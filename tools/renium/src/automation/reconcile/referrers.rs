//! What refers to the instances a push creates.
//!
//! Studio keeps a reference to an instance that was destroyed: the one made
//! again from the files takes its place only where what refers to it is sent
//! again. A store names an instance of its own by its id. One of another
//! store it names by the id Studio had for it, which stands for another
//! instance in the next session of Studio, and by its path.

use super::*;
use crate::editor::paths::build_editor_instance_paths_for_indices;
use crate::settings::bytecode::blocks::{SoughtStrings, rows_led_out};
use crate::settings::bytecode::for_each_reference;
use crate::settings::equivalence::unread_ids;
use ahash::AHashMap;
use std::borrow::Cow;
use std::sync::OnceLock;

/// The created instances of one store that stand below no other of them.
struct CreatedIn<'p> {
    path: &'p Path,
    service: String,
    store: Cow<'p, SettingsBytecode>,
    first: Vec<usize>,
}

/// The instances a push creates, as what refers to them names them.
struct Created<'p> {
    /// Their ids, and those of Studio's as a reference from another store
    /// gives them.
    ids: HashSet<&'p str>,
    /// Those that a push creates in a service it does not write whole.
    of_service: HashMap<&'p str, HashSet<&'p str>>,
    plan: &'p ReconcilePushPlan,
    stores: Vec<CreatedIn<'p>>,
    /// Read for the first reference that leads into one of their services by
    /// no such id.
    places: OnceLock<Places>,
}

/// Places by their names and ordinals from the service down: what stands
/// below each, and whether a created instance stands there.
#[derive(Default)]
struct Places(Vec<Place>);

#[derive(Default)]
struct Place {
    below: AHashMap<String, Vec<(usize, usize)>>,
    created: bool,
}

impl Places {
    fn below(&self, place: usize, name: &str, ordinal: usize) -> Option<usize> {
        let of_name = self.0.get(place)?.below.get(name)?;
        let found = of_name.iter().find(|(at, _)| *at == ordinal);
        found.map(|(_, place)| *place)
    }

    fn add(&mut self, path: EditorInstancePath) {
        if self.0.is_empty() {
            self.0.push(Place::default());
        }
        let mut place = 0;
        for (name, ordinal) in path.path_segments.into_iter().zip(path.path_ordinals) {
            place = self.below(place, &name, ordinal).unwrap_or_else(|| {
                let next = self.0.len();
                self.0.push(Place::default());
                let of_name = self.0[place].below.entry(name).or_default();
                of_name.push((ordinal, next));
                next
            });
        }
        self.0[place].created = true;
    }

    /// Whether the path of `reference` leads to one of them or below one.
    fn lead(&self, reference: &Map<String, Value>) -> bool {
        let list = |key| reference.get(key).and_then(Value::as_array);
        let names = list("pathSegments").into_iter().flatten();
        let mut ordinals = list("pathOrdinals").into_iter().flatten();
        let mut place = 0;
        for name in names {
            let ordinal = ordinals.next().and_then(Value::as_u64).unwrap_or(1);
            let below = (name.as_str()).and_then(|name| self.below(place, name, ordinal as usize));
            let Some(next) = below else {
                return false;
            };
            if self.0[next].created {
                return true;
            }
            place = next;
        }
        false
    }
}

impl<'p> Created<'p> {
    fn of(
        desired: &'p ProjectSnapshot,
        prepared: &'p HashMap<PathBuf, PreparedEditorSettingsChange>,
        plan: &'p ReconcilePushPlan,
    ) -> Result<Self> {
        let targeted = (plan.target_settings_ids.iter())
            .filter_map(|target| target.split_once('/'))
            .collect::<HashSet<_>>();
        let mut of_service = HashMap::<&str, HashSet<&str>>::new();
        for (service, ids) in plan.recreated_instances.iter() {
            of_service.insert(service, ids.iter().map(String::as_str).collect());
        }
        let again = (plan.instance_deletes.iter())
            .flat_map(|change| change.instances.iter().map(|gone| (&change.service, gone)))
            .map(|(service, gone)| (service.as_str(), gone.settings_id.as_str()))
            .filter(|gone| targeted.contains(gone));
        let of_other_class =
            (plan.previous_class_names.keys()).map(|(service, id)| (service.as_str(), id.as_str()));
        for (service, id) in again.chain(of_other_class) {
            of_service.entry(service).or_default().insert(id);
        }
        let mut ids = (plan.recreated_settings_ids.iter())
            .map(String::as_str)
            .collect::<HashSet<_>>();
        ids.extend(of_service.values().flatten());
        let of_studio = (ids.iter())
            .filter_map(|id| id.strip_prefix("debug:"))
            .collect::<Vec<_>>();
        ids.extend(of_studio);
        let mut created = Self {
            ids,
            of_service,
            plan,
            stores: Vec::new(),
            places: OnceLock::new(),
        };
        if created.ids.is_empty() {
            return Ok(created);
        }
        for (path, change) in prepared {
            created.add(path, Cow::Borrowed(&change.current))?;
        }
        let unprepared = |service: &&str| {
            let mut stores = created.stores.iter();
            !stores.any(|store| store.service == *service)
        };
        if created.of_service.keys().any(unprepared) {
            for (path, entry) in stores_of(desired) {
                if let SnapshotEntry::File(bytes) = entry
                    && !prepared.contains_key(path)
                {
                    let store = Cow::Owned(SettingsBytecode::decode_structure(bytes)?);
                    created.add(path, store)?;
                }
            }
        }
        Ok(created)
    }

    fn add(&mut self, path: &'p Path, store: Cow<'p, SettingsBytecode>) -> Result<()> {
        let service = settings_service_name(path, &store, &store)?;
        let instances = &store.instances;
        let created = |row: usize| self.creates(&service, &instances[row]);
        let first = (0..instances.len())
            .filter(|row| created(*row) && !instances[*row].parent_index.is_some_and(created))
            .collect::<Vec<_>>();
        if !first.is_empty() {
            self.stores.push(CreatedIn {
                path,
                service,
                store,
                first,
            });
        }
        Ok(())
    }

    fn creates(&self, service: &str, instance: &SettingsBytecodeInstance) -> bool {
        let ids = self.of_service.get(service);
        self.plan.replaced_services.contains(service) && instance.parent_index.is_some()
            || ids.is_some_and(|ids| ids.contains(instance.settings_id.as_str()))
    }

    fn sought(&self) -> SoughtStrings<'_> {
        let services = self.stores.iter().map(|store| store.service.as_str());
        let mut names = HashSet::new();
        for CreatedIn { store, first, .. } in &self.stores {
            names.extend(first.iter().map(|row| store.instances[*row].name.as_str()));
        }
        SoughtStrings::of(self.ids.iter().copied(), services, names.into_iter())
    }

    /// Nobody waits for another here: a thread of the pool that works them out
    /// can take on another store meanwhile, which asks for the same.
    fn places(&self) -> &Places {
        if let Some(places) = self.places.get() {
            return places;
        }
        let mut places = Places::default();
        for CreatedIn {
            path, store, first, ..
        } in &self.stores
        {
            let mut above = crate::project::storage::store_target(path).unwrap_or_default();
            above.pop();
            let root = store
                .instances
                .iter()
                .find(|instance| instance.parent_index.is_none());
            let root = root.map_or("", |root| root.name.as_str());
            for mut path in
                build_editor_instance_paths_for_indices(store, root, first).into_values()
            {
                path.put_below(&above);
                places.add(path);
            }
        }
        self.places.get_or_init(|| places)
    }

    /// Whether `reference` leads to one of them or into one. `stays` are the
    /// ids of a service that names its own instances by them, whatever is made
    /// again under the same ones in another.
    fn named_by(
        &self,
        reference: &Map<String, Value>,
        stays: Option<&(String, HashSet<&str>)>,
    ) -> bool {
        let service = reference
            .get("pathSegments")
            .and_then(|path| path.get(0)?.as_str());
        let stays = stays.filter(|(own, _)| service.is_none_or(|service| service == own));
        let named = ["settingsId", "instanceId", "debugId"].iter().any(|key| {
            let id = reference.get(*key).and_then(Value::as_str);
            let id = id.filter(|id| stays.is_none_or(|(_, stays)| !stays.contains(id)));
            id.is_some_and(|id| self.ids.contains(id))
        });
        named || {
            service.is_some_and(|service| self.stores.iter().any(|store| store.service == service))
                && self.places().lead(reference)
        }
    }

    fn named_in(
        &self,
        instance: &SettingsBytecodeInstance,
        stays: &(String, HashSet<&str>),
    ) -> bool {
        let mut named = false;
        for value in instance
            .properties
            .values()
            .chain(instance.attributes.values())
        {
            for_each_reference(value, &mut |reference| {
                named = named || self.named_by(reference, Some(stays))
            });
        }
        named
    }

    /// What refers to one of them in the store at `path`, read as `document`.
    fn named_in_document(&self, path: &Path, document: &SettingsBytecode) -> Result<Referring> {
        let service = settings_service_name(path, document, document)?;
        let stays = (document.instances.iter())
            .filter(|own| self.ids.contains(&*own.settings_id) && !self.creates(&service, own))
            .map(|own| own.settings_id.as_str())
            .collect();
        let stays = (service, stays);
        let named = (document.instances.par_iter())
            .filter(|instance| self.named_in(instance, &stays))
            .collect::<Vec<_>>();
        Referring::of(path, document, named.into_iter())
    }

    /// What refers to one of them out of the store at `path`, by its file.
    fn named_out_of(
        &self,
        (path, bytes): (&Path, &[u8]),
        sought: &SoughtStrings,
    ) -> Result<Option<Referring>> {
        let rows = rows_led_out(bytes, None, sought, |reference| {
            self.named_by(reference, None)
        })?;
        if rows.is_empty() {
            return Ok(None);
        }
        let store = SettingsBytecode::held_structure(bytes)?;
        let named = rows.into_iter().map(|row| &store.instances[row]);
        Referring::of(path, &store, named).map(Some)
    }
}

/// The instances of a store a push sends for what they refer to.
struct Referring {
    path: PathBuf,
    service: String,
    ids: Vec<String>,
    /// Whether the push left one of them unread, as one that differs in
    /// nothing.
    unread: bool,
}

impl Referring {
    fn of<'i>(
        path: &Path,
        store: &SettingsBytecode,
        named: impl Iterator<Item = &'i SettingsBytecodeInstance>,
    ) -> Result<Self> {
        let ids = (named.filter(|instance| instance.class_name != "PackageLink"))
            .map(|instance| instance.settings_id.clone())
            .collect();
        Ok(Self {
            path: path.to_path_buf(),
            service: settings_service_name(path, store, store)?,
            ids,
            unread: false,
        })
    }
}

fn stores_of(project: &ProjectSnapshot) -> impl Iterator<Item = (&PathBuf, &SnapshotEntry)> {
    (project.entries.iter()).filter(|(path, _)| {
        (path.file_name().and_then(|name| name.to_str())).is_some_and(is_service_settings_file_name)
    })
}

/// Has `plan` send again what refers to an instance it creates. A service
/// that is imported whole carries its references with it, the ones Studio's
/// reader leaves out included.
pub(crate) fn append_recreated_reference_pushes(
    desired: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let _span = crate::app::profile::span("references to recreated instances");
    let created = Created::of(desired, prepared, plan)?;
    if created.ids.is_empty() {
        return Ok(());
    }
    let sought = created.sought();
    let creates_in = |path: &Path| created.stores.iter().any(|store| store.path == path);
    let creates_beside = |path: &Path| created.stores.iter().any(|store| store.path != path);
    // The files are looked through together and decoded one at a time.
    let found = (stores_of(desired).collect::<Vec<_>>().into_par_iter())
        .map(|(path, entry)| {
            let SnapshotEntry::File(bytes) = entry else {
                return Ok(Vec::new());
            };
            let Some(change) = prepared.get(path) else {
                let named = match creates_in(path) {
                    true => None,
                    false => created.named_out_of((path, bytes), &sought)?,
                };
                return Ok(Vec::from_iter(named));
            };
            // What refers to an instance made again in its own store differs
            // from what Studio has, and was read.
            let mut found = vec![created.named_in_document(path, &change.current)?];
            let unread = unread_ids(&change.current).collect::<HashSet<_>>();
            if !unread.is_empty()
                && creates_beside(path)
                && let Some(mut named) = created.named_out_of((path, bytes), &sought)?
            {
                let new = |id: &str| plan.recreates(&named.service, id);
                named.unread =
                    (named.ids.iter()).any(|id| unread.contains(id.as_str()) && !new(id));
                found.push(named);
            }
            Ok(found)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut found = found.into_iter().flatten().collect::<Vec<_>>();
    let whole = stores_of(desired).filter(|(path, _)| !prepared.contains_key(*path));
    for (path, entry) in whole.filter(|(path, _)| creates_in(path)) {
        let document = settings_document(Some(entry))?;
        found.push(created.named_in_document(path, &document)?);
        drop_settings_document(document);
    }
    drop(created);
    found.retain(|named| !plan.initial_native_services.contains(&named.service));
    for Referring {
        path,
        service,
        ids,
        unread,
    } in found
    {
        if unread {
            plan.unread_referrers.insert(path.clone());
        }
        for id in ids {
            plan.changed_paths.push(path.clone());
            plan.target_settings_ids.push(format!("{service}/{id}"));
            plan.attribute_only_instances.remove(&(service.clone(), id));
        }
    }
    Ok(())
}

#[test]
fn a_push_sends_again_what_refers_to_an_instance_it_creates() -> Result<()> {
    let row = |id: &str, name: &str, class: &str, parent: Option<usize>| {
        SettingsBytecodeInstance::new(format!("debug:{id}"), name.into(), class.into(), parent)
    };
    let store = |instances: Vec<SettingsBytecodeInstance>| {
        let version = crate::settings::bytecode::SETTINGS_BINARY_VERSION;
        let store = SettingsBytecode { version, instances };
        encode_settings_bytecode(&store).map(SnapshotEntry::file)
    };
    // As a pull writes one: Studio's id of that session, and the path.
    let references = [
        ("Early", "0_7", &["ReplicatedStorage", "B"][..]),
        ("Renamed", "0_7", &["ReplicatedStorage", "Was"][..]),
        ("Reopened", "0_70", &["ReplicatedStorage", "B"][..]),
        ("Deep", "0_80", &["ReplicatedStorage", "B", "Tool"][..]),
        ("Beside", "0_9", &["ReplicatedStorage", "Other"][..]),
    ];
    let project = |with_b: bool| -> Result<ProjectSnapshot> {
        let mut storage = vec![row("0_1", "ReplicatedStorage", "ReplicatedStorage", None)];
        storage.push(row("0_9", "Other", "Folder", Some(0)));
        if with_b {
            storage.push(row("0_7", "B", "Folder", Some(0)));
            storage.push(row("0_8", "Tool", "Folder", Some(2)));
        }
        let mut server = vec![row("0_2", "ServerStorage", "ServerStorage", None)];
        for (name, debug_id, path) in references {
            let mut value = row(name, name, "ObjectValue", Some(0));
            let reference = json!({"_type": "Ref", "debugId": debug_id,
                "pathOrdinals": vec![1; path.len()], "pathSegments": path});
            value.properties.insert("Value".into(), reference);
            server.push(value);
        }
        Ok(ProjectSnapshot {
            entries: PathMap::from([
                ("instances/ReplicatedStorage.renium".into(), store(storage)?),
                ("instances/ServerStorage.renium".into(), store(server)?),
            ]),
        })
    };
    let sent = |studio: &ProjectSnapshot, files: &ProjectSnapshot| -> Result<Vec<String>> {
        let plan = super::push_plan::reconciliation_push_plan(studio, files)?;
        Ok((plan.target_settings_ids.iter())
            .filter_map(|id| Some(id.strip_prefix("ServerStorage/debug:")?.to_string()))
            .collect())
    };
    let (files, studio) = (project(true)?, project(false)?);
    assert_eq!(
        sent(&studio, &files)?,
        ["Deep", "Early", "Renamed", "Reopened"]
    );
    assert!(sent(&files, &files)?.is_empty());
    Ok(())
}

/// The stores are looked through on the shared threads, and any reference
/// there can be the first that asks for the places.
#[test]
fn places_never_wait_for_the_thread_that_reads_them() {
    let instance = |row: usize| {
        let name = if row == 0 { "Workspace" } else { "Part" };
        let parent = (row > 0).then_some(0);
        SettingsBytecodeInstance::new(row.to_string(), name.into(), name.into(), parent)
    };
    let store = SettingsBytecode {
        instances: (0..2_000).map(instance).collect(),
        ..Default::default()
    };
    let (told, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let plan = ReconcilePushPlan::default();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build();
        let pool = pool.unwrap();
        for _ in 0..200 {
            let created = Created {
                ids: HashSet::new(),
                of_service: HashMap::new(),
                plan: &plan,
                stores: vec![CreatedIn {
                    path: Path::new("instances/Workspace.renium"),
                    service: "Workspace".into(),
                    store: Cow::Borrowed(&store),
                    first: (1..2_000).collect(),
                }],
                places: OnceLock::new(),
            };
            std::thread::scope(|askers| {
                for _ in 0..8 {
                    askers.spawn(|| pool.install(|| assert!(!created.places().0.is_empty())));
                }
            });
        }
        told.send(()).unwrap();
    });
    let done = done.recv_timeout(std::time::Duration::from_secs(60));
    done.expect("the threads wait for each other");
}
