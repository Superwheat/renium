//! Bind ChangeHistoryService.FinishRecording. An unknown layout fails before
//! any code or transaction is changed.
use super::*;

/// FinishRecording takes a string, an operation and an optional shared table,
/// whose own type is no part of how it is called.
const NAME_AND_RESULT: &str = concat!(
    ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@",
    "$$A6AXV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@",
    "W4FinishRecordingOperation@Enums@2@V?$optional@V?$shared_ptr@$$CB",
);
const OPTIONAL_TABLE_LAST: &str = "@std@@@4@@Z$0A@";

pub(super) fn binding(prepared: &NativeProperty, pid: u32, title: &str) -> Result<Vec<u8>> {
    let current_modules = prepared.memory.modules()?;
    let studio = studio_module(&current_modules)?;
    let layout = package_layout(&studio.path)?;
    let model = active_data_model(pid, &prepared.memory, studio, layout.data, title)?;
    probe_binding(&prepared.memory, studio, &layout, &model)
}

pub(super) fn probe_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    let history = resolve_path(memory, model, &["ChangeHistoryService".into()], &[])?;
    let history_instance = history
        .last()
        .context("Missing ChangeHistoryService")?
        .instance;
    let descriptor =
        find_class_member_descriptor(memory, history_instance, model.layout, "FinishRecording")?;
    let kind = read_rtti_type(memory, descriptor, studio.base, studio.size)
        .context("Missing history descriptor type")?;
    anyhow::ensure!(
        kind.starts_with(NAME_AND_RESULT) && kind.contains(OPTIONAL_TABLE_LAST),
        "Unsupported FinishRecording calling convention"
    );
    let history = history_trace(&studio.path)?;
    anyhow::ensure!(
        memory.read_u64(history_instance)? as usize == studio.base + history.table,
        "Studio's history service is of another type"
    );
    let table = memory.read_u64(descriptor)? as usize;
    let offset = functions::member_field(memory, studio, layout, descriptor, table)?;
    anyhow::ensure!(
        memory.read_u32(descriptor + offset + 8)? == 0,
        "Unsupported history receiver adjustment"
    );
    let expected = studio.base + history.finish;
    let finish = memory.read_u64(descriptor + offset)? as usize;
    let mut binding = vec![0; 80];
    for (at, value) in [(0, descriptor), (8, table), (16, offset), (24, expected)] {
        put_u64(&mut binding, at, value);
    }
    put_u32(&mut binding, 44, u32::try_from(history.playback)?);
    if finish != expected {
        binding = installed_binding(memory, &binding, finish)?;
    }
    verify_functions(memory, studio, &[history.finish])?;
    Ok(binding)
}

/// The binding of the helper that already took this reflection slot over.
fn installed_binding(memory: &ProcessMemory, expected: &[u8], hook: usize) -> Result<Vec<u8>> {
    let loaded = modules(memory.pid)?;
    let helper = loaded
        .iter()
        .find(|module| (module.base..module.base + module.size).contains(&hook))
        .context("History slot points outside a loaded helper")?;
    let mapped = ImageView::open(&helper.path)?;
    let bytes = mapped.bytes();
    anyhow::ensure!(
        helper
            .name
            .eq_ignore_ascii_case(&format!("renium-studio-helper-{:016x}.dll", fnv1a(bytes))),
        "History hook does not belong to a content-addressed helper"
    );
    let image = PeImage::parse(bytes)?;
    verify_loaded_image(memory, helper, image.image_stamp)?;
    let version = image.export("ReniumHistoryAbiVersion")?;
    anyhow::ensure!(
        read_u32(bytes, image.rva_to_offset(version)?)? == 2
            && memory.read_u32(helper.base + version)? == 2,
        "History helper generation has an incompatible ownership ABI; restart this Studio window"
    );
    let entry = image.export("ReniumHistoryFinish")?;
    anyhow::ensure!(
        hook == helper.base + entry,
        "History slot is not the certified helper entry point"
    );
    verify_functions(memory, helper, &[entry])?;
    let mut binding = memory.read_vec(helper.base + image.export("ReniumHistoryBinding")?, 80)?;
    if read_u32(&binding, 44)? == 0 {
        binding[44..48].copy_from_slice(&expected[44..48]);
    }
    anyhow::ensure!(
        binding == expected,
        "The installed history binding is not this Studio's"
    );
    Ok(binding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_says_what_it_put_into_the_history_slot() -> Result<()> {
        let image = PeImage::parse(HELPER_BYTES)?;
        let version = image.export("ReniumHistoryAbiVersion")?;
        assert_eq!(read_u32(HELPER_BYTES, image.rva_to_offset(version)?)?, 2);
        assert!(!image.is_executable(image.export("ReniumHistoryBinding")?));
        assert!(image.is_executable(image.export("ReniumHistoryFinish")?));
        Ok(())
    }
}
