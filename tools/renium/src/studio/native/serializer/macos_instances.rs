//! Instances captured by themselves, on the queue protected properties use.
use super::*;
use crate::studio::native::capture::identities;
use crate::studio::native::serializer::{NativeCaptureRoot, NativeInstances};

/// The descriptor of `Instance.GetDebugId`, its method table, and where it
/// holds the function it calls.
pub(super) fn debug_binding(memory: &Memory, instance: u64) -> Result<[u64; 4]> {
    let member = memory.reflected(memory.member(instance, "GetDebugId")?)?;
    let debug = memory.build.call("GetDebugId", &member)?;
    Ok([
        memory.loaded(member.descriptor),
        memory.table(&member)?,
        debug.field,
        memory.verified(&[debug.function])?[0],
    ])
}

/// The instances and owners of these services, in no order.
pub(super) fn service_roots(memory: &Memory, services: &[String]) -> Result<Vec<(u64, u64)>> {
    let children = memory.children(&[(memory.place.root, 0)])?.remove(0);
    let classes = memory.instance_classes(&children)?;
    let wanted = services.iter().collect::<HashSet<_>>();
    let roots = (children.into_iter().zip(classes))
        .filter_map(|(root, class)| wanted.contains(&class).then_some(root))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        roots.len() == services.len(),
        "The services of the place changed or repeat"
    );
    Ok(roots)
}

/// Captures instances and what they hold in one task on the place's queue. A
/// root that is not where its path says it is fails the whole capture.
pub(crate) fn capture_live_instances(
    pid: u32,
    title: &str,
    roots: &[NativeCaptureRoot<'_>],
    timeout: Duration,
) -> Result<NativeInstances> {
    let service = roots
        .first()
        .and_then(|root| root.segments.first())
        .context("Native capture needs an instance")?;
    let mut prepared = discover_property(
        pid,
        title,
        std::slice::from_ref(service),
        &[],
        "Name",
        timeout,
        None,
        None,
    )?;
    let memory = &prepared.memory;
    let binding = debug_binding(memory, read_u64(&prepared.parameters, 8).unwrap())?;
    let writer = memory.verified(&[memory.build.stream_writer()?])?[0];
    let mut input = (binding.into_iter())
        .chain([memory.place.children, roots.len() as u64, writer])
        .flat_map(u64::to_le_bytes)
        .collect::<Vec<_>>();
    let text = |input: &mut Vec<u8>, text: &str| {
        input.extend((text.len() as u32).to_le_bytes());
        input.extend(text.as_bytes());
    };
    for root in roots {
        text(&mut input, root.expected_debug_id);
        input.extend((root.segments.len() as u32).to_le_bytes());
        for (index, name) in root.segments.iter().enumerate() {
            // A name without a number has to be the only one of its kind.
            let ordinal = root.ordinals.get(index).copied().unwrap_or(0);
            input.extend((ordinal as u32).to_le_bytes());
            text(&mut input, name);
        }
    }
    prepared.parameters.extend(input);
    let answer = prepared.invoke(10)?;
    let (rows, bytes) = (read_u64(&answer, 16))
        .and_then(|count| answer[24..].split_at_checked(count as usize * 64))
        .context("Incomplete native instance capture")?;
    Ok(NativeInstances {
        bytes: bytes.to_vec(),
        identities: identities(rows, 64).collect::<Result<_>>()?,
    })
}
