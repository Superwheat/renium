//! The clock of a test that leaves out what Studio only waits, for as long as
//! Renium waits for something in it. How it goes stands in `renium_pace.h`.
use super::*;

const PACE_REQUEST: u32 = 10;
const PROBE: u32 = 1;

pub(super) fn probe(pid: u32) -> Result<serde_json::Value> {
    ask_helper(pid, PACE_REQUEST, PROBE, [0; 2], &[0; 16], &[])?;
    Ok(serde_json::json!({"contract": "imports of Studio's main image; no engine offsets"}))
}

/// `test` is the name all processes of one test share.
pub(crate) fn skip_waits(pid: u32, test: &str) -> Result<()> {
    super::super::probes::run(pid, "", NativeOperation::Pace)?;
    ask_helper(pid, PACE_REQUEST, 0, [0; 2], &[0; 16], test.as_bytes()).map(drop)
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_test_clock_regression_passes() {
        assert!(
            std::process::Command::new(concat!(env!("OUT_DIR"), "/renium-pace-test"))
                .status()
                .expect("run macOS test clock regression")
                .success()
        );
    }
}
