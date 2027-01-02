use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use ahash::AHashMap;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};

use super::{StageRecord, note_stage, service_settings_path};

/// The attribute by which Rojo knows an instance that a file refers to, the
/// start of the attributes that refer to one, and what the id of such a
/// reference starts with here until its target is found. A store keeps no
/// selectors but its own.
const ROJO_ID: &str = "Rojo_Id";
const ROJO_TARGET: &str = "Rojo_Target_";
const BY_ROJO_ID: &str = "Rojo_Id:";
const AGAIN: &str = "#again";

/// What an instance goes by whose file gives an id that others have already.
pub(super) fn given_again(id: &str, time: usize) -> String {
    format!("{id}{AGAIN}{time}")
}

/// The id as the file gives it.
pub(super) fn id_in_file(id: &str) -> &str {
    id.split_once(AGAIN).map_or(id, |(given, _)| given)
}

/// The properties that `attributes` give as references, as Rojo reads them.
pub(super) fn rojo_references(
    attributes: &Map<String, Value>,
) -> impl Iterator<Item = (&str, Value)> {
    attributes.iter().filter_map(|(name, id)| {
        let property = name.strip_prefix(ROJO_TARGET)?;
        let id = id.as_str().filter(|id| !id.is_empty())?;
        let id = format!("{BY_ROJO_ID}{id}");
        Some((property, json!({ "_type": "Ref", "settingsId": id })))
    })
}

/// The instances of a service, by all that a reference can name them.
pub(super) struct ReferenceIndex<'a> {
    instances: &'a [SettingsBytecodeInstance],
    /// Which one of its name each is below its parent, from one.
    ordinals: Vec<usize>,
    by_settings_id: AHashMap<&'a str, Vec<usize>>,
    by_rojo_id: AHashMap<&'a str, usize>,
    by_name: AHashMap<(Option<usize>, &'a str), Vec<usize>>,
}

impl<'a> ReferenceIndex<'a> {
    pub(super) fn of(instances: &'a [SettingsBytecodeInstance]) -> Self {
        let mut index = Self {
            instances,
            ordinals: Vec::with_capacity(instances.len()),
            by_settings_id: AHashMap::with_capacity(instances.len()),
            by_rojo_id: AHashMap::new(),
            by_name: AHashMap::with_capacity(instances.len()),
        };
        for (at, instance) in instances.iter().enumerate() {
            let ids = &mut index.by_settings_id;
            ids.entry(&instance.settings_id).or_default().push(at);
            if let Some(id) = instance.attributes.get(ROJO_ID).and_then(Value::as_str) {
                index.by_rojo_id.entry(id).or_insert(at);
            }
            let place = (instance.parent_index, instance.name.as_str());
            let named = index.by_name.entry(place).or_default();
            named.push(at);
            index.ordinals.push(named.len());
        }
        index
    }

    fn with_id(&self, id: &str) -> Vec<usize> {
        self.by_settings_id.get(id).cloned().unwrap_or_default()
    }

    /// An id that several files give names none of them, as in Rojo.
    fn with_rojo_id(&self, id: &str) -> Option<usize> {
        let given = || match self.by_settings_id.contains_key(&*given_again(id, 1)) {
            true => None,
            false => self.by_settings_id.get(id)?.first().copied(),
        };
        self.by_rojo_id.get(id).copied().or_else(given)
    }

    pub(super) fn at_names(&self, names: &[&str]) -> Vec<usize> {
        let mut found = vec![None];
        for name in names {
            let below = |parent: &Option<usize>| self.by_name.get(&(*parent, *name));
            let below = found.iter().filter_map(below).flatten();
            found = below.map(|at| Some(*at)).collect();
        }
        found.into_iter().flatten().collect()
    }

    pub(super) fn at_path(&self, names: &[&str], ordinals: &[usize]) -> Option<usize> {
        let below = |parent, (name, ordinal): (&&str, &usize)| {
            let named = self.by_name.get(&(parent, *name))?;
            Some(Some(*named.get(ordinal - 1)?))
        };
        names.iter().zip(ordinals).try_fold(None, below)?
    }

    /// The ordinals on the way to an instance.
    pub(super) fn ordinals_to(&self, at: usize) -> Vec<usize> {
        let way = way_to(self.instances, at).into_iter();
        way.map(|at| self.ordinals[at]).collect()
    }

    /// Those at the `pathSegments` of a reference of the instance at `holder`.
    fn at_path_of(&self, reference: &Map<String, Value>, holder: &[&str]) -> Result<Vec<usize>> {
        let names = (reference["pathSegments"].as_array())
            .context("Reference pathSegments must be an array")?;
        let names = names
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .context("Reference pathSegments must contain strings")?;
        let Some(ordinals) = reference.get("pathOrdinals") else {
            // Below a service, or else from the instance itself outward.
            let around = (1..=holder.len()).rev();
            let around = around.map(|end| [&holder[..end], &names].concat());
            let found = std::iter::once(names.clone())
                .chain(around)
                .map(|names| self.at_names(&names))
                .find(|found| !found.is_empty());
            return found.with_context(|| format!("No instance is at {}", names.join(".")));
        };
        let ordinals = (ordinals.as_array())
            .context("Reference pathOrdinals must be an array")?
            .iter()
            .map(|ordinal| usize::try_from(ordinal.as_u64()?).ok())
            .map(|ordinal| ordinal.filter(|ordinal| *ordinal > 0))
            .collect::<Option<Vec<_>>>()
            .context("Reference pathOrdinals must contain positive integers")?;
        if ordinals.len() != names.len() {
            bail!("Reference pathOrdinals must contain one value per path segment");
        }
        Ok(self.at_path(&names, &ordinals).into_iter().collect())
    }

    /// The instance that everything a reference of `holder` says of its target
    /// is true of. None where it says nothing.
    fn target_of(&self, reference: &Map<String, Value>, holder: &[&str]) -> Result<Option<usize>> {
        if let Some(id) = rojo_id(reference) {
            return Ok(self.with_rojo_id(id));
        }
        let mut named = Vec::new();
        if let Some(row) = reference.get("instanceIndex") {
            let row = (row.as_u64())
                .and_then(|row| usize::try_from(row).ok()?.checked_sub(1))
                .context("Reference instanceIndex must be a positive integer")?;
            if row >= self.instances.len() {
                bail!("Reference instanceIndex does not exist");
            }
            named.push(vec![row]);
        }
        for key in ["settingsId", "instanceId", "referent", "ref"] {
            if let Some(id) = reference.get(key) {
                let id = id
                    .as_str()
                    .with_context(|| format!("Reference {key} must be a string"))?;
                named.push(self.with_id(id));
            }
        }
        if let Some(id) = reference.get("debugId") {
            let id = id.as_str().context("Reference debugId must be a string")?;
            let found = self.with_id(&format!("debug:{id}"));
            // Studio gives an instance another one in each session, while its
            // path stays.
            if !found.is_empty() || !reference.contains_key("pathSegments") {
                named.push(found);
            }
        }
        if reference.contains_key("pathSegments") {
            named.push(self.at_path_of(reference, holder)?);
        } else if reference.contains_key("pathOrdinals") {
            bail!("Reference pathOrdinals require pathSegments");
        }
        if reference.contains_key("path") {
            bail!("Reference path is unsupported; use pathSegments and pathOrdinals");
        }
        // One with id and ordinals was written by a pull. Its target may be
        // one the files leave to Studio, where it is found again.
        if reference.contains_key("pathOrdinals") && named.iter().all(Vec::is_empty) {
            return Ok(None);
        }
        let mut named = named.into_iter();
        let Some(mut found) = named.next() else {
            return Ok(None);
        };
        for other in named {
            found.retain(|at| other.contains(at));
        }
        match found[..] {
            [] => bail!("Reference selectors do not identify the same instance"),
            [target] => Ok(Some(target)),
            _ => bail!("Reference target is ambiguous; include pathOrdinals"),
        }
    }

    /// Has a reference name its target by id and path alone.
    fn give(&self, reference: &mut Map<String, Value>, target: usize) {
        for key in [
            "instanceIndex",
            "instanceId",
            "debugId",
            "path",
            "referent",
            "ref",
        ] {
            reference.remove(key);
        }
        let way = way_to(self.instances, target);
        let names = way.iter().map(|at| json!(self.instances[*at].name));
        let id = json!(self.instances[target].settings_id);
        reference.insert("settingsId".to_string(), id);
        reference.insert("pathSegments".to_string(), names.collect());
        reference.insert("pathOrdinals".to_string(), json!(self.ordinals_to(target)));
    }

    /// Completes the references of `holders`, some of `instances`, that are
    /// `wanted`.
    fn complete(
        &self,
        instances: &[SettingsBytecodeInstance],
        holders: &mut [Holder],
        wanted: &dyn Fn(&Map<String, Value>) -> bool,
    ) -> Result<()> {
        for (at, fields) in holders {
            let way = way_to(instances, *at);
            let holder = way.iter().map(|at| instances[*at].name.as_str());
            let holder = holder.collect::<Vec<_>>();
            for (fields, kind) in fields.iter_mut().zip(["reference", "attribute reference"]) {
                for value in fields.values_mut() {
                    complete_value(value, false, &mut |reference| {
                        if wanted(reference)
                            && let Some(target) = self.target_of(reference, &holder)?
                        {
                            self.give(reference, target);
                        }
                        Ok(())
                    })
                    .with_context(|| format!("Invalid {kind} on {}", holder.join(".")))?;
                }
            }
        }
        Ok(())
    }

    /// Whether the target of a reference is in another service: its path
    /// starts with one, or it has no path and an id this service does not hold.
    fn is_elsewhere(&self, reference: &Map<String, Value>) -> bool {
        if reference.contains_key("instanceIndex") {
            return false;
        }
        if let Some(id) = rojo_id(reference) {
            return self.with_rojo_id(id).is_none();
        }
        if let Some(path) = reference.get("pathSegments").and_then(Value::as_array) {
            return (path.first().and_then(Value::as_str)).is_some_and(|first| {
                crate::rbx::model::is_service_class(first)
                    && !self.by_name.contains_key(&(None, first))
            });
        }
        ["settingsId", "instanceId"].iter().any(|key| {
            (reference.get(*key).and_then(Value::as_str))
                .is_some_and(|id| !self.by_settings_id.contains_key(id))
        })
    }
}

/// The rows from the root down to an instance.
pub(super) fn way_to(instances: &[SettingsBytecodeInstance], at: usize) -> Vec<usize> {
    let mut way = std::iter::successors(Some(at), |at| instances.get(*at)?.parent_index)
        .filter(|at| *at < instances.len())
        .take(instances.len())
        .collect::<Vec<_>>();
    way.reverse();
    way
}

/// The row of an instance that has references, with its properties and its
/// attributes.
type Holder = (usize, [Map<String, Value>; 2]);

/// Hands the instances of `document` that have references to `complete`,
/// beside all instances, which are without those values meanwhile.
fn with_holders(
    document: &mut SettingsBytecode,
    complete: impl FnOnce(&[SettingsBytecodeInstance], &mut [Holder]) -> Result<()>,
) -> Result<()> {
    let mut holders = Vec::new();
    for (at, instance) in document.instances.iter_mut().enumerate() {
        let fields = [&mut instance.properties, &mut instance.attributes];
        let mut values = fields.iter().flat_map(|fields| fields.values());
        if values.any(|value| holds_a_reference(value, false)) {
            holders.push((at, fields.map(std::mem::take)));
        }
    }
    if holders.is_empty() {
        return Ok(());
    }
    let completed = complete(&document.instances, &mut holders);
    for (at, [properties, attributes]) in holders {
        let instance = &mut document.instances[at];
        instance.properties = properties;
        instance.attributes = attributes;
    }
    completed
}

fn is_reference(object: &Map<String, Value>) -> bool {
    object.get("_type").and_then(Value::as_str) == Some("Ref")
        || [
            "settingsId",
            "instanceId",
            "instanceIndex",
            "referent",
            "ref",
            "debugId",
            "pathSegments",
            "pathOrdinals",
            "path",
        ]
        .iter()
        .any(|key| object.contains_key(*key))
}

/// `named`: the value stands under the name `Ref`.
fn holds_a_reference(value: &Value, named: bool) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|value| holds_a_reference(value, false)),
        Value::Object(object) => {
            let mut fields = object.iter();
            named
                || is_reference(object)
                || fields.any(|(key, value)| holds_a_reference(value, key == "Ref"))
        }
        _ => false,
    }
}

fn complete_value(
    value: &mut Value,
    named: bool,
    complete: &mut dyn FnMut(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    match value {
        Value::Array(values) => {
            for value in values {
                complete_value(value, false, complete)?;
            }
        }
        Value::Object(object) => {
            if named || is_reference(object) {
                complete(object)?;
            }
            for (key, value) in object.iter_mut() {
                complete_value(value, key == "Ref", complete)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Gives every reference within a staged service the id and the path of its
/// target. One into another service stays as it is: its target is not staged
/// here. `complete_outward_references` follows with those that have a path
/// only.
pub(super) fn canonicalize_projection_references(document: &mut SettingsBytecode) -> Result<()> {
    let _span = crate::app::profile::span("references completed");
    with_holders(document, |instances, holders| {
        let index = ReferenceIndex::of(instances);
        index.complete(instances, holders, &|reference| {
            if !index.is_elsewhere(reference) {
                return true;
            }
            if rojo_id(reference).is_some() {
                note_stage(|record| record.outward_by_id = true);
            } else if let Some(service) = path_only_service(reference) {
                note_stage(|record| record.outward.insert(service.to_string()));
            }
            false
        })
    })
}

/// Completes the references of the services just staged in `stage` that name
/// their target in another service by its path, as a model or metadata file
/// does. A service that is not in `stage` is read from `rest`; where neither
/// has it, a reference into it is wrong in the `whole` project and else stays
/// as it is. The target of one by a Rojo id can be in any service, and where
/// none has it, the property is not given.
pub(super) fn complete_outward_references(
    services: &BTreeMap<String, Arc<StageRecord>>,
    (stage, rest): (&Path, &Path),
    whole: bool,
) -> Result<()> {
    let mut stores = BTreeMap::new();
    for target in services.values().flat_map(|record| &record.outward) {
        if stores.contains_key(target) {
            continue;
        }
        let store = [stage, rest]
            .map(|root| service_settings_path(&root.join(target)))
            .into_iter()
            .find(|store| store.is_file());
        let document = match store {
            Some(store) => SettingsBytecode::read_structure_file(&store)?,
            None if whole => SettingsBytecode::default(),
            None => continue,
        };
        stores.insert(target, document);
    }
    let indices = (stores.iter())
        .map(|(target, document)| (*target, ReferenceIndex::of(&document.instances)))
        .collect::<BTreeMap<_, _>>();
    for (service, record) in services {
        if record.outward.is_empty() {
            continue;
        }
        let settings = service_settings_path(&stage.join(service));
        let mut document = SettingsBytecode::read_file(&settings)?;
        with_holders(&mut document, |instances, holders| {
            for target in &record.outward {
                if let Some(index) = indices.get(target) {
                    index.complete(instances, holders, &|reference| {
                        path_only_service(reference) == Some(target.as_str())
                    })?;
                }
            }
            Ok(())
        })?;
        document.write_file(&settings)?;
    }
    complete_by_rojo_id(services, (stage, rest))
}

fn complete_by_rojo_id(
    services: &BTreeMap<String, Arc<StageRecord>>,
    (stage, rest): (&Path, &Path),
) -> Result<()> {
    if !services.values().any(|record| record.outward_by_id) {
        return Ok(());
    }
    let mut stores = BTreeMap::new();
    for root in [
        Some(rest).filter(|rest| *rest != stage && rest.is_dir()),
        Some(stage),
    ] {
        let Some(root) = root else { continue };
        for folder in crate::system::files::reach(root, |at| std::fs::read_dir(at))? {
            let folder = folder?;
            let store = service_settings_path(&folder.path());
            if store.is_file() {
                stores.insert(folder.file_name(), SettingsBytecode::read_file(&store)?);
            }
        }
    }
    let indices = (stores.values())
        .map(|document| ReferenceIndex::of(&document.instances))
        .collect::<Vec<_>>();
    for service in services
        .keys()
        .filter(|service| services[*service].outward_by_id)
    {
        let settings = service_settings_path(&stage.join(service));
        let mut document = SettingsBytecode::read_file(&settings)?;
        with_holders(&mut document, |instances, holders| {
            for index in &indices {
                index.complete(instances, holders, &|reference| {
                    rojo_id(reference).is_some_and(|id| index.with_rojo_id(id).is_some())
                })?;
            }
            for (_, [properties, _]) in holders {
                properties.retain(|_, value| value.as_object().and_then(rojo_id).is_none());
            }
            Ok(())
        })?;
        document.write_file(&settings)?;
    }
    Ok(())
}

fn rojo_id(reference: &Map<String, Value>) -> Option<&str> {
    let id = reference.get("settingsId")?.as_str()?;
    id.strip_prefix(BY_ROJO_ID)
}

/// The service of a reference that has the path of its target and no id.
fn path_only_service(reference: &Map<String, Value>) -> Option<&str> {
    let has_id = (["settingsId", "instanceId"].iter()).any(|key| reference.contains_key(*key));
    let path = reference.get("pathSegments")?.as_array()?;
    (path.first()?.as_str()).filter(|_| !has_id)
}
