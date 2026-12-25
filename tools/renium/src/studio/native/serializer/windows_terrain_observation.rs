//! Resolve the Terrain listener interface and Instance property notification ABI.
use super::*;

static LISTENERS: PerBuild<x64::terrain::ListenerTrace> = PerBuild::new();

pub(crate) fn observe_terrain(
    pid: u32,
    title: &str,
    relay_path: &[String],
    catch_up: bool,
) -> Result<()> {
    anyhow::ensure!(
        relay_path.len() == 2
            && relay_path[0] == "CoreGui"
            && relay_path[1].starts_with("ReniumTerrainChanges_"),
        "Invalid Terrain relay path"
    );
    let limit = Duration::from_secs(10);
    let terrain_path = ["Workspace".into(), "Terrain".into()];
    let paths = [relay_path, &terrain_path].map(|segments| NativePropertyPath {
        segments,
        ordinals: &[],
    });
    let mut batch = NativePropertyBatch::in_model(pid, title, &paths, limit, Some(relay_path))?;
    let relay = batch.prepare(0, "Value", limit)?;
    anyhow::ensure!(
        relay.class_name == "BoolValue",
        "Terrain relay changed class"
    );
    relay.ensure_writable()?;
    let mut property = batch.prepare(1, "Name", limit)?;
    anyhow::ensure!(
        read_u64(&relay.parameters, 32)? == read_u64(&property.parameters, 32)?,
        "Terrain and its relay belong to different Studio DataModels"
    );
    anyhow::ensure!(
        property.class_name == "Terrain",
        "Voxel observer target is not Terrain"
    );
    property
        .memory
        .authorize(NativeOperation::TerrainObservation, title)?;
    property.invoke(8)?;
    let mut bytes = property.parameters[96..128].to_vec();
    if bytes.iter().all(|v| *v == 0) {
        bytes = binding(&property, pid)?;
    }
    let parent = relay.memory.read_u64(
        read_u64(&relay.parameters, 16)? as usize + read_u64(&relay.parameters, 131488)? as usize,
    )?;
    for value in [
        read_u64(&relay.parameters, 16)?,
        read_u64(&relay.parameters, 24)?,
        read_u64(&relay.parameters, 56)?,
        parent,
        read_u64(&relay.parameters, 65888)?,
        read_u64(&relay.parameters, 65896)?,
    ] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&relay.parameters[EXPECTED_IDENTITY..EXPECTED_IDENTITY + 16]);
    for field in [40, 64, 65904] {
        bytes.extend_from_slice(&read_u64(&relay.parameters, field)?.to_le_bytes());
    }
    bytes.extend_from_slice(&u64::from(catch_up).to_le_bytes());
    property.parameters[INPUT..INPUT + bytes.len()].copy_from_slice(&bytes);
    put_u32(&mut property.parameters, 65916, bytes.len() as u32);
    property.invoke(8)
}

fn binding(property: &NativeProperty, pid: u32) -> Result<Vec<u8>> {
    let modules = property.memory.modules()?;
    let studio = studio_module(&modules)?;
    let instance = read_u64(&property.parameters, 16)? as usize;
    binding_for_instance(&property.memory, studio, instance)
}

pub(super) fn probe_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    let terrain = resolve_path(memory, model, &["Workspace".into(), "Terrain".into()], &[])?;
    binding_for_instance(
        memory,
        studio,
        terrain.last().context("Missing Terrain")?.instance,
    )
}

fn binding_for_instance(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    instance: usize,
) -> Result<Vec<u8>> {
    let listener = LISTENERS.get(&studio.path, x64::terrain::listener)?;
    anyhow::ensure!(
        memory.read_u64(instance)? as usize == studio.base + listener.terrain,
        "Studio's Terrain is of another type"
    );
    let table = studio.base + listener.table;
    let live = memory.read_u64(instance + listener.offset)? as usize;
    // A helper observes Terrain by pointing the listener at a private copy of
    // its table. A later helper generation must not hook that copy in turn:
    // every generation hooks the engine's own, so older copies simply fall out
    // of use. The copy keeps the type and every function no helper took over.
    let own = |address: usize| (studio.base..studio.base + studio.size).contains(&address);
    let copy = live != table;
    anyhow::ensure!(
        !copy || !own(live) && memory.read_u64(live - 8)? == memory.read_u64(table - 8)?,
        "Studio's Terrain listener is of another type"
    );
    for (slot, method) in listener.methods.iter().enumerate() {
        let original = studio.base + method;
        let current = memory.read_u64(live + slot * 8)? as usize;
        anyhow::ensure!(
            memory.read_u64(table + slot * 8)? as usize == original
                && (current == original || copy && !own(current)),
            "Studio's Terrain listener table changed"
        );
    }
    verify_functions(memory, studio, &[listener.methods[listener.callback]])?;
    Ok([
        table,
        listener.offset,
        listener.methods.len(),
        listener.callback * 8,
    ]
    .into_iter()
    .flat_map(|value| (value as u64).to_le_bytes())
    .collect())
}
