//! Studio's memory for Luau and its allocator give free pages back to the
//! system in small pieces and take them again later. On Linux each piece
//! becomes an area of its own, and a process may have only so many: 65,530 on
//! some systems. A Studio with a large place reached that and crashed. Pages
//! whose content is only forgotten stay one area, and the system gets their
//! memory all the same.
use serde_json::{Value, json};

use super::super::{host, probes::Unjudged};
use super::layout::{holder, imported};
use super::*;

const ALLOCATOR: &str = "mimalloc.dll";
const GIVE_BACK: &str = "VirtualFree";

/// Where Studio and its allocator call the function that gives memory back.
fn slots(memory: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<Vec<usize>> {
    static SLOTS: PerBuild<(Vec<usize>, [u32; 3])> = PerBuild::new();
    let mut slots = Vec::new();
    for module in std::iter::once(studio_module(loaded)?).chain(find_module(loaded, ALLOCATOR)) {
        let (found, stamp) = SLOTS.get(&module.path, |image| {
            let found = imported(image, &[GIVE_BACK])?;
            anyhow::ensure!(!found.is_empty(), "It no longer imports {GIVE_BACK}");
            Ok((
                found.into_iter().map(|(_, slot)| slot).collect(),
                image.image_stamp,
            ))
        })?;
        verify_loaded_image(memory, module, stamp)?;
        slots.extend(found.into_iter().map(|slot| module.base + slot));
    }
    Ok(slots)
}

pub(super) fn probe(memory: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<Value> {
    if !host::serves() {
        return Err(Unjudged::Unsupported("Only Linux limits the areas of a process").into());
    }
    let slots = slots(memory, loaded)?;
    let held = (slots.iter())
        .map(|&slot| Ok(holder(memory, loaded, slot)?.starts_with("renium-studio-helper")))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"calls": slots.len(), "givesBack": held.contains(&false)}))
}

pub(super) fn keep_whole(pid: u32) -> Result<()> {
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::MemoryAreas, "")?;
    let loaded = memory.modules()?;
    let mut slots = slots(&memory, &loaded)?;
    slots.push(0);
    let helper = ensure_helper_loaded(&memory, &loaded)?;
    let bytes = (slots.iter())
        .flat_map(|slot| slot.to_le_bytes())
        .collect::<Vec<_>>();
    let mut input = memory.allocate(bytes.len())?;
    memory.write(input.address, &bytes)?;
    let status = input.run(helper.export("ReniumKeepPages")?, REMOTE_TIMEOUT)?;
    anyhow::ensure!(status == 0, "Studio's memory stays in pieces ({status})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    use windows_sys::Win32::System::Memory::{
        MEM_DECOMMIT, MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualAlloc, VirtualFree, VirtualQuery,
    };

    type Free = unsafe extern "system" fn(*mut c_void, usize, u32) -> i32;

    #[test]
    fn pages_given_back_stay_in_their_area_until_all_of_it_goes() {
        let state = |address: *mut c_void| {
            let mut found = unsafe { std::mem::zeroed::<MEMORY_BASIC_INFORMATION>() };
            unsafe { VirtualQuery(address, &mut found, size_of_val(&found)) };
            (found.State, found.RegionSize)
        };
        // Another test of this process looks for the helper by its name.
        let path = crate::tests::support::temp_dir("pages").join("pages.dll");
        let helper = Path::new(env!("OUT_DIR")).join("renium-studio-helper.dll");
        std::fs::copy(helper, &path).unwrap();
        let library = unsafe { LoadLibraryW(wide(path).as_ptr()) };
        let keep = unsafe { GetProcAddress(library, c"ReniumKeepPages".as_ptr().cast()) }.unwrap();
        let keep: unsafe extern "system" fn(*const *mut Free) -> u32 = unsafe { transmute(keep) };
        let mut slot: Free = VirtualFree;
        assert_eq!(unsafe { keep([&raw mut slot, null_mut()].as_ptr()) }, 0);

        let size = 16 * 4096;
        let kinds = MEM_COMMIT | MEM_RESERVE;
        let pages = unsafe { VirtualAlloc(null(), size, kinds, PAGE_READWRITE) };
        assert_ne!(unsafe { slot(pages.add(4 * 4096), 4096, MEM_DECOMMIT) }, 0);
        assert_eq!(state(pages), (MEM_COMMIT, size));
        assert_ne!(unsafe { slot(pages, 0, MEM_RELEASE) }, 0);
        assert_eq!(state(pages).0, MEM_FREE);
    }
}
