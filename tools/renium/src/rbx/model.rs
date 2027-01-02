use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::{Content as RbxContent, Ref as RbxRef, Variant as RbxVariant};
use rbx_dom_weak::{InstanceBuilder as RbxInstanceBuilder, WeakDom as RbxWeakDom};
use rbx_reflection::PropertyDescriptor as RbxPropertyDescriptor;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::app::output::print_json_output;
use crate::app::timing::{log_timing, set_quiet_timings};
use crate::bytecode::edit::{
    bytecode_service_name, collect_settings_subtree_preorder, fresh_id_start,
    insert_unique_rbx_path, instance_path_key, instance_path_parts_key,
    next_editor_settings_id_fast, path_ordinals_from_value, path_segments_from_value,
    push_stored_instances, stored_instances_push, unique_editor_child_name,
};
use crate::bytecode::explorer::explorer_daemon_services;
use crate::bytecode::references::{
    MovedRows, PlacedStores, ReferenceKeys, has_selector, names_by_selector,
};
use crate::bytecode::target::{
    Route, Target, find_parent, place_store_parent, place_store_target, place_texts,
};
use crate::bytecode::{
    FolderSpellings, SourcePathsBefore, bytecode_input_looks_like_settings_file,
    collect_source_path_updates, resolve_bytecode_cli_settings_file,
};
use crate::cli::{
    BytecodeExportModelArgs, BytecodeExportPlaceArgs, BytecodeImportModelArgs, BytecodeRepackArgs,
};
use crate::editor::paths::{
    ServiceScripts, build_editor_instance_paths, build_editor_instance_paths_for_indices,
    build_editor_instance_paths_with_children, build_editor_source_paths_by_index,
    build_editor_source_paths_by_index_with_children, editor_run_context_value,
    infer_source_script, source_paths_with_moved,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::twins;
use crate::project::config;
use crate::project::layout::apply_configured_project_layout;
use crate::project::package_links::local_project_package_paths;
use crate::rbx::decode::rbx_instance_to_settings_records;
use crate::rbx::encode::{
    BytecodeRbxBuildOptions, BytecodeRbxEncoder, OutsideReference, collect_rbx_subtree_preorder,
    name_outside_references, rbx_model_top_level_refs, rbx_property_descriptor,
    settings_root_indices,
};
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, container_class};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, encode_settings_bytecode,
    settings_reference_index,
};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::export::PublishFiles;
use crate::studio::native::editor::rbx_variant_referent;
use crate::system::files::{
    absolutize_under, canonical_path, check_utf8_name, create_output_writer, exact_path_key,
    file_sha256_hex, hex, is_service_settings_file_name, resolve_existing_project_root,
    service_settings_path, validate_filesystem_instance_name, write_bytes_if_changed,
    write_json_file,
};
use crate::system::listing::{Kind, is_apple_double, link_refusal};
use crate::system::text::few;

/// Service roots are addressed by class, even when their saved Name differs.
pub(crate) fn is_service_class(class_name: &str) -> bool {
    // The usual ones are known before the database is read, and so is a name
    // without the capital that each class begins with.
    DEFAULT_SYNC_SERVICES.contains(&class_name)
        || class_name.starts_with(|first: char| first.is_ascii_uppercase())
            && rbx_reflection_database::get().is_ok_and(|database| {
                let class = database.classes.get(class_name);
                class.is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
            })
}

pub(crate) fn rbx_dom_instance_by_path_unique(
    dom: &RbxWeakDom,
    path_segments: &[String],
    path_ordinals: &[usize],
) -> Result<RbxRef> {
    if path_segments.is_empty() {
        bail!("Path selector cannot be empty");
    }
    if path_ordinals.contains(&0) {
        bail!("Path ordinals are 1-based");
    }
    let mut current = vec![dom.root_ref()];
    for (depth, segment) in path_segments.iter().enumerate() {
        let service_root =
            depth == 0 && dom.root().class.as_str() == "DataModel" && is_service_class(segment);
        let ordinal = path_ordinals.get(depth).copied().unwrap_or(1);
        let mut next = Vec::new();
        for parent_ref in &current {
            let Some(parent) = dom.get_by_ref(*parent_ref) else {
                continue;
            };
            let child = parent
                .children()
                .iter()
                .filter_map(|child_ref| {
                    dom.get_by_ref(*child_ref)
                        .filter(|child| {
                            if service_root {
                                child.class.as_str() == segment
                            } else {
                                child.name == *segment
                            }
                        })
                        .map(|_| *child_ref)
                })
                .nth(ordinal.saturating_sub(1));
            if let Some(child) = child {
                next.push(child);
            }
        }
        if next.is_empty() {
            bail!(
                "No matching place path: {}",
                path_segments[..=depth].join(".")
            );
        }
        current = next;
    }
    current.sort_by_key(ToString::to_string);
    current.dedup();
    let [referent] = current.as_slice() else {
        let candidates = current
            .iter()
            .take(8)
            .map(|referent| rbx_dom_instance_path_segments(dom, *referent).join("."))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "Ambiguous place path: {} matched {} instances [{}]. Use --ords.",
            path_segments.join("."),
            current.len(),
            candidates
        );
    };
    Ok(*referent)
}

pub(crate) fn rbx_dom_instance_path_segments(dom: &RbxWeakDom, referent: RbxRef) -> Vec<String> {
    rbx_dom_instance_path_parts(dom, referent).0
}

#[cfg(test)]
thread_local! {
    pub(crate) static PATH_SIBLING_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn rbx_dom_instance_path_parts(
    dom: &RbxWeakDom,
    referent: RbxRef,
) -> (Vec<String>, Vec<usize>) {
    rbx_dom_path_parts_with(dom, referent, 1, |current, parent, name| {
        dom.get_by_ref(parent).map_or(1, |parent| {
            parent
                .children()
                .iter()
                .take_while(|sibling_ref| **sibling_ref != current)
                .inspect(|_| {
                    #[cfg(test)]
                    PATH_SIBLING_VISITS.set(PATH_SIBLING_VISITS.get() + 1);
                })
                .filter(|sibling_ref| {
                    dom.get_by_ref(**sibling_ref)
                        .is_some_and(|sibling| sibling.name == name)
                })
                .count()
                + 1
        })
    })
}

/// Sibling ordinals belong to one immutable hierarchy. Index a parent's
/// children once when a path first needs them, without retaining full paths
/// for instances the caller never asks about.
pub(crate) struct RbxDomPaths<'a> {
    dom: &'a RbxWeakDom,
    /// The number of an instance among its siblings of one name, and whether
    /// it has any.
    ordinals: AHashMap<RbxRef, (usize, bool)>,
    keys: AHashMap<RbxRef, u128>,
}

impl<'a> RbxDomPaths<'a> {
    pub(crate) fn new(dom: &'a RbxWeakDom) -> Self {
        Self {
            dom,
            ordinals: AHashMap::new(),
            keys: AHashMap::new(),
        }
    }

    /// Those of a tree that lost siblings of some instances, which keep the
    /// `numbers` they had among them.
    pub(crate) fn numbered(
        dom: &'a RbxWeakDom,
        numbers: impl Iterator<Item = (RbxRef, usize)>,
    ) -> Self {
        let ordinals = numbers.map(|(instance, number)| (instance, (number, true)));
        Self {
            dom,
            ordinals: ordinals.collect(),
            keys: AHashMap::new(),
        }
    }

    fn number(&mut self, current: RbxRef, parent: RbxRef) -> (usize, bool) {
        if let Some(number) = self.ordinals.get(&current) {
            return *number;
        }
        let dom = self.dom;
        let siblings = dom
            .get_by_ref(parent)
            .map_or(&[][..], |parent| parent.children());
        let siblings = siblings.iter().filter_map(|child| {
            #[cfg(test)]
            PATH_SIBLING_VISITS.set(PATH_SIBLING_VISITS.get() + 1);
            Some((*child, dom.get_by_ref(*child)?.name.as_str()))
        });
        let mut counts = AHashMap::<&str, usize>::new();
        let numbered = siblings.map(|(child, name)| {
            let count = counts.entry(name).or_default();
            *count += 1;
            (child, name, *count)
        });
        for (child, name, ordinal) in numbered.collect::<Vec<_>>() {
            (self.ordinals.entry(child)).or_insert((ordinal, counts[name] > 1));
        }
        self.ordinals.get(&current).copied().unwrap_or((1, false))
    }

    pub(crate) fn parts(&mut self, referent: RbxRef) -> (Vec<String>, Vec<usize>) {
        rbx_dom_path_parts_with(self.dom, referent, 1, |current, parent, _| {
            self.number(current, parent).0
        })
    }

    /// A number for the path of an instance, the same in every tree that has
    /// the path.
    pub(crate) fn key(&mut self, referent: RbxRef) -> u128 {
        let mut unknown = Vec::new();
        let mut key = 0;
        let mut current = referent;
        while let Some(instance) = self.dom.get_by_ref(current) {
            if let Some(known) = self.keys.get(&current) {
                key = *known;
                break;
            }
            unknown.push(current);
            current = instance.parent();
        }
        for current in unknown.into_iter().rev() {
            let part = rbx_dom_path_part(self.dom, current, 1, |current, parent, _| {
                self.number(current, parent).0
            });
            if let Some(part) = part {
                let half = |seed| {
                    let hash = ahash::RandomState::with_seeds(seed, 2, 3, 4);
                    u128::from(hash.hash_one((key, part)))
                };
                key = half(0) << 64 | half(1);
            }
            self.keys.insert(current, key);
        }
        key
    }

    /// The names of a path, each with its number where siblings share it, so
    /// that the path leads to this instance alone.
    pub(crate) fn names(&mut self, referent: RbxRef) -> Vec<(String, Option<usize>)> {
        let (names, numbers) =
            rbx_dom_path_parts_with(self.dom, referent, (1, false), |current, parent, _| {
                self.number(current, parent)
            });
        let numbers = numbers.into_iter();
        let numbers = numbers.map(|(ordinal, shared)| shared.then_some(ordinal));
        names.into_iter().zip(numbers).collect()
    }
}

/// The name an instance adds to a path and its number, which is `of_service`
/// for a service. None for the root of a place.
fn rbx_dom_path_part<T>(
    dom: &RbxWeakDom,
    current: RbxRef,
    of_service: T,
    number: impl FnOnce(RbxRef, RbxRef, &str) -> T,
) -> Option<(&str, T)> {
    let instance = dom.get_by_ref(current)?;
    let parent = instance.parent();
    let in_place = dom.root().class == "DataModel";
    if current == dom.root_ref() && in_place {
        return None;
    }
    let service_root = (current == dom.root_ref() || parent == dom.root_ref() && in_place)
        && is_service_class(instance.class.as_str());
    Some(if service_root {
        (instance.class.as_str(), of_service)
    } else {
        let name = instance.name.as_str();
        (name, number(current, parent, name))
    })
}

/// The names of a path, each with what `number` gives of the instance, or
/// `of_service` for a service.
fn rbx_dom_path_parts_with<T>(
    dom: &RbxWeakDom,
    referent: RbxRef,
    of_service: T,
    mut number: impl FnMut(RbxRef, RbxRef, &str) -> T,
) -> (Vec<String>, Vec<T>)
where
    T: Copy,
{
    let mut segments = Vec::new();
    let mut ordinals = Vec::new();
    let mut current = referent;
    while let Some(instance) = dom.get_by_ref(current) {
        if let Some((name, ordinal)) = rbx_dom_path_part(dom, current, of_service, &mut number) {
            segments.push(name.to_string());
            ordinals.push(ordinal);
        }
        current = instance.parent();
    }
    segments.reverse();
    ordinals.reverse();
    (segments, ordinals)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RbxPlaceFormat {
    Binary,
    Xml,
}

impl RbxPlaceFormat {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "rbxl" | "binary" | "bin" => Ok(Self::Binary),
            "rbxlx" | "xml" => Ok(Self::Xml),
            "renium" => bail!(
                "Invalid place format \"renium\". Use rbxl or rbxlx (to inspect a project's .renium stores, use `rbx f`, `rbx tr`, or `rbx in`)."
            ),
            other => bail!("Invalid place format {other:?}. Use rbxl or rbxlx."),
        }
    }

    pub(crate) fn from_path(path: &Path) -> Result<Self> {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .with_context(|| format!("Cannot infer place format from {}", path.display()))?;
        Self::parse(extension)
    }

    /// The format of a model, by the name of the format or of the file.
    pub(crate) fn of_model(raw: &str) -> Result<Self> {
        match raw
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "rbxm" | "binary" | "bin" => Ok(Self::Binary),
            "rbxmx" | "xml" => Ok(Self::Xml),
            other => bail!("Invalid model format {other:?}. Use rbxm or rbxmx."),
        }
    }

    fn of_model_file(path: &Path) -> Result<Self> {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .with_context(|| format!("Cannot infer model format from {}", path.display()))?;
        Self::of_model(extension)
    }

    /// The format of a file to read, which may also be a model.
    pub(crate) fn of_file(path: &Path) -> Result<Self> {
        let extension = path.extension().and_then(|value| value.to_str());
        match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("rbxm") => Ok(Self::Binary),
            Some("rbxmx") => Ok(Self::Xml),
            _ => Self::from_path(path),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Binary => "rbxl",
            Self::Xml => "rbxlx",
        }
    }

    pub(crate) fn read(self, path: &Path) -> Result<RbxWeakDom> {
        self.read_with_defaults(path, false, None)
    }

    pub(crate) fn read_for_comparison(self, path: &Path) -> Result<RbxWeakDom> {
        self.read_with_defaults(path, true, None)
    }

    /// `read` without the values of a binary file that are their reflection
    /// default bit for bit: those are named by instance instead, so that a
    /// reader states them again where it needs them. Of a class for which `wanted` gives
    /// names, in lower case, only those are read. An XML file is read whole.
    pub(crate) fn read_sparse(
        self,
        path: &Path,
        wanted: &dyn Fn(&str) -> Option<HashSet<String>>,
    ) -> Result<rbx_binary::SparseDom> {
        let (Self::Binary, reader) = self.open(path)? else {
            return Ok(rbx_binary::SparseDom {
                dom: self.read(path)?,
                elided_defaults: HashMap::new(),
            });
        };
        rbx_binary::Deserializer::new()
            .deserialize_sparse_of(reader, wanted)
            .with_context(|| format!("Failed to read {}", path.display()))
    }

    /// The format the file's own content declares, when it declares one. A
    /// place saved as XML under an .rbxl name, or the reverse, still opens
    /// in Studio, which reads the content rather than the name.
    pub(crate) fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"<roblox!") {
            return Some(Self::Binary);
        }
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let head = String::from_utf8_lossy(&text[..text.len().min(256)]);
        head.trim_start().starts_with('<').then_some(Self::Xml)
    }

    /// The file opened, and the format its content declares or else this one.
    fn open(self, path: &Path) -> Result<(Self, BufReader<File>)> {
        let input =
            File::open(path).with_context(|| format!("Failed to read {}", path.display()))?;
        let mut reader = BufReader::new(input);
        let format = std::io::BufRead::fill_buf(&mut reader)
            .ok()
            .and_then(Self::sniff)
            .unwrap_or(self);
        Ok((format, reader))
    }

    /// The instances of a binary file in the order of its tree, each with
    /// its name, its class and, of the properties of a class `kept` names,
    /// those it lists alone; none for an XML file, which is read whole.
    pub(crate) fn read_flat(
        self,
        path: &Path,
        kept: HashMap<String, HashSet<String>>,
    ) -> Result<Option<rbx_binary::FlatDom>> {
        let (Self::Binary, reader) = self.open(path)? else {
            return Ok(None);
        };
        rbx_binary::Deserializer::new()
            .flat_property_filter(Arc::new(kept))
            .deserialize_flat(reader)
            .with_context(|| format!("Failed to read {}", path.display()))
            .map(Some)
    }

    /// `bare_below` names the services of a binary file whose instances are
    /// read with nothing but their `BASE_GEOMETRY_PROPERTIES`.
    fn read_with_defaults(
        self,
        path: &Path,
        elide_defaults: bool,
        bare_below: Option<&HashSet<String>>,
    ) -> Result<RbxWeakDom> {
        let (format, reader) = self.open(path)?;
        (format.decode(reader, elide_defaults, bare_below))
            .with_context(|| format!("Failed to read {}", path.display()))
    }

    fn decode(
        self,
        reader: impl std::io::Read,
        elide_defaults: bool,
        bare_below: Option<&HashSet<String>>,
    ) -> Result<RbxWeakDom> {
        use crate::rbx::encode::{BASE_GEOMETRY_PROPERTIES, RETAINED_DEFAULT_PROPERTIES};
        let named = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        match self {
            Self::Binary => {
                let mut binary = rbx_binary::Deserializer::new()
                    .elide_defaults(elide_defaults)
                    .retain_defaults_for_properties(named(&RETAINED_DEFAULT_PROPERTIES));
                if let Some(services) = bare_below {
                    binary = binary.keep_below(services.clone(), named(&BASE_GEOMETRY_PROPERTIES));
                }
                Ok(binary.deserialize(reader)?)
            }
            Self::Xml => read_xml(reader),
        }
    }

    pub(crate) fn write(self, path: &Path, dom: &RbxWeakDom, roots: &[RbxRef]) -> Result<()> {
        let temporary = crate::system::files::temp_path_for(path);
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_file(&temporary);
        });
        let mut writer = create_output_writer(&temporary)?;
        match self {
            Self::Binary => {
                rbx_binary::to_writer(&mut writer, dom, roots).map_err(anyhow::Error::from)
            }
            Self::Xml => rbx_xml::to_writer(
                &mut writer,
                dom,
                roots,
                rbx_xml::EncodeOptions::new()
                    .property_behavior(rbx_xml::EncodePropertyBehavior::WriteUnknown),
            )
            .map_err(anyhow::Error::from),
        }
        .and_then(|()| Ok(writer.flush()?))
        .with_context(|| format!("Failed to write {}", path.display()))?;
        drop(writer);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        crate::system::files::publish_temp(&temporary, path)
    }
}

/// The instances of a place or model saved as XML. Rojo writes there the
/// Position that its project names, where Studio has a CFrame.
pub(crate) fn read_xml(reader: impl Read) -> Result<RbxWeakDom> {
    let options = rbx_xml::DecodeOptions::new()
        .property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown);
    let mut dom = rbx_xml::from_reader(reader, options)?;
    let cframe = rbx_dom_weak::Ustr::from("CFrame");
    let parts = ["Position", "Orientation", "Rotation"].map(rbx_dom_weak::Ustr::from);
    let placed = dom.descendants().filter(|instance| {
        let has = |name| instance.properties.contains_key(name);
        !has(&cframe) && parts.iter().any(has)
    });
    let placed = placed.map(rbx_dom_weak::Instance::referent);
    for referent in placed.collect::<Vec<_>>() {
        let Some(instance) = dom.get_by_ref_mut(referent) else {
            continue;
        };
        let mut place = None;
        for name in parts {
            if let Some(RbxVariant::Vector3(part)) = instance.properties.get(&name)
                && crate::bytecode::property_derived_from(&instance.class, &name) == Some("CFrame")
            {
                let part = json!([part.x, part.y, part.z]);
                let whole = crate::bytecode::edit::cframe_with_part(place.as_ref(), &name, &part)?;
                place = Some(whole);
                instance.properties.remove(&name);
            }
        }
        let place = place.as_ref();
        let place = place.and_then(crate::project::package_links::LinkCFrame::from_json);
        let place = place.map(|place| RbxVariant::CFrame(place.into()));
        instance
            .properties
            .extend(place.map(|place| (cframe, place)));
    }
    Ok(dom)
}

/// The exported instances of each service by settings id.
pub(crate) type ServiceSettingsRefs = AHashMap<String, AHashMap<String, RbxRef>>;

#[derive(Default)]
pub(crate) struct BytecodeModelExportRefs<'a> {
    /// The service whose store is being encoded, when it is one store of a
    /// project; `by_index` and `by_settings_id` hold its instances.
    pub(crate) service: Option<&'a str>,
    pub(crate) by_index: AHashMap<usize, RbxRef>,
    pub(crate) by_settings_id: AHashMap<&'a str, RbxRef>,
    /// The settings ids of every service of a place build, by service; a
    /// place build keeps the encoded service's own ids here too. Ids are
    /// unique within one store only, so a reference with a path is looked
    /// up under the path's service.
    pub(crate) settings_ids_by_service: Option<Arc<ServiceSettingsRefs>>,
    /// The ids that one instance of the whole build has, for a reference
    /// that names no service.
    pub(crate) global_by_settings_id: Option<Arc<AHashMap<String, RbxRef>>>,
    pub(crate) by_path_key: HashMap<String, RbxRef>,
    pub(crate) global_by_path_key: Option<Arc<HashMap<String, RbxRef>>>,
    pub(crate) by_path_segments_key: HashMap<String, Option<RbxRef>>,
    pub(crate) global_by_path_segments_key: Option<Arc<HashMap<String, Option<RbxRef>>>>,
    pub(crate) global_paths: Option<Arc<crate::rbx::place_paths::PlaceReferencePaths>>,
}

#[derive(Clone, Copy)]
pub(crate) struct BytecodeExportPropertyMetadata<'db> {
    pub(crate) property: Option<&'db RbxPropertyDescriptor<'db>>,
    pub(crate) descriptor: Option<&'db RbxPropertyDescriptor<'db>>,
    pub(crate) serialized_name: rbx_dom_weak::Ustr,
    /// The name scripts know the value by where it is another one. What a store
    /// of an older version holds beside it under this name is stale.
    pub(crate) logical: Option<&'db str>,
    pub(crate) native_setter_property: bool,
    pub(crate) skipped: bool,
}

pub(crate) struct BytecodeExportClassMetadata<'db> {
    pub(crate) name: rbx_dom_weak::Ustr,
    pub(crate) triangle_mesh_part: bool,
    pub(crate) model: bool,
    pub(crate) decal: bool,
    pub(crate) properties: AHashMap<String, BytecodeExportPropertyMetadata<'db>>,
}

// Class names belong to the structural index. Property names are copied only
// on a cache miss, allowing each row's values to be dropped after conversion.
pub(crate) type BytecodeExportMetadata<'doc, 'db> =
    AHashMap<&'doc str, BytecodeExportClassMetadata<'db>>;

#[derive(Default)]
pub(crate) struct BytecodeModelImportRefs {
    pub(crate) new_index_by_ref: AHashMap<RbxRef, usize>,
    pub(crate) new_index_by_dense_ref: Option<Vec<usize>>,
    pub(crate) settings_id_by_ref: HashMap<RbxRef, String>,
    pub(crate) path_segments_by_ref: Arc<HashMap<RbxRef, Vec<String>>>,
    pub(crate) path_ordinals_by_ref: Arc<HashMap<RbxRef, Vec<usize>>>,
}

fn collect_rbx_dom_path_import_refs(
    dom: &RbxWeakDom,
    parent: RbxRef,
    parent_segments: &[String],
    parent_ordinals: &[usize],
    refs_preorder: &mut Vec<RbxRef>,
    path_segments_by_ref: &mut HashMap<RbxRef, Vec<String>>,
    path_ordinals_by_ref: &mut HashMap<RbxRef, Vec<usize>>,
) {
    let Some(parent_instance) = dom.get_by_ref(parent) else {
        return;
    };
    let mut counts = HashMap::<&str, usize>::new();
    for child_ref in parent_instance.children().iter().copied() {
        let Some(child) = dom.get_by_ref(child_ref) else {
            continue;
        };
        let ordinal = counts.entry(child.name.as_str()).or_default();
        *ordinal += 1;
        let service_root = parent == dom.root_ref()
            && parent_instance.class.as_str() == "DataModel"
            && is_service_class(child.class.as_str());
        let mut segments = Vec::with_capacity(parent_segments.len() + 1);
        segments.extend_from_slice(parent_segments);
        segments.push(if service_root {
            child.class.to_string()
        } else {
            child.name.clone()
        });
        let mut ordinals = Vec::with_capacity(parent_ordinals.len() + 1);
        ordinals.extend_from_slice(parent_ordinals);
        ordinals.push(if service_root { 1 } else { *ordinal });
        refs_preorder.push(child_ref);
        path_segments_by_ref.insert(child_ref, segments.clone());
        path_ordinals_by_ref.insert(child_ref, ordinals.clone());
        collect_rbx_dom_path_import_refs(
            dom,
            child_ref,
            &segments,
            &ordinals,
            refs_preorder,
            path_segments_by_ref,
            path_ordinals_by_ref,
        );
    }
}

pub(crate) fn rbx_dom_path_import_refs(
    dom: &RbxWeakDom,
    include_indices: bool,
) -> BytecodeModelImportRefs {
    let mut refs_preorder = Vec::new();
    let mut path_segments_by_ref = HashMap::new();
    let mut path_ordinals_by_ref = HashMap::new();
    if dom.root().class.as_str() == "DataModel" {
        collect_rbx_dom_path_import_refs(
            dom,
            dom.root_ref(),
            &[],
            &[],
            &mut refs_preorder,
            &mut path_segments_by_ref,
            &mut path_ordinals_by_ref,
        );
    } else {
        let root_ref = dom.root_ref();
        let segments = vec![if is_service_class(dom.root().class.as_str()) {
            dom.root().class.to_string()
        } else {
            dom.root().name.clone()
        }];
        let ordinals = vec![1];
        refs_preorder.push(root_ref);
        path_segments_by_ref.insert(root_ref, segments.clone());
        path_ordinals_by_ref.insert(root_ref, ordinals.clone());
        collect_rbx_dom_path_import_refs(
            dom,
            root_ref,
            &segments,
            &ordinals,
            &mut refs_preorder,
            &mut path_segments_by_ref,
            &mut path_ordinals_by_ref,
        );
    }
    let new_index_by_ref = if include_indices {
        refs_preorder
            .iter()
            .copied()
            .enumerate()
            .map(|(index, referent)| (referent, index))
            .collect()
    } else {
        AHashMap::new()
    };
    BytecodeModelImportRefs {
        new_index_by_ref,
        path_segments_by_ref: Arc::new(path_segments_by_ref),
        path_ordinals_by_ref: Arc::new(path_ordinals_by_ref),
        ..Default::default()
    }
}

struct CanonicalSettingsRefTarget {
    service: String,
    index: usize,
    settings_id: String,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
}

fn insert_unique_settings_ref_target(
    map: &mut HashMap<String, Option<usize>>,
    key: String,
    target: usize,
) {
    match map.entry(key) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(Some(target));
        }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            if entry.get().is_some_and(|existing| existing != target) {
                entry.insert(None);
            }
        }
    }
}

pub(crate) fn canonicalize_settings_reference_documents(
    documents: &mut BTreeMap<String, SettingsBytecode>,
    placed: &PlacedStores,
) -> BTreeSet<String> {
    placed.respell(documents, true);
    let changed = canonicalize_settings_reference_documents_scoped(documents, None, placed);
    placed.respell(documents, false);
    changed
}

pub(crate) fn canonicalize_settings_references_for_moves(
    documents: &mut BTreeMap<String, SettingsBytecode>,
    moved: &MovedRows,
    placed: &PlacedStores,
) -> BTreeSet<String> {
    let mut held = documents.values().flat_map(|document| &document.instances);
    if !held
        .any(|row| (row.properties.values().chain(row.attributes.values())).any(names_by_selector))
    {
        return BTreeSet::new();
    }
    placed.respell(documents, true);
    let changed = canonicalize_settings_reference_documents_scoped(documents, Some(moved), placed);
    placed.respell(documents, false);
    changed
}

fn canonicalize_settings_reference_documents_scoped(
    documents: &mut BTreeMap<String, SettingsBytecode>,
    move_scope: Option<&MovedRows>,
    placed: &PlacedStores,
) -> BTreeSet<String> {
    let _span = crate::app::profile::span("references canonicalized");
    // A reference resolves to an instance with one of its selectors. Those
    // of a reference this pass rewrites become those of its target, which
    // are then the keys of the instances the reference may resolve to next.
    let keying = crate::app::profile::span("reference keys");
    let mut keys = ReferenceKeys::default();
    keys.add_documents(documents, move_scope);
    for (service, document) in documents.iter() {
        keys.add_instances(document, &keys.named(service, document));
    }
    drop(keying);
    let targeting = crate::app::profile::span("reference targets");
    let mut targets = Vec::new();
    let mut local_ids = HashMap::<String, HashMap<String, usize>>::new();
    let mut local_indices = HashMap::<String, Vec<Option<usize>>>::new();
    let mut global_ids = HashMap::<String, Option<usize>>::new();
    let mut exact_paths = HashMap::<String, Option<usize>>::new();
    let mut segment_paths = HashMap::<String, Option<usize>>::new();
    for (service, document) in documents.iter() {
        let named = keys.named(service, document);
        let paths = placed.paths(document, service, &named);
        for index in named {
            let instance = &document.instances[index];
            let Some(path) = paths.get(&index) else {
                continue;
            };
            let target = targets.len();
            targets.push(CanonicalSettingsRefTarget {
                service: service.clone(),
                index,
                settings_id: instance.settings_id.clone(),
                path_segments: path.path_segments.clone(),
                path_ordinals: path.path_ordinals.clone(),
            });
            local_indices
                .entry(service.clone())
                .or_insert_with(|| vec![None; document.instances.len()])[index] = Some(target);
            local_ids
                .entry(service.clone())
                .or_default()
                .entry(instance.settings_id.clone())
                .or_insert(target);
            insert_unique_settings_ref_target(
                &mut global_ids,
                instance.settings_id.clone(),
                target,
            );
            insert_unique_settings_ref_target(
                &mut exact_paths,
                instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                target,
            );
            insert_unique_settings_ref_target(
                &mut segment_paths,
                instance_path_key(&path.path_segments),
                target,
            );
        }
    }

    struct CanonicalReferenceContext<'a> {
        targets: &'a [CanonicalSettingsRefTarget],
        local_ids: &'a HashMap<String, HashMap<String, usize>>,
        local_indices: &'a HashMap<String, Vec<Option<usize>>>,
        global_ids: &'a HashMap<String, Option<usize>>,
        exact_paths: &'a HashMap<String, Option<usize>>,
        segment_paths: &'a HashMap<String, Option<usize>>,
        move_scope: Option<&'a MovedRows>,
        placed: &'a PlacedStores,
    }

    fn resolve(
        object: &Map<String, Value>,
        owner_service: &str,
        context: &CanonicalReferenceContext<'_>,
    ) -> Option<usize> {
        if context.move_scope.is_some() && !has_selector(object) {
            return None;
        }
        let persistent_id = object
            .get("settingsId")
            .or_else(|| object.get("instanceId"))
            .and_then(Value::as_str);
        // Settings ids are unique within a store only. A reference with a
        // path names an instance of the path's service, so its id is looked
        // up there first, and an id or index of the owner's store never
        // stands in for a target in another service.
        let path_service = object
            .get("pathSegments")
            .and_then(Value::as_array)
            .and_then(|segments| context.placed.store_of(segments));
        if let Some(target) = path_service
            .and_then(|service| context.local_ids.get(service))
            .zip(persistent_id)
            .and_then(|(ids, id)| ids.get(id))
        {
            return Some(*target);
        }
        // An id the path's service does not have is not looked up in the
        // other stores: the one instance that happens to carry it there is
        // not the target. Only a reference that names no service is.
        if path_service.is_none()
            && let Some(target) = persistent_id
                .and_then(|id| context.global_ids.get(id))
                .copied()
                .flatten()
        {
            return Some(target);
        }
        if let Some(target) = object
            .get("debugId")
            .and_then(Value::as_str)
            .map(|debug_id| format!("debug:{debug_id}"))
            .and_then(|id| context.global_ids.get(&id).copied().flatten())
        {
            return Some(target);
        }
        if let Some(segments) = object
            .get("pathSegments")
            .and_then(path_segments_from_value)
        {
            if let Some(ordinals) = object
                .get("pathOrdinals")
                .and_then(path_ordinals_from_value)
                && segments.len() == ordinals.len()
                && let Some(target) = context
                    .exact_paths
                    .get(&instance_path_parts_key(&segments, &ordinals))
                    .copied()
                    .flatten()
            {
                return Some(target);
            }
            if let Some(target) = context
                .segment_paths
                .get(&instance_path_key(&segments))
                .copied()
                .flatten()
            {
                return Some(target);
            }
        }
        if path_service.is_some_and(|service| service != owner_service) {
            return None;
        }
        if let Some(index) = object
            .get("instanceIndex")
            .and_then(settings_reference_index)
            && let Some(target) = context
                .local_indices
                .get(owner_service)
                .and_then(|indices| indices.get(index))
                .copied()
                .flatten()
        {
            return Some(target);
        }
        persistent_id.and_then(|id| {
            context
                .local_ids
                .get(owner_service)
                .and_then(|ids| ids.get(id))
                .copied()
        })
    }

    fn apply_target(
        object: &mut Map<String, Value>,
        owner_service: &str,
        target: &CanonicalSettingsRefTarget,
        remove_instance_index: bool,
    ) -> bool {
        // A store keeps a reference to one of its own instances as its row.
        // The rest of it here is no change of the store.
        let is_row = target.service == owner_service
            && !remove_instance_index
            && object.contains_key("instanceIndex")
            && !has_selector(object);
        let mut changed = false;
        let settings_id = Value::String(target.settings_id.clone());
        if object.get("settingsId") != Some(&settings_id) {
            object.insert("settingsId".to_string(), settings_id.clone());
            // That of the session it was captured in says nothing beside it.
            object.remove("debugId");
            changed = true;
        }
        if object.contains_key("instanceId") && object.get("instanceId") != Some(&settings_id) {
            object.insert("instanceId".to_string(), settings_id);
            changed = true;
        }
        let path_segments = Value::Array(
            target
                .path_segments
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        );
        if object.get("pathSegments") != Some(&path_segments) {
            object.insert("pathSegments".to_string(), path_segments);
            changed = true;
        }
        let path_ordinals = Value::Array(
            target
                .path_ordinals
                .iter()
                .map(|ordinal| json!(*ordinal as u64))
                .collect(),
        );
        if object.get("pathOrdinals") != Some(&path_ordinals) {
            object.insert("pathOrdinals".to_string(), path_ordinals);
            changed = true;
        }
        if (target.service != owner_service || remove_instance_index)
            && object.remove("instanceIndex").is_some()
        {
            changed = true;
        }
        changed && !is_row
    }

    fn selected(
        context: &CanonicalReferenceContext<'_>,
        owner_service: &str,
        owner_index: usize,
        target: &CanonicalSettingsRefTarget,
    ) -> bool {
        context.move_scope.is_none_or(|scope| {
            let holds = |rows: &HashMap<String, HashSet<usize>>, service: &str, row| {
                rows.get(service).is_some_and(|rows| rows.contains(row))
            };
            holds(&scope.arrived, owner_service, &owner_index)
                || holds(&scope.moved, &target.service, &target.index)
        })
    }

    fn visit(
        value: &mut Value,
        owner_service: &str,
        owner_index: usize,
        context: &CanonicalReferenceContext<'_>,
    ) -> bool {
        match value {
            Value::Array(values) => {
                let mut changed = false;
                for value in values {
                    changed = visit(value, owner_service, owner_index, context) || changed;
                }
                changed
            }
            Value::Object(object) => {
                let direct_target = (object.get("_type").and_then(Value::as_str) == Some("Ref"))
                    .then(|| resolve(object, owner_service, context))
                    .flatten();
                let mut changed = direct_target
                    .and_then(|index| context.targets.get(index))
                    .filter(|target| selected(context, owner_service, owner_index, target))
                    .is_some_and(|target| {
                        apply_target(object, owner_service, target, context.move_scope.is_some())
                    });
                let wrapped_target = object
                    .get("Ref")
                    .and_then(Value::as_object)
                    .and_then(|reference| resolve(reference, owner_service, context));
                if let Some(target) = wrapped_target
                    .and_then(|index| context.targets.get(index))
                    .filter(|target| selected(context, owner_service, owner_index, target))
                    && let Some(reference) = object.get_mut("Ref").and_then(Value::as_object_mut)
                {
                    changed = apply_target(
                        reference,
                        owner_service,
                        target,
                        context.move_scope.is_some(),
                    ) || changed;
                }
                for nested in object.values_mut() {
                    changed = visit(nested, owner_service, owner_index, context) || changed;
                }
                changed
            }
            _ => false,
        }
    }

    drop(targeting);
    let context = CanonicalReferenceContext {
        targets: &targets,
        local_ids: &local_ids,
        local_indices: &local_indices,
        global_ids: &global_ids,
        exact_paths: &exact_paths,
        segment_paths: &segment_paths,
        move_scope,
        placed,
    };
    let _rewritten = crate::app::profile::span("references rewritten");
    let mut changed_services = BTreeSet::new();
    for (service, document) in documents.iter_mut() {
        let instances = document.instances.par_iter_mut().enumerate();
        let changed = instances.map(|(index, instance)| {
            let mut changed = false;
            let values = instance.properties.values_mut();
            for value in values.chain(instance.attributes.values_mut()) {
                changed |= visit(value, service, index, &context);
            }
            changed
        });
        if changed.reduce(|| false, |one, other| one || other) {
            changed_services.insert(service.clone());
        }
    }
    changed_services
}

pub(crate) fn imported_instance_index(
    refs: &BytecodeModelImportRefs,
    referent: RbxRef,
) -> Option<usize> {
    if let Some(dense) = refs.new_index_by_dense_ref.as_ref() {
        return referent
            .as_u128()
            .and_then(|value| usize::try_from(value).ok())
            .and_then(|value| value.checked_sub(1))
            .and_then(|index| dense.get(index).copied())
            .filter(|index| *index != usize::MAX);
    }
    refs.new_index_by_ref.get(&referent).copied()
}

pub(crate) struct BytecodeModelImportOutcome {
    pub(crate) root_settings_ids: Vec<String>,
    pub(crate) settings_ids: Vec<String>,
    pub(crate) source_writes: Vec<Value>,
    source_files: BTreeMap<PathBuf, Vec<u8>>,
    pub(crate) source_by_settings_id: BTreeMap<String, Vec<u8>>,
}

pub(crate) struct RbxPlaceBuild {
    pub(crate) import_rows: crate::rbx::import_rows::ImportRowCandidates,
    pub(crate) omitted_properties_by_ref: HashMap<RbxRef, HashSet<String>>,
    pub(crate) dom: RbxWeakDom,
    pub(crate) settings_ids_by_ref: HashMap<RbxRef, String>,
    pub(crate) service_roots: Vec<(String, RbxRef)>,
    pub(crate) total_instances: usize,
    pub(crate) has_package_links: bool,
    pub(crate) omitted_properties_by_class: HashMap<String, HashSet<String>>,
    pub(crate) logical_properties_by_ref: HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    pub(crate) unresolved_reference_properties_by_ref: HashMap<RbxRef, HashSet<rbx_dom_weak::Ustr>>,
    pub(crate) outside_references: Vec<OutsideReference>,
    pub(crate) left_folders: Vec<String>,
}

pub(crate) fn source_only_settings_document(
    service_dir: &Path,
    service: &str,
) -> Result<SettingsBytecode> {
    let (mut document, files) =
        source_settings_document(service_dir, service, None, &[], &|_| true)?;
    for (instance, file) in document.instances.iter_mut().zip(files) {
        if let Some(file) = file {
            let text = config::lent::read_script(&file)
                .with_context(|| format!("{} is not valid UTF-8", file.display()))?;
            instance.properties.insert("Source".into(), text.into());
        }
    }
    Ok(document)
}

/// `source_only_settings_document` without the texts of the scripts.
pub(crate) fn source_rows_document(service_dir: &Path, service: &str) -> Result<SettingsBytecode> {
    source_rows(service_dir, service, None).map(|(document, _)| document)
}

/// The rows of a service folder and their files, or only of what is on the
/// way to `target` and below it.
pub(crate) fn source_rows(
    service_dir: &Path,
    service: &str,
    target: Option<&[String]>,
) -> Result<SourceRows> {
    let Some(target) = target.map(|target| target.join("/")) else {
        return source_settings_document(service_dir, service, None, &[], &|_| true);
    };
    let enters = |folder: &str| {
        let shared = folder.len().min(target.len());
        let ends = |path: &str| matches!(path.as_bytes().get(shared), None | Some(b'/'));
        folder.as_bytes()[..shared].eq_ignore_ascii_case(&target.as_bytes()[..shared])
            && ends(folder)
            && ends(&target)
    };
    source_settings_document(service_dir, service, None, &[], &enters)
}

pub(crate) fn source_structure_settings_document(
    service_dir: &Path,
    service: &str,
    naming: &config::ProjectScriptNaming,
    excluded_sources: &[PathBuf],
) -> Result<SettingsBytecode> {
    let excluded = excluded_sources;
    source_settings_document(service_dir, service, Some(naming), excluded, &|_| true)
        .map(|(document, _)| document)
}

/// `source_structure_settings_document` with no other folders than those on
/// the way to `targets`, for a look at what stands there.
pub(crate) fn source_structure_along(
    service_dir: &Path,
    service: &str,
    naming: &config::ProjectScriptNaming,
    excluded_sources: &[PathBuf],
    targets: &[Vec<String>],
) -> Result<SettingsBytecode> {
    let targets = targets.iter().map(|target| target.join("/"));
    let targets = targets.collect::<Vec<_>>();
    let enters = |folder: &str| {
        let leads_to = |target: &String| {
            let below = target.strip_prefix(folder);
            below.is_some_and(|below| below.is_empty() || below.starts_with('/'))
        };
        targets.iter().any(leads_to)
    };
    let excluded = excluded_sources;
    source_settings_document(service_dir, service, Some(naming), excluded, &enters)
        .map(|(document, _)| document)
}

/// The instances of a service folder without a store, and the file of each
/// that is a script.
pub(crate) type SourceRows = (SettingsBytecode, Vec<Option<PathBuf>>);

fn source_settings_document(
    service_dir: &Path,
    service: &str,
    naming: Option<&config::ProjectScriptNaming>,
    excluded_sources: &[PathBuf],
    enters: &dyn Fn(&str) -> bool,
) -> Result<SourceRows> {
    let root_class = if DEFAULT_SYNC_SERVICES.contains(&service) || is_service_class(service) {
        service
    } else {
        "Folder"
    };
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            source_projection_settings_id(service, service, "service"),
            service.to_string(),
            root_class.to_string(),
            None,
        )],
    };
    let mut rows = (document, vec![None]);
    let excluded_source_keys = excluded_sources
        .iter()
        .map(|path| {
            let key = exact_path_key(path);
            if cfg!(any(windows, target_os = "macos")) {
                key.to_ascii_lowercase()
            } else {
                key
            }
        })
        .collect::<Vec<_>>();
    let options = SourceSettingsOptions {
        naming,
        excluded_source_keys: &excluded_source_keys,
        enters,
    };
    if service_dir.is_dir() {
        let entries = directory_entries(service_dir)?;
        append_source_only_children(
            &mut rows,
            (service_dir, entries),
            service,
            0,
            service,
            &options,
        )?;
    }
    Ok(rows)
}

struct SourceSettingsOptions<'a> {
    naming: Option<&'a config::ProjectScriptNaming>,
    excluded_source_keys: &'a [String],
    /// Whether the folder at a path, from the service on, is looked into.
    enters: &'a dyn Fn(&str) -> bool,
}

struct Entry {
    path: PathBuf,
    name: OsString,
    /// None for a script that is left at its source (`lent`).
    of: Option<fs::FileType>,
}

fn directory_entries(directory: &Path) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let lent = config::lent::names_in(directory);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if !lent.contains(&name) && !is_apple_double(&entry.path()) {
            entries.push(Entry {
                path: entry.path(),
                name,
                of: Some(entry.file_type()?),
            });
        }
    }
    entries.extend(lent.into_iter().map(|name| Entry {
        path: directory.join(&name),
        name,
        of: None,
    }));
    Ok(entries)
}

/// What an entry of a folder stands for; none where a link leads nowhere.
fn kind_of(entry: &Entry) -> Result<Option<Kind>> {
    let kind = match entry.of {
        Some(of) => Kind::at(&entry.path, of),
        None => Some(Kind::File),
    };
    let refused = (kind == Some(Kind::Link)).then(|| link_refusal(&entry.path));
    match refused.flatten() {
        Some(refusal) => bail!(refusal),
        None => Ok(kind),
    }
}

/// The class and properties a source directory has as an instance: those of
/// the script in its init file, or a container's below a `parent_class`.
pub(crate) fn source_directory_instance(
    directory: &Path,
    parent_class: &str,
    naming: &config::ProjectScriptNaming,
) -> Result<(String, Map<String, Value>)> {
    let entries = directory_entries(directory)?;
    let (class_name, properties, _) =
        directory_instance(directory, &entries, parent_class, naming)?;
    Ok((class_name, properties))
}

/// `source_directory_instance` of a directory with these `entries`, and its
/// init file.
fn directory_instance(
    directory: &Path,
    entries: &[Entry],
    parent_class: &str,
    naming: &config::ProjectScriptNaming,
) -> Result<(String, Map<String, Value>, Option<PathBuf>)> {
    let mut init_sources = Vec::new();
    for child in entries {
        if kind_of(child)? != Some(Kind::File) {
            continue;
        }
        let name = child.name.to_string_lossy();
        if let Some((class_name, None, run_context)) = infer_source_script(&name, naming) {
            init_sources.push((child.path.clone(), class_name, run_context));
        }
    }
    if naming.apart && init_sources.len() > 1 {
        let order = |(path, ..): &(PathBuf, _, _)| twins::init_order(naming, path);
        init_sources.sort_by_key(order);
        init_sources.truncate(1);
    }
    let [(source_path, class_name, run_context)] = init_sources.as_slice() else {
        if init_sources.is_empty() {
            let name = directory.file_name().unwrap_or_default().to_string_lossy();
            let class_name = container_class(parent_class, &name);
            return Ok((class_name.to_string(), Map::new(), None));
        }
        bail!(
            "{} contains more than one init source file",
            directory.display()
        );
    };
    let mut properties = Map::new();
    if let Some(run_context) = run_context {
        properties.insert(
            "RunContext".to_string(),
            editor_run_context_value(run_context),
        );
    }
    let file = Some(source_path.clone());
    Ok(((*class_name).to_string(), properties, file))
}

fn append_source_only_children(
    rows: &mut SourceRows,
    (directory, mut entries): (&Path, Vec<Entry>),
    service: &str,
    parent_index: usize,
    path_key: &str,
    options: &SourceSettingsOptions<'_>,
) -> Result<()> {
    let cached;
    let resolved_naming = match options.naming {
        Some(naming) => naming,
        None => {
            cached = config::cached_script_naming(directory);
            &cached
        }
    };
    entries.sort_by_cached_key(|entry| entry.name.to_string_lossy().to_ascii_lowercase());
    twins::luau_first(&mut entries, |entry| &entry.path);
    for entry in entries {
        let path = entry.path.as_path();
        check_utf8_name(path)?;
        let physical_key = exact_path_key(path);
        let physical_key = if cfg!(any(windows, target_os = "macos")) {
            physical_key.to_ascii_lowercase()
        } else {
            physical_key
        };
        if options.excluded_source_keys.iter().any(|excluded_key| {
            physical_key == *excluded_key
                || physical_key
                    .strip_prefix(excluded_key)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            continue;
        }
        let file_name = entry.name.to_string_lossy().into_owned();
        if is_service_settings_file_name(&file_name) {
            continue;
        }
        let kind = kind_of(&entry)?;
        if kind == Some(Kind::Folder) {
            let child_path_key = format!("{path_key}/{file_name}");
            if !(options.enters)(&child_path_key) {
                continue;
            }
            let entries = directory_entries(path)?;
            let parent_class = &rows.0.instances[parent_index].class_name;
            let (class_name, properties, file) =
                directory_instance(path, &entries, parent_class, resolved_naming)?;
            let index = rows.1.len();
            rows.1.push(file);
            rows.0.instances.push(SettingsBytecodeInstance {
                settings_id: source_projection_settings_id(service, &child_path_key, &class_name),
                name: file_name.clone(),
                class_name,
                parent_index: Some(parent_index),
                properties,
                attributes: Map::new(),
            });
            let directory = (path, entries);
            append_source_only_children(rows, directory, service, index, &child_path_key, options)?;
            continue;
        }
        if kind != Some(Kind::File) {
            continue;
        }
        let Some((class_name, leaf_name, run_context)) =
            infer_source_script(&file_name, resolved_naming)
        else {
            continue;
        };
        let Some(name) = leaf_name else {
            continue;
        };
        let child_path_key = format!("{path_key}/{file_name}");
        let mut properties = Map::new();
        if let Some(run_context) = run_context {
            properties.insert(
                "RunContext".to_string(),
                editor_run_context_value(run_context),
            );
        }
        rows.1.push(Some(entry.path));
        rows.0.instances.push(SettingsBytecodeInstance {
            settings_id: source_projection_settings_id(service, &child_path_key, class_name),
            name,
            class_name: class_name.to_string(),
            parent_index: Some(parent_index),
            properties,
            attributes: Map::new(),
        });
    }
    Ok(())
}

fn source_projection_settings_id(service: &str, path: &str, class_name: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(service.as_bytes());
    digest.update([0]);
    digest.update(path.as_bytes());
    digest.update([0]);
    digest.update(class_name.as_bytes());
    format!("source:{}", hex(&digest.finalize()))
}

pub(crate) fn bytecode_export_model(mut args: BytecodeExportModelArgs) -> Result<()> {
    place_store_target(
        &mut args.input,
        Some(args.service.as_str()),
        &mut args.selector.target,
    )?;
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        Some(args.service.as_str()),
    )?;
    let store = crate::bytecode::read_store_with_files(&settings_file)?;
    let service = bytecode_service_name(&store.0, &settings_file, &service_hint);
    let root_index = Target::of(&args.selector)?.find(&store.0, &settings_file)?;
    let root_id = store.0.instances[root_index].settings_id.clone();
    let format = match args.format.as_deref() {
        Some(raw) => RbxPlaceFormat::of_model(raw)?,
        None => RbxPlaceFormat::of_model_file(&args.output)?,
    };
    let output = (args.output.as_path(), format);
    let (instances, warning) = write_model(store, &settings_file, &service, root_index, output)?;
    let mut result = json!({
        "ok": true,
        "settingsFile": settings_file,
        "service": service,
        "output": args.output,
        "format": match format {
            RbxPlaceFormat::Binary => "rbxm",
            RbxPlaceFormat::Xml => "rbxmx",
        },
        "rootSettingsIds": [root_id],
        "instances": instances,
    });
    if let Some(warning) = warning {
        result["warning"] = json!(warning);
    }
    print_json_output(&result, args.pretty)
}

/// Writes the instance `target` names in the `stores` as a model, as
/// `write_model` does.
pub(crate) fn build_project_model(
    stores: ServiceFolders<'_>,
    target: &config::ProjectTarget,
    output: &Path,
) -> Result<(usize, Option<String>)> {
    let format = RbxPlaceFormat::of_model_file(output)?;
    let path = match target {
        config::ProjectTarget::Shorthand(path) => path.clone(),
        config::ProjectTarget::Structured { segments, .. } => json!(segments).to_string(),
    };
    let names = Route::of(&path).names();
    let service =
        (names.iter().find(|name| *name != "game")).context("The build target is empty")?;
    let service_dir = stores.folder(service);
    let settings_file = service_settings_path(&service_dir);
    let store = match (settings_file.exists(), service_dir.is_dir()) {
        (true, _) => crate::bytecode::read_store_with_files(&settings_file)?,
        (false, true) => {
            let scripts = source_only_settings_document(&service_dir, service)?;
            (scripts, None, Vec::new())
        }
        (false, false) => {
            return Err(crate::bytecode::missing_service_store_error(&settings_file));
        }
    };
    let target = Target {
        ordinals: target.ordinals(),
        ..Target::path(&path)
    };
    let root_index = target.find(&store.0, &settings_file)?;
    write_model(store, &settings_file, service, root_index, (output, format))
}

/// Writes an instance of a store with what stands below it as a model. Gives
/// the number of instances and what the model does not hold.
fn write_model(
    (mut document, mut rows, moved): crate::bytecode::StoreWithFiles,
    settings_file: &Path,
    service: &str,
    root_index: usize,
    (output, format): (&Path, RbxPlaceFormat),
) -> Result<(usize, Option<String>)> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let children_by_parent = settings_children_by_parent(&document);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
    // An export reads the values of its subtree and, for the size a mesh
    // had before the models above it scaled it, of those models.
    let mut read = subtree.clone();
    let mut above = document.instances[root_index].parent_index;
    while let Some(index) = above.filter(|_| read.len() <= document.instances.len()) {
        read.push(index);
        above = document.instances[index].parent_index;
    }
    crate::bytecode::fill_rows(&mut document, rows.as_mut(), &read)?;
    let service_dir = crate::project::storage::source_directory(settings_file);
    let moved = (moved.into_iter().map(|(file, place)| (place, file))).collect::<HashMap<_, _>>();
    // Without a store the scripts hold their texts.
    let source_paths = match settings_file.exists() {
        true => source_paths_with_moved(&document, service, &service_dir, &subtree, &moved),
        false => vec![None; subtree.len()],
    };
    let mut instance_paths = build_editor_instance_paths_for_indices(&document, service, &subtree);

    let mut export_refs = BytecodeModelExportRefs {
        service: Some(service),
        by_index: AHashMap::with_capacity(subtree.len()),
        by_settings_id: AHashMap::with_capacity(subtree.len()),
        by_path_key: HashMap::with_capacity(subtree.len()),
        by_path_segments_key: HashMap::with_capacity(subtree.len()),
        ..Default::default()
    };
    for index in subtree.iter().copied() {
        let referent = RbxRef::new();
        export_refs.by_index.insert(index, referent);
        if let Some(instance) = document.instances.get(index) {
            export_refs
                .by_settings_id
                .insert(instance.settings_id.as_str(), referent);
        }
        if let Some(path) = instance_paths.remove(&index) {
            insert_unique_rbx_path(
                &mut export_refs.by_path_segments_key,
                instance_path_key(&path.path_segments),
                referent,
            );
            export_refs.by_path_key.insert(
                instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                referent,
            );
        }
    }

    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let mut metadata = BytecodeExportMetadata::new();
    let mut encoder = BytecodeRbxEncoder::new(&document, database, &mut metadata, &export_refs);
    let mut outside = Vec::new();
    for (index, source_path) in subtree.iter().copied().zip(&source_paths) {
        let parent_ref = if index == root_index {
            dom.root_ref()
        } else {
            let parent_index = document.instances[index]
                .parent_index
                .ok_or_else(|| anyhow::anyhow!("Export subtree contains a detached child"))?;
            *export_refs
                .by_index
                .get(&parent_index)
                .ok_or_else(|| anyhow::anyhow!("Export subtree is missing parent referent"))?
        };
        let builder = encoder.build(
            index,
            BytecodeRbxBuildOptions {
                source_path: source_path
                    .as_ref()
                    .map(|path| moved.get(path).unwrap_or(path).as_path()),
                outside_references: Some(&mut outside),
                ..Default::default()
            },
        )?;
        dom.insert(parent_ref, builder);
    }

    crate::rbx::encode::normalize_export_dom(&mut dom, database, true);
    crate::rbx::encode::finish_place_dom(&mut dom);
    let root_ref = *export_refs
        .by_index
        .get(&root_index)
        .ok_or_else(|| anyhow::anyhow!("Export root referent missing"))?;
    name_outside_references(&document, outside.iter_mut());
    let left_empty = settle_outside_references(&mut dom, outside);
    format.write(output, &dom, &[root_ref])?;
    Ok((subtree.len(), left_empty))
}

/// Points the references that lead out of a build at their targets, where
/// `dom` holds these. Says which ones stay empty.
fn settle_outside_references(
    dom: &mut RbxWeakDom,
    references: Vec<OutsideReference>,
) -> Option<String> {
    let mut empty = BTreeMap::<String, (String, usize)>::new();
    for reference in references {
        let target = (reference.path.as_ref()).and_then(|(segments, ordinals)| {
            rbx_dom_instance_by_path_unique(dom, segments, ordinals).ok()
        });
        if let Some(target) = target {
            reference.point_at(target, dom);
        } else {
            let from = empty.entry(reference.to);
            from.or_insert((reference.from, 0)).1 += 1;
        }
    }
    let empty = empty
        .into_iter()
        .map(|(to, (from, count))| match count {
            1 => format!("{from} (to {to})"),
            count => format!("{from} and {} more (to {to})", count - 1),
        })
        .collect::<Vec<_>>();
    (!empty.is_empty()).then(|| {
        format!(
            "Left empty, as the file does not hold what they refer to: {}",
            few(&empty)
        )
    })
}

pub(crate) fn encode_settings_model(document: &SettingsBytecode, binary: bool) -> Result<Vec<u8>> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let root_indices = settings_root_indices(document);
    if root_indices.is_empty() {
        bail!("Model owner has no root instance");
    }
    let service = document.instances[root_indices[0]].name.as_str();
    let paths = build_editor_instance_paths(document, service);
    let mut refs = BytecodeModelExportRefs {
        by_index: AHashMap::with_capacity(document.instances.len()),
        by_settings_id: AHashMap::with_capacity(document.instances.len()),
        by_path_key: HashMap::with_capacity(document.instances.len()),
        by_path_segments_key: HashMap::with_capacity(document.instances.len()),
        ..Default::default()
    };
    for (index, instance) in document.instances.iter().enumerate() {
        let digest = Sha256::digest(instance.settings_id.as_bytes());
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        let value = u128::from_be_bytes(bytes).max(1);
        let referent = RbxRef::some(value);
        refs.by_index.insert(index, referent);
        refs.by_settings_id
            .insert(instance.settings_id.as_str(), referent);
        if let Some(Some(path)) = paths.get(index) {
            insert_unique_rbx_path(
                &mut refs.by_path_segments_key,
                instance_path_key(&path.path_segments),
                referent,
            );
            refs.by_path_key.insert(
                instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                referent,
            );
        }
    }
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let mut metadata = BytecodeExportMetadata::new();
    let mut encoder = BytecodeRbxEncoder::new(document, database, &mut metadata, &refs);
    for index in 0..document.instances.len() {
        let parent = document.instances[index]
            .parent_index
            .and_then(|parent| refs.by_index.get(&parent).copied())
            .unwrap_or_else(|| dom.root_ref());
        let builder = encoder.build(index, BytecodeRbxBuildOptions::default())?;
        dom.insert(parent, builder);
    }
    let roots = root_indices
        .iter()
        .map(|index| refs.by_index[index])
        .collect::<Vec<_>>();
    crate::rbx::encode::normalize_export_dom(&mut dom, database, true);
    crate::rbx::encode::finish_place_dom(&mut dom);
    let mut output = Vec::new();
    if binary {
        rbx_binary::to_writer(&mut output, &dom, &roots)
            .context("Failed to encode binary model")?;
    } else {
        rbx_xml::to_writer_default(&mut output, &dom, &roots)
            .context("Failed to encode XML model")?;
    }
    Ok(output)
}

fn export_value_needs_path_refs(
    value: &Value,
    service: &str,
    ids_by_service: &ServiceSettingsRefs,
    global_ids: &AHashMap<String, RbxRef>,
) -> bool {
    match value {
        Value::Array(values) => values
            .iter()
            .filter(|value| matches!(value, Value::Array(_) | Value::Object(_)))
            .any(|value| export_value_needs_path_refs(value, service, ids_by_service, global_ids)),
        Value::Object(object) => {
            let typed = object.get("_type").and_then(Value::as_str) == Some("Ref");
            let reference = if typed {
                Some(object)
            } else {
                object.get("Ref").and_then(Value::as_object)
            };
            if let Some(reference) = reference {
                // Ids are unique within one store only: a reference with a
                // path resolves by the ids of the path's service, and one
                // without by this store's or the one store that has the id.
                let path_service = reference
                    .get("pathSegments")
                    .and_then(Value::as_array)
                    .and_then(|segments| segments.first())
                    .and_then(Value::as_str);
                let service_has = |service: &str, id: &str| {
                    ids_by_service
                        .get(service)
                        .is_some_and(|ids| ids.contains_key(id))
                };
                let resolved_id = reference
                    .get("settingsId")
                    .or_else(|| reference.get("instanceId"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| match path_service {
                        Some(target) => service_has(target, id),
                        None => service_has(service, id) || global_ids.contains_key(id),
                    });
                if !resolved_id && reference.contains_key("pathSegments") {
                    return true;
                }
                if typed {
                    return false;
                }
            }
            object
                .values()
                .filter(|value| matches!(value, Value::Array(_) | Value::Object(_)))
                .any(|value| {
                    export_value_needs_path_refs(value, service, ids_by_service, global_ids)
                })
        }
        _ => false,
    }
}

/// Prepared input can transfer its ownership to the builder. The identity
/// indexes own only IDs, so they do not keep a converted service's values alive.
pub(crate) enum RbxPlaceDocument<'a> {
    Borrowed(&'a SettingsBytecode),
    Owned(SettingsBytecode),
    Shared(Arc<SettingsBytecode>),
    Selected {
        document: SettingsBytecode,
        source_paths: Vec<Option<PathBuf>>,
    },
    File {
        structure: SettingsBytecode,
        path: PathBuf,
        bytes: Vec<u8>,
    },
}

impl std::ops::Deref for RbxPlaceDocument<'_> {
    type Target = SettingsBytecode;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(document) => document,
            Self::Owned(document) | Self::Selected { document, .. } => document,
            Self::Shared(document) => document,
            Self::File { structure, .. } => structure,
        }
    }
}

impl RbxPlaceDocument<'_> {
    pub(crate) fn from_file_bytes(path: PathBuf, bytes: Vec<u8>) -> Result<Self> {
        let structure = SettingsBytecode::decode_structure(&bytes).with_context(|| {
            format!(
                "Failed to decode {}; repair or refresh this store before retrying the import",
                path.display()
            )
        })?;
        Ok(Self::File {
            structure,
            path,
            bytes,
        })
    }

    /// Gives each Script of a store file its RunContext, which names its
    /// source file.
    fn read_script_contexts(&mut self) -> Result<()> {
        let Self::File {
            structure, bytes, ..
        } = self
        else {
            return Ok(());
        };
        let scripts = (0..structure.instances.len())
            .filter(|index| structure.instances[*index].class_name == "Script")
            .collect::<Vec<_>>();
        if scripts.is_empty() {
            return Ok(());
        }
        let columns = crate::settings::bytecode::property_edit::retained_row_columns(bytes)?;
        let context = crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
        columns.give(structure, &scripts, context)
    }

    fn into_consumable(self) -> Self {
        match self {
            Self::Shared(document) => match Arc::try_unwrap(document) {
                Ok(document) => Self::Owned(document),
                Err(document) => Self::Shared(document),
            },
            other => other,
        }
    }

    fn to_mut(&mut self) -> &mut SettingsBytecode {
        if let Self::Borrowed(document) = self {
            *self = Self::Owned((*document).clone());
        }
        match self {
            Self::Owned(document) => document,
            Self::Shared(document) => Arc::make_mut(document),
            Self::Borrowed(_) | Self::File { .. } | Self::Selected { .. } => unreachable!(),
        }
    }

    fn load(self) -> Result<Self> {
        let Self::File {
            mut structure,
            path,
            bytes,
        } = self
        else {
            return Ok(self);
        };
        let mut columns = crate::settings::bytecode::property_edit::retained_row_columns(&bytes)?;
        drop(bytes);
        for row in &mut structure.instances {
            row.properties.clear();
        }
        // The structure and columns came from one captured file snapshot.
        let count = structure.instances.len();
        if count != 0 {
            columns.materialize(&mut structure, 0..count).with_context(|| {
                format!(
                    "Failed to decode {}; repair or refresh this store before retrying the import",
                    path.display()
                )
            })?;
        }
        columns.finish()?;
        Ok(Self::Owned(structure))
    }

    fn release(self) {
        let document = match self {
            Self::Owned(document) | Self::Selected { document, .. } => Some(document),
            Self::Shared(document) => Arc::into_inner(document),
            Self::Borrowed(_) => None,
            Self::File { structure, .. } => Some(structure),
        };
        if let Some(document) = document {
            rayon::spawn(move || crate::settings::equivalence::drop_settings_document(document));
        }
    }
}

struct PlaceRowValues {
    properties: Map<String, Value>,
    attributes: Map<String, Value>,
    initial_size: Option<rbx_dom_weak::types::Vector3>,
}

fn read_place_chunk_values(
    document: &SettingsBytecode,
    columns: &mut crate::settings::bytecode::property_edit::RetainedRowColumns,
    rows: std::ops::Range<usize>,
    ancestor_scales: &[Option<f32>],
    database: &rbx_reflection::ReflectionDatabase<'_>,
) -> Result<Vec<(usize, Option<PlaceRowValues>)>> {
    let mut classes = AHashMap::new();
    let values = columns.materialize_values(rows.clone())?;
    Ok(rows
        .zip(values)
        .map(|(index, values)| {
            let row = &document.instances[index];
            let mesh = *classes.entry(row.class_name.as_str()).or_insert_with(|| {
                crate::rbx::decode::rbx_reflection_class_is_a(
                    database,
                    &row.class_name,
                    "TriangleMeshPart",
                )
            });
            let initial_size = crate::rbx::encode::synthesized_mesh_initial_size_from_values(
                &row.class_name,
                &values.properties,
                mesh,
                || ancestor_scales[index],
            );
            (
                index,
                Some(PlaceRowValues {
                    properties: values.properties,
                    attributes: values.attributes,
                    initial_size,
                }),
            )
        })
        .collect())
}

fn take_place_row_values(
    document: &mut RbxPlaceDocument<'_>,
    database: &rbx_reflection::ReflectionDatabase<'_>,
) -> Option<Vec<Option<PlaceRowValues>>> {
    let RbxPlaceDocument::Owned(document) = document else {
        return None;
    };
    // Geometry synthesis reads ancestor values. Preserve its existing result
    // before any property map is consumed; no caller has to keep those maps.
    let mut classes = AHashMap::new();
    let sizes = document
        .instances
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let mesh = *classes.entry(row.class_name.as_str()).or_insert_with(|| {
                crate::rbx::decode::rbx_reflection_class_is_a(
                    database,
                    &row.class_name,
                    "TriangleMeshPart",
                )
            });
            crate::rbx::encode::synthesized_mesh_initial_size_for_rbx_export_class(
                document, index, mesh,
            )
        })
        .collect::<Vec<_>>();
    drop(classes);
    Some(
        document
            .instances
            .iter_mut()
            .zip(sizes)
            .map(|(row, initial_size)| {
                Some(PlaceRowValues {
                    properties: std::mem::take(&mut row.properties),
                    attributes: std::mem::take(&mut row.attributes),
                    initial_size,
                })
            })
            .collect(),
    )
}

/// Where the services of a project stand: below its root, but for those that
/// stand elsewhere.
#[derive(Clone, Copy)]
pub(crate) struct ServiceFolders<'a> {
    pub(crate) root: &'a Path,
    pub(crate) elsewhere: Option<&'a HashMap<String, PathBuf>>,
}

impl ServiceFolders<'_> {
    pub(crate) fn folder(&self, service: &str) -> PathBuf {
        let elsewhere = self.elsewhere.and_then(|folders| folders.get(service));
        elsewhere.map_or_else(|| self.root.join(service), Clone::clone)
    }
}

impl<'a, P: AsRef<Path> + ?Sized> From<&'a P> for ServiceFolders<'a> {
    fn from(root: &'a P) -> Self {
        Self {
            root: root.as_ref(),
            elsewhere: None,
        }
    }
}

pub(crate) fn build_rbx_place<'a>(
    stores: impl Into<ServiceFolders<'a>>,
    services: Vec<String>,
    document_overrides: Option<&HashMap<String, &SettingsBytecode>>,
    allow_unrepresentable_properties: bool,
    import_properties: impl Into<PlaceImportProperties>,
    merge_source_files: bool,
) -> Result<RbxPlaceBuild> {
    let documents = document_overrides
        .into_iter()
        .flatten()
        .map(|(service, document)| (service.clone(), RbxPlaceDocument::Borrowed(document)))
        .collect();
    build_rbx_place_with_documents(
        stores,
        services,
        documents,
        allow_unrepresentable_properties,
        import_properties,
        merge_source_files,
    )
}

pub(crate) fn build_rbx_place_with_documents<'a>(
    stores: impl Into<ServiceFolders<'a>>,
    services: Vec<String>,
    documents: HashMap<String, RbxPlaceDocument<'_>>,
    allow_unrepresentable_properties: bool,
    import_properties: impl Into<PlaceImportProperties>,
    merge_source_files: bool,
) -> Result<RbxPlaceBuild> {
    build_rbx_place_with_tuning(
        stores,
        services,
        documents,
        allow_unrepresentable_properties,
        import_properties,
        merge_source_files,
        PlaceBuildTuning::default(),
    )
}

/// Decoded originals have one reader: the supplemental pass for partly read
/// whole-service imports. Ordinary exports and fully read documents need none.
#[derive(Default)]
pub(crate) struct PlaceImportProperties {
    capture_logical: bool,
    pub(crate) retain_rows: HashSet<String>,
    pub(crate) unread_rows: HashMap<String, crate::rbx::import_rows::UnreadRows>,
    /// Only set after the live preflight proved there are no retained packages.
    /// This is the actual payload's subtree bound, not a second batch policy.
    pub(crate) reference_subtree_limit: Option<usize>,
    /// The selected reader is known after preflight; its existing supplemental
    /// policy decides whether serializer-only exceptions need original rows.
    pub(crate) native_reader: bool,
    /// Optional in-memory staged script files avoiding temporary disk copies.
    pub(crate) virtual_files: Option<Arc<crate::editor::types::VirtualStageFiles>>,
    /// Each instance holds the members its store does, where a saved place
    /// gives every instance of a class the same ones.
    pub(crate) members_as_stored: bool,
    /// Instances by their services and ids. Each gets its number here as its
    /// UniqueId.
    pub(crate) numbered: Vec<(String, String)>,
    /// For additive services built with the complete reference index, only these
    /// rows are imported; sibling scripts outside them do not read external files.
    pub(crate) additive_imported_rows: HashMap<String, HashSet<usize>>,
}

impl From<bool> for PlaceImportProperties {
    fn from(capture_logical: bool) -> Self {
        Self {
            capture_logical,
            retain_rows: HashSet::new(),
            unread_rows: HashMap::new(),
            reference_subtree_limit: None,
            native_reader: false,
            virtual_files: None,
            members_as_stored: false,
            numbered: Vec::new(),
            additive_imported_rows: HashMap::new(),
        }
    }
}

impl PlaceImportProperties {
    pub(crate) fn retaining(services: HashSet<String>) -> Self {
        Self {
            capture_logical: true,
            retain_rows: services,
            unread_rows: HashMap::new(),
            reference_subtree_limit: None,
            native_reader: false,
            virtual_files: None,
            members_as_stored: false,
            numbered: Vec::new(),
            additive_imported_rows: HashMap::new(),
        }
    }
}

#[cfg(test)]
pub(crate) static CONVERSION_VISITS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<std::path::PathBuf, Vec<String>>>,
> = std::sync::LazyLock::new(Default::default);

/// Scheduling choices only; references and final hierarchy order span all work.
#[derive(Clone, Copy)]
pub(crate) struct PlaceBuildTuning {
    pub(crate) rows: std::num::NonZeroUsize,
    pub(crate) services: std::num::NonZeroUsize,
    pub(crate) prefetch: bool,
}

impl Default for PlaceBuildTuning {
    fn default() -> Self {
        Self {
            rows: std::num::NonZeroUsize::new(8192).unwrap(),
            services: std::num::NonZeroUsize::new(2).unwrap(),
            prefetch: true,
        }
    }
}

/// The row limit is only a working-set choice. It never partitions identity,
/// hierarchy, reference resolution, or the final binary's class columns.
pub(crate) fn build_rbx_place_with_tuning<'a>(
    stores: impl Into<ServiceFolders<'a>>,
    services: Vec<String>,
    documents: HashMap<String, RbxPlaceDocument<'_>>,
    allow_unrepresentable_properties: bool,
    import_properties: impl Into<PlaceImportProperties>,
    merge_source_files: bool,
    tuning: PlaceBuildTuning,
) -> Result<RbxPlaceBuild> {
    prepare_rbx_place(
        stores.into(),
        services,
        documents,
        allow_unrepresentable_properties,
        merge_source_files,
        tuning,
    )?(import_properties.into())
}

/// Reading and reference indexing need no live policy. Conversion is returned
/// to the caller, so it can overlap preparation with preflight without blocking
/// a Rayon worker on another job in the same pool.
pub(crate) fn prepare_rbx_place<'a>(
    stores: ServiceFolders<'_>,
    services: Vec<String>,
    mut documents: HashMap<String, RbxPlaceDocument<'a>>,
    allow_unrepresentable_properties: bool,
    merge_source_files: bool,
    tuning: PlaceBuildTuning,
) -> Result<impl FnOnce(PlaceImportProperties) -> Result<RbxPlaceBuild> + Send + use<'a>> {
    let src_root = stores.root;
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let phase_started = Instant::now();
    let requested = services.join(", ");
    let inputs = services
        .into_iter()
        .map(|service| {
            let document = documents.remove(&service);
            (service, document)
        })
        .collect::<Vec<_>>();
    // An unselected prepared service must not extend its document's lifetime.
    for document in documents.into_values() {
        document.release();
    }
    let export_inputs = inputs
        .into_par_iter()
        .map(|(service, prepared)| {
            let service_dir = stores.folder(&service);
            let settings_file = service_settings_path(&service_dir);
            if !settings_file.exists() && !service_dir.is_dir() {
                return Ok(None);
            }
            let mut document = if let Some(document) = prepared {
                // A document read by its changed instances is no place.
                anyhow::ensure!(
                    !document.instances.iter().any(|instance| {
                        crate::settings::held::stands_unchanged(&instance.properties)
                    }),
                    "A document whose instances stand for unchanged counterparts is not imported"
                );
                // Native push already owns the exact prepared document. Only
                // source-structure merging needs a mutable copy of that tree.
                document
            } else if !settings_file.exists() {
                let (mut document, source_paths) =
                    source_settings_document(&service_dir, &service, None, &[], &|_| true)?;
                for (instance, file) in document.instances.iter_mut().zip(&source_paths) {
                    let source = ("Source".to_string(), json!(EXTERNAL_SOURCE_MARKER));
                    instance.properties.extend(file.is_some().then_some(source));
                }
                RbxPlaceDocument::Selected {
                    document,
                    source_paths,
                }
            } else {
                let bytes = fs::read(&settings_file)
                    .with_context(|| format!("Failed to read {}", settings_file.display()))?;
                RbxPlaceDocument::from_file_bytes(settings_file.clone(), bytes)?
            };
            let selected_sources = if let RbxPlaceDocument::Selected {
                document: selected,
                source_paths,
            } = document
            {
                document = RbxPlaceDocument::Owned(selected);
                Some(source_paths)
            } else {
                None
            };
            let mut actual_source_paths = HashMap::new();
            let mut left_folders = Vec::new();
            if merge_source_files {
                document.read_script_contexts()?;
            }
            if merge_source_files
                && settings_file.exists()
                && let Some(scripts) = ServiceScripts::ahead_of(&settings_file, &document)?
            {
                document = document.load()?;
                let merged = scripts.merge_into(document.to_mut())?;
                (actual_source_paths, left_folders) = (merged.files, merged.left_folders);
            }
            let service_name = bytecode_service_name(&document, &settings_file, &service);
            let root_index = editor_service_root_index(&document, &service_name)
                .or_else(|| settings_root_indices(&document).into_iter().next())
                .ok_or_else(|| anyhow::anyhow!("No service root found for {service_name}"))?;
            let children_by_parent = settings_children_by_parent(&document);
            let mut subtree = Vec::new();
            collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
            let mut source_paths = if let Some(paths) = selected_sources {
                anyhow::ensure!(
                    paths.len() == document.instances.len(),
                    "Selected source structure changed; rebuild the import before retrying"
                );
                paths
            } else if matches!(document, RbxPlaceDocument::File { .. }) {
                Vec::new()
            } else {
                build_editor_source_paths_by_index_with_children(
                    &document,
                    &service_name,
                    &service_dir,
                    &children_by_parent,
                )
            };
            for (index, instance) in document.instances.iter().enumerate() {
                if let Some(path) = actual_source_paths.get(&instance.settings_id) {
                    source_paths[index] = Some(path.clone());
                }
            }
            let input = (
                service_name,
                settings_file,
                service_dir,
                document,
                source_paths,
                children_by_parent,
                root_index,
                subtree,
            );
            Ok(Some((input, left_folders)))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    let (export_inputs, left_folders): (Vec<_>, Vec<_>) =
        export_inputs.into_iter().flatten().unzip();
    let left_folders = left_folders.concat();

    if export_inputs.is_empty() {
        if requested.is_empty() {
            bail!(
                "{} is empty: it has no service folder and no saved instances",
                src_root.display()
            );
        }
        bail!(
            "{} has no folder or saved instances for {requested}",
            src_root.display()
        );
    }
    log_timing("native editor place input read", phase_started);

    let phase_started = Instant::now();
    let total_instances = export_inputs
        .iter()
        .map(|(_, _, _, _, _, _, _, subtree)| subtree.len())
        .sum();
    // Only the cross-service identity index outlives a converted document.
    // Its owned strings allow the service's property maps to be released.
    let services_at_once = match total_instances < 1024 {
        true => export_inputs.len(),
        false => 1,
    };
    let per_service_refs = (export_inputs.par_iter().with_min_len(services_at_once))
        .map(|(_, _, _, document, _, _, _, subtree)| {
            let referents = subtree
                .par_iter()
                .with_min_len(4096)
                .map(|&index| (index, RbxRef::new()))
                .collect::<Vec<_>>();
            let mut by_index = AHashMap::with_capacity(subtree.len());
            let mut by_settings_id = AHashMap::with_capacity(subtree.len());
            for (index, referent) in referents {
                by_index.insert(index, referent);
                by_settings_id.insert(document.instances[index].settings_id.clone(), referent);
            }
            (by_index, by_settings_id)
        })
        .collect::<Vec<_>>();
    let (per_service_refs, per_service_ids): (Vec<_>, Vec<_>) =
        per_service_refs.into_iter().unzip();
    let settings_ids_by_service = export_inputs
        .iter()
        .map(|(service, ..)| service.clone())
        .zip(per_service_ids)
        .collect::<ServiceSettingsRefs>();
    let services = export_inputs.par_iter().with_min_len(services_at_once);
    let legacy_path_keys = services.any(|(_, _, _, document, ..)| {
        document
            .instances
            .iter()
            .any(|row| row.name.contains(['\0', '\u{1}']))
    });
    let any_file_doc = export_inputs
        .iter()
        .any(|(_, _, _, document, ..)| matches!(document, RbxPlaceDocument::File { .. }));
    let build_global = || {
        let mut global_settings_refs = AHashMap::with_capacity(total_instances);
        for ((_, _, _, document, _, _, _, subtree), by_index) in
            export_inputs.iter().zip(&per_service_refs)
        {
            for &index in subtree {
                global_settings_refs
                    .entry(document.instances[index].settings_id.clone())
                    .and_modify(|referent| *referent = None)
                    .or_insert(Some(by_index[&index]));
            }
        }
        global_settings_refs
            .into_iter()
            .filter_map(|(id, referent)| referent.map(|referent| (id, referent)))
            .collect::<AHashMap<_, _>>()
    };
    let build_compact = || {
        let mut compact_paths = crate::rbx::place_paths::PlaceReferencePaths::default();
        for ((service, _, _, document, _, _, root, subtree), refs) in
            export_inputs.iter().zip(&per_service_refs)
        {
            if editor_service_root_index(document, service) == Some(*root) {
                compact_paths.add_service(document, *root, subtree, refs);
            }
        }
        compact_paths
    };
    let (global_unique_settings_refs, mut compact_paths) = if any_file_doc && !legacy_path_keys {
        rayon::join(build_global, build_compact)
    } else {
        (
            build_global(),
            crate::rbx::place_paths::PlaceReferencePaths::default(),
        )
    };
    let needs_paths = any_file_doc
        || (export_inputs.par_iter().with_min_len(services_at_once)).any(
            |(service, _, _, document, _, _, _, subtree)| {
                subtree.par_chunks(4096).any(|chunk| {
                    chunk.iter().any(|&index| {
                        document.instances[index].properties.values().any(|value| {
                            export_value_needs_path_refs(
                                value,
                                service,
                                &settings_ids_by_service,
                                &global_unique_settings_refs,
                            )
                        })
                    })
                })
            },
        );
    let mut global_path_refs = HashMap::new();
    let mut global_path_segment_refs = HashMap::new();
    if needs_paths && !legacy_path_keys && !any_file_doc {
        compact_paths = build_compact();
    }
    if needs_paths && legacy_path_keys {
        global_path_refs.reserve(total_instances);
        global_path_segment_refs.reserve(total_instances);
        for (service_index, (service, _, _, document, _, children, _, subtree)) in
            export_inputs.iter().enumerate()
        {
            let paths = build_editor_instance_paths_with_children(document, service, children);
            let by_index = &per_service_refs[service_index];
            for &index in subtree {
                let referent = by_index[&index];
                if let Some(Some(path)) = paths.get(index) {
                    insert_unique_rbx_path(
                        &mut global_path_segment_refs,
                        instance_path_key(&path.path_segments),
                        referent,
                    );
                    global_path_refs.insert(
                        instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                        referent,
                    );
                }
            }
        }
    }

    let settings_ids_by_service = Arc::new(settings_ids_by_service);
    let global_unique_settings_refs = Arc::new(global_unique_settings_refs);
    let global_path_refs = Arc::new(global_path_refs);
    let global_path_segment_refs = Arc::new(global_path_segment_refs);
    let compact_paths = Arc::new(compact_paths);
    log_timing("native editor place reference indexes", phase_started);
    #[cfg(test)]
    let conversion_root = src_root.to_path_buf();
    Ok(move |import_properties: PlaceImportProperties| {
        let capture_logical_properties = import_properties.capture_logical;
        let members_as_stored = import_properties.members_as_stored;
        let numbered = import_properties.numbered;
        struct ServiceBuild {
            instances: Vec<(usize, Option<RbxRef>, rbx_dom_weak::Instance)>,
            rows: Vec<(RbxRef, usize, SettingsBytecodeInstance)>,
            omitted_properties_by_ref: HashMap<RbxRef, HashSet<String>>,
            omitted_properties_by_class: HashMap<String, HashSet<String>>,
            logical_properties_by_ref: HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
            unresolved_reference_properties_by_ref: HashMap<RbxRef, HashSet<rbx_dom_weak::Ustr>>,
            outside_references: Vec<OutsideReference>,
        }
        let phase_started = Instant::now();
        let mut import_rows = crate::rbx::import_rows::ImportRowCandidates::default();
        let mut omitted_properties_by_ref = HashMap::new();
        let extra_omissions = crate::editor::types::import_property_omissions(
            HashMap::new(),
            import_properties.native_reader,
        );
        let mut omitted_properties_by_class = HashMap::new();
        let mut logical_properties_by_ref = HashMap::new();
        let mut unresolved_reference_properties_by_ref = HashMap::new();
        let mut outside_references = Vec::new();
        let mut service_roots = Vec::with_capacity(export_inputs.len());
        let mut has_package_links = false;
        let mut inputs = export_inputs
            .into_iter()
            .zip(per_service_refs)
            .enumerate()
            .collect::<Vec<_>>();
        // Overlap dominant services, but return failures in original service order.
        inputs.sort_by_key(|(_, (input, _))| std::cmp::Reverse(input.7.len()));
        let mut inputs = inputs.into_iter();
        let mut converted = Vec::with_capacity(service_roots.capacity());
        let first_failure = std::sync::atomic::AtomicUsize::new(usize::MAX);
        loop {
            let batch = inputs
                .by_ref()
                .take(tuning.services.get())
                .collect::<Vec<_>>();
            if batch.is_empty() {
                break;
            }
            let completed = batch.into_par_iter().filter_map(|(rank, (
            (service, _, service_dir, document, mut source_paths, children, root_index, subtree),
            by_index,
        ))| {
        if rank > first_failure.load(std::sync::atomic::Ordering::Relaxed) {
            document.release();
            return None;
        }
        #[cfg(test)]
        if let Some(visits) = CONVERSION_VISITS.lock().unwrap().get_mut(&conversion_root) { visits.push(service.clone()); }
        let result = (|| {
        let service_started = Instant::now();
        let (mut document, mut columns) = match document {
            RbxPlaceDocument::File {
                structure: mut document,
                bytes,
                ..
            } => {
                let columns = crate::settings::bytecode::property_edit::retained_row_columns(&bytes)
                    .with_context(|| format!("Failed to decode {service}; repair or refresh this store before retrying the import"))?;
                drop(bytes);
                columns.project_properties(
                    &mut document,
                    |name| {
                        name == crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY
                            || crate::rbx::encode::ANCESTOR_MODEL_SCALE_PROPERTIES.contains(&name)
                            || service == "Workspace" && name == "CurrentCamera"
                    },
                    |instance, name, value| {
                        if service == "Workspace" && name == "CurrentCamera" {
                            Some(value)
                        } else if name == crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY {
                            crate::editor::paths::source_path_context_fact(&value)
                        } else {
                            crate::rbx::encode::ancestor_scale_fact(instance, &value)
                        }
                    },
                )?;
                (RbxPlaceDocument::Owned(document), Some(columns))
            }
            other => (other.into_consumable(), None),
        };
        let retain_rows = import_properties.retain_rows.contains(&service);
        let unread_rows = import_properties.unread_rows.get(&service);
        if let Some(rows) = unread_rows { rows.validate(&document)?; }
        let identity = retain_rows.then(|| crate::rbx::import_rows::identity(&document));
        let viewport = (service == "Workspace")
            .then(|| document.instances[root_index].properties.get("CurrentCamera").cloned())
            .flatten();
        let ancestor_scales = if columns.is_some() {
            source_paths = build_editor_source_paths_by_index_with_children(
                &document,
                &service,
                &service_dir,
                &children,
            );
            let scales = (0..document.instances.len())
                .into_par_iter()
                .map(|index| crate::rbx::encode::cumulative_ancestor_model_scale(&document, index))
                .collect::<Vec<_>>();
            // These maps contain only projected context. Real values, including
            // their original spelling and invalid forms, come from materialize.
            for row in &mut document.to_mut().instances {
                row.properties.clear();
            }
            scales
        } else {
            Vec::new()
        };
        let has_package_links = document
            .instances
            .iter()
            .any(|node| node.class_name == "PackageLink");
        let refs = BytecodeModelExportRefs {
            service: Some(service.as_str()),
            by_index,
            settings_ids_by_service: Some(Arc::clone(&settings_ids_by_service)),
            global_by_settings_id: Some(Arc::clone(&global_unique_settings_refs)),
            global_by_path_key: Some(Arc::clone(&global_path_refs)),
            global_by_path_segments_key: Some(Arc::clone(&global_path_segment_refs)),
            global_paths: Some(Arc::clone(&compact_paths)),
            ..Default::default()
        };
        let reference_scopes = import_properties.reference_subtree_limit
            .filter(|_| retain_rows)
            .map(|limit| {
                let viewport = viewport.as_ref().and_then(|value| {
                    crate::rbx::encode::json_to_rbx_property_variant(value,
                        crate::rbx::encode::rbx_property_descriptor(database, &service, "CurrentCamera"), database, &refs)
                }).and_then(|value| match value { RbxVariant::Ref(target) if target.is_some() => Some(target), _ => None });
                let imported = import_properties.additive_imported_rows.get(&service);
                crate::rbx::import_rows::reference_scopes(&document, &service, root_index, &children, &refs, (limit, viewport, imported))
            }).unwrap_or_default();
        // One very large service must not serialize all conversion work
        // onto one worker. Indexed chunks preserve the original order;
        // each encoder owns its metadata and only reads shared refs.
        let convert = |document: &SettingsBytecode, rows: Vec<(usize, Option<PlaceRowValues>)>| {
            let _span = crate::app::profile::span("place row chunk conversion");
            let chunk_size = rows
                .len()
                .div_ceil(rayon::current_num_threads())
                .clamp(64, 4096);
            rows.into_par_iter()
                .chunks(chunk_size)
                .map(|chunk| {
                    let mut instances = Vec::with_capacity(chunk.len());
                    let mut rows = Vec::new();
                    let mut omitted_properties_by_ref = HashMap::new();
                    let mut omitted_properties_by_class = HashMap::new();
                    let mut logical_properties_by_ref = HashMap::new();
                    let mut unresolved_reference_properties_by_ref = HashMap::new();
                    let mut outside_references = Vec::new();
                    let mut metadata = BytecodeExportMetadata::new();
                    let mut encoder =
                        BytecodeRbxEncoder::new(document, database, &mut metadata, &refs);
                    for (index, values) in chunk {
                        let parent_ref = if index == root_index {
                            None
                        } else {
                            let parent_index =
                                document.instances[index].parent_index.ok_or_else(|| {
                                    anyhow::anyhow!("Export subtree contains a detached child")
                                })?;
                            Some(*refs.by_index.get(&parent_index).ok_or_else(|| {
                                anyhow::anyhow!("Export subtree is missing parent referent")
                            })?)
                        };
                        let mut omitted_properties = HashSet::new();
                        let mut logical_properties = HashMap::new();
                        let mut unresolved_reference_properties = HashSet::new();
                        let builder = encoder.build_with_values(
                            index,
                            values
                                .as_ref()
                                .map(|values| crate::rbx::encode::BytecodeRbxValues {
                                    properties: &values.properties,
                                    attributes: &values.attributes,
                                    initial_size: values.initial_size,
                                }),
                            BytecodeRbxBuildOptions {
                                omitted_properties: capture_logical_properties.then_some(&mut omitted_properties),
                                source_path: source_paths.get(index).and_then(Option::as_deref),
                                virtual_files: import_properties.virtual_files.as_deref(),
                                omitted_properties_by_class: allow_unrepresentable_properties
                                    .then_some(&mut omitted_properties_by_class),
                                logical_omitted_properties: capture_logical_properties
                                    .then_some(&mut logical_properties),
                                unresolved_reference_properties: capture_logical_properties
                                    .then_some(&mut unresolved_reference_properties),
                                outside_references: Some(&mut outside_references),
                                skip_source: import_properties
                                    .additive_imported_rows
                                    .get(&service)
                                    .is_some_and(|imported| !imported.contains(&index)),
                            },
                        )?;
                        let referent = refs.by_index[&index];
                        let built = builder.build_leaf(children[index].len());
                        let instance = &document.instances[index];
                        let keep = retain_rows && unread_rows.is_none_or(|rows| rows.contains(index)) && (
                            !omitted_properties.is_empty()
                            || !unresolved_reference_properties.is_empty()
                            || built.properties.values().chain(logical_properties.values()).any(|value| {
                                crate::studio::native::editor::rbx_variant_referent(value).is_some_and(|target| target.is_some()
                                    && reference_scopes.get(&referent).is_none_or(|scope| reference_scopes.get(&target) != Some(scope)))
                            })
                            || crate::rbx::import_rows::has_selected_property(&instance.class_name,
                                values.as_ref().map_or(&instance.properties, |values| &values.properties),
                                omitted_properties_by_class.get(&instance.class_name))?
                            || crate::rbx::import_rows::has_selected_property(&instance.class_name,
                                values.as_ref().map_or(&instance.properties, |values| &values.properties),
                                extra_omissions.get(&instance.class_name))?
                        );
                        if keep {
                            let mut row = SettingsBytecodeInstance::new(instance.settings_id.clone(), instance.name.clone(), instance.class_name.clone(), instance.parent_index);
                            if let Some(values) = values {
                                row.properties = values.properties;
                                row.attributes = values.attributes;
                            } else {
                                row.properties = instance.properties.clone();
                                row.attributes = instance.attributes.clone();
                            }
                            rows.push((referent, index, row));
                        }
                        if !omitted_properties.is_empty() {
                            omitted_properties_by_ref.insert(referent, omitted_properties);
                        }
                        if !logical_properties.is_empty() {
                            logical_properties_by_ref.insert(
                                *refs
                                    .by_index
                                    .get(&index)
                                    .context("Export instance referent is missing")?,
                                logical_properties,
                            );
                        }
                        if !unresolved_reference_properties.is_empty() {
                            unresolved_reference_properties_by_ref.insert(
                                *refs
                                    .by_index
                                    .get(&index)
                                    .context("Export instance referent is missing")?,
                                unresolved_reference_properties,
                            );
                        }
                        instances.push((
                            index,
                            parent_ref,
                            built,
                        ));
                    }
                    Ok(ServiceBuild {
                        instances,
                        rows,
                        omitted_properties_by_ref,
                        omitted_properties_by_class,
                        logical_properties_by_ref,
                        unresolved_reference_properties_by_ref,
                        outside_references,
                    })
                })
                .collect::<Result<Vec<_>>>()
        };
        let mut service_chunks = Vec::new();
        if let Some(store) = columns
            .as_ref()
            .and_then(|c| c.block_store())
            .is_some()
            .then(|| columns.take().unwrap().into_block_store().unwrap())
        {
            let batch_blocks = tuning.rows.get().div_ceil(2048).clamp(2, 8);
            let block_indices = (0..store.block_count()).collect::<Vec<_>>();
            for batch in block_indices.chunks(batch_blocks) {
                store.renew_budget();
                let batch_results = batch
                    .par_iter()
                    .map(|&block_index| {
                        let _span = crate::app::profile::span("place raw block conversion");
                        let build_result: Result<Vec<ServiceBuild>> = store
                            .visit_block_raw(block_index, |first, row_props, row_attrs| {
                                let convert_slice = |range: std::ops::Range<usize>| -> Result<ServiceBuild> {
                                    let mut instances = Vec::with_capacity(range.len());
                                    let mut kept_rows = Vec::new();
                                    let mut omitted_properties_by_ref = HashMap::new();
                                    let mut omitted_properties_by_class = HashMap::new();
                                    let mut logical_properties_by_ref = HashMap::new();
                                    let mut unresolved_reference_properties_by_ref = HashMap::new();
                                    let mut outside_references = Vec::new();
                                    let mut metadata = BytecodeExportMetadata::new();
                                    let mut mesh_classes = AHashMap::<&str, bool>::new();
                                    let mut shared_cache = AHashMap::new();
                                    let mut encoder = BytecodeRbxEncoder::new(
                                        &document,
                                        database,
                                        &mut metadata,
                                        &refs,
                                    );
                                    for local in range {
                                        let index = first + local;
                                        let Some(&referent) = refs.by_index.get(&index) else {
                                            continue;
                                        };
                                        let parent_ref = if index == root_index {
                                            None
                                        } else {
                                            let parent_index = document.instances[index]
                                                .parent_index
                                                .ok_or_else(|| {
                                                    anyhow::anyhow!(
                                                        "Export subtree contains a detached child"
                                                    )
                                                })?;
                                            Some(*refs.by_index.get(&parent_index).ok_or_else(
                                                || {
                                                    anyhow::anyhow!(
                                                        "Export subtree is missing parent referent"
                                                    )
                                                },
                                            )?)
                                        };
                                        let instance = &document.instances[index];
                                        let mesh = *mesh_classes
                                            .entry(instance.class_name.as_str())
                                            .or_insert_with(|| {
                                                crate::rbx::decode::rbx_reflection_class_is_a(
                                                    database,
                                                    &instance.class_name,
                                                    "TriangleMeshPart",
                                                )
                                            });
                                        let initial_size =
                                            crate::rbx::encode::synthesized_mesh_initial_size_from_raw(
                                                &instance.class_name,
                                                &row_props[local],
                                                mesh,
                                                || ancestor_scales[index],
                                            );
                                        let mut omitted_properties = HashSet::new();
                                        let mut logical_properties = HashMap::new();
                                        let mut unresolved_reference_properties = HashSet::new();
                                        let builder = encoder.build_with_raw(
                                            index,
                                            &row_props[local],
                                            row_attrs[local].as_ref(),
                                            initial_size,
                                            &mut shared_cache,
                                            BytecodeRbxBuildOptions {
                                                omitted_properties: capture_logical_properties
                                                    .then_some(&mut omitted_properties),
                                                source_path: source_paths
                                                    .get(index)
                                                    .and_then(Option::as_deref),
                                                virtual_files: import_properties
                                                    .virtual_files
                                                    .as_deref(),
                                                omitted_properties_by_class:
                                                    allow_unrepresentable_properties
                                                        .then_some(&mut omitted_properties_by_class),
                                                logical_omitted_properties:
                                                    capture_logical_properties
                                                        .then_some(&mut logical_properties),
                                                unresolved_reference_properties:
                                                    capture_logical_properties
                                                        .then_some(&mut unresolved_reference_properties),
                                                outside_references: Some(&mut outside_references),
                                                skip_source: import_properties
                                                    .additive_imported_rows
                                                    .get(&service)
                                                    .is_some_and(|imported| !imported.contains(&index)),
                                            },
                                        )?;
                                        let built = builder.build_leaf(children[index].len());
                                        let keep = retain_rows
                                            && unread_rows.is_none_or(|rows| rows.contains(index))
                                            && (!omitted_properties.is_empty()
                                                || !unresolved_reference_properties.is_empty()
                                                || built
                                                    .properties
                                                    .values()
                                                    .chain(logical_properties.values())
                                                    .any(|value| {
                                                        crate::studio::native::editor::rbx_variant_referent(
                                                            value,
                                                        )
                                                        .is_some_and(|target| {
                                                            target.is_some()
                                                                && reference_scopes
                                                                    .get(&referent)
                                                                    .is_none_or(|scope| {
                                                                        reference_scopes.get(&target)
                                                                            != Some(scope)
                                                                    })
                                                        })
                                                    })
                                                || crate::rbx::import_rows::has_selected_raw_property(
                                                    &instance.class_name,
                                                    &row_props[local],
                                                    omitted_properties_by_class
                                                        .get(&instance.class_name),
                                                )?
                                                || crate::rbx::import_rows::has_selected_raw_property(
                                                    &instance.class_name,
                                                    &row_props[local],
                                                    extra_omissions.get(&instance.class_name),
                                                )?);
                                        if keep {
                                            let mut row = SettingsBytecodeInstance::new(
                                                instance.settings_id.clone(),
                                                instance.name.clone(),
                                                instance.class_name.clone(),
                                                instance.parent_index,
                                            );
                                            row.properties =
                                                Map::with_capacity(row_props[local].len());
                                            for (name, val) in &row_props[local] {
                                                row.properties
                                                    .insert((*name).to_string(), val.to_json());
                                            }
                                            if let Some(attrs) = &row_attrs[local] {
                                                row.attributes = attrs.clone();
                                            }
                                            kept_rows.push((referent, index, row));
                                        }
                                        if !omitted_properties.is_empty() {
                                            omitted_properties_by_ref
                                                .insert(referent, omitted_properties);
                                        }
                                        if !logical_properties.is_empty() {
                                            logical_properties_by_ref
                                                .insert(referent, logical_properties);
                                        }
                                        if !unresolved_reference_properties.is_empty() {
                                            unresolved_reference_properties_by_ref
                                                .insert(referent, unresolved_reference_properties);
                                        }
                                        instances.push((index, parent_ref, built));
                                    }
                                    Ok(ServiceBuild {
                                        instances,
                                        rows: kept_rows,
                                        omitted_properties_by_ref,
                                        omitted_properties_by_class,
                                        logical_properties_by_ref,
                                        unresolved_reference_properties_by_ref,
                                        outside_references,
                                    })
                                };
                                const RAW_SUB_CHUNK: usize = 1024;
                                if row_props.len() <= RAW_SUB_CHUNK {
                                    Ok(convert_slice(0..row_props.len()).map(|b| vec![b]))
                                } else {
                                    let ranges: Vec<_> = (0..row_props.len())
                                        .step_by(RAW_SUB_CHUNK)
                                        .map(|s| s..(s + RAW_SUB_CHUNK).min(row_props.len()))
                                        .collect();
                                    Ok(ranges
                                        .into_par_iter()
                                        .map(convert_slice)
                                        .collect::<Result<Vec<_>>>())
                                }
                            })
                            .with_context(|| {
                                format!(
                                    "Failed to decode {service} store block {block_index}; repair or refresh this store before retrying the import"
                                )
                            })?;
                        build_result
                    })
                    .collect::<Result<Vec<_>>>()?;
                for chunks in batch_results {
                    service_chunks.extend(chunks);
                }
            }
        } else if let Some(columns) = columns.as_mut() {
            let read = |columns: &mut crate::settings::bytecode::property_edit::RetainedRowColumns, start: usize| {
                let end = start
                    .saturating_add(tuning.rows.get())
                    .min(document.instances.len());
                let rows = read_place_chunk_values(&document, columns, start..end, &ancestor_scales, database).with_context(|| format!(
                    "Failed to decode {service} store rows {start}..{end}; repair or refresh this store before retrying the import"
                ))?;
                anyhow::Ok(rows
                    .into_iter()
                    .filter(|(index, _)| refs.by_index.contains_key(index))
                    .collect::<Vec<_>>())
            };
            let mut starts = (0..document.instances.len()).step_by(tuning.rows.get());
            if tuning.prefetch {
                if let Some(first) = starts.next() {
                    let mut pending = read(columns, first)?;
                    for start in starts {
                        let (completed, next) = rayon::join(
                            || convert(&document, pending),
                            || read(columns, start),
                        );
                        service_chunks.extend(completed?);
                        pending = next?;
                    }
                    service_chunks.extend(convert(&document, pending)?);
                }
            } else {
                for start in starts {
                    service_chunks.extend(convert(&document, read(columns, start)?)?);
                }
            }
        } else {
            let mut values = take_place_row_values(&mut document, database);
            let rows = subtree
                .iter()
                .map(|&index| (index, values.as_mut().and_then(|rows| rows[index].take())))
                .collect();
            drop(values);
            service_chunks = convert(&document, rows)?;
        }
        if let Some(columns) = columns {
            columns.finish()?;
        }
        let root_ref = *refs
            .by_index
            .get(&root_index)
            .context("Export root referent missing")?;
        let mut order = vec![usize::MAX; document.instances.len()];
        for (rank, &index) in subtree.iter().enumerate() {
            order[index] = rank;
        }
        let outside = service_chunks.iter_mut().flat_map(|chunk| &mut chunk.outside_references);
        name_outside_references(&document, outside);
        // Encoders and their borrowed metadata have ended. Only the converted
        // rows and the owned reference index are needed for DOM assembly.
        document.release();
        drop(refs);
        rayon::spawn(move || drop((source_paths, children, subtree)));
        log_timing(
            &format!("native editor place {service} converted and released"),
            service_started,
        );
        anyhow::Ok((service, root_ref, has_package_links, order, service_chunks, identity))
        })();
        if result.is_err() { first_failure.fetch_min(rank, std::sync::atomic::Ordering::Relaxed); }
        Some((rank, result))
        }).collect::<Vec<_>>();
            converted.extend(completed);
        }
        converted.sort_by_key(|(rank, ..)| *rank);
        // Conversion has released every encoder. These indexes have no reader in
        // DOM assembly; release them before allocating the final instance table.
        rayon::spawn(move || {
            drop((
                global_unique_settings_refs,
                global_path_refs,
                global_path_segment_refs,
                compact_paths,
            ))
        });
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        dom.reserve(total_instances);
        let join_span = crate::app::profile::span("place converted tree join");
        for (_, result) in converted {
            let (service, root_ref, packages, order, service_chunks, identity) = result?;
            let mut kept = Vec::new();
            has_package_links |= packages;
            let mut instances = Vec::with_capacity(order.len());
            for service in service_chunks {
                for (class_name, names) in service.omitted_properties_by_class {
                    omitted_properties_by_class
                        .entry(class_name)
                        .or_insert_with(HashSet::new)
                        .extend(names);
                }
                logical_properties_by_ref.extend(service.logical_properties_by_ref);
                unresolved_reference_properties_by_ref
                    .extend(service.unresolved_reference_properties_by_ref);
                outside_references.extend(service.outside_references);
                instances.extend(service.instances);
                kept.extend(service.rows);
                omitted_properties_by_ref.extend(service.omitted_properties_by_ref);
            }
            // Completion order and row ranges never change hierarchy preorder.
            if !instances.is_sorted_by_key(|(index, _, _)| order[*index]) {
                instances.sort_unstable_by_key(|(index, _, _)| order[*index]);
            }
            for (_, parent_ref, builder) in instances {
                dom.insert_leaf(parent_ref.unwrap_or_else(|| dom.root_ref()), builder);
            }
            if let Some(identity) = identity {
                import_rows
                    .services
                    .insert(service.clone(), (identity, kept));
            }
            service_roots.push((service, root_ref));
        }

        drop(join_span);
        let normalize_span = crate::app::profile::span("place default normalization");
        crate::rbx::encode::normalize_export_dom(&mut dom, database, !members_as_stored);
        drop(normalize_span);
        log_timing("native editor place DOM assembly", phase_started);
        for (number, (service, id)) in (1..).zip(&numbered) {
            let ids = settings_ids_by_service.get(service);
            let node = ids.and_then(|ids| dom.get_by_ref_mut(*ids.get(id)?));
            if let Some(node) = node {
                let number = rbx_dom_weak::types::UniqueId::new(number, 0, 0);
                node.properties.insert("UniqueId".into(), number.into());
            }
        }
        // Reimports need the source identities as well as logical properties.
        // Reuse the already prepared index; ordinary file builds need no copy.
        let settings_ids_by_ref = if capture_logical_properties {
            let mut map = HashMap::with_capacity(total_instances);
            for ids in Arc::try_unwrap(settings_ids_by_service)
                .expect("all service reference indexes were released")
                .into_values()
            {
                for (id, referent) in ids {
                    map.insert(referent, id);
                }
            }
            map
        } else {
            HashMap::new()
        };
        Ok(RbxPlaceBuild {
            import_rows,
            omitted_properties_by_ref,
            dom,
            settings_ids_by_ref,
            service_roots,
            total_instances,
            has_package_links,
            omitted_properties_by_class,
            logical_properties_by_ref,
            unresolved_reference_properties_by_ref,
            outside_references,
            left_folders,
        })
    })
}

const IMPORT_BASE_FILE: &str = "import-base.json";

/// The services of the imported place that Renium does not sync, as a place
/// beside the stores of the others. The project keeps it, so that a build
/// needs no other file.
pub(crate) const OTHER_SERVICES_FILE: &str = "instances/other-services.rbxl";

fn other_services(root: &Path) -> Option<PathBuf> {
    Some(root.join(OTHER_SERVICES_FILE)).filter(|file| file.is_file())
}

fn record_import_base(root: &Path, place: &Path) -> Result<()> {
    let place = crate::system::files::canonical_path(place)
        .map(crate::system::files::strip_extended_prefix)
        .unwrap_or_else(|_| place.to_path_buf());
    let record = json!({
        "path": place,
        "sha256": file_sha256_hex(&place)?,
        "otherServices": other_services(root).map(|file| file_sha256_hex(&file)).transpose()?,
        "importedAt": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default(),
    });
    let path = root.join(".renium").join(IMPORT_BASE_FILE);
    write_json_file(&path, &record, false)
}

/// The place the project was imported from, remembered under `.renium/` so
/// that a later build can take the services it does not track (HttpService,
/// AvatarSettings, PhysicsService, ...) and the root fields it cannot read
/// from that file. With it stands the hash the file had. None where the
/// project has the other services of another import since, as from Git.
pub(crate) fn recorded_import_base(root: &Path) -> Result<Option<(PathBuf, String)>> {
    let path = root.join(".renium").join(IMPORT_BASE_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Could not read {}", path.display()));
        }
    };
    // As a power cut leaves a file.
    let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
        eprintln!(
            "[renium] {} cannot be read, so the services that only the imported place has are left out; `rbx pi PLACE` writes it again",
            path.display()
        );
        return Ok(None);
    };
    if let Some(others) = other_services(root)
        && record["otherServices"].as_str() != Some(&file_sha256_hex(&others)?)
    {
        return Ok(None);
    }
    let field = |name: &str| record[name].as_str().unwrap_or_default().to_string();
    let place = PathBuf::from(field("path"));
    Ok((!place.as_os_str().is_empty()).then(|| (place, field("sha256"))))
}

/// Makes an imported place the base of the project's builds, and `others`,
/// its services that Renium does not sync, part of the project. One that gave
/// only some services does not take the place of a base that is still there.
pub(crate) fn record_import(
    root: &Path,
    place: &Path,
    whole: bool,
    others: Option<Vec<u8>>,
) -> Result<bool> {
    let kept = recorded_import_base(root)?
        .filter(|(base, _)| !whole && base.is_file() && !same_file(base, place));
    if kept.is_none() {
        match (others, other_services(root)) {
            (Some(others), _) => write_bytes_if_changed(&root.join(OTHER_SERVICES_FILE), &others)?,
            (None, Some(before)) => fs::remove_file(before)?,
            (None, None) => {}
        }
        record_import_base(root, place)?;
    }
    Ok(kept.is_none())
}

fn same_file(one: &Path, other: &Path) -> bool {
    let real = |path: &Path| canonical_path(path).ok();
    real(one).is_some_and(|path| real(other) == Some(path))
}

/// A base place read beside the build that goes into it, never whole, so that
/// the two do not stand whole in memory together: the engine geometry of its parts, and
/// the place without the values under the services the build brings.
pub(crate) struct PlaceBase {
    path: PathBuf,
    dom: RbxWeakDom,
    geometry: crate::rbx::encode::EngineGeometry,
    emptied: Vec<String>,
}

impl PlaceBase {
    /// `brought` names the services the build will bring. The merge drops
    /// what stands under the first of each in the place, so those instances
    /// are read with no more than the engine geometry of the place asks for,
    /// and keep only the UniqueId the place counts them by until then.
    pub(crate) fn read(path: &Path, brought: &HashSet<String>) -> Result<Self> {
        let format = RbxPlaceFormat::from_path(path)?;
        // A file that read refuses is read whole, for what a whole read says
        // of it.
        let bare = (!brought.is_empty()).then_some(brought);
        let mut dom =
            (format.read_with_defaults(path, false, bare)).or_else(|_| format.read(path))?;
        let geometry = crate::rbx::encode::capture_engine_geometry(&dom);
        let unique_id = rbx_dom_weak::Ustr::from("UniqueId");
        let mut seen = HashSet::new();
        let mut emptied = Vec::new();
        for service in dom.root().children().to_vec() {
            let Some(instance) = dom.get_by_ref(service) else {
                continue;
            };
            if !seen.insert(instance.class) || !brought.contains(instance.class.as_str()) {
                continue;
            }
            emptied.push(instance.class.to_string());
            let mut below = instance.children().to_vec();
            while let Some(instance) = below.pop().and_then(|next| dom.get_by_ref_mut(next)) {
                let kept = instance.properties.remove(&unique_id);
                instance.properties = kept.map(|value| (unique_id, value)).into_iter().collect();
                below.extend_from_slice(instance.children());
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            dom,
            geometry,
            emptied,
        })
    }
}

/// `merge_build_into_base_dom` of a base read ahead. A base that lost a
/// service the build did not bring after all is read again.
pub(crate) fn merge_build_into_read_base(
    build: &RbxPlaceBuild,
    dom: RbxWeakDom,
    mut base: PlaceBase,
) -> Result<(RbxWeakDom, Vec<RbxRef>)> {
    let brought =
        |service: &String| (build.service_roots.iter()).any(|(built, _)| built == service);
    if !base.emptied.iter().all(brought) {
        let path = std::mem::take(&mut base.path);
        drop(base);
        base = PlaceBase::read(&path, &HashSet::new())?;
    }
    let PlaceBase {
        dom: base_dom,
        geometry,
        ..
    } = base;
    Ok(merge_build_into_base_dom(build, dom, base_dom, geometry))
}

pub(crate) fn refer_to(value: &mut RbxVariant, target: RbxRef) {
    *value = match value {
        RbxVariant::Content(_) => RbxContent::from_referent(target).into(),
        _ => target.into(),
    };
}

/// A reference of a base's own instance into a service the build brings.
struct ReferenceToBuilt {
    owner: RbxRef,
    property: rbx_dom_weak::Ustr,
    to: RbxRef,
    path: (Vec<String>, Vec<usize>),
}

fn references_to_built(build: &RbxPlaceBuild, base: &RbxWeakDom) -> Vec<ReferenceToBuilt> {
    let built = |class: &str| {
        let mut roots = build.service_roots.iter();
        roots.find(|(service, _)| service == class)
    };
    let mut paths = RbxDomPaths::new(base);
    let mut references = Vec::new();
    for service in base.root().children() {
        let root = base
            .get_by_ref(*service)
            .and_then(|root| built(&root.class));
        let below = if root.is_some() { 1 } else { usize::MAX };
        for instance in base.descendants_of(*service).take(below) {
            let owner = root.map_or(instance.referent(), |(_, root)| *root);
            for (name, value) in &instance.properties {
                let Some(to) = rbx_variant_referent(value) else {
                    continue;
                };
                let path = paths.parts(to);
                if path
                    .0
                    .first()
                    .is_some_and(|service| built(service).is_some())
                {
                    references.push(ReferenceToBuilt {
                        owner,
                        property: *name,
                        to,
                        path,
                    });
                }
            }
        }
    }
    references
}

/// Moves the base's other services into the build and gives each built
/// service root the fields of the base's that the build does not carry. Engine
/// geometry the build lacks (collision hulls, union meshes) comes from the
/// same part in the base.
pub(crate) fn merge_build_into_base_dom(
    build: &RbxPlaceBuild,
    mut dom: RbxWeakDom,
    mut base_dom: RbxWeakDom,
    geometry: crate::rbx::encode::EngineGeometry,
) -> (RbxWeakDom, Vec<RbxRef>) {
    let fill = crate::app::profile::span("save merge engine geometry");
    for told in crate::rbx::encode::fill_engine_geometry_from_cache(&mut dom, &geometry) {
        crate::app::output::log_global(4, format_args!("[renium] {told}"));
    }
    drop(geometry);
    drop(fill);
    let services = crate::app::profile::span("save merge services");
    // Only a number from the base can be wider than declared, and the base is
    // the small side: its other services move into the build, not the build
    // into the base.
    coerce_numeric_property_widths(&mut base_dom);
    let references = references_to_built(build, &base_dom);
    let mut kept = base_dom.root().children().to_vec();
    for (service, referent) in &build.service_roots {
        let existing = kept.iter().position(|child| {
            base_dom
                .get_by_ref(*child)
                .is_some_and(|instance| instance.class.as_str() == service)
        });
        if let Some(existing) = existing.map(|index| kept.remove(index)) {
            let base_properties = base_dom
                .get_by_ref(existing)
                .map(|instance| instance.properties.clone())
                .unwrap_or_default();
            if let Some(built) = dom.get_by_ref_mut(*referent) {
                for (name, value) in base_properties {
                    match (name.as_str(), built.properties.get_mut(&name)) {
                        ("Attributes", Some(RbxVariant::Attributes(attributes))) => {
                            if let RbxVariant::Attributes(base_attributes) = value {
                                for (key, attribute) in base_attributes.iter() {
                                    if attributes.get(key.as_str()).is_none() {
                                        attributes.insert(key.clone(), attribute.clone());
                                    }
                                }
                            }
                        }
                        (_, Some(_)) => {}
                        (_, None) => {
                            built.properties.insert(name, value);
                        }
                    }
                }
            }
        }
    }
    let root = dom.root_ref();
    for service in &kept {
        base_dom.transfer(*service, &mut dom, root);
    }
    kept.extend(build.service_roots.iter().map(|(_, referent)| *referent));
    drop(base_dom);
    for reference in references {
        let (names, ordinals) = &reference.path;
        let there = rbx_dom_instance_by_path_unique(&dom, names, ordinals).ok();
        let value = (dom.get_by_ref_mut(reference.owner))
            .and_then(|owner| owner.properties.get_mut(&reference.property))
            .filter(|value| rbx_variant_referent(value) == Some(reference.to));
        if let Some(value) = value {
            refer_to(value, there.unwrap_or_else(RbxRef::none));
        }
    }
    drop(services);
    let finish = crate::app::profile::span("save normalize merged values");
    crate::rbx::encode::finish_place_dom(&mut dom);
    drop(finish);
    (dom, kept)
}

/// Studio adds the containers of a service only together with the service: a
/// StarterPlayer saved without StarterPlayerScripts gives no player a camera
/// or controls.
pub(crate) fn add_engine_containers(dom: &mut RbxWeakDom, service: RbxRef) {
    if (dom.get_by_ref(service)).is_some_and(|service| service.class == "StarterPlayer") {
        add_all_engine_containers(dom, service);
    }
}

fn add_all_engine_containers(dom: &mut RbxWeakDom, service: RbxRef) {
    let Some(instance) = dom.get_by_ref(service) else {
        return;
    };
    let class = instance.class;
    for container in crate::roblox::services::engine_containers(&class) {
        if child_of_class(dom, service, container).is_none() {
            dom.insert(service, RbxInstanceBuilder::new(*container));
        }
    }
}

fn child_of_class(dom: &RbxWeakDom, parent: RbxRef, class: &str) -> Option<RbxRef> {
    let children = dom.get_by_ref(parent)?.children().iter().copied();
    { children }.find(|child| (dom.get_by_ref(*child)).is_some_and(|child| child.class == class))
}

/// A service as Studio makes it for a place that lacks it.
fn new_service(class: &str) -> RbxInstanceBuilder {
    RbxInstanceBuilder::new(class)
        .with_properties(crate::roblox::services::values_of_new_service(class))
}

/// Gives a DOM what Studio adds to a place it opens: those of the `services`
/// it lacks, the containers of all of them, and the camera.
pub(crate) fn add_what_studio_adds(dom: &mut RbxWeakDom, services: &BTreeSet<String>) {
    let root = dom.root_ref();
    for service in services {
        if child_of_class(dom, root, service).is_none() {
            dom.insert(root, new_service(service));
        }
    }
    for service in dom.root().children().to_vec() {
        add_all_engine_containers(dom, service);
    }
    let Some(workspace) = child_of_class(dom, root, "Workspace") else {
        return;
    };
    let camera = child_of_class(dom, workspace, "Camera")
        .unwrap_or_else(|| dom.insert(workspace, RbxInstanceBuilder::new("Camera")));
    if let Some(workspace) = dom.get_by_ref_mut(workspace) {
        let current = (workspace.properties)
            .entry("CurrentCamera".into())
            .or_insert(RbxVariant::Ref(camera));
        if *current == RbxVariant::Ref(RbxRef::none()) {
            *current = RbxVariant::Ref(camera);
        }
    }
}

/// The stores of a project built into a place.
pub(crate) struct ProjectPlace {
    dom: RbxWeakDom,
    roots: Vec<RbxRef>,
    services: Vec<String>,
    base: Option<PathBuf>,
    /// What the place lacks or holds beside the project's files, a line each.
    pub(crate) notes: Vec<String>,
}

/// The place that has what the project at `root` does not hold, from its import.
pub(crate) fn kept_base(root: &Path) -> Option<PathBuf> {
    let recorded = recorded_import_base(root).ok().flatten();
    let recorded = recorded.map(|(path, _)| path);
    (recorded.filter(|path| path.is_file())).or_else(|| other_services(root))
}

impl ProjectPlace {
    /// Builds `services` of the project's `stores` into the place at
    /// `given`, or else into the one the project was imported from, or into
    /// what the project keeps of that.
    pub(crate) fn build(
        project_root: &Path,
        stores: ServiceFolders<'_>,
        services: Vec<String>,
        given: Option<&Path>,
    ) -> Result<Self> {
        let recorded = match given {
            Some(_) => None,
            None => recorded_import_base(project_root)?,
        };
        let others = other_services(project_root);
        let brought = (services.iter())
            .filter(|service| service_settings_path(&stores.folder(service)).exists())
            .cloned()
            .collect::<HashSet<_>>();
        let mut notes = Vec::new();
        let from = |path: &Path| {
            format!(
                "{} (the place this project was imported from)",
                path.display()
            )
        };
        let base = given.map(Path::to_path_buf).or_else(|| {
            let (path, _) = recorded.as_ref()?;
            if path.is_file() {
                return Some(path.clone());
            }
            if others.is_none() || brought.len() < services.len() {
                notes.push(format!(
                    "Services and fields the project does not hold are missing, as {} is gone; import a place again, or name one with `rbx bep --base FILE`",
                    from(path)
                ));
            }
            None
        });
        let recorded = recorded.filter(|_| base.is_some());
        let base = base.or(others);
        let read_base = || -> Result<Option<(PlaceBase, bool)>> {
            let Some(path) = &base else {
                return Ok(None);
            };
            let (read, changed) = rayon::join(
                || PlaceBase::read(path, &brought),
                || -> Result<bool> {
                    match &recorded {
                        Some((_, hash)) => Ok(file_sha256_hex(path)? != *hash),
                        None => Ok(false),
                    }
                },
            );
            let read = match recorded {
                None => read?,
                Some(_) => read.with_context(|| {
                    format!(
                        "{} cannot be read; import a place again, or name one with `rbx bep --base FILE`",
                        from(path)
                    )
                })?,
            };
            Ok(Some((read, changed?)))
        };
        let (read, build) = rayon::join(read_base, || {
            build_rbx_place(stores, services, None, false, false, true)
        });
        let mut build = build?;
        let mut dom = std::mem::replace(
            &mut build.dom,
            RbxWeakDom::new(RbxInstanceBuilder::new("DataModel")),
        );
        let mut roots = (build.service_roots.iter())
            .map(|(_, referent)| *referent)
            .collect::<Vec<_>>();
        if let Some((read, changed)) = read? {
            if changed && let Some(path) = &base {
                notes.push(format!(
                    "{} changed since; what the project does not hold is taken from it as it is now",
                    from(path)
                ));
            }
            (dom, roots) = merge_build_into_read_base(&build, dom, read)?;
        } else {
            crate::rbx::encode::finish_place_dom(&mut dom);
        }
        let holds = |class: &str| {
            let instances = roots.iter().filter_map(|root| dom.get_by_ref(*root));
            instances
                .into_iter()
                .any(|instance| instance.class == class)
        };
        let lighting = (!holds("Lighting")).then(crate::rbx::encode::unconverted_lighting);
        // A place without this service runs the old chat, which Roblox removed.
        let chat =
            (base.is_none() && !holds("TextChatService")).then(|| new_service("TextChatService"));
        let root = dom.root_ref();
        for service in [lighting, chat].into_iter().flatten() {
            roots.push(dom.insert(root, service));
        }
        for root in &roots {
            add_engine_containers(&mut dom, *root);
        }
        notes.extend(settle_outside_references(
            &mut dom,
            std::mem::take(&mut build.outside_references),
        ));
        if let Some(first) = build.left_folders.first() {
            notes.push(format!(
                "Still built as Folders though their script files are gone: {}. `rbx br {first}` removes one",
                few(&build.left_folders)
            ));
        }
        let services = std::mem::take(&mut build.service_roots);
        Ok(Self {
            dom,
            roots,
            services: services.into_iter().map(|(service, _)| service).collect(),
            base,
            notes,
        })
    }

    /// Writes the place and gives its number of instances. Written over the
    /// place the project was imported from, it stays the base of its builds.
    pub(crate) fn write(
        &self,
        project_root: &Path,
        output: &Path,
        format: RbxPlaceFormat,
    ) -> Result<usize> {
        format.write(output, &self.dom, &self.roots)?;
        if (self.base.as_deref()).is_some_and(|base| same_file(base, output))
            && recorded_import_base(project_root)?.is_some_and(|(base, _)| same_file(&base, output))
        {
            record_import_base(project_root, output)?;
        }
        Ok(self.dom.instance_count() - 1)
    }
}

pub(crate) fn bytecode_export_place(mut args: BytecodeExportPlaceArgs) -> Result<()> {
    set_quiet_timings(true);
    apply_configured_project_layout(&mut args.project.project_root, &mut args.project.src_root)?;
    let project_root = resolve_existing_project_root(&args.project.project_root)?;
    let src_root = absolutize_under(&project_root, &args.project.src_root);
    let loaded = config::try_load_project(None, Some(&project_root))?
        .filter(|loaded| absolutize_under(&loaded.root, &loaded.project.source_root) == src_root);
    let projection = loaded
        .as_ref()
        .map(|loaded| config::stage_to_read(loaded, None))
        .transpose()?;
    let stores = match &projection {
        Some(projection) => projection.stores(),
        None => ServiceFolders::from(&src_root),
    };
    let format = match args.format.as_deref() {
        Some(raw) => RbxPlaceFormat::parse(raw)?,
        None => RbxPlaceFormat::from_path(&args.output)?,
    };
    let unbuilt = || {
        (loaded.as_ref().zip(projection.as_ref())).map_or(Ok(None), |(loaded, stage)| {
            config::unbuilt_sources_note(loaded, stage)
        })
    };
    let named = !args.services.concat().trim().is_empty();
    let services = if named {
        crate::snapshot::import::parse_services(&args.services)?
    } else {
        let elsewhere = (stores.elsewhere.into_iter().flatten())
            .map(|(service, _)| service.clone())
            .collect::<Vec<_>>();
        if elsewhere.is_empty()
            && crate::project::storage::service_directories(stores.root)?.is_empty()
        {
            bail!(config::nothing_to_build(&src_root, unbuilt()?));
        }
        explorer_daemon_services(stores.root, &elsewhere)?
    };
    let finding = crate::app::profile::span("project files found");
    let scopes = crate::snapshot::export::service_publish_paths(
        &project_root,
        src_root.strip_prefix(&project_root).unwrap_or(&src_root),
        &services,
    )?;
    let output = std::path::absolute(&args.output)?;
    let kept_in_project = output
        .parent()
        .and_then(|folder| canonical_path(folder).ok())
        .is_some_and(|folder| folder.starts_with(&project_root));
    let found = kept_in_project
        .then(|| PublishFiles::find(&project_root, &scopes))
        .transpose()?;
    drop(finding);
    let build = || {
        let place = || ProjectPlace::build(&project_root, stores, services, args.base.as_deref());
        rayon::join(
            crate::studio::bridge::for_request(place),
            crate::studio::bridge::for_request(unbuilt),
        )
    };
    let ((place, unbuilt), built_from) = match found {
        Some(files) => {
            let (built, files) =
                files.during(&project_root, crate::studio::bridge::for_request(build));
            (built, Some(files))
        }
        None => (build(), None),
    };
    let mut place = place?;
    let own = place.base == other_services(&project_root);
    if let Some(base) = (place.base.as_ref()).filter(|_| named && args.base.is_none() && !own) {
        place.notes.insert(
            0,
            format!(
                "Only {} was built from the project's files; every other service is as {} holds it, without changes made to the files since. Leave out -s to build them all",
                place.services.join(", "),
                base.display()
            ),
        );
    }
    place.notes.extend(unbuilt?);
    let writing = crate::app::profile::span("place written");
    let instances = place.write(&project_root, &args.output, format)?;
    drop(writing);
    let ProjectPlace {
        dom,
        services,
        base,
        notes,
        roots,
    } = place;
    rayon::spawn(move || drop(dom));
    if let Some(files) = built_from.transpose()? {
        let _span = crate::app::profile::span("place remembered");
        crate::automation::reconcile::remember_place(&project_root, &output, &scopes, &files)?;
    }
    let base_source = match args.base {
        Some(_) => "argument",
        None if own => "project",
        None => "import",
    };
    print_json_output(
        &json!({
            "ok": true,
            "output": args.output,
            "format": format.label(),
            "services": services,
            "serviceCount": roots.len(),
            "instances": instances,
            "base": base,
            "baseSource": base.is_some().then_some(base_source),
            "warning": (!notes.is_empty()).then(|| notes.join("\n")),
        }),
        args.pretty,
    )
}

/// A place file can store a number wider than the reflection database
/// declares (Studio writes `Workspace.SimulationRate` as a double while the
/// database says Float32). The writer refuses such a value, so numbers taken
/// from a base place are brought to the declared width. Only numbers are
/// looked up, each class's property once.
pub(crate) fn coerce_numeric_property_widths(dom: &mut RbxWeakDom) {
    use rbx_dom_weak::types::VariantType;
    use rbx_reflection::DataType;

    let Ok(database) = rbx_reflection_database::get() else {
        return;
    };
    let mut declared_types =
        ahash::AHashMap::<(rbx_dom_weak::Ustr, rbx_dom_weak::Ustr), Option<VariantType>>::new();
    let referents = dom
        .descendants()
        .map(|instance| instance.referent())
        .collect::<Vec<_>>();
    for referent in referents {
        let Some(instance) = dom.get_by_ref_mut(referent) else {
            continue;
        };
        let class_name = instance.class;
        for (name, value) in instance.properties.iter_mut() {
            if !matches!(
                value,
                RbxVariant::Float64(_)
                    | RbxVariant::Float32(_)
                    | RbxVariant::Int64(_)
                    | RbxVariant::Int32(_)
            ) {
                continue;
            }
            let Some(declared) = *declared_types
                .entry((class_name, *name))
                .or_insert_with(|| {
                    match rbx_property_descriptor(database, &class_name, name)
                        .map(|descriptor| &descriptor.data_type)
                    {
                        Some(DataType::Value(declared)) => Some(*declared),
                        _ => None,
                    }
                })
            else {
                continue;
            };
            let coerced = match (&*value, declared) {
                (RbxVariant::Float64(number), VariantType::Float32) => {
                    RbxVariant::Float32(*number as f32)
                }
                (RbxVariant::Float32(number), VariantType::Float64) => {
                    RbxVariant::Float64(f64::from(*number))
                }
                (RbxVariant::Int64(number), VariantType::Int32) => {
                    RbxVariant::Int32(*number as i32)
                }
                (RbxVariant::Int32(number), VariantType::Int64) => {
                    RbxVariant::Int64(i64::from(*number))
                }
                _ => continue,
            };
            *value = coerced;
        }
    }
}

pub(crate) fn bytecode_import_model(mut args: BytecodeImportModelArgs) -> Result<()> {
    let service = Some(args.service.as_str());
    place_store_parent(&mut args.input, service, &mut args.parent)?;
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        Some(args.service.as_str()),
    )?;
    let (lock, (mut document, stored)) = crate::bytecode::missing::open_for_child(
        &settings_file,
        &service_hint,
        args.parent.typed(),
        args.push,
    )?;
    let instances_before = document.instances.len();
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let service_dir = crate::project::storage::source_directory(&settings_file);
    let sources_before = SourcePathsBefore::capture(
        &document,
        &build_editor_source_paths_by_index(&document, &service, &service_dir),
    );
    let target_parent_index = find_parent(&args.parent, &document, &settings_file)?;
    let mut dom = read_model_to_import(&args.model)?;
    // Only Studio makes a PackageLink.
    let links = (dom.descendants())
        .filter(|instance| instance.class == "PackageLink")
        .map(|link| link.referent())
        .collect::<Vec<_>>();
    for link in &links {
        dom.destroy(*link);
    }
    let held = stored.unique_ids(&document)?;
    let (rows, mut outcome) = ModelRows::add(
        &mut document,
        (Some(&settings_file), &service),
        &dom,
        target_parent_index,
        held,
    )?;
    let mut writes = outcome.source_files.clone();
    for (path, bytes) in &writes {
        crate::bytecode::check_new_source_file(path, bytes)?;
    }
    let mut removals = Vec::new();
    collect_source_path_updates(
        &sources_before,
        &document,
        &service,
        &service_dir,
        &mut writes,
        &mut removals,
    )?;
    let fill = |row: usize, instance: &mut SettingsBytecodeInstance| {
        rows.fill(row, instance);
    };
    let store = stored.encode_filling(&document, (&rows.unfilled, &fill))?;
    writes.insert(settings_file.clone(), store);
    drop(rows);
    drop((dom, stored));
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let changed_paths = folders.changed_paths(&writes, &removals);
    folders.apply(&writes, &removals)?;
    drop(writes);
    for write in &mut outcome.source_writes {
        if let Some(path) = write["path"].as_str().map(Path::new) {
            write["path"] = json!(folders.spelled(path, true));
        }
    }
    let imported = instances_before..document.instances.len();
    let mut roots = imported.clone().collect::<Vec<_>>();
    roots.retain(|index| document.instances[*index].parent_index == target_parent_index);
    drop(lock);
    let push = args.push.then(|| {
        let roots = outcome.root_settings_ids.clone();
        stored_instances_push(settings_file.clone(), Some(&document), roots, Vec::new())
    });
    let mut result = json!({
        "ok": true,
        "imported": place_texts(&document, &settings_file, &roots),
        "instances": imported.len(),
        "settingsFile": settings_file,
        "service": service,
        "model": args.model,
        "rootSettingsIds": outcome.root_settings_ids,
        "settingsIds": outcome.settings_ids,
        "sourceWrites": outcome.source_writes,
        "changedPaths": changed_paths,
    });
    if !links.is_empty() {
        result["warning"] = json!(format!(
            "Linked Roblox packages in the model: {}. Their instances are here without the link, so they get no updates",
            links.len()
        ));
    }
    if let Some(push) = push {
        drop(document);
        result["push"] = push_stored_instances(push, false)?;
    }
    print_json_output(&result, args.pretty)
}

/// A model file without the values an import leaves out as defaults.
pub(crate) fn read_model_to_import(model: &Path) -> Result<RbxWeakDom> {
    RbxPlaceFormat::of_model_file(model)?.read_with_defaults(model, true, None)
}

/// Adds the instances of a model to a document. The sources of its scripts
/// get the files they have beside `settings_file`, where one is given. None
/// keeps a UniqueId that `held` or the document has.
pub(crate) fn import_rbx_dom_into_document(
    document: &mut SettingsBytecode,
    (settings_file, service): (Option<&Path>, &str),
    dom: &RbxWeakDom,
    target_parent_index: Option<usize>,
    held: AHashSet<Box<str>>,
) -> Result<BytecodeModelImportOutcome> {
    let place = (settings_file, service);
    let (rows, outcome) = ModelRows::add(document, place, dom, target_parent_index, held)?;
    (document.instances.par_iter_mut().enumerate())
        .filter(|(row, _)| rows.unfilled[*row])
        .for_each(|(row, instance)| drop(rows.fill(row, instance)));
    Ok(outcome)
}

/// The instances of a model that a document got behind its own.
struct ModelRows<'m> {
    first: usize,
    instances: Vec<&'m rbx_dom_weak::Instance>,
    refs: BytecodeModelImportRefs,
    database: &'static rbx_reflection::ReflectionDatabase<'static>,
    /// The UniqueIds none of them keeps.
    held: AHashSet<Box<str>>,
    /// Which rows of the document wait for `fill`.
    unfilled: Vec<bool>,
}

impl<'m> ModelRows<'m> {
    /// Gives the instance at `row` the values the model has for it, and the
    /// source of a script back.
    fn fill(&self, row: usize, instance: &mut SettingsBytecodeInstance) -> Option<String> {
        let (mut properties, attributes, source) = rbx_instance_to_settings_records(
            self.instances[row - self.first],
            self.database,
            &self.refs,
            None,
        );
        if crate::settings::equivalence::persistent_identity_of(&properties)
            .is_some_and(|id| self.held.contains(id))
        {
            properties.remove("UniqueId");
        }
        instance.properties = properties;
        instance.attributes = attributes;
        source
    }

    /// `import_rbx_dom_into_document`, whose values only the scripts have
    /// yet: a script's name its file.
    fn add(
        document: &mut SettingsBytecode,
        (settings_file, service): (Option<&Path>, &str),
        dom: &'m RbxWeakDom,
        target_parent_index: Option<usize>,
        mut held: AHashSet<Box<str>>,
    ) -> Result<(Self, BytecodeModelImportOutcome)> {
        let root_refs = rbx_model_top_level_refs(dom);
        if root_refs.is_empty() {
            bail!("Model file contains no importable root instances");
        }
        let database =
            rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;

        let mut refs_preorder = Vec::new();
        for root_ref in &root_refs {
            collect_rbx_subtree_preorder(dom, *root_ref, &mut refs_preorder);
        }

        let instances_before = document.instances.len();
        let siblings = (document.instances.iter())
            .filter(|instance| instance.parent_index == target_parent_index);
        let mut sibling_names =
            (siblings.map(|instance| instance.name.clone())).collect::<HashSet<_>>();
        let mut copies = HashMap::<_, usize>::new();
        let root_ref_set = root_refs.iter().copied().collect::<HashSet<_>>();
        let mut existing_settings_ids = document
            .instances
            .iter()
            .map(|instance| instance.settings_id.clone())
            .collect::<HashSet<_>>();
        let mut next_settings_id_seed = fresh_id_start(document.instances.len());
        let mut new_index_by_ref = AHashMap::with_capacity(refs_preorder.len());
        let mut instances = Vec::with_capacity(refs_preorder.len());
        let mut imported_settings_ids = Vec::with_capacity(refs_preorder.len());
        let mut root_settings_ids = Vec::with_capacity(root_refs.len());

        for referent in refs_preorder.iter().copied() {
            let rbx_instance = dom
                .get_by_ref(referent)
                .ok_or_else(|| anyhow::anyhow!("Model contains a missing referent"))?;
            let is_root = root_ref_set.contains(&referent);
            let parent_index = if is_root {
                target_parent_index
            } else {
                let parent_ref = rbx_instance.parent();
                Some(*new_index_by_ref.get(&parent_ref).ok_or_else(|| {
                    anyhow::anyhow!("Model subtree is missing an imported parent")
                })?)
            };
            let name = if is_root {
                let copies = copies.entry(rbx_instance.name.trim()).or_default();
                let taken = |name: &str| sibling_names.contains(name);
                unique_editor_child_name(&rbx_instance.name, copies, taken)
            } else {
                rbx_instance.name.clone()
            };
            let settings_id = next_editor_settings_id_fast(
                &mut existing_settings_ids,
                &mut next_settings_id_seed,
            );
            let new_index = document.instances.len();
            if is_root {
                sibling_names.insert(name.clone());
                root_settings_ids.push(settings_id.clone());
            }
            document.instances.push(SettingsBytecodeInstance::new(
                settings_id.clone(),
                name,
                rbx_instance.class.to_string(),
                parent_index,
            ));
            imported_settings_ids.push(settings_id);
            new_index_by_ref.insert(referent, new_index);
            instances.push(rbx_instance);
        }

        // Only what a reference names is found by its id and path.
        let targets = (instances.par_iter())
            .flat_map_iter(|instance| {
                instance
                    .properties
                    .values()
                    .filter_map(rbx_variant_referent)
            })
            .filter_map(|referent| Some((*new_index_by_ref.get(&referent)?, referent)))
            .collect::<HashMap<_, _>>();
        let rows = targets.keys().copied().collect::<Vec<_>>();
        let mut refs = BytecodeModelImportRefs {
            new_index_by_ref,
            settings_id_by_ref: (targets.iter())
                .map(|(row, referent)| (*referent, document.instances[*row].settings_id.clone()))
                .collect(),
            ..Default::default()
        };
        let (mut segments, mut ordinals) = (HashMap::new(), HashMap::new());
        for (row, path) in build_editor_instance_paths_for_indices(document, service, &rows) {
            segments.insert(targets[&row], path.path_segments);
            ordinals.insert(targets[&row], path.path_ordinals);
        }
        refs.path_segments_by_ref = Arc::new(segments);
        refs.path_ordinals_by_ref = Arc::new(ordinals);
        // A model exported from this store comes back as other instances: none
        // keeps a UniqueId the store holds already.
        held.extend(crate::settings::equivalence::persistent_identities(
            document,
        ));
        let mut rows = Self {
            first: instances_before,
            instances,
            refs,
            database,
            held,
            unfilled: vec![false; instances_before],
        };
        let mut source_by_index = HashMap::<usize, String>::new();
        for (row, instance) in document
            .instances
            .iter_mut()
            .enumerate()
            .skip(instances_before)
        {
            let script = is_lua_source_class(&instance.class_name);
            rows.unfilled.push(!script);
            if script && let Some(source) = rows.fill(row, instance) {
                source_by_index.insert(row, source);
            }
        }

        let source_paths = settings_file.map(|settings_file| {
            let service_dir = crate::project::storage::source_directory(settings_file);
            build_editor_source_paths_by_index(document, service, &service_dir)
        });
        let mut source_writes = Vec::new();
        let mut source_files = BTreeMap::new();
        let mut source_by_settings_id = BTreeMap::new();
        for (index, source) in &source_by_index {
            source_by_settings_id.insert(
                document.instances[*index].settings_id.clone(),
                source.as_bytes().to_vec(),
            );
            let Some(source_paths) = &source_paths else {
                continue;
            };
            let path = source_paths
                .get(*index)
                .and_then(|path| path.as_ref())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Could not resolve source path for imported script {}",
                        document.instances[*index].name
                    )
                })?;
            source_files.insert(path.clone(), source.as_bytes().to_vec());
            source_writes.push(json!({
                "settingsId": document.instances[*index].settings_id.clone(),
                "path": path,
            }));
        }

        let outcome = BytecodeModelImportOutcome {
            root_settings_ids,
            settings_ids: imported_settings_ids,
            source_writes,
            source_files,
            source_by_settings_id,
        };
        Ok((rows, outcome))
    }
}

pub(crate) fn read_settings_model_document(path: &Path) -> Result<SettingsBytecode> {
    settings_model_document(&read_model_to_import(path)?)
}

/// What `encode_settings_model` made, as it is read from a file.
pub(crate) fn decode_settings_model(bytes: &[u8], binary: bool) -> Result<SettingsBytecode> {
    let format = match binary {
        true => RbxPlaceFormat::Binary,
        false => RbxPlaceFormat::Xml,
    };
    settings_model_document(&format.decode(bytes, true, None)?)
}

fn settings_model_document(dom: &RbxWeakDom) -> Result<SettingsBytecode> {
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let outcome =
        import_rbx_dom_into_document(&mut document, (None, ""), dom, None, AHashSet::new())?;
    let mut sources = outcome.source_by_settings_id;
    for instance in &mut document.instances {
        let Some(source) = sources.remove(&instance.settings_id) else {
            continue;
        };
        instance.properties.insert(
            "Source".to_string(),
            Value::String(
                String::from_utf8(source)
                    .with_context(|| format!("Model source for {} is not UTF-8", instance.name))?,
            ),
        );
    }
    Ok(document)
}

pub(crate) fn bytecode_repack(mut args: BytecodeRepackArgs) -> Result<()> {
    apply_configured_project_layout(&mut args.project.project_root, &mut args.project.src_root)?;
    let settings_files = bytecode_repack_settings_files(&args)?;
    let mut rewritten = Vec::with_capacity(settings_files.len());
    let mut count = 0;
    let mut total_before = 0_u64;
    let mut total_after = 0_u64;

    for settings_file in settings_files {
        let before = fs::metadata(&settings_file)
            .with_context(|| format!("Failed to stat {}", settings_file.display()))?
            .len();
        // A store in blocks is encoded again from a few of them at a time;
        // one that does not come out that way is decoded whole, as any
        // other store is.
        let by_blocks = (fs::read(&settings_file).ok()).and_then(|bytes| {
            crate::settings::bytecode::blocks::encode_again(&bytes)
                .ok()
                .flatten()
        });
        let encoded = match by_blocks {
            Some(encoded) => encoded,
            None => encode_settings_bytecode(&SettingsBytecode::read_file(&settings_file)?)?,
        };
        let changed = fs::read(&settings_file)? != encoded;
        if changed {
            write_bytes_if_changed(&settings_file, &encoded)?;
        }
        let after = fs::metadata(&settings_file)
            .with_context(|| format!("Failed to stat {}", settings_file.display()))?
            .len();
        total_before += before;
        total_after += after;
        count += 1;
        if changed {
            rewritten.push(json!({
                "path": settings_file,
                "bytesBefore": before,
                "bytesAfter": after,
            }));
        }
    }

    print_json_output(
        &json!({
            "ok": true,
            "stores": count,
            "changed": rewritten,
            "bytesBefore": total_before,
            "bytesAfter": total_after,
        }),
        args.pretty,
    )
}

fn bytecode_repack_settings_files(args: &BytecodeRepackArgs) -> Result<Vec<PathBuf>> {
    let project_root = resolve_existing_project_root(&args.project.project_root)?;

    let mut settings_files = Vec::new();
    if args.paths.is_empty() {
        let src_root = absolutize_under(&project_root, &args.project.src_root);
        for entry in std::iter::once(src_root.clone())
            .chain(crate::project::storage::instances_root(&src_root))
            .filter(|root| root.is_dir())
            .flat_map(|root| WalkDir::new(root).into_iter())
        {
            let entry = entry?;
            if entry.file_type().is_file()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(is_service_settings_file_name)
            {
                settings_files.push(entry.into_path());
            }
        }
        settings_files.extend(local_project_package_paths(&project_root)?);
    } else {
        for raw_path in &args.paths {
            let raw = raw_path.to_string_lossy();
            let path = absolutize_under(&project_root, raw_path);
            let settings_file = if path.is_dir() {
                service_settings_path(&path)
            } else if !path.exists() && !bytecode_input_looks_like_settings_file(&raw) {
                let src_root = absolutize_under(&project_root, &args.project.src_root);
                let service = raw.trim();
                validate_filesystem_instance_name(service, "service")?;
                service_settings_path(&src_root.join(service))
            } else {
                path
            };
            if !settings_file.exists() {
                bail!("Settings file does not exist: {}", settings_file.display());
            }
            settings_files.push(settings_file);
        }
    }

    settings_files.sort();
    settings_files.dedup();
    Ok(settings_files)
}

/// A content value that names an instance is a reference like any other: the
/// import leaves it out where its target is outside the payload, so the row
/// that holds it is kept for the pass that writes it afterwards.
#[cfg(test)]
#[test]
fn a_row_whose_content_names_an_instance_is_kept_for_the_supplemental_pass() -> Result<()> {
    use serde_json::json;
    let root = crate::tests::support::temp_dir("import-content-reference-row");
    std::fs::create_dir_all(root.join("Workspace"))?;
    let instance = |id: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
    };
    let mut document = SettingsBytecode {
        version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
        instances: vec![
            instance("Workspace", "Workspace", None),
            instance("Target", "Folder", Some(0)),
            instance("Plain", "Decal", Some(0)),
            instance("Named", "Decal", Some(0)),
        ],
    };
    document.instances[3].properties.insert(
        "TextureContent".into(),
        json!({"_type": "Content", "value": {"_type": "Ref", "settingsId": "Target"}}),
    );
    let build = build_rbx_place(
        &root,
        vec!["Workspace".into()],
        Some(&HashMap::from([("Workspace".into(), &document)])),
        true,
        PlaceImportProperties::retaining(HashSet::from(["Workspace".into()])),
        false,
    )?;
    let kept = build.import_rows.services["Workspace"]
        .1
        .iter()
        .map(|(_, index, _)| *index)
        .collect::<Vec<_>>();
    assert_eq!(kept, [3]);
    Ok(())
}

/// A service has the name of its class in a path only where it stands as one.
#[cfg(test)]
#[test]
fn a_path_names_a_service_by_its_class_at_the_top_of_a_place_alone() {
    use rbx_dom_weak::InstanceBuilder as Builder;

    let lighting = || Builder::new("Lighting").with_name("Mine");
    for (root, top, below) in [
        ("DataModel", "Lighting", "Lighting.Mine"),
        ("Folder", "Model.Mine", "Model.Mine.Mine"),
    ] {
        let mut dom = RbxWeakDom::new(Builder::new(root).with_name("Model"));
        let first = dom.insert(dom.root_ref(), lighting());
        let second = dom.insert(first, lighting());
        let mut paths = RbxDomPaths::new(&dom);
        for (instance, path) in [(first, top), (second, below)] {
            assert_eq!(paths.parts(instance).0.join("."), path);
        }
        // Each instance on the way is looked at once for all below it.
        paths.key(second);
        assert_eq!(paths.keys.len(), 3);
    }
    let service = RbxWeakDom::new(Builder::new("Lighting").with_name("Mine"));
    let mut paths = RbxDomPaths::new(&service);
    assert_eq!(paths.parts(service.root_ref()).0, ["Lighting"]);
}

/// The temporary file of a project lies in its `.renium`, not beside the target.
#[cfg(test)]
#[test]
fn a_place_is_written_into_a_folder_that_is_not_there_yet() -> Result<()> {
    let root = crate::tests::support::temp_dir("place-into-new-folder");
    fs::create_dir_all(root.join(".renium"))?;
    fs::write(root.join(".renium/.gitignore"), "*")?;
    let place = root.join("build/deep/place.rbxl");
    let dom = RbxWeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    RbxPlaceFormat::Binary.write(&place, &dom, &[])?;
    assert!(place.is_file());
    Ok(())
}

/// A folder that is called as the file of a script is no script.
#[cfg(test)]
#[test]
fn a_folder_called_as_an_init_file_makes_no_script() -> Result<()> {
    let root = crate::tests::support::temp_dir("init-folder");
    fs::create_dir(root.join("init.server.luau"))?;
    let naming = config::ProjectScriptNaming::default();
    assert_eq!(
        source_directory_instance(&root, "Workspace", &naming)?.0,
        "Folder"
    );
    fs::write(root.join("init.luau"), "return 1")?;
    let (class, _) = source_directory_instance(&root, "Workspace", &naming)?;
    assert_eq!(class, "ModuleScript");
    Ok(())
}

/// Git on Windows gives a script's file the line ends of Windows. Studio gets
/// it as Rojo sends it, and the file stays.
#[cfg(test)]
#[test]
fn a_script_with_windows_line_ends_goes_to_studio_without_them() -> Result<()> {
    let root = crate::tests::support::temp_dir("script-line-ends");
    let folder = root.join("ReplicatedStorage");
    fs::create_dir_all(&folder)?;
    let file = folder.join("Main.luau");
    fs::write(&file, "local a = 1\r\nreturn a\r\n")?;
    let read = source_rows_document(&folder, "ReplicatedStorage")?;
    let store = service_settings_path(&folder);
    fs::write(
        &store,
        crate::settings::bytecode::encode_settings_bytecode(&read)?,
    )?;
    for given in [
        Some(HashMap::from([("ReplicatedStorage".into(), &read)])),
        None,
    ] {
        let services = vec!["ReplicatedStorage".into()];
        let build = build_rbx_place(&root, services, given.as_ref(), false, false, true)?;
        let mut texts =
            (build.dom.descendants()).filter_map(|it| it.properties.get(&"Source".into()));
        let RbxVariant::String(text) = texts.next().context("The script is there")? else {
            bail!("A script holds text");
        };
        assert_eq!(text, "local a = 1\nreturn a\n");
    }
    assert_eq!(fs::read(&file)?, b"local a = 1\r\nreturn a\r\n");
    Ok(())
}

#[cfg(test)]
#[test]
fn a_surface_appearance_keeps_its_slot_at_the_default() -> Result<()> {
    let database = rbx_reflection_database::get()?;
    let defaults = &database.classes["SurfaceAppearance"].default_properties;
    let given = ["SurfaceSlot", "AlphaMode"].map(|name| {
        let value = defaults.get(name).expect("a known default");
        (name, value.clone())
    });
    let appearance = rbx_dom_weak::InstanceBuilder::new("SurfaceAppearance").with_properties(given);
    let mut dom = RbxWeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let appearance = dom.insert(dom.root_ref(), appearance);
    let root = crate::tests::support::temp_dir("surface-slot");
    let place = root.join("place.rbxl");
    RbxPlaceFormat::Binary.write(&place, &dom, &[appearance])?;
    let read = RbxPlaceFormat::Binary.read_for_comparison(&place)?;
    let read = read
        .get_by_ref(read.root().children()[0])
        .context("nothing was read")?;
    let has = ["SurfaceSlot", "AlphaMode"].map(|name| {
        read.properties
            .contains_key(&rbx_dom_weak::Ustr::from(name))
    });
    assert_eq!(has, [true, false]);
    Ok(())
}

/// A service of the build replaces the one of the base with all below it.
#[cfg(test)]
#[test]
fn only_what_stays_of_a_base_refers_into_the_build() {
    use rbx_dom_weak::InstanceBuilder;
    let target = || InstanceBuilder::new("Folder").with_name("Target");
    let mut base = RbxWeakDom::new(InstanceBuilder::new("DataModel"));
    let add = |dom: &mut RbxWeakDom, parent: RbxRef, class: &str| {
        dom.insert(parent, InstanceBuilder::new(class).with_name(class))
    };
    let root = base.root_ref();
    let [workspace, storage, lighting] =
        ["Workspace", "ReplicatedStorage", "Lighting"].map(|class| add(&mut base, root, class));
    let to = base.insert(storage, target());
    let mut pointer = |parent| {
        let pointer = InstanceBuilder::new("ObjectValue").with_property("Value", to);
        base.insert(parent, pointer)
    };
    let (_replaced, stays) = (pointer(workspace), pointer(lighting));
    let beside = InstanceBuilder::new("ObjectValue").with_property("Value", lighting);
    base.insert(lighting, beside);
    let mut dom = RbxWeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let roots = ["Workspace", "ReplicatedStorage"]
        .map(|class| (class.to_string(), add(&mut dom, root, class)));
    dom.insert(roots[1].1, target());
    let build = RbxPlaceBuild {
        import_rows: Default::default(),
        omitted_properties_by_ref: HashMap::new(),
        dom,
        settings_ids_by_ref: HashMap::new(),
        service_roots: roots.to_vec(),
        total_instances: 3,
        has_package_links: false,
        omitted_properties_by_class: HashMap::new(),
        logical_properties_by_ref: HashMap::new(),
        unresolved_reference_properties_by_ref: HashMap::new(),
        outside_references: Vec::new(),
        left_folders: Vec::new(),
    };
    let found = references_to_built(&build, &base);
    let owners = found.iter().map(|reference| reference.owner);
    assert_eq!(owners.collect::<Vec<_>>(), [stays]);
}
