//! NVIDIA's driver keeps the shaders it made for Studio in files that it reads
//! whole before Studio draws, one for each Studio that runs beside another. A
//! game in Play adds up to a megabyte a second: at 16 GB each Studio of a test
//! started 10 to 15 seconds later and an Edit window up to a minute. The driver
//! begins a new file where one is missing, so a large one goes once no Studio
//! uses it.
use std::collections::BTreeSet;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQueryEx};
use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows_sys::Win32::System::Threading::{
    INFINITE, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ,
    WaitForSingleObject,
};

use crate::system::LockRecover as _;

const LARGE: u64 = 256 << 20;
/// Studios that run together number their files upwards from the first one's.
const TOGETHER: u64 = 16;

/// Keeps the files of this Studio and of those beside it small.
pub(crate) fn keep_small(pid: u32) {
    static WATCHED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    if !WATCHED.lock_recover().insert(pid) {
        return;
    }
    std::thread::spawn(move || {
        const ACCESS: u32 = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE;
        let studio = unsafe { OpenProcess(ACCESS, 0, pid) };
        if !studio.is_null() {
            let studio = unsafe { OwnedHandle::from_raw_handle(studio) };
            let files = files_of(&studio);
            files.iter().for_each(|file| remove_large(file));
            unsafe { WaitForSingleObject(studio.as_raw_handle(), INFINITE) };
            files.iter().for_each(|file| remove_large(file));
        }
        WATCHED.lock_recover().remove(&pid);
    });
}

fn files_of(studio: &OwnedHandle) -> Vec<PathBuf> {
    let studio = studio.as_raw_handle();
    let mut files = Vec::new();
    let mut region = unsafe { std::mem::zeroed::<MEMORY_BASIC_INFORMATION>() };
    let mut at = std::ptr::null();
    while unsafe { VirtualQueryEx(studio, at, &mut region, size_of_val(&region)) } != 0 {
        at = region.BaseAddress.wrapping_byte_add(region.RegionSize);
        if region.Type != MEM_MAPPED {
            continue;
        }
        let mut name = [0; 1024];
        let length =
            unsafe { K32GetMappedFileNameW(studio, region.BaseAddress, name.as_mut_ptr(), 1024) };
        let name = std::ffi::OsString::from_wide(&name[..length as usize]);
        let file =
            Path::new(r"\\?\GLOBALROOT").join(name.to_string_lossy().trim_start_matches('\\'));
        if number(&file).is_some() && !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

fn number(file: &Path) -> Option<u64> {
    let folder = file.parent()?;
    (folder.ends_with(r"NVIDIA\DXCache") && file.extension()? == "nvph")
        .then(|| u64::from_str_radix(file.file_stem()?.to_str()?, 16).ok())?
}

/// The driver shares its open files with nobody, so one in use stays.
fn remove_large(file: &Path) {
    let first = number(file).unwrap_or_default();
    for number in first.saturating_sub(TOGETHER)..=first.saturating_add(TOGETHER) {
        let file = file.with_file_name(format!("{number:016x}.nvph"));
        if std::fs::metadata(&file).is_ok_and(|found| found.len() > LARGE) {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::ptr::null;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
    };

    #[test]
    fn large_files_of_a_studio_go_unless_one_uses_them() {
        let folder = crate::tests::support::temp_dir("shaders").join(r"NVIDIA\DXCache");
        std::fs::create_dir_all(&folder).unwrap();
        let make = |name: &str, length: u64| {
            let file = folder.join(name);
            File::create(&file).unwrap().set_len(length).unwrap();
            file
        };
        let own = make("fc52a93c63b1de42.nvph", 1 << 16);
        let used = make("fc52a93c63b1de43.nvph", LARGE + 1);
        let large = make("fc52a93c63b1de44.nvph", LARGE + 1);
        let small = make("fc52a93c63b1de45.nvph", LARGE);
        let other = make("fc52a93ca039d299.nvph", LARGE + 1);

        let file = File::open(&own).unwrap();
        let view = unsafe {
            let mapping =
                CreateFileMappingW(file.as_raw_handle(), null(), PAGE_READONLY, 0, 0, null());
            let mapping = OwnedHandle::from_raw_handle(mapping);
            MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, 0)
        };
        let this = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                0,
                std::process::id(),
            )
        };
        let files = files_of(&unsafe { OwnedHandle::from_raw_handle(this) });
        let names = files.iter().filter_map(|file| file.file_name());
        assert_eq!(names.collect::<Vec<_>>(), [own.file_name().unwrap()]);
        unsafe { UnmapViewOfFile(view) };

        let driver = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&used)
            .unwrap();
        remove_large(&files[0]);
        let left = |file: &PathBuf| file.exists();
        assert_eq!(
            [&own, &used, &large, &small, &other].map(left),
            [true, true, false, true, true]
        );
        drop(driver);
        remove_large(&files[0]);
        assert!(!used.exists());
        drop(file);
        // The sizes are real on Windows: half a gigabyte with each run.
        std::fs::remove_dir_all(folder.ancestors().nth(2).unwrap()).unwrap();
    }
}
