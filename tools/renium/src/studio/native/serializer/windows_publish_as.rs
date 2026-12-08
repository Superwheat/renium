//! Native StudioPublishService::PublishAs invocation on Windows Studio.
use super::*;
use crate::studio::native::serializer::StudioPublishAsOutcome;
use crate::studio::native::serializer::functions as native_functions;

const PUBLISH_AS_RTTI: &str = ".?AV?$BoundFuncDesc@VStudioPublishService@RBX@@$$A6AX_J00_NVVariant@Reflection@2@11@Z$0A@$06@Reflection@RBX@@";
const HELPER_TIMEOUT_MS: u32 = 15_000;

struct PublishAsBinding {
    service: SharedEntry,
    descriptor: usize,
    table: usize,
    field: usize,
    function: usize,
    void_type: u64,
}

fn find_studio_publish_service(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
) -> Result<SharedEntry> {
    let matches = model
        .roots
        .iter()
        .copied()
        .filter(|root| {
            read_instance_class(memory, root.instance, model.layout).as_deref()
                == Some("StudioPublishService")
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        matches.len() == 1,
        "Studio DataModel has {} StudioPublishService roots (expected 1)",
        matches.len()
    );
    Ok(matches[0])
}

fn verify_publish_as_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<PublishAsBinding> {
    let service = find_studio_publish_service(memory, model)?;
    let descriptor =
        find_class_member_descriptor(memory, service.instance, model.layout, "PublishAs")
            .context("StudioPublishService.PublishAs reflection descriptor was not found")?;
    let signature = read_rtti_type(memory, descriptor, studio.base, studio.size)
        .context("StudioPublishService.PublishAs has no RTTI")?;
    anyhow::ensure!(
        matches_bound_func_rtti(&signature, PUBLISH_AS_RTTI),
        "StudioPublishService.PublishAs signature mismatch on this Studio version ({signature})"
    );
    let table = memory.read_u64(descriptor)? as usize;
    let locator = memory.read_u64(table - 8)? as usize;
    anyhow::ensure!(
        memory.read_u32(locator + 4)? == 0
            && studio
                .base
                .checked_add(memory.read_u32(locator + 20)? as usize)
                == Some(locator),
        "StudioPublishService.PublishAs is not a complete reflection descriptor"
    );
    let (field, function) = properties::function_binding(memory, studio, layout, descriptor, table)
        .context("StudioPublishService.PublishAs dispatch binding could not be verified")?;

    // BoundFuncDesc stores the 7 unique_ptr default-argument pointers right after
    // the 16-byte member pointer + receiver adjustment at `descriptor + field`.
    // Args 1..4 (universeId, placeId, groupId, isPublish) have no defaults (null);
    // arg 5 (publishParameters: Variant) holds a default empty void Variant whose
    // leading Type* is Type::singleton<void>() and whose ops pointer at +8 is null;
    // args 6..7 (willRetryOnConflict, allowOpeningNewPlace) point to default bools.
    let defaults = memory.read_vec(descriptor + field + 16, 7 * 8)?;
    let default_ptrs: [u64; 7] = std::array::from_fn(|index| {
        u64::from_le_bytes(defaults[index * 8..(index + 1) * 8].try_into().unwrap())
    });
    anyhow::ensure!(
        default_ptrs[0..4].iter().all(|&ptr| ptr == 0),
        "StudioPublishService.PublishAs required parameter defaults changed on this Studio version"
    );
    let variant_ptr = default_ptrs[4] as usize;
    anyhow::ensure!(
        likely_pointer(variant_ptr),
        "StudioPublishService.PublishAs default Variant pointer is missing"
    );
    let variant_header = memory.read_vec(variant_ptr, 16)?;
    let void_type = u64::from_le_bytes(variant_header[0..8].try_into().unwrap());
    let variant_ops = u64::from_le_bytes(variant_header[8..16].try_into().unwrap());
    anyhow::ensure!(
        likely_pointer(void_type as usize) && memory.read_u64(void_type as usize).is_ok(),
        "StudioPublishService.PublishAs default Variant type pointer is unreadable"
    );
    anyhow::ensure!(
        variant_ops == 0,
        "StudioPublishService.PublishAs default Variant is not empty (ops={variant_ops:#x})"
    );
    for (slot, &bool_ptr) in default_ptrs[5..7].iter().enumerate() {
        let ptr = bool_ptr as usize;
        anyhow::ensure!(
            likely_pointer(ptr) && memory.read_vec(ptr, 1)?[0] <= 1,
            "StudioPublishService.PublishAs default bool parameter {} could not be verified",
            slot + 6
        );
    }

    Ok(PublishAsBinding {
        service,
        descriptor,
        table,
        field,
        function,
        void_type,
    })
}

fn build_helper_parameters(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    service: SharedEntry,
    task_context: usize,
    entrypoint: usize,
) -> Result<Vec<u8>> {
    let parent_offset = properties::parent_offset(memory, model)?;
    let name_descriptor =
        find_class_member_descriptor(memory, service.instance, model.layout, "Name")?;
    let name_table = memory.read_u64(name_descriptor)? as usize;
    let (name_getter, name_setter) =
        properties::reflection_functions(memory, studio, layout, name_descriptor)?;
    let (identity_binding, identity_getter) =
        properties::identity_binding(memory, studio, layout, model, service.instance)?;
    let service_class = memory.read_u64(service.instance + model.layout.class_descriptor)? as usize;
    let dm_instance = model
        .outer
        .checked_add(model.layout.data_model_instance)
        .context("Studio DataModel instance address overflowed")?;

    let mut parameters = vec![0u8; properties::SIZE];
    for (offset, value) in [
        (0, task_context),
        (8, studio.base + layout.submit_task),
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

    invoke_helper(memory, entrypoint, &mut parameters, 0, HELPER_TIMEOUT_MS)
        .context("Failed to capture StudioPublishService identity")?;
    let identity: [u8; 16] =
        parameters[properties::IDENTITY..properties::IDENTITY + 16].try_into()?;
    parameters[properties::EXPECTED_IDENTITY..properties::EXPECTED_IDENTITY + 16]
        .copy_from_slice(&identity);
    Ok(parameters)
}

fn invoke_helper(
    memory: &ProcessMemory,
    entrypoint: usize,
    parameters: &mut [u8],
    operation: u32,
    timeout_ms: u32,
) -> Result<()> {
    put_u32(parameters, 80, timeout_ms);
    put_u32(parameters, 84, 0);
    put_u32(parameters, properties::EXCEPTION_CODE, 0);
    put_u32(parameters, 65912, operation);
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, parameters)?;
    let exit = remote.run(entrypoint, timeout_ms + 500)?;
    memory.read(remote.address, parameters)?;
    properties::task_result(exit, parameters)
}

pub(crate) fn probe_publish_place_as(
    pid: u32,
    studio_title: &str,
) -> Result<StudioPublishAsOutcome> {
    let memory = ProcessMemory::open_read_only(pid)?;
    let loaded = modules(pid)?;
    let studio = loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(&memory, studio, layout.image_stamp)?;
    let model = active_data_model(pid, &memory, studio, layout.data, studio_title)?;
    let _binding = verify_publish_as_binding(&memory, studio, &layout, &model)?;
    let task_context = data_model_task_context(&memory, studio, &layout, &model)?;
    properties::verified_code(
        &memory,
        studio,
        &layout,
        studio.base + layout.submit_task,
        64,
    )?;
    let _task_abi = task_abi::resolve(&memory, studio, &layout, task_context)?;
    let (_, window_title) = capture_window(pid, studio_title)?;
    Ok(StudioPublishAsOutcome { window_title })
}

pub(crate) fn publish_place_as(
    pid: u32,
    studio_title: &str,
    universe_id: i64,
    place_id: i64,
    is_publish: bool,
) -> Result<StudioPublishAsOutcome> {
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::DescriptorBinding, studio_title)?;
    let loaded = modules(pid)?;
    let studio = loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(&memory, studio, layout.image_stamp)?;
    let model = active_data_model(pid, &memory, studio, layout.data, studio_title)?;
    let binding = verify_publish_as_binding(&memory, studio, &layout, &model)?;
    let task_context = data_model_task_context(&memory, studio, &layout, &model)?;
    let (_, window_title) = capture_window(pid, studio_title)?;

    let helper = ensure_helper_loaded_with_timeout(pid, &memory, &loaded, HELPER_TIMEOUT_MS)?;
    let entrypoint = helper.export("ReniumReadProperty")?;
    let mut parameters = build_helper_parameters(
        &memory,
        studio,
        &layout,
        &model,
        binding.service,
        task_context,
        entrypoint,
    )?;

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
    put_u32(&mut parameters, 65916, input.bytes.len() as u32);
    parameters[properties::INPUT..properties::INPUT + input.bytes.len()]
        .copy_from_slice(&input.bytes);
    invoke_helper(&memory, entrypoint, &mut parameters, 9, HELPER_TIMEOUT_MS)?;
    Ok(StudioPublishAsOutcome { window_title })
}
