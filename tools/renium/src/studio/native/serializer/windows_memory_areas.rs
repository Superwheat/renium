//! Studio's allocator gives free memory back to the system in small pieces and
//! takes them again later. On Linux each piece stays an area of its own, and a
//! process may have only so many: 65,530 on some systems. A Studio with a large
//! place reached that and crashed. Pages whose content is only forgotten stay
//! one area, and the system gets their memory all the same.
use serde_json::{Value, json};

use super::super::{host, probes::Unjudged};
use super::*;

const LIBRARY: &str = "mimalloc.dll";
/// Whether pages are given back, by the allocator's own name.
const OPTION: &str = "purge_decommits";
/// The state of an option that is not looked up in the environment any more.
const SET: u32 = 2;

/// Where the option is in the library: its value, its state, its number and
/// its name, by which it is found.
fn option_in(image: &[u8], base: usize) -> Option<usize> {
    let name = format!("\0{OPTION}\0");
    let name = 1 + (image.windows(name.len())).position(|bytes| bytes == name.as_bytes())?;
    let name = ((base + name) as u64).to_le_bytes();
    let named = image.chunks_exact(8).position(|bytes| bytes == name)?;
    named.checked_sub(2).map(|option| option * 8)
}

fn find<'a>(memory: &ProcessMemory, loaded: &'a [ModuleEntry]) -> Result<(&'a ModuleEntry, usize)> {
    let library = (loaded.iter())
        .find(|module| module.name.eq_ignore_ascii_case(LIBRARY))
        .ok_or(Unjudged::Unsupported("This Studio has another allocator"))?;
    let image = memory.read_vec(library.base, library.size)?;
    let option = option_in(&image, library.base)
        .with_context(|| format!("{LIBRARY} no longer has the option {OPTION}"))?;
    Ok((library, option))
}

pub(super) fn probe(memory: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<Value> {
    if !host::serves() {
        return Err(Unjudged::Unsupported("Only Linux limits the areas of a process").into());
    }
    let (library, option) = find(memory, loaded)?;
    Ok(json!({"module": library.name, "optionRva": option,
        "givesBack": memory.read_u32(library.base + option)? != 0}))
}

pub(super) fn keep_whole(pid: u32) -> Result<()> {
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::MemoryAreas, "")?;
    let loaded = memory.modules()?;
    let (library, option) = find(&memory, &loaded)?;
    let forgets = [0, SET].map(u32::to_le_bytes).concat();
    memory.write(library.base + option, &forgets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_option_is_found_by_its_name() {
        let base = 0x1_8000_0000;
        let mut image = b"\0\0\0reset_purge_decommits\0purge_decommits\0".to_vec();
        image.resize(48, 0);
        let options = image.len();
        for (number, name) in [(4_u32, 3), (5, 25), (6, 0)] {
            for field in [1, SET, number, 0] {
                image.extend(field.to_le_bytes());
            }
            image.extend((base as u64 + name).to_le_bytes());
            image.extend(0_u64.to_le_bytes());
        }
        assert_eq!(option_in(&image, base), Some(options + 32));
        assert_eq!(option_in(&image, base + 8), None);
    }
}
