pub(crate) mod captures;
#[cfg(windows)]
mod card;
pub(crate) mod contents;
#[cfg(target_os = "linux")]
pub(crate) mod desktop;
pub(crate) mod files;
#[cfg(windows)]
mod holders;
pub(crate) mod listing;
pub(crate) mod load;
pub(crate) mod net;
pub(crate) mod path_map;
pub(crate) mod picture;
pub(crate) mod picture_diff;
pub(crate) mod pools;
#[cfg(windows)]
pub(crate) mod processes;
pub(crate) mod project_access;
pub(crate) mod text;
pub(crate) mod tools;
pub(crate) mod vector;
pub(crate) mod watch;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Has this thread give way to all others, for work that no command waits for.
pub(crate) fn give_way() {
    // SAFETY: each call concerns the calling thread alone.
    unsafe {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading as threads;
            threads::SetThreadPriority(
                threads::GetCurrentThread(),
                threads::THREAD_PRIORITY_BELOW_NORMAL,
            );
        }
        #[cfg(target_os = "linux")]
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
        #[cfg(target_os = "macos")]
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

/// The memory programs can still take without the computer swapping, in bytes.
#[cfg(target_os = "linux")]
pub(crate) fn free_memory() -> usize {
    let memory = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let free = memory
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:")?.strip_suffix("kB"));
    free.and_then(|free| free.trim().parse::<usize>().ok())
        .map_or(0, |free| free << 10)
}

#[cfg(windows)]
pub(crate) fn free_memory() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the structure is plain numbers and tells its own size.
    unsafe {
        let mut memory: MEMORYSTATUSEX = std::mem::zeroed();
        memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        match GlobalMemoryStatusEx(&mut memory) {
            0 => 0,
            _ => memory.ullAvailPhys.min(memory.ullAvailPageFile) as usize,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn free_memory() -> usize {
    fn number<T: Default>(name: &std::ffi::CStr) -> T {
        let mut value = T::default();
        let mut size = size_of::<T>();
        // SAFETY: the kernel writes at most `size` bytes of the number.
        unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
        }
        value
    }
    let percent = number::<u32>(c"kern.memorystatus_level");
    (number::<u64>(c"hw.memsize") / 100 * u64::from(percent)) as usize
}

#[test]
fn the_free_memory_is_known() {
    assert!(free_memory() > 1 << 20);
}

/// Whether what this process writes to its error stream reaches nobody.
#[cfg(windows)]
pub(crate) fn is_stderr_discarded() -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType};
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE};
    let mut mode = 0;
    // SAFETY: the handle belongs to this process, and only `mode` is written.
    unsafe {
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        stderr.is_null()
            || stderr == INVALID_HANDLE_VALUE
            || GetFileType(stderr) == FILE_TYPE_CHAR && GetConsoleMode(stderr, &mut mode) == 0
    }
}

/// Whether what this process writes to its error stream reaches nobody.
#[cfg(unix)]
pub(crate) fn is_stderr_discarded() -> bool {
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::fs::MetadataExt;
    let stderr = std::io::stderr().as_fd().try_clone_to_owned();
    let device = |file: std::fs::File| Some(file.metadata().ok()?.rdev());
    let stderr = stderr.map(|fd: OwnedFd| std::fs::File::from(fd));
    let null = std::fs::metadata("/dev/null").map(|null| null.rdev());
    stderr.map_or(true, |stderr| device(stderr) == null.ok())
}

// A poisoned lock still guards valid data here: every holder either finished
// its update or left state a later request re-validates, so waiting callers
// recover the guard instead of propagating the panic.
pub(crate) trait LockRecover<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockRecover<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
