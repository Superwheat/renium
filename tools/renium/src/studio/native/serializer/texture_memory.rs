//! Studio knows the memory of every texture and tells it to Roblox's own
//! scripts only. While Renium asks, that one function, which changes nothing,
//! needs no permission.
use anyhow::{Result, ensure};

#[cfg(target_os = "linux")]
use super::linux::set_permission;
#[cfg(target_os = "macos")]
use super::macos::set_permission;
#[cfg(windows)]
use super::windows::set_permission;

/// The function, one that everybody may call and one for plugins, with their
/// classes. What the three need tells where a function keeps it.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(super) const FUNCTIONS: [(&str, &str); 3] = [
    ("StatsService", "GetPaginatedMemoryByTexture"),
    ("StatsService", "GetTotalMemoryUsageMb"),
    ("Instance", "GetDebugId"),
];
const NOTHING: u8 = 0;
const PLUGIN: u8 = 1;
const ROBLOX: u8 = 8;
/// As much of a function's descriptor as all kinds of members share.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(super) const SHARED: usize = 0x70;

/// Where the three descriptors hold the permission their function needs, and
/// what the first one needs now.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(super) fn permission(held: &[Vec<u8>]) -> Result<(usize, u8)> {
    let [asked, free, plugin] = held else {
        anyhow::bail!("Studio's functions cannot be read")
    };
    let fields: Vec<_> = (0..SHARED)
        .step_by(8)
        .filter(|at| {
            matches!(asked[*at], NOTHING | ROBLOX)
                && asked[at + 1..at + 8] == free[at + 1..at + 8]
                && free[*at] == NOTHING
                && plugin[*at] == PLUGIN
        })
        .collect();
    ensure!(
        fields.len() == 1,
        "{} fields of Studio's functions look like the permission they need",
        fields.len()
    );
    Ok((fields[0], asked[fields[0]]))
}

/// Runs `ask` while any script may call Stats:GetPaginatedMemoryByTexture.
pub(crate) fn with_texture_memory<T>(pid: u32, ask: impl FnOnce() -> Result<T>) -> Result<T> {
    super::probes::run(pid, "", super::probes::NativeOperation::TextureMemory)?;
    let _closed = crate::system::files::OnDrop::new(move || {
        let _ = set_permission(pid, NOTHING, ROBLOX);
    });
    set_permission(pid, ROBLOX, NOTHING)?;
    ask()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_is_the_one_field_that_fits_three_known_functions() {
        let held = |asked, plugin, elsewhere| {
            let descriptor = |class: u8, permission, other| {
                let mut bytes = vec![class; SHARED];
                bytes[0x38] = permission;
                bytes[0x18] = other;
                bytes
            };
            permission(&[
                descriptor(7, asked, 0),
                descriptor(7, NOTHING, 0),
                descriptor(9, plugin, elsewhere),
            ])
            .ok()
        };
        assert_eq!(held(ROBLOX, PLUGIN, 0), Some((0x38, ROBLOX)));
        assert_eq!(held(NOTHING, PLUGIN, 0), Some((0x38, NOTHING)));
        for (asked, plugin, elsewhere) in [(2, PLUGIN, 0), (ROBLOX, 2, 0), (ROBLOX, PLUGIN, PLUGIN)]
        {
            assert_eq!(held(asked, plugin, elsewhere), None);
        }
    }
}
