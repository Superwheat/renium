//! One subscription to the place's own signal of changes, held for as long as
//! the connection that asked for it.
use super::*;
use std::net::Shutdown;

pub(crate) struct AttributeGuard(UnixStream);

impl Drop for AttributeGuard {
    fn drop(&mut self) {
        // The helper closes its side when Studio has ended the subscription.
        let _ = self.0.shutdown(Shutdown::Write);
        let _ = self.0.set_read_timeout(Some(Duration::from_millis(4500)));
        let _ = self.0.read(&mut [0]);
    }
}

/// The signal of the place that ChangeHistoryService listens to.
pub(super) fn signal(memory: &Memory, history: u64) -> Result<u64> {
    let found = memory.build.observation()?;
    anyhow::ensure!(
        memory.pointer(history + found.place)? == memory.place.model,
        "Studio's history listens to another place"
    );
    Ok(memory.place.model + found.signal)
}

/// Fires `Changed` of the plugin's relay with every instance under these
/// services whose attributes change: first with the relay itself, and with
/// nothing when the guard is dropped or this process ends.
pub(crate) fn begin_attribute_relay(
    pid: u32,
    title: &str,
    services: &[String],
    _lifetime: Duration,
    relay_path: &[String],
) -> Result<AttributeGuard> {
    let timeout = Duration::from_secs(5);
    anyhow::ensure!(
        relay_path.len() == 2
            && relay_path[0] == "CoreGui"
            && relay_path[1].starts_with("ReniumAttributeJournal_"),
        "Invalid native attribute relay path"
    );
    let mut memory = Memory::for_process(pid, timeout)?;
    // Found once in a build, outside of the time the preparation gets.
    memory.build.observation()?;
    // Captures of the instances it tells of need this one.
    let build = Arc::clone(&memory.build);
    std::thread::spawn(move || drop(build.stream_writer()));
    memory.deadline = Instant::now() + timeout;
    let place = place_with_relay(&mut memory, title, relay_path)?;
    let mut relay = discover_property(
        pid,
        title,
        relay_path,
        &[],
        "Name",
        timeout,
        None,
        Some(place),
    )?;
    anyhow::ensure!(
        relay.class_name == "ObjectValue",
        "Native attribute relay changed class"
    );
    let memory = &relay.memory;
    let instance = read_u64(&relay.parameters, 8).unwrap();
    let history = instances::service_roots(memory, &["ChangeHistoryService".into()])?[0].0;
    let signal = signal(memory, history)?;
    let found = memory.build.observation()?;
    let changed = memory.reflected(memory.member(instance, "Changed")?)?;
    let event = lookup::relay(&memory.build.image, &changed)?;
    let functions = memory.verified(&[found.connect, found.assign, event.fire])?;
    let services = instances::service_roots(memory, services)?;
    let input = [
        signal,
        functions[0],
        functions[1],
        memory.member(instance, "Attributes")?,
        instance + event.offset,
        functions[2],
        services.len() as u64,
    ]
    .into_iter()
    .chain(services.iter().map(|(service, _)| *service))
    .flat_map(u64::to_le_bytes)
    .collect::<Vec<_>>();
    relay.put_input(&input);
    relay
        .begin(11)
        .map(|(_, connection)| AttributeGuard(connection))
}
