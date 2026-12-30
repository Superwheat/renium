//! Qualify the actual task consumer, not just the submitter's entry signature.
use super::*;

pub(super) fn from_report(
    operation: NativeOperation,
    report: &serde_json::Value,
) -> Result<Option<u32>> {
    if matches!(
        operation,
        NativeOperation::UndoSelection
            | NativeOperation::PackageNotices
            | NativeOperation::TextureMemory
            | NativeOperation::AudioGate
            | NativeOperation::FpsUnlock
            | NativeOperation::SeparateSaves
            | NativeOperation::StudioActions
            | NativeOperation::Input
            | NativeOperation::ViewportCapture
            | NativeOperation::Recording
            | NativeOperation::MemoryAreas
            | NativeOperation::Pace
            | NativeOperation::WeakPlayer
            | NativeOperation::TestPanels
            | NativeOperation::MeshWait
            | NativeOperation::SettingsWait
            | NativeOperation::TestCopy
            | NativeOperation::PlayerInput
    ) {
        return Ok(None);
    }
    match report["taskContinuationAbi"].as_u64() {
        Some(value @ (1 | 2)) => Ok(Some(value as u32)),
        _ => bail!("Native task continuation ABI is missing or unsupported"),
    }
}

/// The queue as the executable shows it, once the running Studio's own objects
/// and code agree with it.
pub(super) fn resolve(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    context: usize,
) -> Result<ContinuationAbi> {
    let tasks = &layout.tasks;
    for rva in [tasks.submit, tasks.consumer] {
        properties::dispatch_code(memory, studio, layout, studio.base + rva)?;
    }
    let manager = memory.read_u64(context + tasks.manager)? as usize;
    anyhow::ensure!(
        memory.read_u64(manager)? as usize == studio.base + tasks.table
            && properties::complete_reflection_type(memory, studio, manager).as_deref()
                == Some(TASK_MANAGER),
        "Native task consumer identity changed"
    );
    Ok(tasks.abi)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_authorization_requires_explicit_supported_abi_evidence() {
        for value in [
            serde_json::Value::Null,
            serde_json::json!(0),
            serde_json::json!(3),
            serde_json::json!(4294967297u64),
        ] {
            assert!(
                from_report(
                    NativeOperation::PackageActions,
                    &serde_json::json!({"taskContinuationAbi": value})
                )
                .is_err()
            );
        }
        for value in [1, 2] {
            assert_eq!(
                from_report(
                    NativeOperation::PackageActions,
                    &serde_json::json!({"taskContinuationAbi": value})
                )
                .unwrap(),
                Some(value)
            );
        }
        for operation in [NativeOperation::Input, NativeOperation::MemoryAreas] {
            let abi = from_report(operation, &serde_json::Value::Null).unwrap();
            assert_eq!(abi, None, "{operation:?}");
        }
    }
}
