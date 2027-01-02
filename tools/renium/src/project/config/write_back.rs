//! What the files that describe instances say of the instances Studio holds:
//! the tree of a project file, metadata files and the files of sync rules.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::automation::reconcile::{Unkept, is_source_path};
use crate::editor::paths::infer_source_script;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, for_each_reference,
    visit_reference_objects_mut,
};
use crate::settings::equivalence::{
    align_settings_ids_to_reference, reconciliation_maps_equal, reconciliation_values_map_equal,
    settings_documents_equivalent,
};
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::SyncedFiles;
use crate::system::files::{
    atomic_write_file, exact_path_key, reach, read_file_if_present, sanitize_name, sha256_hex,
};

use super::adapter_format::{AdapterFormat, localization_json_to_csv};
use super::parts::{DescribedFiles, given_or_empty, part_bytes, project_part, tree_with_part};
use super::projection::{
    is_metadata_sidecar, is_of_files, metadata_sidecar_target, normalize_property_map,
    projection_field_owners, projection_settings_id, set_stage_properties, stage_services,
};
use super::projection_references::{complete_outward_references, id_in_file, rojo_references};
use super::syncback::{
    ProjectedPart, StagedServices, export_model_json, extracted_settings_document,
    is_nested_project_path, model_json_bytes_are_hierarchical, owners_in, projection_copy,
    reverse_model_bytes, reversible_bytes, stabilize_reference_indices,
};
use super::{
    FilterRule, LoadedProject, ProjectTarget, ProjectionFieldOwner, ProjectionStage,
    ProjectionTransform, StagedPlaces, compiled_files_to_studio_filters, jsonc_holding,
    load_project, mapped_places, name_and_row, names_of, parse_jsonc_value, project_script_naming,
    stage_pushed, staged_path_to_project_source, take_attributes_among, with_row,
};

/// A change of Studio that the file which gives the instance cannot say.
#[derive(Clone, Debug)]
pub(crate) struct Unheld {
    pub(crate) service: String,
    /// The file, or empty where the change is beside what it gives.
    pub(crate) path: PathBuf,
    pub(crate) kind: UnheldKind,
    pub(crate) note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UnheldKind {
    Changed,
    /// Studio does not have what the file gives where the project maps it, so
    /// that an edit of the file has nowhere to go.
    Gone,
    /// The project maps the file only since the last sync, and Studio has yet
    /// to get what it makes.
    Unsent,
    /// The file was edited after a sync told of the change, which that edit
    /// replaces.
    Edited,
    /// Studio has no instance for the folder, which stays for files in it that make
    /// none, such as a README.
    Absent,
}

/// What all of `unheld` tell.
pub(crate) fn unheld_note(unheld: &[Unheld]) -> Option<String> {
    const NAMED: usize = 4;
    let mut notes = (unheld.iter())
        .filter_map(|unheld| unheld.note.clone())
        .collect::<Vec<_>>();
    if let Some(more @ 1..) = notes.len().checked_sub(NAMED) {
        notes.truncate(NAMED);
        notes.push(format!("The same goes for {more} more files."));
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// The bytes of files, or that there is none. A part of the project file is
/// one of them (`project_part`).
type Files = BTreeMap<PathBuf, Option<Vec<u8>>>;

/// The services as the files of the project make them.
pub(super) struct Composed {
    pub(super) stage: ProjectionStage,
    pub(super) services: StagedServices,
    pub(super) fields: Vec<ProjectionFieldOwner>,
}

/// The instances of the services as the project at `root` makes them, but for
/// what it maps `without`.
pub(crate) fn composed_services(
    root: &Path,
    services: &[String],
    without: &[PathBuf],
) -> Result<HashMap<String, SettingsBytecode>> {
    let mut loaded = load_project(None, Some(root))?;
    if !without.is_empty() {
        let base = loaded.root.clone();
        let left_out = |source: &Path| {
            let files = base.join(files_of(source));
            without.iter().any(|path| base.join(path) == files)
        };
        loaded
            .project
            .mounts
            .retain(|mount| !left_out(&mount.source));
        let mut tree = serde_json::to_value(&loaded.project.tree)?;
        drop_mapped(&mut tree, &left_out);
        loaded.project.tree = serde_json::from_value(tree)?;
    }
    let services = services.iter().cloned().collect();
    Ok(Composed::of(&loaded, &services, (None, false))?
        .services
        .documents)
}

/// `composed_services` of the stage at `root` that sends the project at
/// `authored`, in the copy that its push takes them from: a service whose files
/// hold what they did is not composed again.
pub(crate) fn services_to_send(
    (root, authored): (&Path, &Path),
    services: &[String],
    without: &[PathBuf],
) -> Result<HashMap<String, SettingsBytecode>> {
    if !without.is_empty() {
        return composed_services(root, services, without);
    }
    let loaded = load_project(None, Some(root))?;
    let stage = stage_pushed(&loaded, authored, || {
        Ok(Some(services.iter().cloned().collect()))
    })?;
    if !stage.is_temporary() {
        return composed_services(root, services, without);
    }
    let mut documents = HashMap::new();
    for service in services {
        let store = crate::system::files::service_settings_path(&stage.root().join(service));
        if store.is_file() {
            documents.insert(service.clone(), SettingsBytecode::read_file(&store)?);
        }
    }
    Ok(documents)
}

/// `services_to_send` with the files that `before` names as they were, where
/// the last push left just that.
pub(crate) fn services_last_sent(
    (root, authored): (&Path, &Path),
    services: &[String],
    before: &BTreeMap<&Path, Option<&[u8]>>,
) -> Result<Option<HashMap<String, SettingsBytecode>>> {
    super::projection::left_by_last_push(
        &load_project(None, Some(root))?,
        authored,
        services,
        before,
    )
}

/// Leaves of `places` those where the project at `root` neither maps nor makes
/// anything.
pub(crate) fn retain_unmade(root: &Path, places: &mut BTreeMap<Vec<String>, String>) -> Result<()> {
    let mapped = mapped_places(root)?;
    places.retain(|target, _| !mapped.contains_key(target));
    if places.is_empty() {
        return Ok(());
    }
    let services = places.keys().map(|target| target[0].clone());
    let services = services.collect::<BTreeSet<_>>();
    let made = Composed::of(&load_project(None, Some(root))?, &services, (None, false))?.services;
    let made = lookups(&made);
    places.retain(|target, _| {
        (made.get(target[0].as_str())).is_none_or(|made| made.at(target).is_none())
    });
    Ok(())
}

/// Where the files of a mapped `source` are, which for a project file is
/// around it.
pub(crate) fn files_of(source: &Path) -> &Path {
    match is_nested_project_path(source) {
        true => source.parent().unwrap_or(source),
        false => source,
    }
}

fn drop_mapped(node: &mut Value, left_out: &impl Fn(&Path) -> bool) {
    let Some(node) = node.as_object_mut() else {
        return;
    };
    node.retain(|_, below| !(below["$path"].as_str()).is_some_and(|path| left_out(path.as_ref())));
    // A node that only held what is left out goes with it.
    let nothing = Value::Object(Map::new());
    node.retain(|_, below| {
        let was_empty = *below == nothing;
        drop_mapped(below, left_out);
        was_empty || *below != nothing
    });
}

/// What one file gives: fields of instances, or whole ones.
#[derive(Default)]
struct Given<'a> {
    fields: Vec<&'a ProjectionFieldOwner>,
    made: Vec<&'a ProjectionTransform>,
}

impl Given<'_> {
    /// Whether the project has an instance it is for.
    fn finds(&self, places: &Lookups<'_>) -> bool {
        let found = |owner: &&ProjectionFieldOwner| {
            (places.get(owner.target[0].as_str()))
                .is_some_and(|made| made.at(&owner.target).is_some())
        };
        !self.made.is_empty() || self.fields.iter().any(found)
    }
}

impl Composed {
    /// Composes `services`, whose scripts stay where they are read unless
    /// `copies`: with the files of another time in place for a moment.
    pub(super) fn of(
        loaded: &LoadedProject,
        services: &BTreeSet<String>,
        (studio, copies): (Option<&Path>, bool),
    ) -> Result<Self> {
        let copy = projection_copy(loaded)?;
        let records = stage_services(loaded, &copy.0, services.clone(), !copies)?;
        let folders = (copy.0.as_path(), studio.unwrap_or(&copy.0));
        complete_outward_references(&records, folders, false)?;
        let stage = ProjectionStage::of_copy(copy, records);
        let mut documents = HashMap::new();
        for service in services {
            let store = crate::system::files::service_settings_path(&stage.root().join(service));
            if store.is_file() {
                documents.insert(service.clone(), SettingsBytecode::read_file(&store)?);
            }
        }
        Ok(Self {
            fields: projection_field_owners(loaded, &stage, &owners_in(loaded, &stage)?)?,
            services: StagedServices::of(stage.root(), documents),
            stage,
        })
    }

    fn files(&self) -> BTreeMap<&Path, Given<'_>> {
        let mut files = BTreeMap::<&Path, Given<'_>>::new();
        for owner in self.fields.iter().filter(|owner| owner.gives()) {
            files.entry(&owner.file).or_default().fields.push(owner);
        }
        for made in self.stage.transforms().filter(|made| !made.is_project()) {
            files.entry(&made.source).or_default().made.push(made);
        }
        files
    }
}

/// `document` with what looks its instances up.
pub(super) struct Lookup<'a> {
    document: &'a SettingsBytecode,
    children: Vec<Vec<usize>>,
    ids: OnceCell<HashMap<&'a str, usize>>,
}

impl<'a> Lookup<'a> {
    pub(super) fn new(document: &'a SettingsBytecode) -> Self {
        Self {
            document,
            children: settings_children_by_parent(document),
            ids: OnceCell::new(),
        }
    }

    pub(super) fn at(&self, target: &[String]) -> Option<usize> {
        let named = |index: &usize, name: &String| {
            let row = &self.document.instances[*index];
            let (name, id) = name_and_row(name);
            row.name == name && id.is_none_or(|id| row.settings_id == id)
        };
        let (service, below) = target.split_first()?;
        let root = (0..self.document.instances.len()).find(|index| {
            self.document.instances[*index].parent_index.is_none() && named(index, service)
        })?;
        below.iter().try_fold(root, |index, name| {
            (self.children[index].iter().copied()).find(|child| named(child, name))
        })
    }

    /// What stands at `target`, alone.
    pub(super) fn part(&self, target: &[String]) -> Option<SettingsBytecode> {
        let (mut rows, mut below) = (Vec::new(), vec![self.at(target)?]);
        while let Some(row) = below.pop() {
            rows.push(row);
            below.extend(self.children[row].iter().rev());
        }
        Some(extracted_settings_document(self.document, &rows))
    }

    /// The instance at `target` and the others of its name there, by their
    /// numbers. With a `class` those of another one that a script file or a
    /// folder of their own can hold are left out.
    pub(super) fn alike(&self, target: &[String], class: Option<&str>) -> Vec<usize> {
        let alike = self.named(target).enumerate().filter(|(_, row)| {
            class.is_none_or(|class| row.class_name == class || !is_of_files(row))
        });
        alike.map(|(at, _)| at + 1).collect()
    }

    /// The instances called as the one at `target`, beside it.
    fn named(&self, target: &[String]) -> impl Iterator<Item = &SettingsBytecodeInstance> {
        let (name, above) = target.split_last().unzip();
        let above = above.and_then(|above| self.at(above));
        let children = above.map_or(&[][..], |above| &self.children[above]);
        let name = name.map_or("", |name| name_and_row(name).0);
        let rows = children
            .iter()
            .map(|child| &self.document.instances[*child]);
        rows.filter(move |row| row.name == name)
    }

    /// The class of the one with the number `nth` among these.
    pub(super) fn class_of(&self, target: &[String], nth: usize) -> Option<&str> {
        let row = self.named(target).nth(nth.checked_sub(1)?)?;
        Some(&row.class_name)
    }

    pub(super) fn class_at(&self, target: &[String]) -> Option<&str> {
        Some(&self.document.instances[self.at(target)?].class_name)
    }

    fn by_id(&self, id: &str) -> Option<usize> {
        let ids = self.ids.get_or_init(|| {
            (self.document.instances.iter().enumerate())
                .map(|(index, instance)| (instance.settings_id.as_str(), index))
                .collect()
        });
        ids.get(id).copied()
    }

    /// The numbers of the instances on the way to the one at `target` among
    /// those of their names.
    pub(super) fn numbers(&self, target: &[String]) -> Vec<usize> {
        let numbers = (1..=target.len()).map(|depth| {
            let own = self.at(&target[..depth]);
            let above = own.and_then(|own| self.document.instances[own].parent_index);
            let (Some(own), Some(above)) = (own, above) else {
                return 1;
            };
            let name = &self.document.instances[own].name;
            let named = |row: &&usize| self.document.instances[**row].name == *name;
            let namesakes = self.children[above].iter().filter(named);
            namesakes.take_while(|row| **row != own).count() + 1
        });
        numbers.collect()
    }

    /// The names on the way to the instance at `index`, each that it shares
    /// with others with its id, too.
    fn exact_path(&self, index: usize) -> Vec<String> {
        let row = |index: usize| &self.document.instances[index];
        let part = |index: usize| {
            let name = &row(index).name;
            let beside = row(index).parent_index.map(|above| &self.children[above]);
            let mut beside = beside.into_iter().flatten();
            match beside.any(|other| *other != index && row(*other).name == *name) {
                true => with_row(name, &row(index).settings_id),
                false => name.clone(),
            }
        };
        let above = |index: &usize| row(*index).parent_index;
        let mut path = std::iter::successors(Some(index), above)
            .map(part)
            .collect::<Vec<_>>();
        path.reverse();
        path
    }

    fn held(&self, index: usize) -> Held<'_> {
        Held {
            document: self.document,
            instance: &self.document.instances[index],
        }
    }
}

/// Where `studio` has the instance at `target` of `made` in the place where it
/// was made.
pub(super) fn place_there(
    made: &Lookup<'_>,
    studio: &Lookup<'_>,
    target: &[String],
) -> Option<Vec<String>> {
    let place = studio_place(made, studio, target);
    place.filter(|place| names_of(place) == names_of(target))
}

/// The instance of `studio` that is the one at `target` of `made`.
pub(super) fn studio_place(
    made: &Lookup<'_>,
    studio: &Lookup<'_>,
    target: &[String],
) -> Option<Vec<String>> {
    let id = &made.document.instances[made.at(target)?].settings_id;
    let there = studio.at(target);
    let is_it = there.is_some_and(|row| studio.document.instances[row].settings_id == *id);
    let index = match is_it {
        true => there,
        false => studio.by_id(id).or(there),
    };
    index.map(|index| studio.exact_path(index))
}

#[derive(Clone, Copy)]
struct Held<'a> {
    document: &'a SettingsBytecode,
    instance: &'a SettingsBytecodeInstance,
}

impl<'a> Held<'a> {
    /// The names of its values, and whether of an attribute.
    fn names(&self) -> impl Iterator<Item = (bool, &'a String)> + use<'a> {
        let properties = self.instance.properties.keys().map(|name| (false, name));
        properties.chain(self.instance.attributes.keys().map(|name| (true, name)))
    }
}

impl Held<'_> {
    /// The one value `name`, alone in a record.
    fn alone(&self, name: &str, attribute: bool) -> Map<String, Value> {
        let values = match attribute {
            true => &self.instance.attributes,
            false => &self.instance.properties,
        };
        let value = values.get(name).cloned();
        let mut record = Map::from_iter(value.map(|value| (name.to_string(), value)));
        if record
            .values()
            .any(super::model_json::contains_reference_value)
        {
            stabilize_reference_indices(&mut record, &self.document.instances);
        }
        record
    }

    fn holds_alike(&self, other: &Held<'_>, name: &str, attribute: bool) -> bool {
        let (left, right) = (self.alone(name, attribute), other.alone(name, attribute));
        match attribute {
            true => reconciliation_values_map_equal(&left, &right),
            false => reconciliation_maps_equal(&self.instance.class_name, &left, &right),
        }
    }
}

pub(super) type Lookups<'a> = HashMap<&'a str, Lookup<'a>>;

pub(super) fn lookups(services: &StagedServices) -> Lookups<'_> {
    (services.documents.iter())
        .map(|(service, document)| (service.as_str(), Lookup::new(document)))
        .collect()
}

/// What Studio holds of the services, beside what tells its instances apart.
pub(super) struct Studio<'a> {
    pub(super) services: &'a StagedServices,
    pub(super) lookups: Lookups<'a>,
    /// Instances whose place the project maps and Studio does not have.
    pub(super) lost: Vec<Vec<String>>,
    /// Those the project maps only since the last sync.
    pub(super) unsent: Vec<Vec<String>>,
}

impl<'a> Studio<'a> {
    pub(super) fn of(services: &'a StagedServices) -> Self {
        Self {
            services,
            lookups: lookups(services),
            lost: Vec::new(),
            unsent: Vec::new(),
        }
    }

    fn has(&self, target: &[String]) -> bool {
        let held = self.lookups.get(target[0].as_str());
        held.is_some_and(|held| held.at(target).is_some())
    }

    /// Whether Studio holds all that a file gives as `made` has it.
    fn holds(&self, given: &Given<'_>, made: &Composed, places: &Lookups<'_>) -> bool {
        let lost = |target: &[String]| {
            (self.lost.iter()).any(|lost| target.starts_with(lost) || lost.starts_with(target))
                || self.unsent.iter().any(|unsent| target.starts_with(unsent))
        };
        let fields = given.fields.iter().all(|owner| {
            let service = owner.target[0].as_str();
            let (Some(made), Some(studio)) = (places.get(service), self.lookups.get(service))
            else {
                return true;
            };
            let Some(index) = made.at(&owner.target) else {
                return true;
            };
            let place = place_there(made, studio, &owner.target);
            let Some(held) = place.and_then(|place| studio.at(&place)) else {
                return lost(&owner.target);
            };
            owner.holds(&studio.held(held), &made.held(index))
        });
        fields
            && given.made.iter().all(|transform| {
                let service = transform.target[0].as_str();
                let place = match (places.get(service), self.lookups.get(service)) {
                    (Some(made), Some(studio)) => place_there(made, studio, &transform.target),
                    _ => None,
                };
                match (
                    made.services.held(places, &transform.target).ok(),
                    place.and_then(|place| self.services.held(&self.lookups, &place).ok()),
                ) {
                    (Some(made), Some(studio)) => projected_parts_alike(made, studio),
                    (made, studio) => made.is_none() && studio.is_none() || lost(&transform.target),
                }
            })
    }
}

impl Studio<'_> {
    /// Where Studio has what the file at `path` makes.
    pub(super) fn places_of(&self, made: &Composed, path: &Path) -> Vec<ProjectTarget> {
        let of_file = made.stage.transforms().filter(|made| made.source == path);
        of_file
            .filter_map(|transform| {
                let service = &transform.target[0];
                let document = made.services.documents.get(service)?;
                let held = self.lookups.get(service.as_str())?;
                let place = studio_place(&Lookup::new(document), held, &transform.target)?;
                Some(ProjectTarget::from_parts(names_of(&place), Vec::new()))
            })
            .collect()
    }
}

/// The values of `given` that Studio holds otherwise than the files, which
/// it was sent, or nothing where more than values differs.
fn values_unkept(
    given: &Given<'_>,
    (made, places): (&Composed, &Lookups<'_>),
    studio: &Studio<'_>,
    filters: &[FilterRule],
) -> Option<Result<Vec<Unkept>>> {
    let mut unkept = Vec::new();
    for owner in &given.fields {
        let service = owner.target[0].as_str();
        let (made, held) = (places.get(service)?, studio.lookups.get(service)?);
        let (made, held) = (
            made.held(made.at(&owner.target)?),
            held.held(held.at(&place_there(made, held, &owner.target)?)?),
        );
        if made.instance.class_name != held.instance.class_name {
            return None;
        }
        let found = owner.unlike(&held, &made).map(|(attribute, name)| {
            Unkept::of(
                names_of(&owner.target),
                places[service].numbers(&owner.target),
                (made.instance, held.instance),
                (attribute, name.to_string()),
                filters,
            )
        });
        match found.collect::<Result<Vec<_>>>() {
            Ok(found) => unkept.extend(found),
            Err(error) => return Some(Err(error)),
        }
    }
    for transform in &given.made {
        let made = with_texts(made.services.held(places, &transform.target).ok()?);
        let service = transform.target[0].as_str();
        let (own, there) = (places.get(service)?, studio.lookups.get(service)?);
        let place = place_there(own, there, &transform.target)?;
        let mut held = with_texts(studio.services.held(&studio.lookups, &place).ok()?);
        align_settings_ids_to_reference(&made, &mut held);
        let names = names_of(&transform.target);
        let (root, above) = names.split_last()?;
        let numbers = own.numbers(&transform.target);
        let paths = crate::editor::paths::build_editor_instance_paths(&made, root);
        for (row, path) in paths.into_iter().enumerate() {
            let (instance, path) = (&made.instances[row], path?);
            let place = (held.instances.iter())
                .position(|held| held.settings_id == instance.settings_id)?;
            let [as_made, as_held] = [(&made, row), (&held, place)].map(|(document, row)| Held {
                document,
                instance: &document.instances[row],
            });
            let found = (as_made.names().chain(as_held.names()))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|(attribute, name)| !as_held.holds_alike(&as_made, name, *attribute))
                .map(|(attribute, name)| {
                    Unkept::of(
                        [above, &path.path_segments].concat(),
                        [&numbers[..], &path.path_ordinals[1..]].concat(),
                        (instance, as_held.instance),
                        (attribute, name.clone()),
                        filters,
                    )
                })
                .collect::<Result<Vec<_>>>();
            let found = match found {
                Ok(found) => found,
                Err(error) => return Some(Err(error)),
            };
            for value in &found {
                value.give(&mut held.instances[place]);
            }
            unkept.extend(found);
        }
        if !documents_alike(made, held) {
            return None;
        }
    }
    Some(Ok(unkept))
}

impl Given<'_> {
    /// Whether it gives each value that `other` does.
    fn gives_all_of(&self, other: &Given<'_>) -> bool {
        other.fields.iter().all(|other| {
            let mut own = self.fields.iter().filter(|own| own.target == other.target);
            own.any(|own| {
                own.properties.is_superset(&other.properties)
                    && own.attributes.is_superset(&other.attributes)
                    && (own.tags || !other.tags)
            })
        })
    }
}

impl ProjectionFieldOwner {
    fn gives(&self) -> bool {
        self.class_name
            || self.settings_id
            || self.tags
            || !self.properties.is_empty()
            || !self.attributes.is_empty()
    }

    fn holds(&self, studio: &Held<'_>, made: &Held<'_>) -> bool {
        (!self.class_name || studio.instance.class_name == made.instance.class_name)
            && self.unlike(studio, made).next().is_none()
    }

    /// The names it gives, and whether of an attribute, that `studio` does
    /// not hold as `made` does.
    fn unlike<'a>(
        &'a self,
        studio: &'a Held<'_>,
        made: &'a Held<'_>,
    ) -> impl Iterator<Item = (bool, &'a str)> {
        let class_name = &made.instance.class_name;
        let saved = |name: &'a String| {
            crate::bytecode::property_derived_from(class_name, name).unwrap_or(name)
        };
        (self.properties.iter().map(move |name| (false, saved(name))))
            .chain(self.attributes.iter().map(|name| (true, name.as_str())))
            .chain(self.tags.then_some((false, "Tags")))
            .filter(|(attribute, name)| !studio.holds_alike(made, name, *attribute))
    }
}

/// `part` with the text of its scripts as their Source.
fn with_texts((mut document, sources): ProjectedPart<'_>) -> SettingsBytecode {
    for instance in &mut document.instances {
        if crate::editor::sync::is_lua_source_class(&instance.class_name) {
            let source = sources.get(&instance.settings_id);
            let text = source.map_or_else(String::new, |source| source.text.replace("\r\n", "\n"));
            (instance.properties).insert("Source".to_string(), Value::String(text));
        }
    }
    document
}

/// Whether two parts of staged copies hold the same, as a push compares them:
/// what Studio alone gives an instance is no difference.
pub(super) fn projected_parts_alike(left: ProjectedPart<'_>, right: ProjectedPart<'_>) -> bool {
    documents_alike(with_texts(left), with_texts(right))
}

pub(super) fn documents_alike(mut left: SettingsBytecode, mut right: SettingsBytecode) -> bool {
    align_settings_ids_to_reference(&left, &mut right);
    let texts = |document: &mut SettingsBytecode| {
        (document.instances.iter_mut())
            .filter_map(|instance| {
                let text = instance.properties.remove("Source")?;
                Some((instance.settings_id.clone(), text))
            })
            .collect::<BTreeMap<_, _>>()
    };
    texts(&mut left) == texts(&mut right) && settings_documents_equivalent(&left, &right)
}

/// Runs `work` on the project with `files` in it, and then puts back those
/// it has.
fn with_files<T>(
    loaded: &LoadedProject,
    files: &Files,
    work: impl FnOnce(&LoadedProject) -> Result<T>,
) -> Result<T> {
    let put = |path: &Path, bytes: Option<&[u8]>| -> Result<()> {
        match bytes {
            Some(bytes) => atomic_write_file(path, bytes),
            None if path.is_file() => reach(path, |at| fs::remove_file(at)),
            None => Ok(()),
        }
    };
    let mut other = loaded.clone();
    let mut own = Files::new();
    let absent = absent_folders(files.keys().map(PathBuf::as_path));
    let result = (|| {
        for (path, bytes) in files {
            if let Some((_, service)) = project_part(path) {
                tree_with_part(&mut other.project.tree, service, bytes.as_deref())?;
            } else {
                own.insert(path.clone(), read_file_if_present(path)?);
                put(path, bytes.as_deref())?;
            }
        }
        work(&other)
    })();
    for (path, bytes) in &own {
        put(path, bytes.as_deref())?;
    }
    for folder in absent.iter().filter(|folder| folder.is_dir()) {
        reach(folder, |at| fs::remove_dir_all(at))?;
    }
    result
}

/// The folders that writing `files` makes, the ones below them left out.
pub(crate) fn absent_folders<'a>(files: impl Iterator<Item = &'a Path>) -> BTreeSet<PathBuf> {
    files
        .filter(|path| project_part(path).is_none())
        .filter_map(|path| {
            let absent = path.ancestors().skip(1);
            absent.take_while(|folder| !folder.exists()).last()
        })
        .map(Path::to_path_buf)
        .collect()
}

fn current(loaded: &LoadedProject, path: &Path) -> Result<Option<Vec<u8>>> {
    match project_part(path) {
        Some((_, service)) => part_bytes(loaded.project.tree.get(service)).map(Some),
        None => Ok(read_file_if_present(path)?),
    }
}

/// What the described files that changed since the last sync held at it. A
/// script the project no longer has stands empty beside its metadata file: what
/// Studio holds as that gave it is no change of Studio.
fn before_edits(
    loaded: &LoadedProject,
    services: &BTreeSet<String>,
    (own, places): (&BTreeMap<&Path, Given<'_>>, &Lookups<'_>),
    last_sync: &SyncedFiles,
) -> Result<Files> {
    let source_root = loaded.root.join(&loaded.project.source_root);
    let project_file = loaded.tree_file();
    let project_file = project_file.strip_prefix(&loaded.root)?;
    let staged = RefCell::new(StagedPlaces::of(loaded)?);
    let services_of = |path: &Path| -> Result<Vec<String>> {
        if let Some((_, service)) = project_part(path) {
            return Ok(vec![service.to_string()]);
        }
        let staged = staged.borrow_mut().of_source(&loaded.root.join(path))?;
        let names = (staged.iter()).filter_map(|staged| staged.iter().next()?.to_str());
        Ok(names.map(|name| metadata_stem(name).to_string()).collect())
    };
    // One that a folder is mapped to can have no store and no part.
    let has_file = |service: &String| {
        let of_it = |path: &PathBuf| services_of(path).is_ok_and(|names| names.contains(service));
        last_sync.hashes.keys().any(of_it)
    };
    let synced = services
        .iter()
        .filter(|service| {
            let store = crate::project::storage::service_store(&source_root.join(service));
            let store = store.strip_prefix(&loaded.root).unwrap_or(&store);
            [store, &project_file.join(service)]
                .iter()
                .any(|path| last_sync.hashes.contains_key(*path))
                || has_file(service)
        })
        .collect::<BTreeSet<_>>();
    let of_synced = |path: &Path| {
        Ok::<_, anyhow::Error>(services_of(path)?.iter().any(|it| synced.contains(it)))
    };
    let described = DescribedFiles::of_project(Some(loaded.clone()));
    let mut before = Files::new();
    let mut described_by_gone = BTreeSet::new();
    for (path, digest) in last_sync.hashes.iter() {
        if !described.holds(path) {
            continue;
        }
        let file = loaded.root.join(path);
        if is_metadata_sidecar(path) && !own.contains_key(&*file) {
            for staged in staged.borrow_mut().of_source(&file)? {
                let mut target = metadata_sidecar_target(loaded, &staged)?;
                if places.contains_key(&*target[0]) {
                    described_by_gone.insert((path.parent(), target.pop()));
                }
            }
        }
        let now = current(loaded, &file)?;
        if now.is_some_and(|bytes| sha256_hex(&bytes) == *digest) || !of_synced(path)? {
            continue;
        }
        if let Some(bytes) = last_sync.kept(path) {
            before.insert(file, Some(bytes.into()));
        }
    }
    if !described_by_gone.is_empty() {
        let naming = project_script_naming(&loaded.project);
        for path in last_sync.hashes.keys().filter(|path| is_source_path(path)) {
            let name = path.file_name().and_then(OsStr::to_str);
            let script = name.and_then(|name| infer_source_script(name, &naming));
            let file = loaded.root.join(path);
            let stands = |ending| file.with_extension(ending).exists();
            if script.is_some_and(|(_, name, _)| described_by_gone.contains(&(path.parent(), name)))
                && !stands("luau")
                && !stands("lua")
            {
                before.insert(file, Some(Vec::new()));
            }
        }
    }
    for file in own.keys() {
        let path = file.strip_prefix(&loaded.root)?;
        if !last_sync.hashes.contains_key(path) && of_synced(path)? {
            let nothing = project_part(path).map(|_| b"{}".to_vec());
            before.insert(file.to_path_buf(), nothing);
        }
    }
    Ok(before)
}

/// What the project made of `services` with the described files as they were at
/// the last sync, where one of these changed since.
pub(super) fn as_last_synced(
    loaded: &LoadedProject,
    services: &BTreeSet<String>,
    now: &Composed,
    last_sync: &SyncedFiles,
) -> Result<Option<Composed>> {
    let (own, places) = (now.files(), lookups(&now.services));
    let before = before_edits(loaded, services, (&own, &places), last_sync)?;
    if before.is_empty() {
        return Ok(None);
    }
    with_files(loaded, &before, |loaded| {
        Composed::of(loaded, services, (Some(now.stage.root()), true)).map(Some)
    })
}

/// Those of the `sent` files that the project has otherwise.
fn sent_otherwise(loaded: &LoadedProject, sent: &Files) -> Result<Files> {
    let mut files = Files::new();
    for (path, bytes) in sent {
        let file = loaded.root.join(path);
        if current(loaded, &file)? != *bytes {
            files.insert(file, bytes.clone());
        }
    }
    Ok(files)
}

/// The service a metadata file beside the service folders describes.
pub(super) fn metadata_stem(name: &str) -> &str {
    name.split_once(".meta.json").map_or(name, |(stem, _)| stem)
}

/// The described files as Studio holds their instances, and what the project
/// makes with them. A file Studio still holds as the last sync left it is the
/// one of that sync, so what changed in it since is an edit of the files. In
/// one just `sent`, a value that Studio holds otherwise is `found`.
pub(super) fn described_as_held(
    (loaded, services): (&LoadedProject, &BTreeSet<String>),
    now: Composed,
    studio: &Studio<'_>,
    last_sync: Option<&SyncedFiles>,
    mut sent: Option<(&Files, &mut Vec<(PathBuf, Unkept)>)>,
) -> Result<(Composed, Files, Vec<Unheld>)> {
    let root = now.stage.root().to_path_buf();
    let own = now.files();
    let places = lookups(&now.services);
    let before = match (&sent, last_sync) {
        (Some((sent, _)), _) => sent_otherwise(loaded, sent)?,
        (None, Some(files)) => before_edits(loaded, services, (&own, &places), files)?,
        (None, None) => Files::new(),
    };
    let mut differing = (own.iter())
        .filter(|(_, given)| !studio.holds(given, &now, &places))
        .map(|(path, _)| path.to_path_buf())
        .chain(
            (before.keys())
                .filter(|path| sent.is_some() || !own.contains_key(path.as_path()))
                .cloned(),
        )
        .collect::<BTreeSet<_>>();
    let edited = sent.is_none() && before.keys().any(|path| own.contains_key(path.as_path()));
    if differing.is_empty() && !edited {
        drop((own, places));
        return Ok((now, Files::new(), Vec::new()));
    }
    // A project that no longer builds with an earlier file is only told by
    // what it has now.
    let then = (!before.is_empty())
        .then(|| {
            with_files(loaded, &before, |loaded| {
                Composed::of(loaded, services, (Some(&root), true))
            })
            .ok()
        })
        .flatten();
    let then = then
        .as_ref()
        .map(|then| (then, then.files(), lookups(&then.services)));
    // What Studio holds of a value that a file gives no more is the file's.
    if let Some((_, files, _)) = then.as_ref().filter(|_| edited) {
        let gives_less = |path: &&PathBuf| {
            let given = [files, &own].map(|files| files.get(path.as_path()));
            matches!(given, [Some(told), Some(now)] if !now.gives_all_of(told))
        };
        differing.extend(before.keys().filter(gives_less).cloned());
    }
    let filters = match sent {
        Some(_) => compiled_files_to_studio_filters(loaded)?,
        None => Vec::new(),
    };
    let mut side = Files::new();
    let mut written = Vec::new();
    let mut unheld = BTreeMap::new();
    for path in differing {
        let earlier = before.get(&path);
        let (start, made, given, places) = match (earlier, &then, own.get(path.as_path())) {
            (Some(Some(bytes)), Some((then, files, then_places)), given) => {
                let found = |given: &&Given<'_>| given.finds(then_places);
                let changed = |given: &&Given<'_>| !studio.holds(given, then, then_places);
                let (told, given) = (files.get(path.as_path()).filter(found), given.filter(found));
                if told.or(given).is_none() {
                    // What it gives is new since then, and not in Studio yet.
                    if !files.contains_key(path.as_path()) {
                        side.insert(path, Some(bytes.clone()));
                    }
                    continue;
                }
                side.insert(path.clone(), Some(bytes.clone()));
                match (told.filter(changed), given.filter(changed)) {
                    (Some(told), _) => (bytes.clone(), *then, told, then_places),
                    // Studio changed what the file gives only since then.
                    (None, Some(given)) if sent.is_none() => {
                        let bytes = current(loaded, &path)?.context("The file is gone")?;
                        (bytes, &now, given, &places)
                    }
                    _ => continue,
                }
            }
            (Some(None), _, Some(given))
                if !(given.made.iter()).any(|made| studio.has(&made.target)) =>
            {
                side.insert(path, None);
                continue;
            }
            (_, _, Some(given)) => match current(loaded, &path)? {
                Some(bytes) => (bytes, &now, given, &places),
                None => continue,
            },
            _ => continue,
        };
        if let Some((_, found)) = &mut sent
            && let Some(unkept) = values_unkept(given, (made, places), studio, &filters)
        {
            let file = path.strip_prefix(&loaded.root)?;
            found.extend((unkept?.into_iter()).map(|unkept| (file.to_path_buf(), unkept)));
            continue;
        }
        let as_held = if given.made.is_empty() {
            fields_as_held(loaded, &path, &start, given, places, studio)
        } else {
            made_as_held(loaded, &path, &start, given, (made, places), studio)
        };
        match as_held {
            Ok(files) => {
                written.push(path);
                side.extend(files);
            }
            Err(_) => {
                unheld.insert(path.clone(), not_said(loaded, &path, given));
            }
        }
    }
    side.retain(|path, bytes| {
        current(loaded, path).map_or(true, |held| held.as_ref() != bytes.as_ref())
    });
    drop((own, places, then));
    let composed = match side.is_empty() {
        true => now,
        false => with_files(loaded, &side, |loaded| {
            Composed::of(loaded, services, (Some(&root), true))
        })
        .context("The files as Studio holds their instances do not build")?,
    };
    let files = composed.files();
    let places = lookups(&composed.services);
    for path in written {
        if let Some(given) = files.get(path.as_path())
            && !studio.holds(given, &composed, &places)
        {
            unheld.insert(path.clone(), not_said(loaded, &path, given));
        }
    }
    drop((files, places));
    side.retain(|path, _| !is_source_path(path));
    Ok((composed, side, unheld.into_values().collect()))
}

fn not_said(loaded: &LoadedProject, path: &Path, given: &Given<'_>) -> Unheld {
    let named = |path: &Path| exact_path_key(path.strip_prefix(&loaded.root).unwrap_or(path));
    let made = &given.made;
    let given = (given.fields.iter().map(|owner| &owner.target))
        .chain(made.iter().map(|made| &made.target))
        .collect::<Vec<_>>();
    let mut targets = (given.iter())
        .map(|target| names_of(target).join("."))
        .collect::<Vec<_>>();
    targets.dedup();
    let (file, push) = match project_part(path) {
        Some((file, service)) => (named(file), format!("-s {service} --replace-studio")),
        None => (named(path), named(path)),
    };
    let targets = crate::system::text::few(&targets);
    // Its own file holds the text alone.
    let is_text = |made: &ProjectionTransform| {
        !made.is_named && matches!(made.format, Some(AdapterFormat::Text | AdapterFormat::Csv))
    };
    let keep = match made.iter().any(|made| is_text(made)) {
        true => named(&path.with_extension("meta.json")),
        false => "that file".to_string(),
    };
    let note = cannot_say(&targets, &file, &keep, &push);
    Unheld {
        service: given[0][0].clone(),
        path: path.to_path_buf(),
        kind: UnheldKind::Changed,
        note: Some(note),
    }
}

pub(super) fn cannot_say(targets: &str, file: &str, keep: &str, push: &str) -> String {
    format!(
        "Studio changed {targets} in a way {file} cannot say. Write it into {keep} to keep it; `rbx ps {push}` then makes Studio what the file says."
    )
}

fn fields_as_held(
    loaded: &LoadedProject,
    path: &Path,
    start: &[u8],
    given: &Given<'_>,
    places: &Lookups<'_>,
    studio: &Studio<'_>,
) -> Result<Files> {
    let text = std::str::from_utf8(start)?;
    let mut json = parse_jsonc_value(text)?;
    let part = project_part(path).is_some();
    let sidecar = is_metadata_sidecar(path);
    let below = match (part || sidecar, json.get("schemaVersion").is_some()) {
        (true, _) => None,
        (false, true) => Some("root"),
        (false, false) => Some("tree"),
    };
    let mut to = path.to_path_buf();
    let mut owners = given.fields.clone();
    owners.sort_by_key(|owner| std::cmp::Reverse(owner.pointer.len()));
    for owner in owners {
        let service = owner.target[0].as_str();
        let (Some(made), Some(held)) = (places.get(service), studio.lookups.get(service)) else {
            continue;
        };
        let Some(index) = made.at(&owner.target) else {
            continue;
        };
        let mut names = owner.pointer.clone();
        match below {
            Some(root) if names.is_empty() => names.push(root.to_string()),
            Some(_) => names.insert(0, "tree".to_string()),
            None => {}
        }
        let lost = |lost: &Vec<String>| lost.starts_with(&owner.target);
        let Some(place) = studio_place(made, held, &owner.target) else {
            if sidecar {
                return Ok(Files::from([(path.to_path_buf(), None)]));
            }
            if !studio.lost.iter().any(lost) {
                take_member(&mut json, &names);
            }
            continue;
        };
        if sidecar && names_of(&place) != names_of(&owner.target) {
            to = moved_file(loaded, path, &owner.target, &place)?;
        }
        let held_index = held.at(&place).context("Studio's instance is gone")?;
        let node = node_at(&mut json, &names).context("The file has no such node")?;
        give_fields(node, &made.held(index), &held.held(held_index), false)?;
        let name = name_and_row(&place[place.len() - 1]).0;
        if !sidecar
            && names
                .last()
                .is_some_and(|key| *key == owner.target[owner.target.len() - 1])
            && *name != owner.target[owner.target.len() - 1]
        {
            if studio.lost.iter().any(lost) {
                bail!("The project maps files below it");
            }
            let node = take_member(&mut json, &names).context("The file has no such node")?;
            names.pop();
            let parent = node_at(&mut json, &names).context("The file has no such node")?;
            parent.insert(name.to_string(), node);
        }
    }
    let bytes = if part {
        serde_json::to_vec(&given_or_empty(&json))?
    } else {
        jsonc_holding(text, &json)?.into_bytes()
    };
    let mut files = Files::from([(path.to_path_buf(), None)]);
    files.insert(to, Some(bytes));
    Ok(files)
}

fn node_at<'a>(json: &'a mut Value, names: &[String]) -> Option<&'a mut Map<String, Value>> {
    (names.iter())
        .try_fold(json, |node, name| node.get_mut(name))?
        .as_object_mut()
}

fn take_member(json: &mut Value, names: &[String]) -> Option<Value> {
    let (name, above) = names.split_last()?;
    node_at(json, above)?.remove(name)
}

/// The file for the instance now at `place` that `file` was for at `target`.
fn moved_file(
    loaded: &LoadedProject,
    file: &Path,
    target: &[String],
    place: &[String],
) -> Result<PathBuf> {
    let name = file.file_name().and_then(|name| name.to_str());
    let name = name.context("The file has no UTF-8 name")?;
    let (target, place) = (&names_of(target), &names_of(place));
    let (old, new) = (&target[target.len() - 1], &place[place.len() - 1]);
    if sanitize_name(new) != *new {
        bail!("No file can have the name {new}");
    }
    let within = |place: &[String]| {
        let folder = place.iter().collect::<PathBuf>();
        staged_path_to_project_source(loaded, &folder.join(name))
    };
    let to = if within(target)? == file {
        within(place)?
    } else {
        let rest = (name.strip_prefix(old.as_str())).context("The file has a name of its own")?;
        let staged = place.iter().collect::<PathBuf>();
        staged_path_to_project_source(loaded, &staged.with_file_name(format!("{new}{rest}")))?
    };
    if to != file && to.exists() {
        bail!("{} is there already", to.display());
    }
    Ok(to)
}

fn made_as_held(
    loaded: &LoadedProject,
    path: &Path,
    start: &[u8],
    given: &Given<'_>,
    (made, places): (&Composed, &Lookups<'_>),
    studio: &Studio<'_>,
) -> Result<Files> {
    let of_service = |made: &&&ProjectionTransform| places.contains_key(made.target[0].as_str());
    let transform = (given.made.iter().find(of_service)).context("The file makes nothing")?;
    let target = &transform.target;
    let service = target[0].as_str();
    let held = studio
        .lookups
        .get(service)
        .context("Studio has no such service")?;
    let place = studio_place(&places[service], held, target);
    let names = names_of(target);
    let is_there = place.as_ref().is_some_and(|place| names_of(place) == names);
    if transform.is_named && !is_there {
        bail!("The project names the file");
    }
    let Some(place) = place else {
        return Ok(Files::from([(path.to_path_buf(), None)]));
    };
    let to = match is_there {
        true => path.to_path_buf(),
        false => moved_file(loaded, path, target, &place)?,
    };
    let mut made = with_texts(made.services.held(places, target)?);
    let mut held = with_texts(studio.services.held(&studio.lookups, &place)?);
    held.instances[0].name.clone_from(&names[names.len() - 1]);
    align_settings_ids_to_reference(&made, &mut held);
    let root = std::slice::from_ref(&names[names.len() - 1]);
    let text = |name| {
        held.instances[0]
            .properties
            .get(name)
            .and_then(Value::as_str)
    };
    let bytes = match transform.format {
        None => {
            let source = text("Source").context("The instance is no script")?;
            source.as_bytes().to_vec()
        }
        Some(AdapterFormat::Csv) => {
            let contents = text("Contents").context("The instance is no LocalizationTable")?;
            localization_json_to_csv(contents, std::str::from_utf8(start)?)?
        }
        Some(format @ AdapterFormat::Text) => reversible_bytes(path, format, &held, root, None)?,
        Some(AdapterFormat::ModelJson) => {
            give_ids(&mut made, &mut held, &names.join("/"));
            let bytes = model_as_held(start, &made, &held, root)?;
            let refers = |bytes: &[u8]| -> Result<bool> {
                let model = parse_jsonc_value(std::str::from_utf8(bytes)?)?;
                Ok(super::model_json::contains_reference_value(&model))
            };
            if loaded.shares_with_rojo() && refers(&bytes)? && !refers(start)? {
                bail!("Rojo reads no reference written as a value");
            }
            bytes
        }
        Some(AdapterFormat::Rbxm | AdapterFormat::Rbxmx) => {
            reverse_model_bytes(path, &held, &HashMap::new())?
        }
        Some(_) => bail!("The file is not made from Studio"),
    };
    let mut files = Files::from([(path.to_path_buf(), None)]);
    files.insert(to, Some(bytes));
    Ok(files)
}

/// Gives the instances of a model at `place` the ids its file has for them,
/// and those it does not have yet ids that nothing else goes by.
fn give_ids(made: &mut SettingsBytecode, held: &mut SettingsBytecode, place: &str) {
    rename_instances(made, |id| id_in_file(id).to_string());
    let given = made.instances.iter().map(|row| row.settings_id.as_str());
    let given = given.collect::<HashSet<_>>();
    rename_instances(held, |id| {
        let own = (0..).map(|time| format!("{place}/{id}/{time}"));
        let own = own.map(|own| projection_settings_id("model-json-added", &own));
        std::iter::once(id_in_file(id).to_string())
            .filter(|id| given.contains(id.as_str()))
            .chain(own.filter(|own| !given.contains(own.as_str())))
            .next()
            .unwrap_or_default()
    });
}

/// Gives every instance the id that `to` makes of the one it has, and the
/// references to it too.
fn rename_instances(document: &mut SettingsBytecode, to: impl Fn(&str) -> String) {
    let ids = (document.instances.iter())
        .map(|row| (row.settings_id.clone(), to(&row.settings_id)))
        .collect::<HashMap<_, _>>();
    for instance in &mut document.instances {
        instance.settings_id.clone_from(&ids[&instance.settings_id]);
        for record in [&mut instance.properties, &mut instance.attributes] {
            give_references(record, &ids);
        }
    }
}

/// Gives the references that go by an id alone the one it has in `ids`.
pub(super) fn give_references(record: &mut Map<String, Value>, ids: &HashMap<String, String>) {
    visit_reference_objects_mut(record, |reference| {
        let id = reference.get("settingsId").and_then(Value::as_str);
        let own = id.and_then(|id| ids.get(id));
        if let Some(own) = own.filter(|_| !reference.contains_key("pathSegments")) {
            reference.insert("settingsId".to_string(), json!(own));
        }
    });
}

fn model_as_held(
    start: &[u8],
    made: &SettingsBytecode,
    held: &SettingsBytecode,
    root: &[String],
) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(start)?;
    let model = if model_json_bytes_are_hierarchical(start)? {
        let (made, held) = (Lookup::new(made), Lookup::new(held));
        let raw = parse_jsonc_value(text)?;
        let node = raw.as_object().context("A model is a JSON object")?;
        let mut named = HashSet::new();
        let model = model_node(node, Some((&made, 0)), (&held, 0), &named)?;
        for_each_reference(&model, &mut |reference| {
            let id = reference.get("settingsId").and_then(Value::as_str);
            named.extend(id.map(str::to_string));
        });
        match named.is_empty() {
            true => model,
            false => model_node(node, Some((&made, 0)), (&held, 0), &named)?,
        }
    } else {
        serde_json::from_slice(&export_model_json(held, root, false)?)?
    };
    Ok(jsonc_holding(text, &model)?.into_bytes())
}

/// The node of a model for an instance Studio holds, with `raw` as far as
/// that says it. Those that a reference of the file has to find are `named`
/// by their ids.
fn model_node(
    raw: &Map<String, Value>,
    made: Option<(&Lookup<'_>, usize)>,
    (studio, index): (&Lookup<'_>, usize),
    named: &HashSet<String>,
) -> Result<Value> {
    let mut node = raw.clone();
    let held = studio.held(index);
    let nothing = SettingsBytecodeInstance::new(
        String::new(),
        String::new(),
        held.instance.class_name.clone(),
        None,
    );
    let unmade = Held {
        document: studio.document,
        instance: &nothing,
    };
    if made.is_none() {
        node.insert(key_for(&node, "name"), json!(held.instance.name));
        node.insert(key_for(&node, "className"), json!(held.instance.class_name));
    }
    let id = &held.instance.settings_id;
    if named.contains(id) && !node.contains_key("$id") {
        node.insert("id".to_string(), json!(id));
    }
    let as_made = made.map(|(lookup, index)| lookup.held(index));
    give_fields(&mut node, as_made.as_ref().unwrap_or(&unmade), &held, true)?;
    let key = key_for(&node, "children");
    let given = (node
        .get(&key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten())
    .filter_map(Value::as_object)
    .collect::<Vec<_>>();
    let mut taken = BTreeSet::new();
    let mut kept = BTreeMap::new();
    for child in &given {
        let name = child
            .get("name")
            .or(child.get("Name"))
            .and_then(Value::as_str);
        if let (Some(name), Some((made, index))) = (name, made) {
            let found = (made.children[index].iter().copied()).find(|child| {
                made.document.instances[*child].name == name && !taken.contains(child)
            });
            if let Some(found) = found {
                taken.insert(found);
                kept.insert(&made.document.instances[found].settings_id, (*child, found));
            }
        }
    }
    let position = |child: &usize| {
        let id = &studio.document.instances[*child].settings_id;
        let raw = kept.get(id).map(|(raw, _)| *raw);
        raw.and_then(|raw| given.iter().position(|given| std::ptr::eq(*given, raw)))
    };
    let mut present = studio.children[index].clone();
    present.sort_by_key(|child| position(child).unwrap_or(usize::MAX));
    let children = (present.into_iter())
        .map(|child| {
            let instance = &studio.document.instances[child];
            let Some((raw, found)) = kept.get(&instance.settings_id) else {
                return model_node(&like(&node), None, (studio, child), named);
            };
            let made = made.map(|(made, _)| (made, *found));
            let mut child = model_node(raw, made, (studio, child), named)?;
            if let Some(node) = child.as_object_mut() {
                let key = key_for(node, "name");
                node.insert(key, json!(instance.name));
            }
            Ok(child)
        })
        .collect::<Result<Vec<_>>>()?;
    if !children.is_empty() || node.contains_key(&key) {
        node.insert(key, Value::Array(children));
    }
    Ok(Value::Object(node))
}

/// An empty node that writes its keys as `node` does.
fn like(node: &Map<String, Value>) -> Map<String, Value> {
    let upper = node.contains_key("ClassName") || node.contains_key("Children");
    Map::from_iter(upper.then(|| ("ClassName".to_string(), Value::Null)))
}

/// The key `node` has for `name`, or would have.
fn key_for(node: &Map<String, Value>, name: &str) -> String {
    let upper = format!("{}{}", name[..1].to_ascii_uppercase(), &name[1..]);
    let dollar = format!("${name}");
    for key in [name, &upper, &dollar] {
        if node.contains_key(key) {
            return key.to_string();
        }
    }
    let as_others = |key: &String| match key.as_bytes() {
        [b'$', ..] => Some(dollar.clone()),
        // Rojo knows this one in lower case only.
        _ if name == "attributes" => None,
        [b'A'..=b'Z', ..] => Some(upper.clone()),
        _ => None,
    };
    (node.keys().find_map(as_others)).unwrap_or_else(|| name.to_string())
}

/// Brings what `node` gives of an instance to what Studio holds of it. The
/// node of a model says the `whole` instance.
fn give_fields(
    node: &mut Map<String, Value>,
    made: &Held<'_>,
    held: &Held<'_>,
    whole: bool,
) -> Result<()> {
    let class_key = key_for(node, "className");
    let class_name = held.instance.class_name.as_str();
    if class_name != made.instance.class_name && (whole || node.contains_key(&class_key)) {
        node.insert(class_key, json!(class_name));
    }
    for (section, attribute) in [("properties", false), ("attributes", true)] {
        let key = key_for(node, section);
        let mut given = match node.get(&key) {
            None => Map::new(),
            Some(value) => (value.as_object().cloned()).context("Values are an object")?,
        };
        let among = key_for(node, "properties");
        if attribute
            && let Some(Value::Object(mut properties)) = node.get(&among).cloned()
            && properties.contains_key("Attributes")
        {
            // Rojo reads these or those among the properties, not both.
            take_attributes_among(&mut properties, &mut given);
            let values = values_as_held(&given, None, made, held, whole)?;
            if values != given {
                node.insert(among, Value::Object(properties));
                node.insert(key, Value::Object(values));
            }
            continue;
        }
        let class = (!attribute).then_some(class_name);
        let values = values_as_held(&given, class, made, held, whole)?;
        if values != given {
            node.insert(key, Value::Object(values));
        }
    }
    let key = key_for(node, "tags");
    if (whole || node.contains_key(&key)) && !held.holds_alike(made, "Tags", false) {
        match held.instance.properties.get("Tags") {
            Some(tags) if node.contains_key(&key) => drop(node.insert(key, tags.clone())),
            // Rojo reads the tags among the properties alone.
            Some(tags) => {
                let key = key_for(node, "properties");
                let properties = node.entry(key).or_insert_with(|| json!({}));
                let properties = properties.as_object_mut().context("Values are an object")?;
                properties.insert("Tags".to_string(), tags.clone());
            }
            None => drop(node.remove(&key)),
        }
    }
    Ok(())
}

fn values_as_held(
    given: &Map<String, Value>,
    class: Option<&str>,
    made: &Held<'_>,
    held: &Held<'_>,
    whole: bool,
) -> Result<Map<String, Value>> {
    let attribute = class.is_none();
    let mut values = given.clone();
    let mut said = BTreeSet::from(["Tags".to_string()]);
    let mut renamed = BTreeSet::new();
    for (name, was) in given {
        let normal = normalize_property_map(
            class.map(|_| made.instance.class_name.as_str()),
            &Map::from_iter([(name.clone(), was.clone())]),
        )?;
        let saved = (normal.keys())
            .map(|saved| {
                class
                    .and_then(|class| crate::bytecode::property_derived_from(class, saved))
                    .map_or_else(|| saved.clone(), str::to_string)
            })
            .collect::<BTreeSet<_>>();
        said.extend(saved.iter().cloned());
        if (saved.iter()).all(|saved| held.holds_alike(made, saved, attribute)) {
            continue;
        }
        values.remove(name);
        let now = saved.iter().map(|saved| {
            let value = held.alone(saved, attribute).remove(saved)?;
            Some((saved.clone(), value))
        });
        let now = now.collect::<Option<Map<_, _>>>();
        let value = now.and_then(|now| spelled(class, name, Some(was), &now));
        match value {
            Some(value) => drop(values.insert(name.clone(), value)),
            None => renamed.extend(saved),
        }
    }
    let own = match attribute {
        true => &held.instance.attributes,
        false => &held.instance.properties,
    };
    if whole {
        // What an attribute says of a reference, a property cannot change.
        said.extend(rojo_references(&held.instance.attributes).map(|(name, _)| name.to_string()));
        let unsaid = own
            .keys()
            .filter(|name| !said.contains(*name) && !held.holds_alike(made, name, attribute));
        renamed.extend(unsaid.cloned());
    }
    for name in renamed {
        if let Some(value) = held.alone(&name, attribute).remove(&name) {
            let now = Map::from_iter([(name.clone(), value.clone())]);
            let value = spelled(class, &name, None, &now).unwrap_or(value);
            values.insert(name, value);
        }
    }
    Ok(values)
}

/// What Studio holds `now` of the property `name`, by the names it is saved
/// under, as a file writes it: in the form `was` has where that says it
/// exactly, else in one that Rojo reads too.
pub(super) fn spelled(
    class: Option<&str>,
    name: &str,
    was: Option<&Value>,
    now: &Map<String, Value>,
) -> Option<Value> {
    let (saved, held) = now.iter().next()?;
    let saved = saved.as_str();
    // A `Position` is saved in the `CFrame`.
    let set = |class: &str, before: &Map<String, Value>, given: Map<String, Value>| {
        let mut instance =
            SettingsBytecodeInstance::new(String::new(), String::new(), class.to_string(), None);
        instance.properties.clone_from(before);
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![instance],
        };
        set_stage_properties(&mut document, 0, given).ok()?;
        document.instances.pop().map(|instance| instance.properties)
    };
    let is = class.and_then(|class| set(class, &Map::new(), now.clone()));
    let is = is.as_ref().unwrap_or(now);
    let says = |value: &Value| {
        let given = Map::from_iter([(name.to_string(), value.clone())]);
        let Ok(normal) = normalize_property_map(class, &given) else {
            return false;
        };
        let Some(class) = class else {
            return reconciliation_values_map_equal(&normal, now);
        };
        set(class, is, normal).is_some_and(|given| {
            given.len() == is.len() && reconciliation_maps_equal(class, &given, is)
        })
    };
    let mut forms = Vec::new();
    let is_over = |channel: &str| held[channel].as_f64().is_some_and(|channel| channel > 1.0);
    if held["_type"] == "Color3" && ["r", "g", "b"].iter().any(|channel| is_over(channel)) {
        // Rojo takes these numbers as they are, as Studio did.
        return numbers_of(&short(held));
    }
    let read = match saved {
        "CFrame" | "Grip" | "AttachmentPoint" if name != saved => {
            let place = held.get("components")?.as_array()?.get(..3)?;
            json!({"_type": "Vector3", "x": place[0], "y": place[1], "z": place[2]})
        }
        "TimeOfDay" if name != saved => {
            let seconds = crate::settings::equivalence::time_of_day_seconds(held.as_str()?)?;
            json!(seconds / 3600.0)
        }
        _ => held.clone(),
    };
    let read = short(&read);
    let wrapper = was.and_then(Value::as_object).filter(|was| was.len() == 1);
    let wrapper = wrapper.and_then(|was| was.iter().next());
    let inner = wrapper.map_or(was, |(_, inner)| Some(inner));
    let hex = inner
        .and_then(Value::as_str)
        .is_some_and(|was| was.starts_with('#'));
    forms.extend(hex.then(|| color_code(&read)).flatten());
    if inner.is_none_or(|was| !was.is_object()) {
        forms.extend(
            read.get("name")
                .filter(|_| read.get("enumType").is_some())
                .cloned(),
        );
        let of_two = matches!(read["_type"].as_str(), Some("UDim" | "UDim2"));
        let numbers = numbers_of(&read).filter(|_| !of_two || inner.is_some());
        forms.extend(numbers);
    }
    let typed = inner.is_some_and(|was| was.get("_type").is_some());
    if read.get("_type").is_some() && !typed {
        forms.extend(rojo_form(class, saved, held));
    }
    forms.push(read);
    forms.push(held.clone());
    if let Some((key, _)) = wrapper {
        let wrapped = forms
            .iter()
            .map(|form| json!({ key: form }))
            .collect::<Vec<_>>();
        forms.splice(0..0, wrapped);
    }
    forms.into_iter().find(says)
}

/// A value under the name of its type, as Rojo writes one that the property
/// alone does not tell.
fn rojo_form(class: Option<&str>, saved: &str, held: &Value) -> Option<Value> {
    let variant = crate::rbx::encode::project_variant(class, saved, held)?;
    let form = serde_json::to_value(&variant).ok()?;
    Some(short(&form))
}

fn color_code(value: &Value) -> Option<Value> {
    let scale = if value["_type"] == "Color3uint8" {
        1.0
    } else {
        255.0
    };
    let [r, g, b] = ["r", "g", "b"].map(|channel| value[channel].as_f64());
    let byte = |channel: f64| (channel * scale).round() as u8;
    Some(json!(format!(
        "#{:02x}{:02x}{:02x}",
        byte(r?),
        byte(g?),
        byte(b?)
    )))
}

/// The numbers of a value of several, as a list.
fn numbers_of(value: &Value) -> Option<Value> {
    let kind = value.get("_type")?.as_str()?;
    let names: &[&str] = match kind {
        "Vector2" => &["x", "y"],
        "Vector3" => &["x", "y", "z"],
        "Color3" | "Color3uint8" => &["r", "g", "b"],
        "UDim" => &["scale", "offset"],
        "UDim2" => &["xScale", "xOffset", "yScale", "yOffset"],
        "CFrame" => return value.get("components").cloned(),
        _ => return None,
    };
    let numbers = names.iter().map(|name| value.get(name).cloned());
    let mut numbers = numbers.collect::<Option<Vec<_>>>()?;
    if kind == "Color3uint8" {
        for number in &mut numbers {
            *number = short(&json!((number.as_f64()? / 255.0) as f32));
        }
    }
    if kind == "UDim2" {
        numbers = numbers
            .chunks(2)
            .map(|pair| Value::Array(pair.to_vec()))
            .collect();
    }
    Some(Value::Array(numbers))
}

/// `value` with each number in the fewest digits that name it.
pub(super) fn short(value: &Value) -> Value {
    match value {
        Value::Number(number) => {
            let Some(exact) = number.as_f64().filter(|_| number.is_f64()) else {
                return value.clone();
            };
            if exact.fract() == 0.0 && exact.abs() < 1e15 {
                return json!(exact as i64);
            }
            let single = exact as f32;
            let digits = (f64::from(single) == exact).then(|| single.to_string().parse::<f64>());
            digits
                .and_then(Result::ok)
                .map_or_else(|| value.clone(), |digits| json!(digits))
        }
        Value::Array(values) => Value::Array(values.iter().map(short).collect()),
        Value::Object(values) => Value::Object(
            (values.iter())
                .map(|(name, value)| (name.clone(), short(value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::projection_references::given_again;
    use super::super::syncback::syncback_project_projection;
    use super::*;
    use crate::system::files::service_settings_path;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    fn row(id: &str, above: Option<usize>, to: Option<Value>) -> SettingsBytecodeInstance {
        let mut row = settings_instance(id, id, "ObjectValue", above);
        row.properties
            .extend(to.map(|to| ("Value".to_string(), to)));
        row
    }

    #[test]
    fn instances_of_a_model_go_by_the_ids_of_its_file() {
        let by_id = |id: &str| json!({ "_type": "Ref", "settingsId": id });
        let outward = json!({ "_type": "Ref", "settingsId": "new", "pathSegments": ["A"] });
        let (again, own) = (given_again("door", 1), |time: usize| {
            projection_settings_id("model-json-added", &format!("Map/new/{time}"))
        });
        let mut made = settings_document(vec![
            row("map", None, Some(by_id(&again))),
            row(&again, Some(0), None),
            row(&own(0), Some(0), None),
        ]);
        let mut held = settings_document(vec![
            row("map", None, Some(by_id(&again))),
            row(&again, Some(0), Some(by_id("new"))),
            row("new", Some(0), Some(outward.clone())),
        ]);
        give_ids(&mut made, &mut held, "Map");
        let told = |document: &SettingsBytecode| {
            let rows = document.instances.iter();
            rows.map(|row| {
                (
                    row.settings_id.clone(),
                    row.properties.get("Value").cloned(),
                )
            })
            .collect::<Vec<_>>()
        };
        let map = ("map".to_string(), Some(by_id("door")));
        let wanted = [map.clone(), ("door".to_string(), None), (own(0), None)];
        assert_eq!(told(&made), wanted);
        let door = ("door".to_string(), Some(by_id(&own(1))));
        assert_eq!(told(&held), [map, door, (own(1), Some(outward))]);
    }

    /// Two of one name are told apart by their place among the others alone.
    #[test]
    fn a_model_keeps_the_order_and_the_ids_its_file_has() -> Result<()> {
        let start = r#"{"className":"Model","children":[
            {"name":"P","className":"ObjectValue","$id":"one"},
            {"name":"P","className":"ObjectValue","$id":"two"}]}"#;
        let named = |id: &str, value| {
            let mut row = row(id, Some(0), value);
            row.name = "P".to_string();
            row
        };
        let root = || settings_instance("m", "M", "Model", None);
        let made = settings_document(vec![root(), named("one", None), named("two", None)]);
        let to_two = json!({ "_type": "Ref", "settingsId": "two" });
        let held = settings_document(vec![root(), named("two", None), named("one", Some(to_two))]);
        let text = String::from_utf8(model_as_held(
            start.as_bytes(),
            &made,
            &held,
            &["M".into()],
        )?)?;
        let model = parse_jsonc_value(&text)?;
        let children = model["children"].as_array().unwrap();
        let ids = children
            .iter()
            .map(|child| (&child["$id"], child.get("id")));
        let wanted = [(&json!("one"), None), (&json!("two"), None)];
        assert_eq!(ids.collect::<Vec<_>>(), wanted, "{text}");
        assert!(children[0].to_string().contains("two") && children.len() == 2);
        Ok(())
    }

    /// Studio's own id would name nothing once the place is opened again.
    #[test]
    fn a_new_instance_gets_an_id_of_its_own_in_a_model() -> Result<()> {
        let root = temp_dir("model-ids");
        let project = json!({
            "schemaVersion": 1,
            "tree": {"ReplicatedStorage": {"Kit": {"$path": "kit"}}},
            "syncRules": [
                {"pattern": "**/*.model.json", "suffix": ".model.json", "use": "model-json"},
            ],
        });
        fs::create_dir(root.join("kit"))?;
        fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        let model = root.join("kit/Map.model.json");
        let child = r#"{"Name":"One","ClassName":"ObjectValue"}"#;
        let text = format!(r#"{{"ClassName":"Model","Children":[{child}]}}"#);
        fs::write(&model, text)?;
        let loaded = load_project(None, Some(&root))?;
        let stage = super::super::stage_project(&loaded)?.dated();
        let staged = service_settings_path(&stage.root().join("ReplicatedStorage"));
        let mut document = SettingsBytecode::read_file(&staged)?;
        let at = |name| (document.instances.iter()).position(|row| row.name == name);
        let (map, one) = (at("Map"), at("One").unwrap());
        let two = settings_instance("studio:1", "Two", "Folder", map);
        let to_two = json!({ "_type": "Ref", "settingsId": "studio:1" });
        (document.instances[one].properties).insert("Value".into(), to_two);
        document.instances.push(two);
        document.write_file(&staged)?;
        syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
        let taken = super::super::read_jsonc(&model)?;
        let children = &taken["Children"];
        let id = children[1]["id"].as_str().unwrap();
        assert!(id.starts_with("projection:"), "{taken}");
        assert_eq!(children[0]["Properties"]["Value"]["settingsId"], id);
        Ok(())
    }

    #[test]
    fn files_of_another_time_stand_only_while_they_are_read() -> Result<()> {
        let root = temp_dir("another-time");
        let tree = r#"{"name":"P","tree":{"$className":"DataModel"}}"#;
        fs::write(root.join("default.project.json"), tree)?;
        fs::write(root.join("now.txt"), "now")?;
        let loaded = load_project(None, Some(&root))?;
        let at = |path: &str| loaded.root.join(path);
        let files = Files::from([
            (at("gone/deep/then.txt"), Some(b"then".to_vec())),
            (at("now.txt"), None),
            (at("never.txt"), None),
        ]);
        with_files(&loaded, &files, |_| {
            assert_eq!(fs::read_to_string(at("gone/deep/then.txt"))?, "then");
            assert!(!at("now.txt").exists());
            Ok(())
        })?;
        assert_eq!(fs::read_to_string(at("now.txt"))?, "now");
        assert!(!at("gone").exists() && !at("never.txt").exists());
        Ok(())
    }
}
