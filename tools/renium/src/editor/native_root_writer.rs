//! The queued native-root writes of one push request: one lookup of their
//! targets, and one plugin fence and engine task for many of them.
use super::*;
use crate::app::output::log_global;
use crate::app::timing::log_timing;
use crate::automation::property_access::property_text_matches;
use crate::editor::types::EditorPropertyChange;
use crate::settings::equivalence::SavedFieldDifference;
use crate::snapshot::export::fetch_text_chunks;
use crate::studio::automation::property_access::saved_field_text;
use crate::studio::bridge::{BridgeTarget, DEFAULT_EXPORT_CHUNK_SIZE};
use crate::studio::native::field_batch::{
    NATIVE_LIMIT, NativeField, NativeFieldValue, NativePropertyPath,
};
use serde_json::json;
use std::time::{Duration, Instant};

// The plugin's rollback fence around native writes (BridgeEditorSync
// NATIVE_WRITE_SECONDS), less the time its expiry callback needs.
const NATIVE_WRITE_FENCE: Duration = NATIVE_LIMIT;
/// The plugin expects the changes of all writes of a fence in one frame.
const WRITES_PER_FENCE: usize = 5_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MovedTarget {
    index: usize,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
}

struct Writer<'a> {
    bridge: &'a BridgeServer,
    transaction_id: &'a str,
    runtime_id: String,
    pid: u32,
    title: String,
    /// What the writes give for the mesh of each part.
    meshes: HashMap<MeshTarget<'a>, GivenMesh<'a>>,
    /// Whether one fence takes many writes; the plugin of an older Renium
    /// has a request for each.
    many: bool,
}

type MeshTarget<'a> = (&'a [String], &'a [usize]);

#[derive(Default)]
struct GivenMesh<'a> {
    has_size: bool,
    fidelity: Option<&'a str>,
}

fn mesh_target(write: &RootWrite) -> MeshTarget<'_> {
    (&write.path_segments, &write.path_ordinals)
}

/// What came of the writes of one fence.
struct Fenced {
    /// How many of them, from the first, are done.
    done: usize,
    /// The indices of those that changed something.
    changed: Vec<usize>,
    terrain: Option<String>,
}

/// Writes all of `writes` with their `texts` and gives the grids Terrain held
/// when the plugin was asked for them.
pub(super) fn apply(
    bridge: &BridgeServer,
    transaction_id: &str,
    writes: &[RootWrite],
    texts: &[String],
    known_before_terrain: Option<&[u8]>,
) -> Result<Option<Value>> {
    let (runtime_id, pid, title) = access::studio(bridge, None)?;
    let mut meshes = HashMap::<_, GivenMesh<'_>>::new();
    for (write, text) in writes.iter().zip(texts) {
        match write.name.as_str() {
            "MeshSize" => meshes.entry(mesh_target(write)).or_default().has_size = true,
            "CollisionFidelity" => {
                meshes.entry(mesh_target(write)).or_default().fidelity = Some(text);
            }
            _ => {}
        }
    }
    let writer = Writer {
        bridge,
        transaction_id,
        runtime_id,
        pid,
        title,
        meshes,
        many: bridge.takes_many_at_once(),
    };
    let voxels = |write: &RootWrite| write.class_name == "Terrain" && write.name == "SmoothGrid";
    let held = match known_before_terrain {
        None if writes.iter().any(voxels) => writer.held_terrain()?,
        _ => None,
    };
    let (before, held_smooth) = held.unzip();
    let held_smooth = held_smooth.flatten();
    let known_before_terrain = known_before_terrain.or(held_smooth.as_deref());
    let moved = writer.moved_targets(writes)?;
    let path = |write: &RootWrite| match moved.get(&write.index) {
        Some(moved) => (moved.path_segments.clone(), moved.path_ordinals.clone()),
        None => (write.path_segments.clone(), write.path_ordinals.clone()),
    };
    let fields = (writes.iter().zip(texts))
        .filter(|(write, _)| !voxels(write))
        .collect::<Vec<_>>();
    if !fields.is_empty() {
        let paths = (fields.iter().map(|(write, _)| path(write))).collect::<Vec<_>>();
        let paths = paths
            .iter()
            .map(|(segments, ordinals)| NativePropertyPath { segments, ordinals });
        let mut batch = access::Batch::new(writer.pid, &writer.title, &paths.collect::<Vec<_>>())?;
        // A mesh is loaded for its new id before its size and fidelity are set.
        let (meshes, others): (Vec<_>, Vec<_>) = (fields.iter().enumerate())
            .map(|(target, (write, text))| (target, *write, text.as_str()))
            .partition(|(_, write, _)| write.native_name() == "MeshId");
        writer.set(&mut batch, &meshes)?;
        writer.set(&mut batch, &others)?;
    }
    for write in writes.iter().filter(|write| voxels(write)) {
        let (segments, ordinals) = path(write);
        writer.set_terrain(write, &segments, &ordinals, known_before_terrain)?;
    }
    Ok(before)
}

impl Writer<'_> {
    fn state(&self, mut params: Value, timeout: u64) -> Result<Value> {
        params["transactionId"] = json!(self.transaction_id);
        self.bridge.call_for_runtime_with_timeout(
            "getEditorTransactionState",
            params,
            BridgeTarget::Edit,
            &self.runtime_id,
            Some(Duration::from_secs(timeout)),
        )
    }

    /// The grids Terrain has in Studio, which a write of them compares with
    /// those the transaction began with.
    fn held_terrain(&self) -> Result<Option<(Value, Option<Vec<u8>>)>> {
        let state = self.state(json!({"captureTerrainPayload": true}), 30)?;
        if state["terrainPayloadHeld"] != true {
            let payload = state["terrainPayload"].as_str();
            return payload.map(decode_before_terrain_grids).transpose();
        }
        let (payload, _) = fetch_text_chunks(DEFAULT_EXPORT_CHUNK_SIZE, |start, max_len| {
            self.bridge.call_chunk_for_runtime(
                "getEditorTransactionState",
                json!({"transactionId": self.transaction_id, "terrainPayloadStart": start, "maxLen": max_len}),
                BridgeTarget::Edit,
                &self.runtime_id,
            )
        })?;
        decode_before_terrain_grids(&payload).map(Some)
    }

    /// The writes whose targets have another path than they were queued with.
    fn moved_targets(&self, writes: &[RootWrite]) -> Result<HashMap<usize, MovedTarget>> {
        let indices = writes.iter().map(|write| write.index).collect::<Vec<_>>();
        let state = self.state(json!({"describeNativeRootWrites": indices}), 30)?;
        let targets: Vec<MovedTarget> = serde_json::from_value(state["nativeRootTargets"].clone())
            .context("Studio did not return the native write targets")?;
        Ok((targets.into_iter().map(|target| (target.index, target))).collect())
    }

    /// Runs `work` while the plugin keeps rollback away and expects the
    /// changes of the writes `indices`. Gives what the plugin says after it.
    fn fenced(
        &self,
        indices: &[usize],
        work: impl FnOnce(&Value, &str, Instant) -> Result<Fenced>,
    ) -> Result<(Fenced, Vec<usize>)> {
        let (begin, named, begins) = match self.many {
            true => {
                let begin = json!({"nativeRootWrites": indices});
                (begin, "nativeRootWrites", json!(indices.len()))
            }
            false => {
                let begin = json!({"nativeRootWrite": indices[0]});
                (begin, "nativeRootWrite", json!(indices[0]))
            }
        };
        let begun = self.state(begin, 10);
        let deadline = Instant::now() + NATIVE_WRITE_FENCE;
        let result = begun.and_then(|begun| {
            ensure!(
                begun[named] == begins,
                "Studio did not prepare the native root writes"
            );
            let token = (begun["historyRecording"].as_str())
                .context("Studio omitted the native write recording")?;
            work(&begun, token, deadline)
        });
        let (done, changed, terrain) = match &result {
            Ok(fenced) => (fenced.done, &fenced.changed[..], fenced.terrain.as_deref()),
            Err(_) => (0, indices, None),
        };
        // Release the plugin's operation fence even after a failed read/write, or
        // when the answer that it began was lost. If the daemon dies, the bounded
        // plugin fence expires and cancels the recording.
        let mut finish = match self.many {
            true => json!({
                "nativeRootWrites": &indices[..done], "finishNativeRootWrites": true,
                "nativeRootChanged": changed,
            }),
            false => json!({
                "nativeRootWrite": indices[0], "finishNativeRootWrite": true,
                "nativeRootChanged": !changed.is_empty(),
            }),
        };
        finish["nativeTerrainBaseline"] = json!(terrain);
        let finished = self.state(finish, 10);
        let (fenced, uncooked) = (result?, finished?["needsMeshCook"].take());
        let uncooked = match uncooked {
            Value::Bool(needed) => indices.iter().copied().filter(|_| needed).collect(),
            Value::Null => Vec::new(),
            indices => serde_json::from_value(indices).context("Studio named no meshes to load")?,
        };
        Ok((fenced, uncooked))
    }

    fn set(
        &self,
        batch: &mut access::Batch,
        mut writes: &[(usize, &RootWrite, &str)],
    ) -> Result<()> {
        while !writes.is_empty() {
            let started = Instant::now();
            let most = if self.many { WRITES_PER_FENCE } else { 1 };
            let next = &writes[..writes.len().min(most)];
            let indices = next.iter().map(|(_, write, _)| write.index);
            let indices = indices.collect::<Vec<_>>();
            let fields = next.iter().map(|(target, write, text)| NativeField {
                target: *target,
                class: &write.class_name,
                property: write.native_name(),
                text: Some(text),
            });
            let fields = fields.collect::<Vec<_>>();
            let (fenced, uncooked) = self.fenced(&indices, |_, token, deadline| {
                let (done, changed) =
                    set_fields(batch, &fields, Some(token), deadline, &mut refuse(&fields))?;
                Ok(Fenced {
                    done,
                    changed: changed.into_iter().map(|at| indices[at]).collect(),
                    terrain: None,
                })
            })?;
            log_global(
                5,
                format_args!(
                    "[renium] native root writes: {} of {} done, {} changed, {:.1} ms",
                    fenced.done,
                    writes.len(),
                    fenced.changed.len(),
                    started.elapsed().as_secs_f64() * 1000.0,
                ),
            );
            let has_size =
                |write| (self.meshes.get(&mesh_target(write))).is_some_and(|mesh| mesh.has_size);
            let meshes = next[..fenced.done].iter().filter(|(_, write, _)| {
                uncooked.contains(&write.index)
                    || self.many && write.native_name() == "MeshId" && !has_size(write)
            });
            self.cook(&meshes.collect::<Vec<_>>())?;
            writes = &writes[fenced.done..];
        }
        Ok(())
    }

    /// A natively written MeshId skips the engine's mesh load; Studio loads the
    /// assets and applies them so the parts stop rendering at their native scale.
    fn cook(&self, meshes: &[&(usize, &RootWrite, &str)]) -> Result<()> {
        let Some((_, first, _)) = meshes.first() else {
            return Ok(());
        };
        let loads = meshes.iter().map(|(_, write, _)| {
            let given = self.meshes.get(&mesh_target(write));
            json!({"index": write.index, "fidelity": given.and_then(|given| given.fidelity)})
        });
        let failed = if self.many {
            let loads = loads.collect::<Vec<_>>();
            let mut loaded = self.state(json!({"loadMeshes": loads}), 90)?;
            serde_json::from_value::<Vec<Value>>(loaded["failedMeshes"].take())
                .context("Studio did not say which meshes it loaded")?
        } else {
            let cook = json!({"nativeRootWrite": first.index, "cookNativeRootWrite": true});
            let cooked = self.state(cook, 90)?;
            let failed = json!({"index": first.index, "error": cooked["cookError"]});
            Vec::from_iter((cooked["cooked"] != true).then_some(failed))
        };
        if let Some(failed) = failed.first() {
            let mesh = (meshes.iter()).find(|(_, write, _)| failed["index"] == write.index);
            let (_, write, text) = mesh.context("Studio named a mesh that was not written")?;
            bail!(
                "Studio could not load the mesh {text} for {}, which would leave it rendered at the asset's native size: {}",
                write.path_segments.join("."),
                failed["error"].as_str().unwrap_or("unknown error")
            );
        }
        Ok(())
    }

    fn set_terrain(
        &self,
        write: &RootWrite,
        segments: &[String],
        ordinals: &[usize],
        known_before: Option<&[u8]>,
    ) -> Result<()> {
        let grid = |name: &str| (write.value.get(name)).map(decode_terrain_grid_value);
        let smooth = grid("SmoothGrid").transpose()?;
        // Beside new voxels an empty cache means that Studio builds its own.
        let physics = grid("PhysicsGrid").transpose()?;
        let physics = physics.filter(|grid| smooth.is_none() || !grid.is_empty());
        ensure!(
            smooth.is_some() || physics.is_some(),
            "Terrain transfer has no grids"
        );
        let mut terrain = access::prepare_terrain(self.pid, &self.title, segments, ordinals)?;
        self.fenced(&[write.index], |begun, token, _| {
            access::register_history(self.pid, &self.title, token)?;
            terrain.expect(
                begun["terrainBaseline"]
                    .as_str()
                    .context("Studio omitted the Terrain baseline")?,
            )?;
            let removed = match (known_before, &smooth) {
                (Some(before), Some(target)) => removed_smooth_grid_chunks(before, target)
                    .ok()
                    .filter(|chunks| !chunks.is_empty() && chunks.len() <= 64),
                _ => None,
            };
            let changed = if let Some(chunks) = removed {
                terrain.lock_baseline(token)?;
                let clear = json!({"nativeRootWrite": write.index, "clearTerrainChunks": chunks});
                let _ = self.state(clear, 30);
                terrain.write_after_clear(token, smooth.as_deref(), physics.as_deref())?
            } else {
                terrain.write(token, smooth.as_deref(), physics.as_deref())?
            };
            Ok(Fenced {
                done: 1,
                changed: changed.then_some(write.index).into_iter().collect(),
                terrain: Some(terrain.fingerprint()),
            })
        })?;
        Ok(())
    }
}

/// Fails the writes of `fields` with the first one that fails.
fn refuse<'a>(
    fields: &'a [NativeField<'_>],
) -> impl FnMut(usize, anyhow::Error) -> Result<()> + 'a {
    |at, error| {
        let named = format!(
            "Could not write {}.{}",
            fields[at].class, fields[at].property
        );
        Err(error.context(named))
    }
}

/// How long a saved field may hold something else after its setter. Meshes, which
/// settle for longer, are set in a recording, and what Studio refuses would hold
/// up each push.
const SAVED_FIELD_SETTLES: Duration = Duration::from_secs(1);

/// Sets as many of the first `fields` as the first half of the fence has time
/// for, and reads back until each holds its text. Gives how many these are,
/// and the places of those that held something else; `failed` is given that of
/// each one that is not set. Once `recording` is cancelled, Studio sets them
/// back.
fn set_fields(
    batch: &mut access::Batch,
    fields: &[NativeField<'_>],
    recording: Option<&str>,
    deadline: Instant,
    failed: &mut dyn FnMut(usize, anyhow::Error) -> Result<()>,
) -> Result<(usize, Vec<usize>)> {
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let holds = |at: usize, value: &NativeFieldValue| {
        let (class, name) = (fields[at].class, fields[at].property);
        property_text_matches(
            class,
            name,
            fields[at].text.unwrap_or_default(),
            &value.text,
        )
    };
    ensure!(
        remaining() >= Duration::from_millis(500),
        "Studio was too busy to start the native writes inside their fence"
    );
    let (mut done, mut open, mut changed) = (0, Vec::<(usize, String)>::new(), Vec::new());
    while done < fields.len() && (done == 0 || remaining() > NATIVE_WRITE_FENCE / 2) {
        for value in batch.run(&fields[done..], recording, remaining())? {
            match value {
                Ok(value) if value.set => {
                    if !holds(done, &value) {
                        changed.push(done);
                    }
                    open.push((done, value.text));
                }
                Ok(_) => {}
                Err(error) => failed(done, error)?,
            }
            done += 1;
        }
    }
    let (set, mut unread) = (Instant::now(), open.len());
    let mut pause = Duration::ZERO;
    while !open.is_empty() {
        // Some engine setters (mesh collision cooking, for example) finish on
        // another task. Never repeat the mutation or block Studio's queue while
        // waiting for it. A setter acknowledgement alone is not success.
        let refused = recording.is_none() && unread == 0 && set.elapsed() > SAVED_FIELD_SETTLES;
        if refused || remaining() <= pause {
            for (at, held) in open {
                let held = anyhow::anyhow!("Studio took the write but holds {held:.80}");
                failed(at, held)?;
            }
            break;
        }
        std::thread::sleep(pause);
        let reads = open.iter().map(|(at, _)| NativeField {
            text: None,
            ..fields[*at]
        });
        let values = batch.run(&reads.collect::<Vec<_>>(), None, remaining())?;
        let read = values.len();
        unread = unread.saturating_sub(read);
        let mut left = Vec::new();
        for ((at, _), value) in open.iter().zip(values) {
            match value {
                Ok(value) if !holds(*at, &value) => left.push((*at, value.text)),
                Ok(_) => {}
                Err(error) => failed(*at, error)?,
            }
        }
        pause = match left.len() < read {
            true => Duration::ZERO,
            false => (pause * 2).clamp(Duration::from_millis(1), Duration::from_millis(8)),
        };
        // What still settles is asked for again after the rest.
        open.drain(..read);
        open.append(&mut left);
    }
    Ok((done, changed))
}

/// `set_fields` for all of `fields`, in as many fences as they take.
fn set_all(
    batch: &mut access::Batch,
    fields: &[NativeField<'_>],
    recording: Option<&str>,
    mut failed: impl FnMut(usize, anyhow::Error) -> Result<()>,
) -> Result<Vec<usize>> {
    let (mut first, mut all_changed) = (0, Vec::new());
    while first < fields.len() {
        let deadline = Instant::now() + NATIVE_WRITE_FENCE;
        let mut failed = |at: usize, error| failed(first + at, error);
        let (done, changed) =
            set_fields(batch, &fields[first..], recording, deadline, &mut failed)?;
        all_changed.extend(changed.into_iter().map(|at| first + at));
        first += done;
    }
    Ok(all_changed)
}

/// Sets `fields` of the instances at `paths` in Studio, without the plugin.
/// Once `recording` is cancelled, Studio sets back what they held.
pub(in crate::editor) fn set_native_fields(
    bridge: &BridgeServer,
    paths: &[NativePropertyPath<'_>],
    fields: &[NativeField<'_>],
    recording: Option<&str>,
) -> Result<()> {
    let (_, pid, title) = access::studio(bridge, None)?;
    let mut batch = access::Batch::new(pid, &title, paths)?;
    set_all(&mut batch, fields, recording, refuse(fields)).map(|_| ())
}

/// Sets each of `fields`, which the plugin cannot, in the Studio at `runtime`,
/// and gives of each whether it held something else.
pub(in crate::editor) fn write_saved_fields(
    bridge: &BridgeServer,
    runtime: &str,
    fields: &[&SavedFieldDifference],
) -> Result<Vec<Result<bool>>> {
    let (mut results, mut texts) = (Vec::with_capacity(fields.len()), Vec::new());
    for (target, field) in fields.iter().enumerate() {
        let text = saved_field_text(&field.value, &field.class_name, &field.property);
        results.push(text.map(|text| texts.push((target, text))).map(|()| false));
    }
    if texts.is_empty() {
        return Ok(results);
    }
    let started = Instant::now();
    let (_, pid, title) = access::studio(bridge, Some(runtime))?;
    let paths = fields.iter().map(|field| NativePropertyPath {
        segments: &field.path_segments,
        ordinals: &field.path_ordinals,
    });
    let mut batch = access::Batch::new(pid, &title, &paths.collect::<Vec<_>>())?;
    let writes = texts.iter().map(|(target, text)| NativeField {
        target: *target,
        class: &fields[*target].class_name,
        property: &fields[*target].property,
        text: Some(text),
    });
    let writes = writes.collect::<Vec<_>>();
    let mut failed = Vec::new();
    let changed = set_all(&mut batch, &writes, None, |at, error| {
        failed.push((at, error));
        Ok(())
    })?;
    for at in changed {
        results[writes[at].target] = Ok(true);
    }
    for (at, error) in failed {
        results[writes[at].target] = Err(error);
    }
    log_timing("native writes of saved fields", started);
    Ok(results)
}

/// Checks that `text`, which Studio holds under `property`, says what is saved
/// under `name`.
pub(crate) fn check_held(
    class: &str,
    name: &str,
    property: &str,
    wanted: &Value,
    text: &str,
) -> Result<()> {
    let geometry = crate::editor::native_geometry::is_mesh_geometry_property(class, name);
    if geometry && crate::editor::native_geometry::is_unmeasured(wanted) {
        return Ok(());
    }
    let wanted = saved_field_text(wanted, class, name)?;
    let matches = property_text_matches(class, property, &wanted, text);
    ensure!(matches, "it holds {text:.80} and not {wanted:.80}");
    Ok(())
}

/// Whether Studio holds what `rows` say of `fields`, each a row and a name of
/// it that the plugin cannot read. A field that cannot be read is not proven.
pub(crate) fn held_fields<N: AsRef<str>>(
    bridge: &BridgeServer,
    rows: &[EditorPropertyChange],
    fields: &[(usize, N)],
) -> Vec<bool> {
    if fields.is_empty() {
        return Vec::new();
    }
    let started = Instant::now();
    let reads = fields.iter().enumerate().map(|(target, (row, name))| {
        let class = &rows[*row].class_name;
        let property = native_name(class, name.as_ref());
        NativeField {
            target,
            class,
            property,
            text: None,
        }
    });
    let reads = reads.collect::<Vec<_>>();
    let read = || {
        let (_, pid, title) = access::studio(bridge, None)?;
        let paths = fields.iter().map(|(row, _)| NativePropertyPath {
            segments: &rows[*row].path_segments,
            ordinals: &rows[*row].path_ordinals,
        });
        let mut batch = access::Batch::new(pid, &title, &paths.collect::<Vec<_>>())?;
        let mut values = Vec::with_capacity(reads.len());
        while values.len() < reads.len() {
            values.extend(batch.run(&reads[values.len()..], None, NATIVE_LIMIT)?);
        }
        anyhow::Ok(values)
    };
    let values = read().unwrap_or_else(|error| {
        let error = format_args!("[renium] native reads unavailable: {error:#}");
        log_global(3, error);
        Vec::new()
    });
    let mut values = values.into_iter();
    let held = fields.iter().zip(&reads).map(|((row, name), field)| {
        let (Some(value), name) = (values.next(), name.as_ref()) else {
            return false;
        };
        let class = field.class;
        let matches = value.and_then(|value| {
            let wanted = &rows[*row].properties[name];
            check_held(class, name, field.property, wanted, &value.text)
        });
        if let Err(error) = &matches {
            log_global(
                5,
                format_args!("[renium] {class}.{name} is not as saved in Studio: {error:#}"),
            );
        }
        matches.is_ok()
    });
    let held = held.collect();
    log_timing("native reads of saved fields", started);
    held
}
