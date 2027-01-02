//! Native StudioPublishService::PublishAs invocation on Windows Studio.
use super::*;
use crate::studio::native::serializer::functions as native_functions;

pub(super) const PUBLISH_AS_RTTI: &str =
    ".?AV?$BoundFuncDesc@VStudioPublishService@RBX@@$$A6AX_J00_NVVariant@Reflection@2@11@Z$0A@";
pub(super) const IDENTITY_TIMEOUT_MS: u32 = properties::TASK_LIMIT_MS;
const PUBLISH_TIMEOUT_MS: u32 = 15_000;

struct PublishAsBinding {
    service: SharedEntry,
    descriptor: usize,
    table: usize,
    field: usize,
    function: usize,
    defaults: usize,
    void_type: u64,
}

fn verify_publish_as_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<PublishAsBinding> {
    let service = service_root(memory, model, "StudioPublishService")?;
    let descriptor =
        find_class_member_descriptor(memory, service.instance, model.layout, "PublishAs")
            .context("StudioPublishService.PublishAs reflection descriptor was not found")?;
    let signature = properties::complete_reflection_type(memory, studio, descriptor)
        .context("StudioPublishService.PublishAs has no complete reflection type")?;
    anyhow::ensure!(
        signature.starts_with(PUBLISH_AS_RTTI),
        "StudioPublishService.PublishAs signature mismatch on this Studio version ({signature})"
    );
    let table = memory.read_u64(descriptor)? as usize;
    let (field, function) = properties::function_binding(memory, studio, layout, descriptor, table)
        .context("StudioPublishService.PublishAs dispatch binding could not be verified")?;
    let fields = properties::object_pointer_fields(memory, studio, descriptor)
        .context("StudioPublishService.PublishAs descriptor fields could not be verified")?;
    let (defaults, void_type) = publish_as_defaults(memory, descriptor, &fields)?;

    Ok(PublishAsBinding {
        service,
        descriptor,
        table,
        field,
        function,
        defaults,
        void_type,
    })
}

pub(super) fn publish_as_defaults(
    memory: &ProcessMemory,
    descriptor: usize,
    fields: &BTreeSet<(usize, usize)>,
) -> Result<(usize, u64)> {
    // The descriptor's verified methods reference the three optional arguments.
    // Locate their pointers independently of where the member function moved.
    let mut found = None;
    let mut rejected = None;
    for &(variant, mask) in fields {
        if mask != usize::MAX
            || variant < 5 * 8
            || !fields.contains(&(variant + 8, mask))
            || !fields.contains(&(variant + 16, mask))
        {
            continue;
        }
        let offset = variant - 4 * 8;
        let Ok(slots) = memory.read_vec(descriptor + offset, 7 * 8) else {
            continue;
        };
        if slots[..4 * 8].iter().any(|&byte| byte != 0) || read_u64(&slots, 4 * 8)? == 0 {
            continue;
        }
        match default_variant(memory, &slots) {
            Ok(void_type) => {
                anyhow::ensure!(
                    found.is_none(),
                    "StudioPublishService.PublishAs has multiple matching default argument tables"
                );
                found = Some((offset, void_type));
            }
            Err(error) => rejected = Some(error),
        }
    }
    match (found, rejected) {
        (Some(binding), _) => Ok(binding),
        (None, Some(error)) => Err(error),
        (None, None) => bail!(
            "StudioPublishService.PublishAs default table not found (four required parameters followed by Variant and two bool defaults)"
        ),
    }
}

fn default_variant(memory: &ProcessMemory, slots: &[u8]) -> Result<u64> {
    let variant_ptr = read_u64(slots, 4 * 8)? as usize;
    anyhow::ensure!(
        likely_pointer(variant_ptr),
        "StudioPublishService.PublishAs default Variant pointer is missing"
    );
    let variant_header = memory
        .read_vec(variant_ptr, 16)
        .context("StudioPublishService.PublishAs default Variant header is unreadable")?;
    let void_type = read_u64(&variant_header, 0)?;
    let variant_ops = read_u64(&variant_header, 8)?;
    anyhow::ensure!(
        memory.file.is_some()
            || likely_pointer(void_type as usize) && memory.read_u64(void_type as usize).is_ok(),
        "StudioPublishService.PublishAs default Variant type pointer is unreadable"
    );
    anyhow::ensure!(
        variant_ops == 0,
        "StudioPublishService.PublishAs default Variant is not empty (ops={variant_ops:#x})"
    );
    for slot in 5..7 {
        let ptr = read_u64(slots, slot * 8)? as usize;
        anyhow::ensure!(
            likely_pointer(ptr) && memory.read_vec(ptr, 1).is_ok_and(|value| value[0] <= 1),
            "StudioPublishService.PublishAs default bool parameter {} could not be verified",
            slot + 1
        );
    }

    Ok(void_type)
}

fn identity_request(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    service: SharedEntry,
    task_context: usize,
) -> Result<Vec<u8>> {
    let parent_offset = properties::parent_offset(memory, model)
        .context("StudioPublishService parent layout could not be verified")?;
    let name_descriptor =
        find_class_member_descriptor(memory, service.instance, model.layout, "Name")
            .context("StudioPublishService.Name descriptor was not found")?;
    let name_table = memory.read_u64(name_descriptor)? as usize;
    let (name_getter, name_setter) =
        properties::reflection_functions(memory, studio, layout, name_descriptor)
            .context("StudioPublishService.Name binding could not be verified")?;
    let (identity_binding, identity_getter) =
        properties::identity_binding(memory, studio, layout, model, service.instance)
            .context("StudioPublishService identity getter could not be verified")?;
    let service_class = memory.read_u64(service.instance + model.layout.class_descriptor)? as usize;
    let dm_instance = model
        .outer
        .checked_add(model.layout.data_model_instance)
        .context("Studio DataModel instance address overflowed")?;
    let self_pointer = service.instance + model.layout.self_pointer;
    anyhow::ensure!(
        memory.read_u64(self_pointer)? as usize == service.instance
            && memory.read_u64(self_pointer + 8)? as usize == service.owner
            && memory.read_u64(service.instance + parent_offset)? as usize == dm_instance,
        "StudioPublishService ownership or parent changed before identity capture"
    );

    let mut parameters = vec![0u8; properties::SIZE];
    for (offset, value) in [
        (0, task_context),
        (8, studio.base + layout.tasks.submit),
        (16, service.instance),
        (24, service.owner),
        (32, model.owner),
        (40, name_descriptor),
        (48, name_getter),
        (56, service_class),
        (64, name_table),
        (72, model.layout.class_descriptor),
        (65888, identity_binding),
        (65896, identity_getter),
        (65904, name_setter),
        (131488, parent_offset),
        (131504, service.instance),
        (131512, dm_instance),
        (132024, model.layout.self_pointer),
    ] {
        put_u64(&mut parameters, offset, value);
    }
    put_u32(&mut parameters, 131496, 2);
    properties::set_task(&mut parameters, 0, IDENTITY_TIMEOUT_MS);
    Ok(parameters)
}

fn invoke_helper(memory: &ProcessMemory, entrypoint: usize, parameters: &mut [u8]) -> Result<()> {
    let timeout_ms = read_u32(parameters, 80)?;
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, parameters)?;
    let exit = remote.run(entrypoint, timeout_ms + 500)?;
    memory.read(remote.address, parameters)?;
    properties::task_result(exit, parameters)
}

pub(super) fn probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    task_context: usize,
) -> Result<serde_json::Value> {
    let binding = verify_publish_as_binding(memory, studio, layout, model)?;
    if memory.file.is_some() {
        let service = binding.service.instance;
        let (_, identity) = properties::identity_binding(memory, studio, layout, model, service)?;
        return Ok(serde_json::json!({
            "functionRva": binding.function - studio.base, "memberSlot": binding.field,
            "defaultsOffset": binding.defaults, "identityGetter": identity,
        }));
    }
    let request = identity_request(memory, studio, layout, model, binding.service, task_context)?;
    let identity_timeout = read_u32(&request, 80)?;
    let limit = properties::TASK_LIMIT_MS;
    for (stage, timeout) in [
        ("identity", identity_timeout),
        ("PublishAs", PUBLISH_TIMEOUT_MS),
    ] {
        anyhow::ensure!(
            (1..=limit).contains(&timeout),
            "StudioPublishService {stage} timeout is {timeout} ms, expected 1 to {limit} ms"
        );
    }
    Ok(serde_json::json!({
        "service": binding.service.instance, "descriptor": binding.descriptor,
        "memberSlot": binding.field, "defaultsOffset": binding.defaults,
        "identityGetter": read_u64(&request, 65896)?, "identityTimeoutMs": identity_timeout,
        "publishTimeoutMs": PUBLISH_TIMEOUT_MS,
    }))
}

pub(crate) struct PreparedPublishAs {
    pub(crate) window_title: String,
    memory: ProcessMemory,
    entrypoint: usize,
    parameters: Vec<u8>,
}

impl PreparedPublishAs {
    pub(crate) fn publish(mut self) -> Result<String> {
        invoke_helper(&self.memory, self.entrypoint, &mut self.parameters)?;
        Ok(self.window_title)
    }
}

pub(crate) fn prepare_publish_as(
    pid: u32,
    studio_title: &str,
    universe_id: i64,
    place_id: i64,
    is_publish: bool,
) -> Result<PreparedPublishAs> {
    let memory = ProcessMemory::open(pid)?;
    let search = memory.search();
    memory.authorize(NativeOperation::PublishAs, studio_title)?;
    let loaded = modules(pid)?;
    let studio = studio_module(&loaded)?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(&memory, studio, layout.image_stamp)?;
    let model = active_data_model(pid, &memory, studio, &layout, studio_title)?;
    let binding = verify_publish_as_binding(&memory, studio, &layout, &model)?;
    let task_context = data_model_task_context(&memory, studio, &layout, &model)?;
    let (_, window_title) = memory.window(studio_title)?;

    let mut parameters = identity_request(
        &memory,
        studio,
        &layout,
        &model,
        binding.service,
        task_context,
    )?;
    drop(search);
    let helper = ensure_helper_loaded_with_timeout(&memory, &loaded, PUBLISH_TIMEOUT_MS)?;
    let entrypoint = helper.export("ReniumReadProperty")?;
    invoke_helper(&memory, entrypoint, &mut parameters)
        .context("Failed to capture StudioPublishService identity")?;
    parameters.copy_within(
        properties::IDENTITY..properties::IDENTITY + 16,
        properties::EXPECTED_IDENTITY,
    );

    let mut input = native_functions::publish_as_input(
        universe_id,
        place_id,
        0,
        is_publish,
        false,
        false,
        binding.void_type,
    )?;
    input.bytes[..8].copy_from_slice(&(binding.descriptor as u64).to_le_bytes());
    input.bytes[8..16].copy_from_slice(&(binding.table as u64).to_le_bytes());
    input.bytes[16..20].copy_from_slice(&(binding.field as u32).to_le_bytes());
    input.bytes[24..32].copy_from_slice(&(binding.function as u64).to_le_bytes());
    properties::set_task(&mut parameters, 9, PUBLISH_TIMEOUT_MS);
    put_u32(&mut parameters, 65916, input.bytes.len() as u32);
    parameters[properties::INPUT..properties::INPUT + input.bytes.len()]
        .copy_from_slice(&input.bytes);
    Ok(PreparedPublishAs {
        window_title,
        memory,
        entrypoint,
        parameters,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use properties::tests::{answer, own_memory};

    unsafe extern "system" fn fail(_: *mut u8) -> u32 {
        0xE407
    }

    #[test]
    fn a_prepared_save_tells_which_window_it_was_or_why_it_failed() -> Result<()> {
        let prepared = |entrypoint: usize| -> Result<PreparedPublishAs> {
            let mut parameters = vec![0; properties::SIZE];
            properties::set_task(&mut parameters, 9, PUBLISH_TIMEOUT_MS);
            Ok(PreparedPublishAs {
                window_title: "Place - Roblox Studio".into(),
                memory: own_memory()?,
                entrypoint,
                parameters,
            })
        };
        let saved = prepared(answer as *const () as usize)?.publish()?;
        assert_eq!(saved, "Place - Roblox Studio");
        let failed = prepared(fail as *const () as usize)?.publish();
        let told = format!("{:#}", failed.unwrap_err());
        assert!(told.contains("Studio refused the property task"), "{told}");
        Ok(())
    }
}
