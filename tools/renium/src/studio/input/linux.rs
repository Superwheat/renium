use super::StudioWindow;
pub(super) use crate::studio::native::serializer::{enlarge_small_view, studio_window_title};
use anyhow::{Result, bail};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-input-shield"));

pub struct WindowHandle {
    pid: u32,
    viewport: Option<(i32, i32)>,
}

pub type InputShield = super::unix_shield::InputShield;

pub fn input_shield(handle: &WindowHandle) -> Result<InputShield> {
    helper(handle, concat!("Renium ", env!("CARGO_PKG_VERSION")))
}

/// Studio draws no world into a picture of a minimized window.
pub fn restore_window(handle: &WindowHandle) -> Result<()> {
    helper(handle, "").map(drop)
}

/// Brings a minimized window back and keeps an input shield called `label`
/// over it; without a label it ends there.
fn helper(handle: &WindowHandle, label: &str) -> Result<InputShield> {
    let (width, height) = handle.viewport.unwrap_or_default();
    super::unix_shield::start(
        HELPER,
        "Linux",
        [
            window_pid(handle.pid)?.to_string(),
            width.to_string(),
            height.to_string(),
            std::process::id().to_string(),
            label.to_string(),
        ],
    )?
    .ready()
}

/// The pid the windows of a process carry: the Flatpak's sandbox counts its
/// own, and `/proc` names that one last.
fn window_pid(pid: u32) -> Result<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let pids = status.lines().find_map(|line| line.strip_prefix("NSpid:"));
    let own = pids.and_then(|pids| pids.split_whitespace().next_back());
    Ok(own.map_or(Ok(pid), str::parse)?)
}

pub fn window_for_pid(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
    if pid == 0 {
        bail!("Studio PID is invalid");
    }
    Ok(StudioWindow {
        label: format!("Studio PID {pid}"),
        handle: WindowHandle { pid, viewport },
    })
}

pub fn capture_window_rgba(_handle: &WindowHandle) -> Result<(u32, u32, Vec<u8>)> {
    bail!("Window capture is only supported on Windows and macOS")
}

pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
    std::thread::spawn(move || crate::studio::native::serializer::watch_auto_recovery_dialog(pid));
}
