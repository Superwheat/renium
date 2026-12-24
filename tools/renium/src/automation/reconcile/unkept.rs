//! Values of the files that Studio does not hold after a push sent them: it
//! keeps another one, or nothing can write them. The push that meets one names
//! it. From then on Studio's value stands for the files' while neither side
//! changes, so that nothing sends it again or brings it into the files.

use super::*;
use crate::editor::types::PendingImportFields;
use crate::rbx::encode::other_content_uri_name;
use crate::settings::held::resolve;
use crate::snapshot::export::is_store_path;

/// Where a push's summary holds the writes Studio did not take, until
/// `settle`.
const NOT_TAKEN: &str = "_notTaken";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Unkept {
    path_segments: Vec<String>,
    #[serde(default)]
    path_ordinals: Vec<usize>,
    class_name: String,
    name: String,
    #[serde(default)]
    attribute: bool,
    /// The files' value; `Null` where they have none.
    #[serde(rename = "value", default)]
    files: Value,
    /// Studio's value, once a capture has shown it.
    #[serde(default)]
    studio: Option<Value>,
    #[serde(rename = "notKept", default)]
    reason: String,
}

impl Unkept {
    /// The row of a write that a push's summary lists as not taken.
    fn of_write(row: &Value) -> Option<Self> {
        let mut unkept = Self::deserialize(row).ok()?;
        unkept.attribute = row["kind"] == "attribute";
        if unkept.reason.is_empty() {
            unkept.reason = "scripts cannot set it".into();
        }
        Some(unkept)
    }

    fn is_field_of(&self, other: &Self) -> bool {
        self.path_segments == other.path_segments
            && self.path_ordinals == other.path_ordinals
            && self.attribute == other.attribute
            && self.name == other.name
    }

    fn label(&self) -> String {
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

    fn held(&self, document: &mut SettingsBytecode, row: usize) -> Value {
        let values = self.values(&mut document.instances[row]);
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

    fn put(&self, document: &mut SettingsBytecode, row: usize, value: Value) {
        let other = other_content_uri_name(&self.class_name, &self.name);
        let values = self.values(&mut document.instances[row]);
        values.remove(other.unwrap_or(&self.name));
        if value.is_null() {
            values.remove(&self.name);
        } else {
            values.insert(self.name.clone(), value);
        }
    }

    /// Its row in `document`, whose root is the instance at `target`.
    fn row_in(&self, document: &SettingsBytecode, target: &[String]) -> Option<usize> {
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
}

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
        let target = crate::project::storage::store_target(path).unwrap_or_default();
        let mut rows = (self.rows.iter_mut())
            .filter(|row| !target.is_empty() && row.path_segments.starts_with(&target))
            .peekable();
        if rows.peek().is_none() {
            return Ok(None);
        }
        let mut files = decoded_settings_document(Some(&SnapshotEntry::File(files()?)))?;
        let mut studio = decoded_settings_document(Some(&SnapshotEntry::File(studio()?)))?;
        let mut given = false;
        for row in rows {
            let (Some(wanted), Some(place)) =
                (row.row_in(&files, &target), row.row_in(&studio, &target))
            else {
                continue;
            };
            let (wanted, held) = (row.held(&mut files, wanted), row.held(&mut studio, place));
            if !row.same(&wanted, &row.files) || row.same(&wanted, &held) {
                continue;
            }
            let known = row.studio.get_or_insert_with(|| {
                self.changed = true;
                held.clone()
            });
            let known = known.clone();
            if row.same(&known, &held) {
                row.put(&mut studio, place, wanted);
                given = true;
            }
        }
        given.then(|| encode_settings_bytecode(&studio)).transpose()
    }
}

/// Lets the values Studio did not keep stand as the files' in what was read
/// of Studio.
pub(super) fn stand_in(
    root: &Path,
    key: &str,
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    let mut known = Known::read(unkept_path(root, key))?;
    if known.rows.is_empty() {
        return Ok(());
    }
    for (path, held) in &mut studio.entries {
        let (Some(SnapshotEntry::File(wanted)), SnapshotEntry::File(bytes)) =
            (files.entries.get(path), &*held)
        else {
            continue;
        };
        if !is_store_path(path) || wanted == bytes {
            continue;
        }
        if let Some(bytes) = known.stand_in(path, || Ok(wanted.clone()), || Ok(bytes.clone()))? {
            *held = SnapshotEntry::File(bytes);
        }
    }
    known.save()
}

/// `stand_in` for a push, unless it `sends_all` that differs or nothing does.
pub(super) fn stand_in_for_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    sends_all: bool,
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    if sends_all {
        return Ok(());
    }
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    stand_in(Path::new(&context.root), &key, files, studio)
}

/// Verifies what a push left in Studio at the paths it changed.
pub(super) fn verified_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    observed: &mut ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    pending: &[PendingImportFields],
) -> Result<Vec<Unkept>> {
    let values = NewInstanceValues::of(bridge, context.runtime_id.as_deref());
    let policy = verify::Verification::of(false, pending, &values);
    verified(sides, observed, (pending, &values), |observed| {
        let prepared = &mut HashMap::new();
        verify::verify_committed_push_readback(sides.0, sides.1, observed, paths, prepared, policy)
    })
}

/// Verifies what a push left in Studio with `verify`. A field in which Studio
/// holds another value than was sent does not fail it: `observed` gets the
/// files' value there, and the answer names the field, unless it is `pending`.
pub(super) fn verified(
    (before, desired): (&ProjectSnapshot, &ProjectSnapshot),
    observed: &mut ProjectSnapshot,
    (pending, values): (&[PendingImportFields], &NewInstanceValues<'_>),
    mut verify: impl FnMut(&mut ProjectSnapshot) -> Result<(Vec<PathBuf>, Option<String>)>,
) -> Result<Vec<Unkept>> {
    let (mut mismatches, mut details) = verify(observed)?;
    let mut unkept = Vec::new();
    for path in mismatches.iter().filter(|path| is_store_path(path)) {
        unkept.extend(take((before, desired), observed, path, (pending, values))?);
    }
    if !unkept.is_empty() {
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
    (pending, values): (&[PendingImportFields], &NewInstanceValues<'_>),
) -> Result<Vec<Unkept>> {
    let (Some(wanted), Some(held)) = (desired.entries.get(path), observed.entries.get(path)) else {
        return Ok(Vec::new());
    };
    let desired = settings_document(Some(wanted))?;
    let mut held = settings_document(Some(held))?;
    let mut before = settings_document(before.entries.get(path))?;
    if !align_settings_ids_to_reference(&desired, &mut held)
        || !before.instances.is_empty() && !align_settings_ids_to_reference(&desired, &mut before)
    {
        return Ok(Vec::new());
    }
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
            let mut field = Unkept {
                path_segments: [above.as_slice(), &at.path_segments].concat(),
                path_ordinals: [&vec![1; above.len()][..], &at.path_ordinals].concat(),
                class_name: instance.class_name.clone(),
                name,
                attribute,
                files: Value::Null,
                studio: None,
                reason: String::new(),
            };
            let stated = field.values(&mut instance.clone()).clone();
            field.files = verify::verification_value(&stated, &field.name, !attribute)
                .map_or(Value::Null, |value| Value::clone(&resolve(value)));
            let kept = field.held(&mut read, place);
            field.reason = match &kept {
                Value::Null => "Studio does not keep it".into(),
                kept => format!("Studio holds {}", short_reconciliation_value(Some(kept))),
            };
            field.studio = Some(kept);
            field.put(&mut held, place, field.files.clone());
            unkept.push(field);
        }
    }
    if !unkept.is_empty() {
        let bytes = encode_settings_bytecode(&held)?;
        observed
            .entries
            .insert(path.to_path_buf(), SnapshotEntry::File(bytes));
    }
    Ok(unkept)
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
    let found = (unkept.into_iter())
        .filter(|field| !fields.iter().any(|known| known.is_field_of(field)))
        .collect::<Vec<_>>();
    crate::editor::sync::record_unsupported_properties(summary, found.iter().map(Unkept::label));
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

/// What a session says of the values its pushes could not make Studio hold.
pub(crate) fn unkept_note(summary: &Map<String, Value>) -> Option<String> {
    let named = (summary.get("unsupportedProperties")?.as_array()?.iter())
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| {
        format!(
            "Studio does not hold these values; the files keep them, and everything else is synced: {}.",
            named.join(", ")
        )
    })
}
