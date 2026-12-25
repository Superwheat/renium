//! The permission of Studio's texture count, in its reflected function.
use super::super::texture_memory::{FUNCTIONS, SHARED, permission};
use super::*;

/// The three functions in Studio's image, and which image that is.
fn descriptors(studio: &ModuleEntry) -> Result<(Vec<usize>, [u32; 3])> {
    static DESCRIPTORS: PerBuild<(Vec<usize>, [u32; 3])> = PerBuild::new();
    DESCRIPTORS.get(&studio.path, |image| {
        let descriptors = FUNCTIONS.map(|(class, name)| {
            let class = match class {
                "StatsService" => "StatsService@Stats",
                class => class,
            };
            Ok(reflection::registration(image, class, name)?.descriptor)
        });
        Ok((
            descriptors.into_iter().collect::<Result<_>>()?,
            image.image_stamp,
        ))
    })
}

/// Where the permission is in this Studio, and what it is.
fn find(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<(usize, u8)> {
    let (descriptors, stamp) = descriptors(studio)?;
    verify_loaded_image(memory, studio, stamp)?;
    let held = descriptors
        .iter()
        .map(|descriptor| memory.read_vec(studio.base + descriptor, SHARED))
        .collect::<Result<Vec<_>>>()?;
    let (field, needed) = permission(&held)?;
    Ok((studio.base + descriptors[0] + field, needed))
}

pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    if memory.file.is_some() {
        return Ok(serde_json::json!({"functions": descriptors(studio)?.0,
            "runningOnly": "the permission they need"}));
    }
    let (address, needed) = find(memory, studio)?;
    Ok(serde_json::json!({"permission": address - studio.base, "needed": needed}))
}

pub(crate) fn set_permission(pid: u32, from: u8, to: u8) -> Result<()> {
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::TextureMemory, "")?;
    let current_modules = memory.modules()?;
    let studio = studio_module(&current_modules)?;
    let (address, needed) = find(&memory, studio)?;
    if needed == from {
        memory.write(address, &[to])?;
    }
    Ok(())
}
