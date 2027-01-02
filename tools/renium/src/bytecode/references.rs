//! References between instances as the stores hold them: completing the ones
//! a command writes, and keeping the stored ones on their targets when an
//! edit renames, moves or removes instances.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::bytecode::edit::{
    collect_settings_subtree_preorder, instance_path_key, instance_path_parts_key,
};
use crate::bytecode::explorer::display_path;
use crate::bytecode::store_index::{Located, StoreIndex};
use crate::editor::paths::build_editor_instance_paths_for_indices;
use crate::editor::types::EditorInstancePath;
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::roblox::services::explorer_service_order;
use crate::settings::bytecode::property_edit::{
    RetainedPropertyColumns, read_for_structural_edit_if_contains,
};
use crate::settings::bytecode::{
    SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode, SettingsBytecodeInstance,
    is_reference_object, positions_named, settings_reference_index, strict_reference_path,
    visit_reference_objects_mut,
};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::system::files::{service_settings_path, validate_filesystem_instance_name};

/// A reference as a command writes it by hand: by settings id alone, or by
/// path alone, with the service the path leads into.
enum WrittenReference {
    SettingsId(String),
    Path(String),
}

fn written_reference(object: &Map<String, Value>) -> Option<WrittenReference> {
    let typed = object.get("_type").and_then(Value::as_str) == Some("Ref");
    let id = object
        .get("settingsId")
        .or_else(|| object.get("instanceId"));
    let segments = object
        .get("pathSegments")
        .and_then(Value::as_array)
        .filter(|segments| !segments.is_empty());
    match (id, segments) {
        (Some(id), None) => id
            .as_str()
            .map(|id| WrittenReference::SettingsId(id.to_string())),
        (None, Some(segments))
            if typed
                && !["instanceIndex", "debugId", "path", "referent", "ref"]
                    .iter()
                    .any(|selector| object.contains_key(*selector)) =>
        {
            segments[0]
                .as_str()
                .map(|service| WrittenReference::Path(service.to_string()))
        }
        _ => None,
    }
}

/// What the references in a written value leave open: settings ids given
/// without a path, and the services that paths given without an id lead into.
#[derive(Default)]
pub(crate) struct WrittenReferences {
    settings_ids: BTreeSet<String>,
    path_services: BTreeSet<String>,
}

impl WrittenReferences {
    pub(crate) fn of(value: &Value) -> Self {
        let mut written = Self::default();
        written.collect(value);
        written
    }

    /// Whether a settings id was given alone; its store is not known, so
    /// every store of the project is searched for it.
    pub(crate) fn needs_every_store(&self) -> bool {
        !self.settings_ids.is_empty()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.settings_ids.is_empty() && self.path_services.is_empty()
    }

    pub(crate) fn path_services(&self) -> impl Iterator<Item = &str> {
        self.path_services.iter().map(String::as_str)
    }

    fn collect(&mut self, value: &Value) {
        match value {
            Value::Array(values) => values.iter().for_each(|value| self.collect(value)),
            Value::Object(object) => {
                match written_reference(object) {
                    Some(WrittenReference::SettingsId(id)) => {
                        self.settings_ids.insert(id);
                    }
                    Some(WrittenReference::Path(service)) => {
                        self.path_services.insert(service);
                    }
                    None => {}
                }
                object.values().for_each(|value| self.collect(value));
            }
            _ => {}
        }
    }
}

/// One store as the references a command writes are looked up in it.
pub(crate) struct StoreView<'a> {
    pub(crate) service: &'a str,
    pub(crate) document: &'a SettingsBytecode,
    pub(crate) index: &'a mut StoreIndex,
}

/// Where a command writes a reference.
#[derive(Clone, Copy)]
pub(crate) struct Holder<'a> {
    /// The instance of the own store that has the property.
    pub(crate) row: usize,
    pub(crate) property: &'a str,
    /// Later ops of the batch may still put the target in place, so only what
    /// the instance itself holds goes by a name yet.
    pub(crate) early: bool,
}

/// Where the first names of a reference by path lead.
pub(crate) enum Start<'a> {
    /// The instance at this row of a store, by so many of the names.
    At(StoreView<'a>, usize, usize),
    /// An op of the batch that is refused already.
    Refused,
}

/// The stores the references of a value may lead into, as the command that
/// writes the value holds them.
pub(crate) trait ReferenceStores {
    /// The store with the `store_key` `service`, where there is one.
    fn store(&mut self, service: &str) -> Result<Option<StoreView<'_>>>;

    /// The store the value is written to.
    fn own_store(&mut self) -> StoreView<'_>;

    fn every_store(&mut self) -> Result<Vec<StoreView<'_>>>;

    /// The stores of the folders the project maps.
    fn placed(&self) -> &PlacedStores;

    /// The instance of the op whose `#ref` the names start with.
    fn op_instance(&mut self, _names: &[String]) -> Option<Start<'_>> {
        None
    }
}

/// Why a reference stays as it is written.
pub(crate) enum Unresolved {
    /// Its service has no store to look in.
    Unchecked,
    /// It names nothing, as this says.
    Missing(String),
}

impl Unresolved {
    /// Refuses a reference that names nothing once every instance is there.
    pub(crate) fn check(unresolved: Option<Self>) -> Result<()> {
        match unresolved {
            Some(Self::Missing(refusal)) => bail!(refusal),
            _ => Ok(()),
        }
    }
}

/// Completes the references in `value`. One by settings id gains its target's
/// path, as a pull stores it, so both sides compare equal. One by path gains
/// its target's id and ordinals, so it stays on the target through later
/// renames and moves; the path starts at a service, or else in the instance
/// that `holder` names or one of those above it (`StoreIndex::around`).
/// Returns the first one that stays as it is, also since Roblox does not take
/// its target.
pub(crate) fn qualify(
    value: &mut Value,
    stores: &mut dyn ReferenceStores,
    holder: Holder<'_>,
) -> Result<Option<Unresolved>> {
    let mut unresolved = None;
    match value {
        Value::Array(values) => {
            for value in values {
                let nested = qualify(value, stores, holder)?;
                unresolved = unresolved.or(nested);
            }
        }
        Value::Object(object) => {
            match written_reference(object) {
                Some(WrittenReference::SettingsId(id)) => {
                    unresolved = qualify_settings_id(object, &id, stores, holder)?;
                }
                Some(WrittenReference::Path(_)) => {
                    unresolved = qualify_path(object, stores, holder)?;
                }
                None => {}
            }
            for nested in object.values_mut() {
                let nested = qualify(nested, stores, holder)?;
                unresolved = unresolved.or(nested);
            }
        }
        _ => {}
    }
    Ok(unresolved)
}

/// The instance a reference leads to.
struct Target {
    service: String,
    row: usize,
    class_name: String,
    path: EditorInstancePath,
}

impl Target {
    /// `own` is the store that holds the reference, which names what the store
    /// itself has from its root down.
    fn at(view: StoreView<'_>, row: usize, own: &str) -> Self {
        let mut path = view.index.path(view.document, row);
        if view.service != own {
            let mut above = view.service.split('/').map(str::to_string);
            above.next_back();
            path.put_below(&above.collect::<Vec<_>>());
        }
        Self {
            service: view.service.to_string(),
            row,
            class_name: view.document.instances[row].class_name.clone(),
            path,
        }
    }
}

fn qualify_settings_id(
    reference: &mut Map<String, Value>,
    settings_id: &str,
    stores: &mut dyn ReferenceStores,
    holder: Holder<'_>,
) -> Result<Option<Unresolved>> {
    let mut found = Vec::new();
    let own = stores.own_store().service.to_string();
    for view in stores.every_store()? {
        if let Some(row) = view.index.id(view.document, settings_id)
            && !view.index.is_removed(row)
        {
            found.push(Target::at(view, row, &own));
        }
    }
    if found.len() > 1 {
        let services = found.iter().map(|target| target.service.as_str());
        let services = services.collect::<BTreeSet<_>>();
        let services = services.into_iter().collect::<Vec<_>>().join(", ");
        let services = services.replace('/', ".");
        bail!(
            "Reference target is ambiguous: {settings_id} exists in {services}; include pathSegments and pathOrdinals"
        );
    }
    let Some(target) = found.pop() else {
        bail!("Reference target was not found: {settings_id}");
    };
    let refused = refused_target(stores, holder, Ok(&target));
    if refused.is_none() {
        reference.insert("pathSegments".to_string(), json!(target.path.path_segments));
        reference.insert("pathOrdinals".to_string(), json!(target.path.path_ordinals));
    }
    Ok(refused)
}

fn qualify_path(
    reference: &mut Map<String, Value>,
    stores: &mut dyn ReferenceStores,
    holder: Holder<'_>,
) -> Result<Option<Unresolved>> {
    let (names, ordinals) =
        strict_reference_path(reference)?.context("Reference has no pathSegments")?;
    let label = display_path(&names, ordinals.as_deref());
    let ordinals = ordinals.as_deref().unwrap_or_default();
    let below = |used: usize| (&names[used..], ordinals.get(used..).unwrap_or_default());
    let root = |view: &StoreView<'_>| editor_service_root_index(view.document, view.service);
    let own = stores.own_store();
    let holder_store = own.service.to_string();
    // The PrimaryPart of a Model is one of its own parts.
    let of_model = holder.property == "PrimaryPart";
    let mut starts_here = false;
    let (view, found) = match stores.op_instance(&names) {
        Some(Start::Refused) => return Ok(Some(Unresolved::Unchecked)),
        Some(Start::At(view, row, used)) => {
            let found = view.index.locate(view.document, row, below(used), &label)?;
            (view, found)
        }
        None => {
            let own = stores.own_store();
            let from_root =
                root(&own).is_some_and(|root| own.document.instances[root].name == names[0]);
            let (store, used) = match from_root {
                true => (holder_store.clone(), 1),
                false => stores.placed().led_into(&names),
            };
            let is_own = store == holder_store;
            if is_own || stores.store(&store)?.is_some() {
                let view = match is_own {
                    true => stores.own_store(),
                    false => stores.store(&store)?.context("The store is gone")?,
                };
                let found = match root(&view) {
                    Some(root) => view
                        .index
                        .locate(view.document, root, below(used), &label)?,
                    None => Located::Missing,
                };
                (view, found)
            } else if explorer_service_order(&names[0]).is_some() {
                return Ok(Some(Unresolved::Unchecked));
            } else {
                let view = stores.own_store();
                let within = holder.early || of_model && names.len() == 1;
                starts_here = true;
                let found =
                    (view.index).around(view.document, holder.row, below(0), &label, within)?;
                (view, found)
            }
        }
    };
    let Located::At(row) = found else {
        let service = view.service.replace('/', ".");
        let refused = (of_model && starts_here)
            .then(|| refused_target(stores, holder, Err(&label)))
            .flatten();
        return Ok(refused.or_else(|| {
            Some(Unresolved::Missing(match label.starts_with('#') {
                true => format!(
                    "Reference target was not found: {label} is the ref of no op in this `rbx ba --batch`"
                ),
                false => format!(
                    "Reference target was not found: {label} is not in the {service} store; add it first or in the same `rbx ba --batch` (`rbx f {service} NAME` finds a path, `rbx pl` refreshes the store from Studio)"
                ),
            }))
        }));
    };
    let settings_id = view.document.instances[row].settings_id.clone();
    let target = Target::at(view, row, &holder_store);
    let refused = refused_target(stores, holder, Ok(&target));
    if refused.is_none() {
        set_reference_target(reference, &settings_id, &target.path);
    }
    Ok(refused)
}

/// The class of the instances a reference property takes, where Roblox takes
/// only those; the reflection database does not have it.
fn target_class(property: &str) -> Option<&'static str> {
    Some(match property {
        "PrimaryPart" | "Part0" | "Part1" | "RootPart" => "BasePart",
        "Attachment0" | "Attachment1" => "Attachment",
        "SoundGroup" => "SoundGroup",
        "CurrentCamera" => "Camera",
        "NextSelectionDown"
        | "NextSelectionLeft"
        | "NextSelectionRight"
        | "NextSelectionUp"
        | "SelectedObject"
        | "SelectionImageObject" => "GuiObject",
        "RootLocalizationTable" => "LocalizationTable",
        "HoverHapticEffect" | "PressHapticEffect" => "HapticEffect",
        "StyleSheet" => "StyleSheet",
        "TargetTextChannel" => "TextChannel",
        _ => return None,
    })
}

/// Why Roblox does not take a target, or a path that a Model has no part for:
/// it is of another class than the property takes, or a PrimaryPart that the
/// Model does not hold.
fn refused_target(
    stores: &mut dyn ReferenceStores,
    holder: Holder<'_>,
    target: Result<&Target, &str>,
) -> Option<Unresolved> {
    let wanted = target_class(holder.property)?;
    let database = rbx_reflection_database::get().ok()?;
    let is_wanted = |class_name: &str| rbx_reflection_class_is_a(database, class_name, wanted);
    let own = stores.own_store();
    let instances = &own.document.instances;
    let parent = |row: &usize| instances[*row].parent_index;
    let of_model = holder.property == "PrimaryPart";
    let given = match target {
        Err(label) => format!("it holds no {label}"),
        Ok(target) => {
            let known = database.classes.contains_key(target.class_name.as_str());
            let is_held = || {
                target.service == own.service
                    && std::iter::successors(parent(&target.row), parent)
                        .any(|above| above == holder.row)
            };
            let path = display_path(&target.path.path_segments, Some(&target.path.path_ordinals));
            if known && !is_wanted(&target.class_name) {
                format!("{path} is a {}", target.class_name)
            } else if of_model && !is_held() {
                format!("{path} is outside it")
            } else {
                return None;
            }
        }
    };
    // The nearest instance the property does take, as an example.
    let places = std::iter::successors(Some(holder.row), parent);
    let fitting = places
        .take(if of_model { 1 } else { usize::MAX })
        .find_map(|place| {
            let below = own.index.subtree(place).into_iter().skip(1);
            let mut fitting = below.filter(|row| is_wanted(&instances[*row].class_name));
            fitting.find(|row| *row != holder.row)
        });
    let example = fitting.map(|row| {
        let from = of_model.then_some(holder.row);
        own.index.path_text(own.document, row, from)
    });
    let example = match example {
        Some(path) => format!("; for example `-p '{}={path}'`", holder.property),
        None if of_model => " and no other part".to_string(),
        None => String::new(),
    };
    let takes = match of_model {
        true => "a part inside the Model",
        false => &format!("a {wanted}"),
    };
    Some(Unresolved::Missing(format!(
        "{} takes {takes}, and {given}{example}",
        holder.property
    )))
}

pub(crate) fn set_reference_target(
    reference: &mut Map<String, Value>,
    settings_id: &str,
    path: &EditorInstancePath,
) {
    for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
        reference.remove(selector);
    }
    reference.insert("settingsId".to_string(), json!(settings_id));
    reference.insert("pathSegments".to_string(), json!(path.path_segments));
    reference.insert("pathOrdinals".to_string(), json!(path.path_ordinals));
}

/// The project's stores as a store command reads them to complete the
/// references it writes. Each store is read or looked through once, when a
/// reference first needs it.
#[derive(Default)]
pub(crate) struct ReferencedStores {
    others: BTreeMap<String, (SettingsBytecode, StoreIndex)>,
    own: Option<StoreIndex>,
    placed: Option<PlacedStores>,
}

impl ReferencedStores {
    /// The own store has instances with another name or parent now.
    pub(crate) fn forget_own(&mut self) {
        self.own = None;
    }

    /// Completes the references in `value`, which is written to the store at
    /// `settings_file` whose content is `own_document` (`qualify`).
    pub(crate) fn qualify(
        &mut self,
        value: &mut Value,
        (settings_file, own_document): (&Path, &SettingsBytecode),
        holder: Holder<'_>,
    ) -> Result<Option<Unresolved>> {
        if WrittenReferences::of(value).is_empty() {
            return Ok(None);
        }
        let own_service = crate::project::storage::store_key(settings_file)
            .context("Service settings path has no service name")?;
        let mut stores = CommandStores {
            others: &mut self.others,
            own_service: &own_service,
            own_document,
            own_index: (self.own).get_or_insert_with(|| StoreIndex::new(own_document)),
            source_root: crate::project::storage::source_root_of(settings_file),
            placed: (self.placed).get_or_insert_with(|| PlacedStores::beside(settings_file)),
        };
        qualify(value, &mut stores, holder)
    }
}

/// The stores of a command that edits the one of `own_service` alone.
struct CommandStores<'a> {
    others: &'a mut BTreeMap<String, (SettingsBytecode, StoreIndex)>,
    own_service: &'a str,
    own_document: &'a SettingsBytecode,
    own_index: &'a mut StoreIndex,
    source_root: Option<PathBuf>,
    placed: &'a PlacedStores,
}

impl CommandStores<'_> {
    fn read(&mut self, path: &Path) -> Result<()> {
        let service = crate::project::storage::store_key(path)
            .context("Service settings path has no service name")?;
        if service != self.own_service && !self.others.contains_key(&service) && path.is_file() {
            let document = SettingsBytecode::read_structure_file(path)?;
            let index = StoreIndex::new(&document);
            self.others.insert(service, (document, index));
        }
        Ok(())
    }
}

impl ReferenceStores for CommandStores<'_> {
    fn store(&mut self, service: &str) -> Result<Option<StoreView<'_>>> {
        if let Some(path) = self.placed.store_file(self.source_root.as_deref(), service) {
            self.read(&path)?;
        }
        let mut others = self.others.iter_mut();
        let held = others.find(|(held, _)| *held == service);
        Ok(held.map(|(service, (document, index))| StoreView {
            service,
            document,
            index,
        }))
    }

    fn own_store(&mut self) -> StoreView<'_> {
        StoreView {
            service: self.own_service,
            document: self.own_document,
            index: self.own_index,
        }
    }

    fn every_store(&mut self) -> Result<Vec<StoreView<'_>>> {
        if let Some(source_root) = self.source_root.take() {
            for path in crate::project::storage::stores_beside(&source_root)? {
                self.read(&path)?;
            }
            self.source_root = Some(source_root);
        }
        let mut stores = (self.others.iter_mut())
            .map(|(service, (document, index))| StoreView {
                service,
                document,
                index,
            })
            .collect::<Vec<_>>();
        stores.push(StoreView {
            service: self.own_service,
            document: self.own_document,
            index: self.own_index,
        });
        Ok(stores)
    }

    fn placed(&self) -> &PlacedStores {
        self.placed
    }
}

/// The stores of the folders a project maps below its services, the deepest
/// first: each by its `store_key`, the names from the service down to what it
/// holds, and its file. A reference in such a store names what the store has
/// from the folder down; every other one names its target from the service.
#[derive(Default)]
pub(crate) struct PlacedStores(Vec<(String, Vec<String>, PathBuf)>);

impl PlacedStores {
    /// Those of the project the store at `settings_file` belongs to.
    pub(crate) fn beside(settings_file: &Path) -> Self {
        let project = crate::project::storage::project_of(settings_file);
        let mut stores = project.map_or_else(Vec::new, |(project, ..)| {
            crate::project::storage::mapped_stores(&project)
        });
        stores.sort_by_key(|(target, _)| std::cmp::Reverse(target.len()));
        let keyed = |(target, file): (Vec<String>, PathBuf)| (target.join("/"), target, file);
        Self(stores.into_iter().map(keyed).collect())
    }

    /// The file of the store `key`, which a service may lack.
    pub(crate) fn store_file(&self, source_root: Option<&Path>, key: &str) -> Option<PathBuf> {
        if let Some((.., file)) = self.0.iter().find(|(placed, ..)| placed == key) {
            return Some(file.clone());
        }
        validate_filesystem_instance_name(key, "service").ok()?;
        Some(service_settings_path(&source_root?.join(key)))
    }

    /// The store a path from the service down leads into, and how many of its
    /// names lead to what that store holds.
    pub(crate) fn led_into(&self, names: &[String]) -> (String, usize) {
        let into = self
            .0
            .iter()
            .find(|(_, target, _)| names.starts_with(target));
        into.map_or_else(
            || (names.first().cloned().unwrap_or_default(), 1),
            |(key, target, _)| (key.clone(), target.len()),
        )
    }

    /// `led_into` for a path as a stored reference has it.
    pub(crate) fn store_of<'a>(&'a self, segments: &'a [Value]) -> Option<&'a str> {
        let into = self.0.iter().find(|(_, target, _)| {
            target.len() <= segments.len()
                && (target.iter().zip(segments)).all(|(name, segment)| segment == name)
        });
        into.map(|(key, ..)| key.as_str())
            .or_else(|| segments.first()?.as_str())
    }

    /// The paths of the instances at `rows` of the store `key`, from the
    /// service down.
    pub(crate) fn paths(
        &self,
        document: &SettingsBytecode,
        key: &str,
        rows: &[usize],
    ) -> HashMap<usize, EditorInstancePath> {
        let mut paths = build_editor_instance_paths_for_indices(document, key, rows);
        if let Some((_, target, _)) = self.0.iter().find(|(placed, ..)| placed == key) {
            let above = &target[..target.len() - 1];
            paths.values_mut().for_each(|path| path.put_below(above));
        }
        paths
    }

    /// Gives the references in the stores of mapped folders among `documents`
    /// the paths every other store has, from the service down, or takes the
    /// names above the folder off them again.
    pub(crate) fn respell(
        &self,
        documents: &mut BTreeMap<String, SettingsBytecode>,
        from_service: bool,
    ) {
        for (key, target, _) in &self.0 {
            let Some(document) = documents.get_mut(key) else {
                continue;
            };
            let (above, own) = target.split_at(target.len() - 1);
            let start = if from_service { own } else { target };
            let respell = |reference: &mut Map<String, Value>| {
                let segments = reference
                    .get_mut("pathSegments")
                    .and_then(Value::as_array_mut);
                let Some(segments) = segments.filter(|segments| {
                    start.len() <= segments.len()
                        && (start.iter().zip(segments.iter()))
                            .all(|(name, segment)| segment == name)
                }) else {
                    return;
                };
                if from_service {
                    segments.splice(0..0, above.iter().map(|name| json!(name)));
                } else {
                    segments.drain(..above.len());
                }
                let ordinals = reference
                    .get_mut("pathOrdinals")
                    .and_then(Value::as_array_mut);
                match ordinals {
                    Some(ordinals) if from_service => {
                        ordinals.splice(0..0, above.iter().map(|_| json!(1)));
                    }
                    Some(ordinals) => {
                        ordinals.drain(..above.len().min(ordinals.len()));
                    }
                    None => {}
                }
                if reference.contains_key("settingsId") {
                    reference.remove("instanceId");
                }
            };
            for instance in &mut document.instances {
                visit_reference_objects_mut(&mut instance.properties, respell);
                visit_reference_objects_mut(&mut instance.attributes, respell);
            }
        }
    }
}

/// What the references in some values name their targets by: each id (a
/// debug id as the id it stands for), each path with its last name, and each
/// position, under the service of the store that holds the reference. Only
/// an instance with one of these, or with the id or path of an instance
/// that has one, can be the target of such a reference, so a lookup of
/// targets builds the paths of those instances alone.
#[derive(Default)]
pub(crate) struct ReferenceKeys {
    ids: AHashSet<String>,
    names: AHashSet<String>,
    paths: AHashSet<u64>,
    rows: HashMap<String, HashSet<usize>>,
}

/// The names of the path an object holds, from the instance it leads to up.
fn path_upwards(object: &Map<String, Value>) -> impl Iterator<Item = &str> {
    let segments = object.get("pathSegments").and_then(Value::as_array);
    (segments.into_iter().flatten().rev()).map_while(Value::as_str)
}

/// A number for each end of the path that `names` gives from its last one up.
fn path_ends<'a>(names: impl Iterator<Item = &'a str>) -> impl Iterator<Item = u64> {
    names.scan(DefaultHasher::new(), |end, name| {
        name.hash(end);
        Some(end.finish())
    })
}

/// The end of the path of the instance at `row` that starts below its
/// service, whose name a mapped store does not give.
fn path_below_service(document: &SettingsBytecode, row: usize) -> Option<u64> {
    let above = |row: &usize| document.instances[*row].parent_index;
    let rows = std::iter::successors(Some(row), |row| {
        above(row).filter(|row| above(row).is_some())
    });
    path_ends(rows.map(|row| document.instances[row].name.as_str())).last()
}

impl ReferenceKeys {
    /// Adds what each object at any depth of `value`, a value of a store of
    /// `service`, names an instance by, of the objects `wanted` takes.
    fn add_value_where(
        &mut self,
        service: &str,
        value: &Value,
        wanted: &dyn Fn(&Map<String, Value>) -> bool,
    ) {
        match value {
            Value::Array(values) => {
                (values.iter()).for_each(|value| self.add_value_where(service, value, wanted));
            }
            Value::Object(object) => {
                if wanted(object) {
                    for key in ["settingsId", "instanceId"] {
                        if let Some(id) = object.get(key).and_then(Value::as_str) {
                            self.ids.insert(id.to_string());
                        }
                    }
                    if let Some(id) = object.get("debugId").and_then(Value::as_str) {
                        self.ids.insert(format!("debug:{id}"));
                    }
                    (self.names).extend(path_upwards(object).next().map(str::to_string));
                    self.paths.extend(path_ends(path_upwards(object)));
                    if let Some(row) = object
                        .get("instanceIndex")
                        .and_then(settings_reference_index)
                    {
                        self.rows
                            .entry(service.to_string())
                            .or_default()
                            .insert(row);
                    }
                }
                (object.values()).for_each(|value| self.add_value_where(service, value, wanted));
            }
            _ => {}
        }
    }

    /// Whether `object`, a value of a store of `service`, names an instance
    /// by one of these keys.
    fn names_object(&self, service: &str, object: &Map<String, Value>) -> bool {
        let id = |key: &str| object.get(key).and_then(Value::as_str);
        id("settingsId")
            .into_iter()
            .chain(id("instanceId"))
            .any(|id| self.ids.contains(id))
            || id("debugId").is_some_and(|id| self.ids.contains(&format!("debug:{id}")))
            || path_ends(path_upwards(object)).any(|end| self.paths.contains(&end))
            || (object
                .get("instanceIndex")
                .and_then(settings_reference_index))
            .zip(self.rows.get(service))
            .is_some_and(|(row, rows)| rows.contains(&row))
    }

    /// Adds the values of each instance of `documents`, by service. With
    /// `scope` only the values of the instances that arrived count, and of any
    /// other the objects that name one that moved: no other reference can take
    /// another target.
    pub(crate) fn add_documents(
        &mut self,
        documents: &BTreeMap<String, SettingsBytecode>,
        scope: Option<&MovedRows>,
    ) {
        let mut moved = Self::default();
        for (service, rows) in scope.into_iter().flat_map(|scope| &scope.moved) {
            if let Some(document) = documents.get(service) {
                let rows = rows
                    .iter()
                    .copied()
                    .filter(|row| *row < document.instances.len());
                let rows = rows.collect::<Vec<_>>();
                moved.add_instances(document, &rows);
                moved.rows.entry(service.clone()).or_default().extend(rows);
            }
        }
        for (service, document) in documents {
            let arrived = scope.and_then(|scope| scope.arrived.get(service));
            let rows = document.instances.par_iter().enumerate();
            let keys = rows.fold(Self::default, |mut keys, (row, instance)| {
                let whole = scope.is_none() || arrived.is_some_and(|rows| rows.contains(&row));
                let wanted =
                    |object: &Map<String, Value>| whole || moved.names_object(service, object);
                let values = instance.properties.values();
                values
                    .chain(instance.attributes.values())
                    .for_each(|value| keys.add_value_where(service, value, &wanted));
                keys
            });
            self.add(keys.reduce(Self::default, |mut one, other| {
                one.add(other);
                one
            }));
        }
    }

    fn add(&mut self, mut other: Self) {
        if self.ids.len() < other.ids.len() {
            std::mem::swap(self, &mut other);
        }
        self.ids.extend(other.ids);
        self.names.extend(other.names);
        self.paths.extend(other.paths);
        for (service, rows) in other.rows {
            self.rows.entry(service).or_default().extend(rows);
        }
    }

    /// The instances of `document`, a store of `service`, these keys name,
    /// in order.
    pub(crate) fn named(&self, service: &str, document: &SettingsBytecode) -> Vec<usize> {
        let rows = self.rows.get(service);
        (document.instances.iter().enumerate())
            .filter(|(row, instance)| {
                self.ids.contains(&instance.settings_id)
                    || (self.names.contains(&instance.name)
                        && path_below_service(document, *row)
                            .is_some_and(|path| self.paths.contains(&path)))
                    || rows.is_some_and(|rows| rows.contains(row))
            })
            .map(|(row, _)| row)
            .collect()
    }

    /// Takes the id and path of each instance at `rows` of `document` as
    /// keys too: a reference that takes the selectors of its target names
    /// the instances that share them.
    pub(crate) fn add_instances(&mut self, document: &SettingsBytecode, rows: &[usize]) {
        for row in rows {
            let instance = &document.instances[*row];
            self.ids.insert(instance.settings_id.clone());
            self.names.insert(instance.name.clone());
            self.paths.extend(path_below_service(document, *row));
        }
    }
}

/// Where the instances of one edited store were before the edit, of those
/// the references followed name.
struct EarlierTargets<'a> {
    by_settings_id: AHashMap<&'a str, usize>,
    by_exact_path: AHashMap<String, usize>,
    by_segments: AHashMap<String, Option<usize>>,
    paths: HashMap<usize, EditorInstancePath>,
}

/// One store an edit renamed, moved or removed instances in.
struct EditedStore<'a> {
    service: &'a str,
    before: &'a SettingsBytecode,
    placed: &'a PlacedStores,
    /// The instances of `before` the references followed name.
    named: Vec<usize>,
    /// Where each instance of the store is now and its id there, by the id it
    /// has in the store, of those a reference followed names or an instance of
    /// `named` has the id of.
    current: HashMap<String, (String, EditorInstancePath)>,
    /// The ids of the instances the edit added and removed again.
    short_lived: &'a HashSet<String>,
    earlier: OnceLock<EarlierTargets<'a>>,
}

/// What an edit did to the instance a reference names.
enum Followed<'a> {
    /// The instance is where the reference says, or the reference names
    /// nothing the edit touched.
    Unchanged,
    Moved(&'a str, &'a EditorInstancePath),
    Removed,
}

fn same_path(path: &EditorInstancePath, segments: &[String], ordinals: Option<&[usize]>) -> bool {
    path.path_segments == segments && ordinals == Some(path.path_ordinals.as_slice())
}

impl<'a> EditedStore<'a> {
    /// `keys` are what the followed references name their targets by. Where
    /// the instances are before the edit is found beside where they are now.
    fn new(
        service: &'a str,
        before: &'a SettingsBytecode,
        documents: &BTreeMap<String, SettingsBytecode>,
        left: &'a LeftStore,
        (keys, placed): (&ReferenceKeys, &'a PlacedStores),
    ) -> Self {
        let store = Self {
            service,
            before,
            placed,
            named: keys.named(service, before),
            current: HashMap::new(),
            short_lived: &left.short_lived,
            earlier: OnceLock::new(),
        };
        let current = || {
            let _span = crate::app::profile::span("current targets");
            let mut ids = (store.named.iter())
                .map(|row| before.instances[*row].settings_id.as_str())
                .collect::<AHashSet<_>>();
            ids.extend(keys.ids.iter().map(String::as_str));
            let mut held = BTreeMap::<&str, Vec<(&str, usize)>>::new();
            for (id, (now, row)) in &left.crossed {
                if ids.contains(id.as_str()) {
                    held.entry(now).or_default().push((id, *row));
                }
            }
            if let Some(after) = documents.get(service) {
                let rows = after.instances.iter().enumerate();
                let rows = rows.map(|(row, instance)| (instance.settings_id.as_str(), row));
                let rows = rows.filter(|(id, _)| ids.contains(id));
                held.entry(service).or_default().extend(rows);
            }
            let mut current = HashMap::new();
            for (now, held) in held {
                let after = &documents[now];
                let rows = held.iter().map(|(_, row)| *row).collect::<Vec<_>>();
                let mut paths = placed.paths(after, now, &rows);
                current.extend(held.into_iter().filter_map(|(id, row)| {
                    let now = after.instances[row].settings_id.clone();
                    Some((id.to_string(), (now, paths.remove(&row)?)))
                }));
            }
            current
        };
        let (current, _) = rayon::join(current, || store.earlier());
        Self { current, ..store }
    }

    fn earlier(&self) -> &EarlierTargets<'a> {
        self.earlier.get_or_init(|| {
            let _span = crate::app::profile::span("earlier targets");
            let paths = (self.placed).paths(self.before, self.service, &self.named);
            let mut by_settings_id = AHashMap::with_capacity(paths.len());
            let mut by_exact_path = AHashMap::with_capacity(paths.len());
            let mut by_segments = AHashMap::<String, Option<usize>>::with_capacity(paths.len());
            for index in self.named.iter().copied() {
                let Some(path) = paths.get(&index) else {
                    continue;
                };
                by_settings_id.insert(self.before.instances[index].settings_id.as_str(), index);
                by_exact_path.insert(
                    instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                    index,
                );
                by_segments
                    .entry(instance_path_key(&path.path_segments))
                    .and_modify(|unique| *unique = None)
                    .or_insert(Some(index));
            }
            EarlierTargets {
                by_settings_id,
                by_exact_path,
                by_segments,
                paths,
            }
        })
    }

    /// What the edit did to the instance a reference names. The instance is
    /// the one with the reference's settings id when the store knows that
    /// id, now or before the edit, and otherwise the one that was at the
    /// reference's path before the edit. A reference whose target the edit
    /// left in place stays as it is, also when it stores another path. An
    /// instance the edit added and removed again is in neither document; a
    /// reference written to it in between is one to a removed instance.
    fn follow(
        &self,
        settings_id: Option<&str>,
        segments: &[String],
        ordinals: Option<&[usize]>,
    ) -> Followed<'_> {
        let known_now = settings_id.and_then(|id| self.current.get(id));
        if known_now.is_none()
            && let Some(id) = settings_id
            && self.short_lived.contains(id)
        {
            return Followed::Removed;
        }
        if known_now.is_some_and(|(_, now)| same_path(now, segments, ordinals)) {
            return Followed::Unchanged;
        }
        let earlier = self.earlier();
        let earlier_index = settings_id
            .and_then(|id| earlier.by_settings_id.get(id).copied())
            .or_else(|| {
                known_now
                    .is_none()
                    .then(|| earlier.index_at(segments, ordinals))
                    .flatten()
            });
        let (target_id, now) = match earlier_index {
            Some(index) => {
                let target_id = self.before.instances[index].settings_id.as_str();
                match self.current.get(target_id) {
                    Some(now) => now,
                    None => return Followed::Removed,
                }
            }
            // An instance the edit created was at the stored path when the
            // reference was written; the edit may have moved it since.
            None => match known_now {
                Some(now) => now,
                None => return Followed::Unchanged,
            },
        };
        let stayed = earlier_index
            .and_then(|index| earlier.paths.get(&index))
            .is_some_and(|was| same_path(now, &was.path_segments, Some(&was.path_ordinals)));
        if stayed {
            Followed::Unchanged
        } else {
            Followed::Moved(target_id, now)
        }
    }
}

impl EarlierTargets<'_> {
    /// The instance that was at a path: at its exact place when the path
    /// has ordinals, and otherwise the only instance with these names.
    fn index_at(&self, segments: &[String], ordinals: Option<&[usize]>) -> Option<usize> {
        match ordinals {
            Some(ordinals) => self
                .by_exact_path
                .get(&instance_path_parts_key(segments, ordinals))
                .copied(),
            None => self
                .by_segments
                .get(&instance_path_key(segments))
                .copied()
                .flatten(),
        }
    }
}

/// One of the project's other stores as an edit that renames, moves or
/// removes instances reads it: by its instances, those whose references the
/// edit may change with their values.
pub(crate) struct ReferringStore {
    pub(crate) file: PathBuf,
    pub(crate) document: SettingsBytecode,
    pub(crate) stored: RetainedPropertyColumns,
}

/// Whether an object names an instance by an id or a path: a reference by
/// position follows its instance wherever it stands.
pub(crate) fn has_selector(object: &Map<String, Value>) -> bool {
    let mut selectors = SETTINGS_REFERENCE_SELECTOR_KEYS[1..].iter();
    selectors.any(|key| object.contains_key(*key))
}

/// Whether a value holds an object that `has_selector`, at any depth.
pub(crate) fn names_by_selector(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(names_by_selector),
        Value::Object(object) => has_selector(object) || object.values().any(names_by_selector),
        _ => false,
    }
}

/// The references by position in a store: the row each names and the row that
/// holds it.
pub(crate) struct Positions {
    held: Vec<(usize, usize)>,
    /// How many rows of the document were looked at.
    seen: usize,
}

impl Positions {
    /// Those the store at `stored` holds, and those of the rows its document
    /// holds whole.
    pub(crate) fn of(
        document: &SettingsBytecode,
        stored: &RetainedPropertyColumns,
    ) -> Result<Self> {
        let held = stored.positions_held()?.into_iter();
        let mut positions = Self {
            held: held.map(|(row, named)| (named, row)).collect(),
            seen: 0,
        };
        positions.look_further(document);
        Ok(positions)
    }

    /// Takes those of the instances added since.
    fn look_further(&mut self, document: &SettingsBytecode) {
        let rows = (document.instances.iter().enumerate()).skip(self.seen);
        let held = rows.flat_map(|(row, instance)| {
            let values = (instance.properties.values()).chain(instance.attributes.values());
            let named = positions_named(values);
            named.into_iter().map(move |at| (at, row))
        });
        self.held.extend(held);
        self.held.sort_unstable();
        self.held.dedup();
        self.seen = document.instances.len();
    }

    /// The instances that refer to one at `rows` by its position.
    pub(crate) fn holders_of(&mut self, document: &SettingsBytecode, rows: &[usize]) -> Vec<usize> {
        if self.seen < document.instances.len() {
            self.look_further(document);
        }
        let holders = rows.iter().flat_map(|row| {
            let from = self.held.partition_point(|(named, _)| named < row);
            let named = self.held[from..].iter();
            named
                .take_while(move |(named, _)| named == row)
                .map(|(_, holder)| *holder)
        });
        holders.collect()
    }
}

/// The values of the instances at `holders` that refer to one at `gone` by its
/// position, each by the id of its instance and its name.
pub(crate) fn values_naming(
    document: &SettingsBytecode,
    holders: impl Iterator<Item = usize>,
    gone: &HashSet<usize>,
) -> Vec<(String, String)> {
    let values = holders.flat_map(|row| {
        let instance = &document.instances[row];
        let values = instance
            .properties
            .iter()
            .map(move |value| (instance, value));
        values.filter(|(_, (_, value))| {
            (positions_named(std::iter::once(*value)).iter()).any(|named| gone.contains(named))
        })
    });
    values
        .map(|(instance, (name, _))| (instance.settings_id.clone(), name.clone()))
        .collect()
}

/// Gives the references by position to and from the instances at `leaving`,
/// which an edit takes out of the store, the id and the path of their target.
/// `holders` are the instances that hold one, whole in the document.
pub(crate) fn name_positions(
    (document, index): (&mut SettingsBytecode, &mut StoreIndex),
    holders: impl IntoIterator<Item = usize>,
    leaving: &HashSet<usize>,
    above: &[String],
) {
    for row in holders {
        let leaves = leaving.contains(&row);
        let instance = &mut document.instances[row];
        let mut records = [
            std::mem::take(&mut instance.properties),
            std::mem::take(&mut instance.attributes),
        ];
        for record in &mut records {
            visit_reference_objects_mut(record, |reference| {
                let at = reference.get("instanceIndex");
                let at = at.and_then(settings_reference_index);
                let named = |at: &usize| leaves || leaving.contains(at);
                let Some(at) = at.filter(|at| *at < document.instances.len() && named(at)) else {
                    return;
                };
                if !reference.contains_key("pathSegments") {
                    let mut path = index.path(document, at);
                    path.put_below(above);
                    set_reference_target(reference, &document.instances[at].settings_id, &path);
                }
            });
        }
        let [properties, attributes] = records;
        let instance = &mut document.instances[row];
        (instance.properties, instance.attributes) = (properties, attributes);
    }
}

/// Gives their values to the instances of a store read by its instances
/// that name an instance by an id or a path, of the blocks that hold one of
/// `names`: the ones whose references an edit of the instances `names`
/// stand for may change.
pub(crate) fn materialize_referrers(
    document: &mut SettingsBytecode,
    stored: &mut RetainedPropertyColumns,
    names: &HashSet<String>,
) -> Result<()> {
    let _span = crate::app::profile::span("referrers read");
    let names = names.iter().map(String::as_str).collect();
    stored.materialize_where(document, Some(&names), names_by_selector)
}

/// The strings a reference to one of the instances at `rows` holds, which
/// are of the store at `settings_file`: the names the store goes by, and the
/// id of each instance.
pub(crate) fn names_of_moved(
    (settings_file, service): (&Path, &str),
    document: &SettingsBytecode,
    rows: &[usize],
) -> HashSet<String> {
    let mut names = HashSet::from([service.to_string()]);
    names.extend(crate::project::storage::store_service_name(settings_file));
    for row in rows {
        let id = &document.instances[*row].settings_id;
        names.extend(id.strip_prefix("debug:").map(str::to_string));
        names.insert(id.clone());
    }
    names
}

/// Gives their values to the root of a store read by its instances and to
/// each instance whose references a rename or a move of the instances `names`
/// stand for may change. Reads beside it the stores at `others` for the same
/// names.
pub(crate) fn read_with_referring<'p>(
    (document, stored): (&mut SettingsBytecode, &mut RetainedPropertyColumns),
    names: &HashSet<String>,
    others: impl Iterator<Item = &'p PathBuf>,
) -> Result<BTreeMap<String, ReferringStore>> {
    let root = |instance: &SettingsBytecodeInstance| instance.parent_index.is_none();
    let root = document.instances.iter().position(root);
    std::thread::scope(|scope| {
        let own = scope.spawn(crate::studio::bridge::for_request(|| {
            stored.materialize(document, root.as_slice())?;
            materialize_referrers(document, stored, names)
        }));
        let others = read_referring_stores(others, names, &[]);
        own.join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        others
    })
}

/// The stores read at once, each on a decode budget of its own.
const REFERRING_STORES_AT_ONCE: usize = 4;

/// Each store at `files` that holds every string of one of the sets in
/// `required`, where there are any, by its service and with the values of
/// the instances that refer to something `names` stands for.
pub(crate) fn read_referring_stores<'p>(
    files: impl Iterator<Item = &'p PathBuf>,
    names: &HashSet<String>,
    required: &[Vec<String>],
) -> Result<BTreeMap<String, ReferringStore>> {
    let _span = crate::app::profile::span("referring stores read");
    let files = files.collect::<Vec<_>>();
    let read_one = |file: &&PathBuf| {
        let Some((mut document, mut stored)) =
            read_for_structural_edit_if_contains(file, required)?
        else {
            return Ok(None);
        };
        materialize_referrers(&mut document, &mut stored, names)?;
        Ok(Some((document, stored)))
    };
    let read = (files.chunks(REFERRING_STORES_AT_ONCE))
        .flat_map(|chunk| chunk.par_iter().map(read_one).collect::<Vec<Result<_>>>())
        .collect::<Vec<_>>();
    let mut stores = BTreeMap::new();
    for (file, read) in files.into_iter().zip(read) {
        let Some((document, stored)) = read? else {
            continue;
        };
        let service = crate::project::storage::store_key(file)
            .context("Service settings path has no service name")?;
        let file = file.clone();
        stores.insert(
            service,
            ReferringStore {
                file,
                document,
                stored,
            },
        );
    }
    Ok(stores)
}

/// Readies a store read by its instances, `own`, for an edit that renames
/// or moves the instances at `indices`: the root and each instance whose
/// references the edit may change take their values. Returns the project's
/// other stores, at `others`, read likewise.
pub(crate) fn read_for_moves<'p>(
    store: (&Path, &str),
    own: (&mut SettingsBytecode, &mut RetainedPropertyColumns),
    indices: &[usize],
    others: impl Iterator<Item = &'p PathBuf>,
) -> Result<BTreeMap<String, ReferringStore>> {
    let children = settings_children_by_parent(own.0);
    let mut rows = Vec::new();
    for index in indices {
        collect_settings_subtree_preorder(&children, *index, &mut rows);
    }
    let names = names_of_moved(store, own.0, &rows);
    read_with_referring(own, &names, others)
}

/// Readies a store read by its instances, `own`, for an edit that removes
/// instances at the paths `removed`. Returns the project's other stores, at
/// `others`, that hold every name of one of those paths, read by their
/// instances; where there are any, the instances of `own` whose references
/// the removal may change take their values, as theirs did.
pub(crate) fn read_for_removal<'p>(
    settings_file: &Path,
    (document, stored): (&mut SettingsBytecode, &mut RetainedPropertyColumns),
    removed: &[Vec<String>],
    others: impl Iterator<Item = &'p PathBuf>,
) -> Result<BTreeMap<String, ReferringStore>> {
    let names = crate::project::storage::store_service_name(settings_file)
        .into_iter()
        .collect();
    let referring = read_referring_stores(others, &names, removed)?;
    if !referring.is_empty() {
        materialize_referrers(document, stored, &names)?;
    }
    Ok(referring)
}

fn names_edited_store(
    value: &Value,
    edited: &BTreeMap<String, &SettingsBytecode>,
    placed: &PlacedStores,
) -> bool {
    match value {
        Value::Array(values) => {
            (values.iter()).any(|value| names_edited_store(value, edited, placed))
        }
        Value::Object(object) => {
            object
                .get("pathSegments")
                .and_then(Value::as_array)
                .and_then(|segments| placed.store_of(segments))
                .is_some_and(|service| edited.contains_key(service))
                || object
                    .values()
                    .any(|value| names_edited_store(value, edited, placed))
        }
        _ => false,
    }
}

fn follow_reference(
    reference: &mut Map<String, Value>,
    stores: &HashMap<&str, EditedStore<'_>>,
    placed: &PlacedStores,
    cleared: &mut bool,
) -> bool {
    let Ok(Some((segments, ordinals))) = strict_reference_path(reference) else {
        return false;
    };
    let Some(store) = stores.get(placed.led_into(&segments).0.as_str()) else {
        return false;
    };
    let settings_id = reference
        .get("settingsId")
        .or_else(|| reference.get("instanceId"))
        .and_then(Value::as_str);
    match store.follow(settings_id, &segments, ordinals.as_deref()) {
        Followed::Unchanged => false,
        Followed::Moved(settings_id, path) => {
            set_reference_target(reference, settings_id, path);
            true
        }
        Followed::Removed => {
            for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
                reference.remove(selector);
            }
            *cleared = true;
            true
        }
    }
}

/// What following the references changed.
#[derive(Default)]
pub(crate) struct FollowedReferences {
    /// The services whose document changed.
    pub(crate) changed: BTreeSet<String>,
    /// By service, the rows and names of the values whose instance is gone.
    pub(crate) cleared: BTreeMap<String, Vec<(usize, String)>>,
}

/// Brings the references into edited stores up to date. `edited` holds, by
/// service, each store an edit renamed, moved or removed instances in, as it
/// was before; `documents` holds the stores as they are now. A reference
/// that carries the path of an instance the edit renamed or moved (also by
/// renaming or moving an ancestor, or by shifting its ordinal) takes the new
/// path, and one to a removed instance is cleared, in whichever store it
/// sits. Returns the services whose document changed; a store is named by its
/// `store_key`.
pub(crate) fn follow_edited_references(
    edited: &BTreeMap<String, &SettingsBytecode>,
    documents: &mut BTreeMap<String, SettingsBytecode>,
    placed: &PlacedStores,
) -> BTreeSet<String> {
    follow_edits_of_steps(edited, &BTreeMap::new(), documents, placed).changed
}

/// The instances an edit renamed and moved, by service.
#[derive(Default)]
pub(crate) struct MovedRows {
    /// Those now at another path: the references to them follow.
    pub(crate) moved: HashMap<String, HashSet<usize>>,
    /// Those that came from another store: the references they hold are read
    /// from another store than before.
    pub(crate) arrived: HashMap<String, HashSet<usize>>,
}

impl MovedRows {
    /// Those of an edit within the store of `service`.
    pub(crate) fn within(service: &str, moved: HashSet<usize>) -> Self {
        Self {
            moved: HashMap::from([(service.to_string(), moved)]),
            arrived: HashMap::new(),
        }
    }
}

/// What an edit of several steps took out of a store.
#[derive(Default)]
pub(crate) struct LeftStore {
    /// The ids of the instances the edit added and removed again: they are in
    /// no store before or after, and a reference a step wrote to one of them
    /// is cleared like one to any removed instance.
    pub(crate) short_lived: HashSet<String>,
    /// The instances the edit moved into another store, by the ids they had
    /// in this one: that store and their rows there.
    pub(crate) crossed: HashMap<String, (String, usize)>,
}

/// `follow_edited_references` for an edit of several steps, with what they
/// took out of each store.
pub(crate) fn follow_edits_of_steps(
    edited: &BTreeMap<String, &SettingsBytecode>,
    left: &BTreeMap<String, LeftStore>,
    documents: &mut BTreeMap<String, SettingsBytecode>,
    placed: &PlacedStores,
) -> FollowedReferences {
    let _span = crate::app::profile::span("edited references follow");
    placed.respell(documents, true);
    let followed = follow_from_service(edited, left, documents, placed);
    placed.respell(documents, false);
    followed
}

fn follow_from_service(
    edited: &BTreeMap<String, &SettingsBytecode>,
    left: &BTreeMap<String, LeftStore>,
    documents: &mut BTreeMap<String, SettingsBytecode>,
    placed: &PlacedStores,
) -> FollowedReferences {
    let finding = crate::app::profile::span("reference holders found");
    let mut holders = Vec::new();
    for (service, document) in documents.iter() {
        for (index, instance) in document.instances.iter().enumerate() {
            if instance
                .properties
                .values()
                .chain(instance.attributes.values())
                .any(|value| names_edited_store(value, edited, placed))
            {
                holders.push((service.clone(), index));
            }
        }
    }
    drop(finding);
    let mut all = FollowedReferences::default();
    if holders.is_empty() {
        return all;
    }
    let targeting = crate::app::profile::span("followed targets");
    // Only a reference whose path leads into an edited store is followed.
    let followed = |object: &Map<String, Value>| {
        let segments = object.get("pathSegments").and_then(Value::as_array);
        segments
            .and_then(|segments| placed.store_of(segments))
            .is_some_and(|service| edited.contains_key(service))
    };
    let mut keys = ReferenceKeys::default();
    for (service, index) in &holders {
        let instance = &documents[service].instances[*index];
        let values = instance.properties.values();
        values
            .chain(instance.attributes.values())
            .for_each(|value| keys.add_value_where(service, value, &followed));
    }
    let none = LeftStore::default();
    let stores = edited
        .iter()
        .map(|(service, before)| {
            (
                service.as_str(),
                EditedStore::new(
                    service,
                    before,
                    documents,
                    left.get(service).unwrap_or(&none),
                    (&keys, placed),
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    drop(targeting);
    let _following = crate::app::profile::span("references rewritten");
    for (service, document) in documents.iter_mut() {
        let mut held = vec![false; document.instances.len()];
        for (_, index) in holders.iter().filter(|(holder, _)| holder == service) {
            held[*index] = true;
        }
        let followed = (document.instances.par_iter_mut().zip(held).enumerate())
            .filter(|(_, (_, held))| *held)
            .filter_map(|(row, (instance, _))| {
                let (mut followed, mut cleared) = (false, false);
                for record in [&mut instance.properties, &mut instance.attributes] {
                    visit_reference_objects_mut(record, |reference| {
                        followed |= follow_reference(reference, &stores, placed, &mut cleared);
                    });
                }
                let names = instance.properties.iter().filter(|_| cleared);
                let names = names.filter(|(_, value)| names_nothing(value));
                followed.then(|| {
                    names
                        .map(|(name, _)| (row, name.clone()))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        if !followed.is_empty() {
            all.changed.insert(service.clone());
        }
        let cleared = followed.concat();
        if !cleared.is_empty() {
            all.cleared.insert(service.clone(), cleared);
        }
    }
    let targets = (stores.into_values())
        .map(|store| {
            let earlier = store.earlier.into_inner();
            let earlier =
                earlier.map(|earlier| (earlier.by_exact_path, earlier.by_segments, earlier.paths));
            (store.current, earlier)
        })
        .collect::<Vec<_>>();
    rayon::spawn(move || drop((targets, keys, holders)));
    all
}

/// Whether a value is a reference to no instance.
fn names_nothing(value: &Value) -> bool {
    value.as_object().is_some_and(|reference| {
        let mut selectors = SETTINGS_REFERENCE_SELECTOR_KEYS.iter();
        is_reference_object(reference) && !selectors.any(|key| reference.contains_key(*key))
    })
}

#[cfg(test)]
mod follow_tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};

    #[test]
    fn a_store_changes_only_where_a_reference_in_it_has_another_way_to_go() {
        let workspace = |name: &str| {
            settings_document(vec![
                settings_instance("root", "Workspace", "Workspace", None),
                settings_instance("door", name, "Part", Some(0)),
                settings_instance("lamp", "Lamp", "Part", Some(0)),
            ])
        };
        let before = workspace("Door");
        let mut now = workspace("Gate");
        (now.instances).push(settings_instance("new", "New", "Part", Some(0)));
        let changed = |id: &str, name: &str| {
            let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
            let value = json!({
                "_type": "Ref", "settingsId": id, "pathSegments": ["Workspace", name],
                "pathOrdinals": [1, 1],
            });
            holder.properties.insert("Value".into(), value);
            let root = settings_instance("root", "Lighting", "Lighting", None);
            let mut documents = BTreeMap::from([
                ("Workspace".to_string(), now.clone()),
                (
                    "Lighting".to_string(),
                    settings_document(vec![root, holder]),
                ),
            ]);
            let followed = follow_edits_of_steps(
                &BTreeMap::from([("Workspace".to_string(), &before)]),
                &BTreeMap::new(),
                &mut documents,
                &PlacedStores::default(),
            );
            let value = &documents["Lighting"].instances[1].properties["Value"];
            let leads_to = value["pathSegments"][1].as_str().unwrap().to_string();
            (followed.changed.contains("Lighting"), leads_to)
        };
        assert_eq!(changed("lamp", "Lamp"), (false, "Lamp".to_string()));
        assert_eq!(changed("new", "New"), (false, "New".to_string()));
        assert_eq!(changed("door", "Door"), (true, "Gate".to_string()));
    }
}
