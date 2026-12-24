//! The permission of Studio's texture count, in its reflected function.
use super::super::super::texture_memory::{SHARED, permission};
use super::*;

impl Memory {
    /// Where the permission is in the executable, and what it is in this Studio.
    pub(super) fn texture_permission(&self) -> Result<(u64, u8)> {
        let descriptors = self.build.texture_functions()?;
        let read = |at: &u64| self.read(self.loaded(*at), SHARED);
        let held = descriptors.iter().map(read).collect::<Result<Vec<_>>>()?;
        let (field, needed) = permission(&held)?;
        Ok((descriptors[0] + field as u64, needed))
    }
}

pub(crate) fn set_permission(pid: u32, from: u8, to: u8) -> Result<()> {
    let mut memory = Memory::for_process(pid, Duration::from_secs(5))?;
    memory.place = memory.selected_place(&super::super::super::target_name(pid, "")?)?;
    let (address, needed) = memory.texture_permission()?;
    if needed == from {
        set_byte(
            pid,
            &memory.build,
            address,
            u32::from(from) << 8 | u32::from(to),
        )?;
    }
    Ok(())
}
