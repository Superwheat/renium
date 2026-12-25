//! Capture persistent engine identities on the same DataModel queue used by
//! protected properties when its structural locator is available.
use super::instances::{debug_binding, service_roots};
use super::*;
use crate::studio::native::serializer::macos_identity_rows::decode_identities;
use rbx_dom_weak::types::UniqueId;

pub(crate) fn capture_identities(
    pid: u32,
    title: &str,
    services: &[String],
    timeout: Duration,
) -> Result<Option<HashMap<String, UniqueId>>> {
    super::super::super::optional_native(
        read_identities(pid, title, services, timeout)
            .map_err(|error| macos_deadline::identity_capture_error(pid, error)),
    )
}

fn read_identities(
    pid: u32,
    title: &str,
    services: &[String],
    timeout: Duration,
) -> Result<HashMap<String, UniqueId>> {
    let started = Instant::now();
    anyhow::ensure!(
        !services.is_empty() && services.len() <= 64,
        "Native identity capture needs 1–64 services"
    );
    // The capture task itself validates the queue ABI, retains the DataModel,
    // and validates the service graph before reading identities. A separate
    // descriptor probe duplicates discovery and used to queue an empty task.
    let mut prepared = discover_property(
        pid,
        title,
        &[services[0].clone()],
        &[],
        "Name",
        timeout,
        None,
        None,
    )?;
    let memory = &prepared.memory;
    let instance = read_u64(&prepared.parameters, 8).unwrap();
    let binding = debug_binding(memory, instance)?;
    let roots = service_roots(memory, services)?;
    let mut input = Vec::new();
    for value in binding
        .into_iter()
        .chain([memory.place.children, roots.len() as u64])
    {
        input.extend_from_slice(&value.to_le_bytes());
    }
    for (instance, owner) in roots {
        input.extend_from_slice(&instance.to_le_bytes());
        input.extend_from_slice(&owner.to_le_bytes());
    }
    prepared.put_input(&input);
    let discovered = Instant::now();
    let rows = prepared.invoke(4)?;
    let captured = Instant::now();
    let identities = decode_identities(&rows[16..])?;
    super::super::super::probes::record(
        pid,
        NativeOperation::Capture,
        &Ok(serde_json::json!({
            "instances": identities.len(),
            "discoveryMs": discovered.duration_since(started).as_secs_f64() * 1000.0,
            "captureMs": captured.duration_since(discovered).as_secs_f64() * 1000.0,
            "decodeMs": captured.elapsed().as_secs_f64() * 1000.0,
            "responseBytes": rows.len(),
        })),
    );
    Ok(identities)
}
