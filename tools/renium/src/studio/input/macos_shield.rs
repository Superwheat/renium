use anyhow::Result;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-input-shield"));

pub(super) type InputShield = super::unix_shield::InputShield;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn GetFrontProcess(process: *mut [u32; 2]) -> i16;
    fn GetProcessPID(process: *const [u32; 2], pid: *mut i32) -> i32;
}

/// The shield keeps the user's own input out while Studio is the active app,
/// so only then an input has to wait until it is up.
fn may_be_active(pid: i32) -> bool {
    let (mut process, mut active) = ([0; 2], 0);
    // SAFETY: both calls only write to the places given.
    let known = unsafe {
        GetFrontProcess(&raw mut process) == 0
            && GetProcessPID(&raw const process, &raw mut active) == 0
    };
    !known || active == pid
}

pub(super) fn input_shield(target_pid: i32, window_number: u32) -> Result<InputShield> {
    let shield = super::unix_shield::start(
        HELPER,
        "macOS",
        [
            target_pid.to_string(),
            window_number.to_string(),
            std::process::id().to_string(),
            concat!("Renium ", env!("CARGO_PKG_VERSION")).to_string(),
        ],
    )?;
    match may_be_active(target_pid) {
        true => shield.ready(),
        false => Ok(shield),
    }
}
