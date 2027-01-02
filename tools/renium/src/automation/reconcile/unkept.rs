//! Values of the files that Studio does not hold after a push sent them: it
//! keeps another one, or nothing can write them. The push that meets one names
//! it. From then on Studio's value stands for the one the files had, while
//! Studio does not change, so that no pull brings Studio's into the files and
//! Live Sync does not send it forever. A push that is asked for sends it again,
//! and names it again unless Studio takes it. One that the filters of the
//! project keep from Studio is known in the same way, and no push names it.

use super::common_state::PlacesTaken;
use super::*;
use crate::editor::types::PendingImportFields;
use crate::project::config::FilterRule;
use crate::rbx::encode::other_content_uri_name;
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::bytecode::property_edit::decode_for_property_edit;
use crate::settings::held::resolve;
use crate::snapshot::export::is_store_path;

/// Where a push's summary holds the writes Studio did not take, until
/// `settle`.
const NOT_TAKEN: &str = "_notTaken";

/// Where a push's summary counts the values that differ because the filters of
/// the project leave them to Studio.
pub(super) const LEFT_BY_FILTERS: &str = "leftByFilters";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Unkept {
    path_segments: Vec<String>,
    #[serde(default)]
    path_ordinals: Vec<usize>,
    /// The instance's identity, by which it is found under another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    class_name: String,
    name: String,
    #[serde(default)]
    attribute: bool,
    /// The files' value; `Null` where they have none.
    #[serde(rename = "value", default)]
    files: Value,
    /// Studio's value, once a capture has shown it; `Null` where it has none.
    #[serde(
        rename = "holds",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "shown"
    )]
    studio: Option<Value>,
    #[serde(rename = "notKept", default)]
    reason: String,
    /// Whether Studio held its own value when it was last compared.
    #[serde(default)]
    differs: bool,
    /// Whether the files had another value to send by then.
    #[serde(default)]
    edited: bool,
    /// Whether the filters of the project kept the files' value from Studio.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    filtered: bool,
    /// Whether a file beside the stores gives it, so that no store tells of it.
    #[serde(default)]
    pub(crate) described: bool,
}

fn shown<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

/// How a capture of Studio reads the values that files describing instances
/// give and Studio does not keep.
#[derive(Default)]
pub(crate) enum UnkeptValues {
    /// As the pair knows them.
    #[default]
    Unread,
    /// As the files have those the pair knows.
    Known(Known),
    /// As changes of Studio.
    Changed,
    /// As changes of Studio, which the files go over with the mapped folders
    /// that have another name there.
    Replaced,
    /// As the files have them, which were just sent: those of `sent`, and
    /// the project's own beside them. Each is `found` with its file.
    Sent {
        sent: BTreeMap<PathBuf, Option<Vec<u8>>>,
        found: Vec<(PathBuf, Unkept)>,
    },
}

impl UnkeptValues {
    pub(crate) fn sent(sent: BTreeMap<PathBuf, Option<Vec<u8>>>) -> Mutex<Self> {
        let found = Vec::new();
        Mutex::new(Self::Sent { sent, found })
    }
}

impl Unkept {
    /// The value `name` that `wanted` has and `held` has otherwise, of the
    /// instance at `path_segments` in a project with these `filters`.
    pub(crate) fn of(
        path_segments: Vec<String>,
        path_ordinals: Vec<usize>,
        (wanted, held): (&SettingsBytecodeInstance, &SettingsBytecodeInstance),
        (attribute, name): (bool, String),
        filters: &[FilterRule],
    ) -> Result<Self> {
        let field = (attribute, name.as_str());
        let filtered = kept_out::leaves_value(filters, &path_segments, [wanted, held], field)?;
        let mut unkept = Self {
            path_segments,
            path_ordinals,
            id: Some(wanted.settings_id.clone()),
            class_name: wanted.class_name.clone(),
            name,
            attribute,
            files: Value::Null,
            studio: None,
            reason: String::new(),
            differs: true,
            edited: false,
            filtered,
            described: false,
        };
        unkept.files = unkept.held(wanted);
        let kept = unkept.held(held);
        unkept.reason = match &kept {
            Value::Null => "Studio does not keep it".into(),
            kept => format!("Studio holds {}", short_reconciliation_value(Some(kept))),
        };
        unkept.studio = Some(kept);
        Ok(unkept)
    }

    /// The row of a write that a push's summary lists as not taken.
    fn of_write(row: &Value) -> Option<Self> {
        let mut unkept = Self::deserialize(row).ok()?;
        unkept.attribute = row["kind"] == "attribute";
        unkept.differs = true;
        if row["missing"] == true && row["stays"] != true {
            unkept.studio = Some(Value::Null);
        }
        if unkept.reason.is_empty() {
            unkept.reason = "scripts cannot set it".into();
        }
        Some(unkept)
    }

    fn is_field_of(&self, other: &Self) -> bool {
        let stands_there =
            self.path_segments == other.path_segments && self.path_ordinals == other.path_ordinals;
        (stands_there || self.id.is_some() && self.id == other.id)
            && self.attribute == other.attribute
            && self.name == other.name
    }

    pub(crate) fn label(&self) -> String {
        let path = self.path_segments.join(".");
        format!("{path}.{} ({})", self.name, self.reason)
    }

    fn values<'a>(&self, instance: &'a mut SettingsBytecodeInstance) -> &'a mut Map<String, Value> {
        if self.attribute {
            &mut instance.attributes
        } else {
            &mut instance.properties
        }
    }

    fn held(&self, instance: &SettingsBytecodeInstance) -> Value {
        let values = if self.attribute {
            &instance.attributes
        } else {
            &instance.properties
        };
        verify::verification_value(values, &self.name, !self.attribute)
            .map_or(Value::Null, |value| Value::clone(&resolve(value)))
    }

    fn same(&self, left: &Value, right: &Value) -> bool {
        let held = |value| Some(value).filter(|value: &&Value| !value.is_null());
        verify::verification_values_equal(
            !self.attribute,
            &self.class_name,
            &self.name,
            held(left),
            held(right),
        )
    }

    /// Gives `instance` the files' value.
    pub(crate) fn give(&self, instance: &mut SettingsBytecodeInstance) {
        self.set(instance, self.files.clone());
    }

    fn set(&self, instance: &mut SettingsBytecodeInstance, value: Value) {
        let other = other_content_uri_name(&self.class_name, &self.name);
        let values = self.values(instance);
        values.remove(other.unwrap_or(&self.name));
        if value.is_null() {
            values.remove(&self.name);
        } else {
            values.insert(self.name.clone(), value);
        }
    }

    /// The row of its identity in `document`.
    fn row_by_id(&self, document: &SettingsBytecode) -> Option<usize> {
        let id = self.id.as_ref()?;
        (document.instances.iter())
            .position(|row| row.settings_id == *id && row.class_name == self.class_name)
    }

    /// Its row in `document`, whose root is the instance at `target`.
    fn row_in(&self, document: &SettingsBytecode, target: &[String]) -> Option<usize> {
        (self.row_by_id(document)).or_else(|| self.row_at_path(document, target))
    }

    fn row_at_path(&self, document: &SettingsBytecode, target: &[String]) -> Option<usize> {
        let mut parent = None;
        let names = self.path_segments.iter().enumerate();
        for (depth, name) in names.skip(target.len() - 1) {
            let ordinal = self.path_ordinals.get(depth).copied().unwrap_or(1);
            parent = (document.instances.iter().enumerate())
                .filter(|(_, instance)| instance.parent_index == parent && instance.name == *name)
                .nth(ordinal.saturating_sub(1))
                .map(|(row, _)| row);
            parent?;
        }
        parent.filter(|row| document.instances[*row].class_name == self.class_name)
    }

    fn value_in(&self, document: &SettingsBytecode, target: &[String]) -> Option<Value> {
        let row = self.row_in(document, target)?;
        Some(self.held(&document.instances[row]))
    }

    /// Whether an answer tells of it: an edit of the files is sent first.
    pub(crate) fn is_named(&self) -> bool {
        self.differs && !self.edited && !self.filtered
    }

    fn is_stored_in(&self, target: &[String]) -> bool {
        !self.described && self.path_segments.starts_with(target)
    }

    /// The stores it is in where a folder between `target` and it has its own.
    fn stores_below(&self, target: &[String]) -> impl Iterator<Item = PathBuf> {
        (target.len() + 1..=self.path_segments.len()).map(|depth| {
            let (name, above) = self.path_segments[..depth].split_last().expect("a name");
            let folder = above
                .iter()
                .fold(PathBuf::from("instances"), |path, name| path.join(name));
            folder.join(format!("{name}.renium"))
        })
    }

    fn is_of(&self, services: &[String]) -> bool {
        (self.path_segments.first()).is_some_and(|service| services.contains(service))
    }
}

/// Reads the store at a path of a project.
type ReadStore<'a> = &'a dyn Fn(&Path) -> Result<Option<FileBytes>>;

/// The values a pair knows as not kept.
#[derive(Clone)]
pub(crate) struct Known {
    path: PathBuf,
    rows: Vec<Unkept>,
    changed: bool,
}

pub(crate) fn unkept_path(root: &Path, key: &str) -> PathBuf {
    pull_state_path(root, key)
        .with_extension("")
        .with_extension("unkept")
}

impl Known {
    pub(crate) fn read(path: PathBuf) -> Result<Self> {
        let rows = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            rows,
            changed: false,
        })
    }

    pub(crate) fn has_any_in(&self, service: &str) -> bool {
        (self.rows.iter()).any(|row| row.is_of(std::slice::from_ref(&service.to_string())))
    }

    pub(crate) fn save(&self) -> Result<()> {
        if self.changed {
            atomic_write_file(&self.path, &serde_json::to_vec(&self.rows)?)?;
        }
        Ok(())
    }

    /// Studio's copy of the store at `path` with the files' values where
    /// Studio still holds what it kept instead; `None` where that is nowhere.
    pub(crate) fn stand_in(
        &mut self,
        path: &Path,
        files: impl FnOnce() -> Result<Vec<u8>>,
        studio: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>> {
        let Some(target) = self.known_target(path) else {
            return Ok(None);
        };
        let last_sync = self.path.with_extension("pull.rmp");
        let synced = std::cell::LazyCell::new(|| {
            let bytes = types::last_synced_files(&last_sync)?.kept(path)?;
            decoded_settings_document(Some(&SnapshotEntry::file(bytes))).ok()
        });
        let (files, studio) = (files()?, studio()?);
        if files == studio {
            for row in self.rows.iter_mut().filter(|row| row.is_stored_in(&target)) {
                self.changed |= std::mem::take(&mut row.differs);
            }
            return Ok(None);
        }
        let files = decoded_settings_document(Some(&SnapshotEntry::file(files)))?;
        let mut studio = decoded_settings_document(Some(&SnapshotEntry::file(studio)))?;
        let given = self.give(&target, (&files, true), &|| synced.as_ref(), &mut studio);
        given.then(|| encode_settings_bytecode(&studio)).transpose()
    }

    /// Forgets the references that Studio holds after all, to an instance it
    /// has at another place than the files. `store` reads the store at a path
    /// from the project at `root` and from Studio.
    pub(crate) fn forget_followed(&mut self, root: &Path, store: [ReadStore<'_>; 2]) -> Result<()> {
        if !self.rows.iter().any(|row| row.files["_type"] == "Ref") {
            return Ok(());
        }
        let last = types::last_synced_files(&self.path.with_extension("pull.rmp"));
        let Some(last) = last else {
            return Ok(());
        };
        let mut apart = Vec::new();
        for path in last.hashes.keys().filter(|path| is_store_path(path)) {
            let [files, studio] = store;
            if let (Some(was), Some(is)) = (files(path)?.or_else(|| last.kept(path)), studio(path)?)
                && !same_structure_frame(&was, &is)
            {
                let [was, is] = [was, is].map(|store| SettingsBytecode::decode_structure(&store));
                apart.push((root.join(path), [was?, is?]));
            }
        }
        let places = PlacesTaken::between(apart)?;
        let count = self.rows.len();
        self.rows.retain(|row| {
            let mut there = Map::from_iter([(row.name.clone(), row.files.clone())]);
            let followed = places.name_in_values(&mut there);
            let holds = |held: &Value| followed && row.same(&there[&row.name], held);
            !row.studio.as_ref().is_some_and(holds)
        });
        self.changed |= self.rows.len() < count;
        Ok(())
    }

    /// Has these stand where the stores at `paths` have their instances now,
    /// and forgets those whose instance is gone from there. With `renamed`, a
    /// reference the files had as it was sent when they were last compared is
    /// theirs as they have it now: the sync since led it to where its target
    /// stands.
    fn follow<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a PathBuf>,
        read: impl Fn(&Path) -> Option<SnapshotEntry>,
        renamed: bool,
    ) -> Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let mut stores = Vec::new();
        for path in paths.into_iter().filter(|path| is_store_path(path)) {
            let (Some(target), Some(store)) =
                (crate::project::storage::store_target(path), read(path))
            else {
                continue;
            };
            stores.push((target, decoded_settings_document(Some(&store))?));
        }
        let mut changed = false;
        self.rows.retain_mut(|row| {
            let own = (stores.iter())
                .filter(|(target, _)| !row.described && row.path_segments.starts_with(target))
                .max_by_key(|(target, _)| target.len())
                .filter(|(target, _)| !row.stores_below(target).any(|path| read(&path).is_some()));
            let Some((target, store)) = own else {
                return true;
            };
            let by_id = (stores.iter())
                .find_map(|(target, store)| Some((target, store, row.row_by_id(store)?)));
            let found = by_id.or_else(|| Some((target, store, row.row_at_path(store, target)?)));
            let Some((target, store, place)) = found else {
                changed = true;
                return false;
            };
            let (service, above) = target.split_last().expect("a store has a target");
            let paths = crate::editor::paths::build_editor_instance_paths_for_indices(
                store,
                service,
                &[place],
            );
            if let Some(at) = paths.get(&place) {
                let id = Some(store.instances[place].settings_id.clone());
                let segments = [above, &at.path_segments].concat();
                let ordinals = [&vec![1; above.len()][..], &at.path_ordinals].concat();
                changed |= (&row.path_segments, &row.path_ordinals, &row.id)
                    != (&segments, &ordinals, &id);
                (row.path_segments, row.path_ordinals, row.id) = (segments, ordinals, id);
            }
            let value = row.held(&store.instances[place]);
            let is_reference = [&row.files, &value]
                .iter()
                .all(|side| side["_type"] == "Ref");
            if renamed && is_reference && row.is_named() && row.files != value {
                row.files = value;
                changed = true;
            }
            true
        });
        self.changed |= changed;
        Ok(())
    }

    /// What the store at `path` holds, where any of these is in it. The project
    /// file's entry of a service has that service's name and is no store.
    fn known_target(&self, path: &Path) -> Option<Vec<String>> {
        let target = crate::project::storage::store_target(path).filter(|_| is_store_path(path))?;
        let mut rows = self.rows.iter();
        (!target.is_empty() && rows.any(|row| row.is_stored_in(&target))).then_some(target)
    }

    /// Forgets the values that the store at `path` no longer has in `files` as
    /// they were sent, and those that Studio `took`: set again, such a value
    /// is an edit like any other.
    fn forget(
        &mut self,
        path: &Path,
        files: impl FnOnce() -> Option<SnapshotEntry>,
        took: impl Fn(&Unkept, &[String]) -> bool,
    ) -> Result<()> {
        let Some(target) = self.known_target(path) else {
            return Ok(());
        };
        let Some(files) = files() else {
            return Ok(());
        };
        let files = decoded_settings_document(Some(&files))?;
        let count = self.rows.len();
        self.rows.retain(|row| {
            (row.value_in(&files, &target).filter(|_| !row.described))
                .is_none_or(|value| row.same(&value, &row.files) && !took(row, &target))
        });
        self.changed |= self.rows.len() < count;
        Ok(())
    }

    /// `store`, at `target`, with what Studio `held` where it has the files'
    /// values of these; `None` where that is nowhere.
    pub(crate) fn without(
        &self,
        target: &[String],
        store: &[u8],
        held: impl Fn(&Unkept) -> Option<Value>,
    ) -> Result<Option<Vec<u8>>> {
        let (mut store, mut stored) = decode_for_property_edit(store)?;
        let rows = (self.rows.iter())
            .filter(|row| row.path_segments.starts_with(target))
            .filter_map(|row| Some((row, row.row_in(&store, target)?)))
            .collect::<Vec<_>>();
        let places = rows.iter().map(|(_, place)| *place).collect::<Vec<_>>();
        stored.materialize(&mut store, &places)?;
        let mut any = false;
        for (row, place) in rows {
            if row.same(&row.held(&store.instances[place]), &row.files)
                && let Some(held) = held(row)
            {
                row.set(&mut store.instances[place], held);
                any = true;
            }
        }
        any.then(|| stored.encode(&store)).transpose()
    }

    /// The stores of `held`, a copy of Studio that a push or a pull left with
    /// the files' values of these, as Studio holds them, and whether each of
    /// these is in one: other files may give it. `None` where a value of it is
    /// not known.
    fn as_studio_holds(
        &self,
        held: &ProjectSnapshot,
        services: &[String],
    ) -> Result<Option<(HeldEntries, bool)>> {
        let mut studio = HeldEntries::new();
        let rows = self.rows.iter().filter(|row| row.is_of(services));
        if rows.clone().any(|row| row.studio.is_none()) {
            return Ok(None);
        }
        let stored = std::cell::Cell::new(0);
        for (path, entry) in &held.entries {
            let (Some(target), SnapshotEntry::File(store)) = (self.known_target(path), entry)
            else {
                continue;
            };
            let left = self.without(&target, store, |row| {
                let held = row.studio.clone().filter(|_| row.is_of(services))?;
                stored.set(stored.get() + 1);
                Some(held)
            })?;
            studio.extend(left.map(|store| (path.clone(), Some(SnapshotEntry::file(store)))));
        }
        Ok(Some((studio, stored.get() == rows.count())))
    }

    /// The store of `service` that a sync left, as Studio took it.
    pub(crate) fn taken(files: &SyncedFiles, service: &str, store: Vec<u8>) -> Result<Vec<u8>> {
        let known = Self::read(files.unkept_path())?;
        let target = [service.to_string()];
        if !known.rows.iter().any(|row| row.is_of(&target)) {
            return Ok(store);
        }
        let taken = known.without(&target, &store, |row| row.studio.clone())?;
        Ok(taken.unwrap_or(store))
    }

    /// Forgets the values that the `stores` a sync left no longer have.
    pub(crate) fn forget_replaced(files: &SyncedFiles, stores: &[(PathBuf, String)]) -> Result<()> {
        let mut known = Self::read(files.unkept_path())?;
        let paths = stores.iter().map(|(path, _)| path);
        known.follow(
            paths,
            |path| files.kept(path).map(SnapshotEntry::file),
            false,
        )?;
        for (path, _) in stores {
            let synced = || files.kept(path).map(SnapshotEntry::file);
            known.forget(path, synced, |_, _| false)?;
        }
        known.save()
    }

    /// `stand_in` for the instance at `target` and those below it, and
    /// whether that changed `studio`. A value that the `files` changed since
    /// stands as the last sync has it, which is `synced`, and so does one whose
    /// instance they removed, renamed or moved since. The files of a store have
    /// the values of its own instances alone.
    pub(crate) fn give<'a>(
        &mut self,
        target: &[String],
        (files, is_store): (&SettingsBytecode, bool),
        synced: &dyn Fn() -> Option<&'a SettingsBytecode>,
        studio: &mut SettingsBytecode,
    ) -> bool {
        let mut given = false;
        for row in (self.rows.iter_mut())
            .filter(|row| row.path_segments.starts_with(target) && !(is_store && row.described))
        {
            let Some(place) = row.row_in(studio, target) else {
                continue;
            };
            let held = row.held(&studio.instances[place]);
            let was_sent = || {
                synced()
                    .and_then(|synced| row.value_in(synced, target))
                    .is_some_and(|was| row.same(&was, &row.files))
            };
            let is_known = (row.studio.as_ref()).is_none_or(|known| row.same(known, &held));
            let Some(wanted) = row.value_in(files, target) else {
                let was_sent = was_sent();
                if was_sent && is_known && !row.same(&row.files, &held) {
                    row.give(&mut studio.instances[place]);
                    given = true;
                }
                if was_sent || is_store {
                    self.changed |= row.differs || row.edited;
                    (row.differs, row.edited) = (false, false);
                }
                continue;
            };
            let edited = !row.same(&wanted, &row.files);
            let differs = !row.same(&wanted, &held) && is_known && (!edited || was_sent());
            let edited = differs && edited;
            self.changed |=
                (differs, edited) != (row.differs, row.edited) || differs && row.studio.is_none();
            (row.differs, row.edited) = (differs, edited);
            if differs {
                row.studio.get_or_insert(held);
                row.give(&mut studio.instances[place]);
                given = true;
            }
        }
        given
    }
}

/// The pair's file of these where a push of `services` has any to send again:
/// it compares with what Studio holds in their place then, and what differs of
/// them is found anew.
pub(super) fn before_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    (key, services): (&str, &[String]),
) -> Result<Option<PathBuf>> {
    let mut known = Known::read(unkept_path(Path::new(&context.root), key))?;
    if !known.rows.iter().any(|row| row.is_of(services)) {
        return Ok(None);
    }
    if let Some(runtime) = context.runtime_id.as_deref() {
        join_pending_targeted_baseline(bridge, runtime);
        let held = bridge.verified_full_pushes.lock_recover().remove(runtime);
        if let Some(mut held) = held
            && let Some((studio, true)) = known.as_studio_holds(&held.project, services)?
            && !studio.keys().any(|path| held.left.changed.contains(path))
        {
            held.give_studios(studio);
            (bridge.verified_full_pushes.lock_recover()).insert(runtime.to_string(), held);
        }
    }
    for row in known.rows.iter_mut().filter(|row| row.is_of(services)) {
        known.changed |= std::mem::take(&mut row.differs);
    }
    known.save()?;
    Ok(Some(known.path))
}

/// The stores of `held`, a copy of Studio that a pull left with the files'
/// values where Studio did not take them, as a capture would read them.
pub(super) fn as_captured(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &ProjectSnapshot,
) -> Result<HeldEntries> {
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let known = Known::read(unkept_path(Path::new(&context.root), &key))?;
    if known.rows.is_empty() {
        return Ok(HeldEntries::new());
    }
    let studio = known.as_studio_holds(held, &sync_services())?;
    Ok(studio.map_or_else(HeldEntries::new, |(studio, _)| studio))
}

/// Names what differs still after a push of `services`, and forgets the rest
/// once Studio has it.
pub(super) fn after_push(
    known: PathBuf,
    services: &[String],
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let mut known = Known::read(known)?;
    let differs = (known.rows.iter()).filter(|row| row.is_of(services) && row.is_named());
    crate::editor::sync::record_unsupported_properties(summary, differs.map(Unkept::label));
    let done = summary.get("ok") != Some(&Value::Bool(false))
        && summary.get("verified") != Some(&Value::Bool(false))
        && !push_applied_nothing(summary);
    if done {
        let count = known.rows.len();
        (known.rows).retain(|row| !row.is_of(services) || row.differs);
        known.changed = known.rows.len() < count;
    }
    known.save()
}

/// Gives `synced`, the stores as the last sync left them, Studio's values
/// where Studio did not take the files': there the files hold an edit still,
/// and an instance they removed, renamed or moved has none of Studio's.
pub(super) fn leave_unsent(
    files: &SyncedFiles,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    synced: &mut ProjectSnapshot,
) -> Result<()> {
    let known = Known::read(files.unkept_path())?;
    for path in differences {
        let Some(target) = known.known_target(path) else {
            continue;
        };
        let sides = [project, studio, &*synced].map(|side| side.entries.get(path));
        let [Some(wanted), Some(held), Some(SnapshotEntry::File(last))] = sides else {
            continue;
        };
        let [wanted, held] = [wanted, held].map(|side| decoded_settings_document(Some(side)));
        let (wanted, held) = (wanted?, held?);
        let left = known.without(&target, last, |row| {
            let [wanted, held] = [&wanted, &held].map(|side| row.value_in(side, &target));
            held.filter(|held| {
                (row.studio.as_ref()).is_none_or(|known| row.same(known, held))
                    && wanted.is_none_or(|wanted| !row.same(&wanted, held))
            })
        })?;
        (synced.entries).extend(left.map(|bytes| (path.clone(), SnapshotEntry::file(bytes))));
    }
    Ok(())
}

/// Has what the pair knows stand where the project at `root` has it, whose
/// stores at `paths` are as Studio is. `renamed` is for a start of Live Sync,
/// as `Known::follow` has it.
pub(crate) fn follow_unkept<'a>(
    root: &Path,
    key: &str,
    paths: impl Iterator<Item = &'a Path>,
    renamed: bool,
) -> Result<()> {
    let mut known = Known::read(unkept_path(root, key))?;
    let paths = (paths.filter(|path| is_store_path(path)))
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    if paths.iter().any(|path| known.known_target(path).is_some()) {
        let read = |path: &Path| fs::read(root.join(path)).ok().map(SnapshotEntry::file);
        known.follow(&paths, read, renamed)?;
        known.save()?;
    }
    Ok(())
}

/// What Live Sync knows after it sent `changed`: where these stand now, and
/// what Studio holds of `unproven`, whose values its answer did not prove.
pub(super) fn after_live_push(
    pair: (&BoundContext, &BridgeServer, &str),
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    sent: (&HashSet<PathBuf>, &HashSet<PathBuf>),
    summary: &mut Map<String, Value>,
) {
    if let Err(error) = read_after_live_push(pair, sides, sent, summary) {
        log_global(
            1,
            format_args!("[renium] what Studio kept was not read: {error:#}"),
        );
    }
}

fn read_after_live_push(
    (context, bridge, key): (&BoundContext, &BridgeServer, &str),
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    (changed, unproven): (&HashSet<PathBuf>, &HashSet<PathBuf>),
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let root = Path::new(&context.root);
    let mut known = Known::read(unkept_path(root, key))?;
    let read = |path: &Path| match sides.1.entries.get(path) {
        None if !changed.contains(path) => fs::read(root.join(path)).ok().map(SnapshotEntry::file),
        entry => entry.cloned(),
    };
    known.follow(changed, read, false)?;
    known.save()?;
    if unproven.is_empty() {
        return Ok(());
    }
    let services = services_for_snapshot_paths(context, unproven);
    let (stage, mut captured) =
        push_flow::capture_sent_services(context, bridge, &services, (unproven, sides.1))?;
    let unkept = verified_push(
        context,
        (bridge, &stage),
        sides,
        &mut captured,
        unproven,
        &[],
    )?;
    settle(context, bridge, summary, unkept)
}

/// Lets the values Studio did not keep stand as the files' in what was read
/// of Studio, which the files get from the `stage`.
pub(super) fn stand_in(
    root: &Path,
    key: &str,
    files: &ProjectSnapshot,
    (stage, studio): (&ExportProjectStage, &mut ProjectSnapshot),
) -> Result<()> {
    let mut known = Known::read(unkept_path(root, key))?;
    if known.rows.is_empty() {
        return Ok(());
    }
    let store = |side: &ProjectSnapshot, path: &Path| match side.entries.get(path) {
        Some(SnapshotEntry::File(store)) => Ok(Some(store.clone())),
        _ => Ok(None),
    };
    known.forget_followed(
        root,
        [&|path| store(files, path), &|path| store(studio, path)],
    )?;
    let mut stood = HashSet::new();
    for (path, held) in &mut studio.entries {
        let (Some(SnapshotEntry::File(wanted)), SnapshotEntry::File(bytes)) =
            (files.entries.get(path), &*held)
        else {
            continue;
        };
        if !is_store_path(path) {
            continue;
        }
        if let Some(bytes) = known.stand_in(path, || Ok(wanted.to_vec()), || Ok(bytes.to_vec()))? {
            *held = SnapshotEntry::file(bytes);
            stood.insert(path.clone());
        }
    }
    apply_snapshot_paths(&stage.project_root, &stood, studio)?;
    known.save()
}

/// The services in which the pair knows of values that Studio did not keep.
pub(super) fn known_services(root: &Path, key: &str) -> Result<HashSet<String>> {
    let known = Known::read(unkept_path(root, key))?;
    let services = known.rows.into_iter().map(|row| row.path_segments);
    Ok(services
        .filter_map(|path| path.into_iter().next())
        .collect())
}

/// Verifies what a push left in Studio at the paths it changed.
pub(super) fn verified_push(
    context: &BoundContext,
    (bridge, readback): (&BridgeServer, &ExportProjectStage),
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    observed: &mut ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    pending: &[PendingImportFields],
) -> Result<Vec<Unkept>> {
    let values = NewInstanceValues::of(bridge, context.runtime_id.as_deref());
    let policy = verify::Verification::of(false, pending, &values);
    let root = Path::new(&context.root);
    let mut unkept = verified(root, sides, observed, (pending, &values), |observed| {
        let prepared = &mut HashMap::new();
        verify::verify_committed_push_readback(sides.0, sides.1, observed, paths, prepared, policy)
    })?;
    unkept.extend(readback.found_unkept(paths));
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let mut known = Known::read(unkept_path(Path::new(&context.root), &key))?;
    for path in paths {
        let held = std::cell::LazyCell::new(|| {
            decoded_settings_document(observed.entries.get(path)).unwrap_or_default()
        });
        known.forget(
            path,
            || sides.1.entries.get(path).cloned(),
            |row, target| {
                !unkept.iter().any(|field| field.is_field_of(row))
                    && (row.value_in(&held, target)).is_some_and(|held| row.same(&held, &row.files))
            },
        )?;
    }
    known.save()?;
    Ok(unkept)
}

/// Verifies what a push left in Studio with `verify`. A field in which Studio
/// holds another value than was sent does not fail it: `observed` gets the
/// files' value there, and the answer names the field, unless it is `pending`.
/// Nor does a joint that Studio replaced by its own.
pub(super) fn verified(
    root: &Path,
    (before, desired): (&ProjectSnapshot, &ProjectSnapshot),
    observed: &mut ProjectSnapshot,
    (pending, values): (&[PendingImportFields], &NewInstanceValues<'_>),
    mut verify: impl FnMut(&mut ProjectSnapshot) -> Result<(Vec<PathBuf>, Option<String>)>,
) -> Result<Vec<Unkept>> {
    let (mut mismatches, mut details) = verify(observed)?;
    let mut unkept = Vec::new();
    let mut given = false;
    let filters = match mismatches.is_empty() {
        true => None,
        false => crate::editor::sync::files_to_studio_filter_rules(root)?,
    };
    let filters = filters.unwrap_or_default();
    for path in mismatches.iter().filter(|path| is_store_path(path)) {
        let known = (pending, values, &*filters);
        if let Some(found) = take((before, desired), observed, path, known)? {
            given = true;
            unkept.extend(found);
        }
    }
    if given {
        (mismatches, details) = verify(observed)?;
    }
    if mismatches.is_empty() {
        return Ok(unkept);
    }
    Err(retention_failure(
        "pushed project changes",
        &mismatches,
        details.as_deref(),
    ))
}

fn take(
    (before, desired): (&ProjectSnapshot, &ProjectSnapshot),
    observed: &mut ProjectSnapshot,
    path: &Path,
    (pending, values, filters): (
        &[PendingImportFields],
        &NewInstanceValues<'_>,
        &[FilterRule],
    ),
) -> Result<Option<Vec<Unkept>>> {
    let (Some(wanted), Some(held)) = (desired.entries.get(path), observed.entries.get(path)) else {
        return Ok(None);
    };
    let desired = settings_document(Some(wanted))?;
    let mut held = settings_document(Some(held))?;
    let mut before = settings_document(before.entries.get(path))?;
    if !align_settings_ids_to_reference(&desired, &mut held)
        || !before.instances.is_empty() && !align_settings_ids_to_reference(&desired, &mut before)
    {
        return Ok(None);
    }
    let replaced = pairing::give_joints_studio_replaced(&desired, &mut held);
    let mut read = held.clone();
    verify::mask_reported_pending_fields(path, &desired, &mut read, pending)?;
    let mut above = crate::project::storage::store_target(path).unwrap_or_default();
    let root = above.pop().unwrap_or_default();
    let paths = crate::editor::paths::build_editor_instance_paths(&desired, &root);
    let places = |document: &SettingsBytecode| {
        (document.instances.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.clone(), row))
            .collect::<HashMap<_, _>>()
    };
    let (was_at, held_at) = (places(&before), places(&held));
    let mut unkept = Vec::new();
    for (row, instance) in desired.instances.iter().enumerate() {
        let (Some(&place), Some(at)) = (held_at.get(&instance.settings_id), &paths[row]) else {
            continue;
        };
        if held.instances[place].class_name != instance.class_name
            || instance.class_name == "PackageLink"
            || is_reconciliation_protected_workspace_camera(&held, place)
        {
            continue;
        }
        let was = (was_at.get(&instance.settings_id)).map(|row| &before.instances[*row]);
        let unlike =
            |held: &SettingsBytecode| verify::unlike_fields(was, instance, &held.instances[place]);
        if unlike(&read).is_empty() {
            continue;
        }
        for (attribute, name) in values.with_left_out((&desired, row), (&mut read, place), unlike) {
            let field = Unkept::of(
                [above.as_slice(), &at.path_segments].concat(),
                [&vec![1; above.len()][..], &at.path_ordinals].concat(),
                (instance, &read.instances[place]),
                (attribute, name),
                filters,
            )?;
            field.give(&mut held.instances[place]);
            unkept.push(field);
        }
    }
    if unkept.is_empty() && !replaced {
        return Ok(None);
    }
    let bytes = encode_settings_bytecode(&held)?;
    observed
        .entries
        .insert(path.to_path_buf(), SnapshotEntry::file(bytes));
    Ok(Some(unkept))
}

/// Notes in a push's summary the writes Studio did not take, each given as
/// the push sent it, and names them.
pub(crate) fn note_not_taken(summary: &mut Map<String, Value>, writes: Vec<Value>) {
    if writes.is_empty() {
        return;
    }
    let named = writes.iter().filter_map(Unkept::of_write);
    crate::editor::sync::record_unsupported_properties(summary, named.map(|row| row.label()));
    let noted = summary.entry(NOT_TAKEN).or_insert_with(|| json!([]));
    if let Some(noted) = noted.as_array_mut() {
        noted.extend(writes);
    }
}

/// Whether a push left nothing unwritten but references whose target Studio
/// lacks: those are empty there.
pub(super) fn lacks_targets_alone(summary: &Map<String, Value>) -> bool {
    let count = |key: &str| {
        summary
            .get(key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let noted = summary.get(NOT_TAKEN).and_then(Value::as_array);
    let missing = (noted.into_iter().flatten()).filter(|row| row["missing"] == true);
    count("unsupportedProperties") == missing.count() && !summary.contains_key(LEFT_BY_FILTERS)
}

/// Remembers what a push could not make Studio hold, and names what its
/// summary does not name yet.
pub(crate) fn settle(
    context: &BoundContext,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    unkept: Vec<Unkept>,
) -> Result<()> {
    let not_taken = summary.remove(NOT_TAKEN);
    let mut fields = (not_taken.as_ref().and_then(Value::as_array))
        .into_iter()
        .flatten()
        .filter_map(Unkept::of_write)
        .collect::<Vec<_>>();
    for field in &mut fields {
        if let Some(read) = unkept.iter().find(|read| read.is_field_of(field)) {
            field.studio.clone_from(&read.studio);
            field.described = read.described;
        }
    }
    let found = (unkept.into_iter())
        .filter(|field| !fields.iter().any(|known| known.is_field_of(field)))
        .collect::<Vec<_>>();
    let (named, left) = found
        .iter()
        .partition::<Vec<_>, _>(|field| field.is_named());
    crate::editor::sync::record_unsupported_properties(
        summary,
        named.into_iter().map(Unkept::label),
    );
    if !left.is_empty() {
        summary.insert(LEFT_BY_FILTERS.into(), json!(left.len()));
    }
    fields.extend(found);
    if fields.is_empty() {
        return Ok(());
    }
    let identity = PairIdentity::from_context(context, bridge)?;
    let mut known = Known::read(unkept_path(Path::new(&context.root), &identity.pair_key()))?;
    (known.rows).retain(|row| !fields.iter().any(|field| field.is_field_of(row)));
    known.rows.extend(fields);
    known.changed = true;
    known.save()
}

/// What a session says of the files' values that Studio does not hold.
pub(crate) fn unkept_note(root: &Path, key: &str) -> Result<Option<String>> {
    let known = Known::read(unkept_path(root, key))?;
    let named = (known.rows.iter().filter(|row| row.is_named()))
        .map(Unkept::label)
        .collect::<Vec<_>>();
    Ok((!named.is_empty()).then(|| {
        format!(
            "Studio does not hold these values; the files keep them, and everything else is synced: {}. `rbx ps` sends them again.",
            named.join(", ")
        )
    }))
}
