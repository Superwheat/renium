//! Has Studio end a wait for a mesh that can never come. Why it would wait
//! stands in `renium_mesh_wait.h`.
use super::*;

const MESH_WAIT_REQUEST: u32 = 11;

pub(super) fn readings(path: &Path) -> Result<serde_json::Value> {
    let build = lookup::Build::of(path)?;
    let (found, base) = (build.mesh_wait()?, build.image.base);
    Ok(serde_json::json!({
        "call": found.call - base,
        "fetch": found.fetch - base,
        "tasks": found.tasks[0] - base,
    }))
}

/// Asks again, which changes nothing in a Studio that has it and says why one
/// has not.
pub(super) fn probe(pid: u32) -> Result<serde_json::Value> {
    end_mesh_waits(pid)?;
    readings(&process_executable_path(pid)?)
}

pub(crate) fn end_mesh_waits(pid: u32) -> Result<()> {
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    let (found, base) = (build.mesh_wait()?, build.image.base);
    ask_helper(
        pid,
        MESH_WAIT_REQUEST,
        0,
        [found.fetch - base, found.call - base],
        &build.image.uuid,
        found
            .tasks
            .map(|at| (at - base).to_le_bytes())
            .as_flattened(),
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_task_of_a_test_does_not_wait_for_good_for_a_mesh() {
        assert!(
            std::process::Command::new(concat!(env!("OUT_DIR"), "/renium-mesh-wait-test"))
                .status()
                .expect("run macOS mesh wait test")
                .success()
        );
    }
}
