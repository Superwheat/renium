pub(crate) mod captures;
#[cfg(windows)]
mod card;
pub(crate) mod contents;
pub(crate) mod cores;
#[cfg(target_os = "linux")]
pub(crate) mod desktop;
pub(crate) mod files;
pub(crate) mod held;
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

/// The arguments this program was given, without what Renium adds for itself.
pub(crate) fn arguments() -> Vec<std::ffi::OsString> {
    #[cfg(windows)]
    let arguments = crate::project::workflows::windows_launch::apart::arguments();
    #[cfg(not(windows))]
    let arguments = std::env::args_os().collect();
    arguments
}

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

/// Has this thread go before those of other programs, for short work that
/// somebody waits for. Linux lets no program ask for that.
pub(crate) fn go_first() {
    #[cfg(windows)]
    // SAFETY: the call concerns the calling thread alone.
    unsafe {
        use windows_sys::Win32::System::Threading as threads;
        threads::SetThreadPriority(
            threads::GetCurrentThread(),
            threads::THREAD_PRIORITY_ABOVE_NORMAL,
        );
    }
    #[cfg(target_os = "macos")]
    // SAFETY: as above.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
}

/// When this computer started: what a program wrote before that may be torn.
pub(crate) fn computer_started() -> std::time::SystemTime {
    #[cfg(windows)]
    // SAFETY: the call takes nothing and only reads a counter.
    let running = std::time::Duration::from_millis(unsafe {
        windows_sys::Win32::System::SystemInformation::GetTickCount64()
    });
    #[cfg(unix)]
    let running = {
        #[cfg(target_os = "linux")]
        const RUNNING: libc::clockid_t = libc::CLOCK_BOOTTIME;
        #[cfg(not(target_os = "linux"))]
        const RUNNING: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the call writes only the one structure it is given.
        unsafe { libc::clock_gettime(RUNNING, &raw mut time) };
        std::time::Duration::from_secs(time.tv_sec.unsigned_abs())
    };
    (std::time::SystemTime::now().checked_sub(running)).unwrap_or(std::time::UNIX_EPOCH)
}

/// Whether the computer still runs since `started`, which `computer_started`
/// told: two readings of it differ by some seconds at most.
pub(crate) fn runs_since(started: std::time::SystemTime) -> bool {
    let now = computer_started();
    let apart = (now.duration_since(started)).unwrap_or_else(|error| error.duration());
    apart < std::time::Duration::from_secs(10)
}

/// The memory of this computer, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Memory {
    /// What programs can still take without the computer swapping.
    pub(crate) free: u64,
    pub(crate) total: u64,
    /// Whether what Windows can promise to programs, with the page file, runs
    /// out before the memory itself.
    pub(crate) promised: bool,
}

pub(crate) fn free_memory() -> usize {
    memory().free as usize
}

#[cfg(target_os = "linux")]
pub(crate) fn memory() -> Memory {
    let told = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let of = |name: &str| {
        let mut lines = told.lines();
        let size = lines.find_map(|line| line.strip_prefix(name)?.strip_suffix("kB"));
        size.and_then(|size| size.trim().parse::<u64>().ok())
            .map_or(0, |size| size << 10)
    };
    Memory {
        free: of("MemAvailable:"),
        total: of("MemTotal:"),
        promised: false,
    }
}

#[cfg(windows)]
pub(crate) fn memory() -> Memory {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the structure is plain numbers and tells its own size.
    let told = unsafe {
        let mut told: MEMORYSTATUSEX = std::mem::zeroed();
        told.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut told) == 0 {
            return Memory::default();
        }
        told
    };
    what_ends_first(
        [told.ullAvailPhys, told.ullTotalPhys],
        [told.ullAvailPageFile, told.ullTotalPageFile],
    )
}

/// Of the free and all memory, and of what Windows can promise, what has less left.
#[cfg(windows)]
fn what_ends_first(memory: [u64; 2], promises: [u64; 2]) -> Memory {
    let promised = promises[0] < memory[0];
    let [free, total] = if promised { promises } else { memory };
    Memory {
        free,
        total,
        promised,
    }
}

#[cfg(windows)]
#[test]
fn what_windows_can_promise_counts_where_it_ends_first() {
    let told = |free, total, promised| Memory {
        free,
        total,
        promised,
    };
    assert_eq!(what_ends_first([4, 16], [9, 20]), told(4, 16, false));
    assert_eq!(what_ends_first([4, 16], [3, 20]), told(3, 20, true));
}

#[cfg(windows)]
#[test]
fn a_thread_gives_way_or_goes_first() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    // SAFETY: the call concerns the calling thread alone.
    let now = || unsafe { GetThreadPriority(GetCurrentThread()) };
    let told = std::thread::spawn(move || {
        give_way();
        let gives_way = now();
        go_first();
        [gives_way, now()]
    });
    assert_eq!(told.join().unwrap(), [-1, 1]);
}

#[cfg(target_os = "macos")]
pub(crate) fn memory() -> Memory {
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
    let total = number::<u64>(c"hw.memsize");
    Memory {
        free: total / 100 * u64::from(percent),
        total,
        promised: false,
    }
}

#[test]
fn the_free_memory_is_known() {
    assert!(free_memory() > 1 << 20);
    let memory = memory();
    assert!(memory.free > 1 << 20 && memory.free <= memory.total);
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

#[test]
fn what_nobody_reads_on_the_error_stream_is_known() {
    const MARK: &str = "RENIUM_TEST_ERROR_STREAM";
    if let Ok(mark) = std::env::var(MARK) {
        assert_eq!(is_stderr_discarded(), mark == "nobody");
        return;
    }
    for (mark, stream) in [
        ("somebody", std::process::Stdio::piped()),
        ("nobody", std::process::Stdio::null()),
    ] {
        let test = "system::what_nobody_reads_on_the_error_stream_is_known";
        let ran = tools::hidden_command(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(MARK, mark)
            .stderr(stream)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(said.contains(" 1 passed;"), "{mark}: {said}");
    }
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
