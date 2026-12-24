//! Terrain's own notification of changed voxels, relayed to the plugin.
use super::*;

pub(crate) fn observe_terrain(
    pid: u32,
    title: &str,
    relay_path: &[String],
    catch_up: bool,
) -> Result<()> {
    super::super::super::probes::run(pid, title, NativeOperation::TerrainObservation)?;
    anyhow::ensure!(
        relay_path.len() == 2
            && relay_path[0] == "CoreGui"
            && relay_path[1].starts_with("ReniumTerrainChanges_"),
        "Invalid Terrain relay path"
    );
    let mut memory = Memory::for_process(pid, Duration::from_secs(10))?;
    let mut matches = Vec::new();
    for context in memory.request(5, &[0], title)?.chunks(64) {
        memory.place = Place::parse(context)?;
        if resolve_path(&memory, relay_path, &[]).is_ok() {
            matches.push(memory.place);
        }
    }
    anyhow::ensure!(
        matches.len() == 1,
        "Terrain relay must identify exactly one Studio DataModel ({} matches)",
        matches.len()
    );
    let place = matches[0];
    let (relay, _) = prepare(
        pid,
        title,
        relay_path,
        &[],
        "Value",
        Duration::from_secs(10),
        None,
        Some(place),
    )?;
    anyhow::ensure!(
        relay.class_name == "BoolValue",
        "Terrain relay changed class"
    );
    relay.ensure_writable()?;
    let (mut property, _) = prepare(
        pid,
        title,
        &["Workspace".into(), "Terrain".into()],
        &[],
        "Name",
        Duration::from_secs(10),
        None,
        Some(place),
    )?;
    anyhow::ensure!(
        property.class_name == "Terrain",
        "Voxel observer target is not Terrain"
    );
    let mut bytes = property.invoke(8)?[16..].to_vec();
    if bytes.iter().all(|v| *v == 0) {
        let instance = read_u64(&property.parameters, 8).unwrap();
        bytes = binding(&property.memory, instance)?;
    }
    let parent = relay.memory.pointer(
        read_u64(&relay.parameters, 8).unwrap() + read_u64(&relay.parameters, 96).unwrap(),
    )?;
    for value in [
        read_u64(&relay.parameters, 8).unwrap(),
        read_u64(&relay.parameters, 16).unwrap(),
        read_u64(&relay.parameters, 40).unwrap(),
        parent,
        read_u64(&relay.parameters, 64).unwrap(),
        read_u64(&relay.parameters, 72).unwrap(),
    ] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&relay.parameters[664..680]);
    for field in [24, 32, 56] {
        bytes.extend_from_slice(&read_u64(&relay.parameters, field).unwrap().to_le_bytes());
    }
    bytes.extend_from_slice(&u64::from(catch_up).to_le_bytes());
    property.parameters[680..680 + bytes.len()].copy_from_slice(&bytes);
    put32(&mut property.parameters, 136, bytes.len() as u32);
    property.invoke(8).map(|_| ())
}

/// The listener's method table, where a Terrain holds it, how many methods it
/// has and which one hears of changes.
pub(super) fn binding(memory: &Memory, instance: u64) -> Result<Vec<u8>> {
    let listener = memory.build.terrain_listener()?;
    let table = memory.loaded(listener.table);
    let held = memory.pointer(instance + listener.offset)?;
    // Renium's own copy of the table keeps the type and all other methods.
    let methods = |table| memory.read(table - 16, 16 + 8 * listener.count as usize);
    let (mut original, mut current) = (methods(table)?, methods(held)?);
    for methods in [&mut original, &mut current] {
        put64(methods, 16 + listener.slot as usize, 0);
    }
    anyhow::ensure!(
        original == current,
        "Terrain does not hear of changes through its own listener"
    );
    Ok([table, listener.offset, listener.count, listener.slot]
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .collect())
}
