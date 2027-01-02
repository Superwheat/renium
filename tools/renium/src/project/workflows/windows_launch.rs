//! Start Studio without activating its first window. Rust's stable Command API
//! does not expose STARTUPINFO.wShowWindow (including our Rust 1.89 minimum).
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, OpenEventW, OpenProcess, ResetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, GetWindowThreadProcessId, HHOOK, HOOKPROC, IsWindowVisible,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, SetPropW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_CALLWNDPROC, WH_CBT, WM_NULL,
};

pub(crate) mod apart;

use apart::{Start, Started};

use crate::studio::game_mouse::Held;
use crate::studio::native::serializer::host;
use crate::system::LockRecover;
use crate::system::processes::{self, Process};

/// How a Studio that answers its messages is asked, and how long, in ms.
const ANSWER: (u32, u32) = (SMTO_ABORTIFHUNG | SMTO_BLOCK, 2000);
const UOI_NAME: u32 = 2;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const DESKTOP_ENUMERATE: u32 = 0x0040;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetProcessWindowStation() -> *mut core::ffi::c_void;
    fn GetThreadDesktop(thread: u32) -> *mut core::ffi::c_void;
    fn GetUserObjectInformationW(
        object: *mut core::ffi::c_void,
        index: u32,
        info: *mut core::ffi::c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn OpenDesktopW(
        desktop: *const u16,
        flags: u32,
        inherit: i32,
        desired_access: u32,
    ) -> *mut core::ffi::c_void;
    fn EnumDesktopWindows(
        desktop: *mut core::ffi::c_void,
        callback: windows_sys::Win32::UI::WindowsAndMessaging::WNDENUMPROC,
        lparam: isize,
    ) -> i32;
    fn CloseDesktop(desktop: *mut core::ffi::c_void) -> i32;
}

fn object_name(object: *mut core::ffi::c_void) -> Option<String> {
    let mut name = [0u16; 256];
    let mut needed = 0u32;
    let read = !object.is_null()
        && unsafe {
            GetUserObjectInformationW(
                object,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                std::mem::size_of_val(&name) as u32,
                &mut needed,
            )
        } != 0;
    let length = name.iter().position(|unit| *unit == 0)?;
    read.then(|| String::from_utf16_lossy(&name[..length]))
}

pub(crate) fn thread_desktop_name() -> Option<String> {
    object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) })
}

pub(crate) fn visible_desktop_wide() -> Option<Vec<u16>> {
    object_name(unsafe { GetProcessWindowStation() })?
        .eq_ignore_ascii_case("WinSta0")
        .then(|| "WinSta0\\Default\0".encode_utf16().collect())
}

fn build_unicode_environment<I, K, V>(entries: I, removed: &[&str]) -> Vec<u16>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut kept: Vec<(Vec<u16>, Vec<u16>, Vec<u16>)> = entries
        .into_iter()
        .filter_map(|(key, value)| {
            let key_os = key.as_ref();
            if key_os
                .to_str()
                .is_some_and(|text| removed.iter().any(|drop| text.eq_ignore_ascii_case(drop)))
            {
                return None;
            }
            let key_wide: Vec<u16> = key_os.encode_wide().collect();
            let value_wide: Vec<u16> = value.as_ref().encode_wide().collect();
            if key_wide.contains(&0) || value_wide.contains(&0) {
                return None;
            }
            let sort_key: Vec<u16> = key_wide
                .iter()
                .map(|&unit| {
                    if unit <= 0x7f {
                        (unit as u8).to_ascii_uppercase() as u16
                    } else {
                        unit
                    }
                })
                .collect();
            Some((sort_key, key_wide, value_wide))
        })
        .collect();
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    let mut block = Vec::new();
    for (_, key, value) in kept {
        block.extend_from_slice(&key);
        block.push(b'=' as u16);
        block.extend_from_slice(&value);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// For a command that is going to start a process of Renium.
pub(crate) fn turn_to_explorer() {
    apart::turn_to_explorer();
}

/// Has the next program start at once, also where Explorer has to start it.
pub(crate) fn expect_start() -> crate::system::files::OnDrop<impl FnOnce()> {
    apart::expect()
}

/// Starts a hidden program in `folder`, or else where this one runs.
pub(crate) fn spawn_detached_on_visible_desktop(
    executable: &Path,
    arguments: &[&OsStr],
    folder: Option<&Path>,
    removed_env: &[&str],
) -> std::io::Result<u32> {
    let start = Start::new(executable, arguments, removed_env)?;
    let started = start.hidden().within(folder).run()?;
    Ok(started.pid)
}

const LAUNCH_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-launch.dll"));

fn launch_module_bytes(studio_executable: Option<&Path>) -> std::borrow::Cow<'static, [u8]> {
    studio_executable
        .and_then(|exe| {
            crate::studio::native::patches::helper_bytes_for_executable(
                exe,
                crate::studio::native::patches::HelperKind::Launch,
            )
        })
        .map(std::borrow::Cow::Owned)
        .unwrap_or(std::borrow::Cow::Borrowed(LAUNCH_BYTES))
}

fn launch_module_path_in_with_bytes(base: &Path, bytes: &[u8]) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let short_hash = u64::from_le_bytes(digest[..8].try_into().unwrap());
    let directory = crate::system::files::expand_short_names(base.to_path_buf()).join(format!(
        "launch-{}-{short_hash:016x}",
        env!("CARGO_PKG_VERSION")
    ));
    let path = directory.join("renium-launch.dll");
    if std::fs::read(&path).ok().as_deref() != Some(bytes) {
        crate::system::files::atomic_write_file(&path, bytes)?;
    }
    Ok(path)
}

pub(crate) fn launch_module_path_for(studio_executable: Option<&Path>) -> Result<PathBuf> {
    let base = crate::app::update::user_data_dir()
        .map(|dir| dir.join("native"))
        .unwrap_or_else(|_| std::env::temp_dir().join("renium-native"));
    let bytes = launch_module_bytes(studio_executable);
    launch_module_path_in_with_bytes(&base, &bytes)
}

/// The launch guard, loaded before a Studio starts: its first window comes
/// as soon as the process has read its settings.
pub(crate) struct LaunchModule(usize);

impl LaunchModule {
    fn load(studio_executable: Option<&Path>) -> Result<Self> {
        Self::at(&launch_module_path_for(studio_executable)?)
    }

    pub(crate) fn at(path: &Path) -> Result<Self> {
        Ok(Self(load_launch_module(path)? as usize))
    }

    fn handle(&self) -> HMODULE {
        self.0 as HMODULE
    }

    fn entry(&self, name: &std::ffi::CStr) -> Result<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self.handle(), name.as_ptr().cast()) }
            .with_context(|| format!("Studio launch guard omitted {name:?}"))
    }

    fn hook(&self, name: &std::ffi::CStr) -> Result<HOOKPROC> {
        let entry = self.entry(name)?;
        Ok(Some(unsafe {
            std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(i32, usize, isize) -> isize,
            >(entry)
        }))
    }
}

impl Drop for LaunchModule {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.handle()) };
    }
}

fn load_launch_module(path: &Path) -> Result<HMODULE> {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(std::io::Error::last_os_error()).context("Could not load Studio launch guard");
    }
    Ok(module)
}

fn armed_event_name(pid: u32) -> Vec<u16> {
    format!("Local\\renium-launch-armed-{pid}\0")
        .encode_utf16()
        .collect()
}

fn is_process_armed(pid: u32) -> bool {
    let name = armed_event_name(pid);
    let event = unsafe { OpenEventW(SYNCHRONIZE, 0, name.as_ptr()) };
    let ready = unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0;
    unsafe { CloseHandle(event) };
    ready
}

fn visit_process_windows(pid: u32, visit: &mut dyn FnMut(HWND, u32) -> bool) {
    struct Search<'a> {
        pid: u32,
        visit: &'a mut dyn FnMut(HWND, u32) -> bool,
    }
    unsafe extern "system" fn each(
        window: HWND,
        parameter: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::BOOL {
        let search = unsafe { &mut *(parameter as *mut Search) };
        let mut owner = 0u32;
        let thread_id = unsafe { GetWindowThreadProcessId(window, &mut owner) };
        (owner != search.pid || thread_id == 0 || (search.visit)(window, thread_id)) as i32
    }
    let mut search = Search { pid, visit };
    let default_desktop_name: Vec<u16> = "Default\0".encode_utf16().collect();
    let desktop = unsafe {
        OpenDesktopW(
            default_desktop_name.as_ptr(),
            0,
            0,
            DESKTOP_READOBJECTS | DESKTOP_ENUMERATE,
        )
    };
    if !desktop.is_null() {
        unsafe {
            EnumDesktopWindows(desktop, Some(each), &mut search as *mut Search as isize);
            CloseDesktop(desktop);
        }
    } else {
        unsafe { EnumWindows(Some(each), &mut search as *mut Search as isize) };
    }
}

fn find_process_window(pid: u32) -> Option<(HWND, u32)> {
    let mut found = None;
    visit_process_windows(pid, &mut |window, thread_id| {
        let visible = unsafe { IsWindowVisible(window) } != 0;
        if visible || found.is_none() {
            found = Some((window, thread_id));
        }
        !visible
    });
    found
}

// Quote each argument using Windows CRT rules. Keeping UTF-16 preserves paths
// containing non-ASCII characters and avoids any shell interpretation.
fn append_argument(output: &mut Vec<u16>, argument: &OsStr) -> Result<()> {
    output.push(b'"' as u16);
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        match unit {
            0 => bail!("Studio launch arguments cannot contain NUL"),
            92 => slashes += 1,
            _ => {
                let count = if unit == 34 { slashes * 2 + 1 } else { slashes };
                output.extend(std::iter::repeat_n(92, count));
                output.push(unit);
                slashes = 0;
            }
        }
    }
    output.extend(std::iter::repeat_n(92, slashes * 2));
    output.push(b'"' as u16);
    Ok(())
}

pub(crate) fn spawn(executable: &Path, arguments: &[&OsStr]) -> Result<u32> {
    let guard = LaunchModule::load(Some(executable));
    let started = Start::new(executable, arguments, &[])
        .and_then(|start| start.run())
        .with_context(|| {
            format!(
                "Failed to launch {} in the background",
                executable.display()
            )
        })?;
    let pid = started.pid;
    attach_new_process_guard(started, guard);
    Ok(pid)
}

fn attach_new_process_guard(started: Started, guard: Result<LaunchModule>) {
    let pid = started.pid;
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    std::thread::spawn(move || {
        let armed = guard.and_then(|guard| {
            let timeout = Duration::from_secs(20);
            let process = started.process.as_raw_handle();
            wait_and_arm_thread(pid, started.thread, process, timeout, &guard)
        });
        if let Err(error) = armed {
            crate::app::output::log_global(
                1,
                format_args!("[renium] Studio {pid} may open in front: {error:#}"),
            );
        }
        let _ = done_tx.try_send(());
    });
    let _ = done_rx.recv_timeout(Duration::from_secs(4));
}

fn wait_and_arm_thread(
    pid: u32,
    main_thread_id: u32,
    process_handle: HANDLE,
    timeout: Duration,
    guard: &LaunchModule,
) -> Result<()> {
    if is_process_armed(pid) {
        return Ok(());
    }
    let event_name = armed_event_name(pid);
    let armed_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, event_name.as_ptr()) };
    if armed_event.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("Could not create Studio launch guard event");
    }
    let _close_event = crate::system::files::OnDrop::new(|| unsafe {
        CloseHandle(armed_event);
    });
    let hook_proc = guard.hook(here(c"ReniumBootstrapCbtHook"))?;
    let handles = [armed_event, process_handle];
    let deadline = Instant::now() + timeout;
    let mut hook: HHOOK = std::ptr::null_mut();
    let result = (|| -> Result<()> {
        while Instant::now() < deadline {
            if hook.is_null() {
                hook =
                    unsafe { SetWindowsHookExW(WH_CBT, hook_proc, guard.handle(), main_thread_id) };
            }
            let wait_ms = if hook.is_null() { 10 } else { 200 };
            let status = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if status == WAIT_OBJECT_0 || status == WAIT_OBJECT_0 + 1 {
                return Ok(());
            }
            if let Some((_, window_tid)) = find_process_window(pid)
                && window_tid != main_thread_id
            {
                let _ = protect_new_process(pid);
                if is_process_armed(pid) {
                    return Ok(());
                }
            }
        }
        Ok(())
    })();
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
    result
}

/// Guards a Studio that starts now: until the user visits it, it stays under
/// every other window.
fn protect_new_process(pid: u32) -> Result<()> {
    arm_process(pid, c"ReniumBootstrapCallWndProc")
}

/// Guards a Studio that is open already, where the user may have it in view.
pub(crate) fn protect_process(pid: u32) -> Result<()> {
    arm_process(pid, c"ReniumBootstrapOpened")
}

fn arm_process(pid: u32, hook: &std::ffi::CStr) -> Result<()> {
    if is_process_armed(pid) {
        return Ok(());
    }
    call_on_ui_thread(pid, here(hook), 0, ANSWER)
}

/// On Linux the window manager decides who gets the focus, and the guard would
/// refuse what the user picks in its taskbar, which is no window of Wine.
fn here(hook: &std::ffi::CStr) -> &std::ffi::CStr {
    match host::serves() {
        true => c"ReniumKeepBehind",
        false => hook,
    }
}

/// Guards the Studio that Renium on Linux started.
pub(crate) fn protect_started(pid: u32) -> Result<()> {
    let guard = LaunchModule::load(None)?;
    arm_started(pid, &guard)
}

fn arm_started(pid: u32, guard: &LaunchModule) -> Result<()> {
    let Some(thread_id) = first_thread_of(pid) else {
        return protect_new_process(pid);
    };
    let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        return Err(std::io::Error::last_os_error()).context("Could not watch Studio start");
    }
    let _close = crate::system::files::OnDrop::new(|| unsafe {
        CloseHandle(process);
    });
    wait_and_arm_thread(pid, thread_id, process, Duration::from_secs(20), guard)
}

/// Joins a Studio the user opened to the others before it reads its sign-in.
/// Its UI thread can stay busy until shortly before that.
pub(crate) fn keep_sign_in(pid: u32) -> Result<()> {
    if is_process_armed(pid) {
        return Ok(());
    }
    call_on_ui_thread(pid, c"ReniumKeepSignIn", 0, (SMTO_BLOCK, 20_000))
}

pub(crate) fn keep_layout(pid: u32) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while layout_window(pid).is_none() && Instant::now() < deadline {
        call_on_ui_thread(pid, c"ReniumKeepLayout", 0, ANSWER)?;
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

/// Studio mutes its sound once its application turns inactive. While this
/// lives, it counts as active wherever the focus goes, so a recording hears it;
/// neither the window in front nor the focus of its game view changes.
pub(crate) struct Heard {
    pid: u32,
    recording: usize,
}

pub(crate) fn hear(pid: u32) -> Result<Heard> {
    let name: Vec<u16> = format!("Local\\renium-recorded-{pid}\0")
        .encode_utf16()
        .collect();
    let recording = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    if recording.is_null() {
        return Err(std::io::Error::last_os_error()).context("Could not mark Studio as recorded");
    }
    let told = recording_changed(pid).and_then(|()| {
        if unsafe { WaitForSingleObject(recording, 0) } == WAIT_OBJECT_0 {
            return Ok(());
        }
        layout_status(pid)?;
        bail!("Studio's window did not answer");
    });
    if let Err(error) = told {
        unsafe { CloseHandle(recording) };
        return Err(error);
    }
    Ok(Heard {
        pid,
        recording: recording as usize,
    })
}

impl Drop for Heard {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.recording as HANDLE) };
        let _ = recording_changed(self.pid);
    }
}

fn recording_changed(pid: u32) -> Result<()> {
    call_on_ui_thread(pid, c"ReniumRecordingChanged", 1, ANSWER)
}

fn layout_window(pid: u32) -> Option<(HWND, i32)> {
    let name: Vec<u16> = "ReniumLayout\0".encode_utf16().collect();
    let mut found = None;
    visit_process_windows(pid, &mut |window, _| {
        let state = unsafe { GetPropW(window, name.as_ptr()) } as usize as i32;
        if state != 0 {
            found = Some((window, state));
        }
        state == 0
    });
    found
}

pub(crate) fn note_settings_change(pid: u32) {
    if let Some((window, _)) = layout_window(pid) {
        let name: Vec<u16> = "ReniumSettingsChange\0".encode_utf16().collect();
        unsafe { SetPropW(window, name.as_ptr(), GetTickCount() as usize as HANDLE) };
    }
}

pub(crate) fn layout_status(pid: u32) -> Result<()> {
    let (_, state) =
        layout_window(pid).context("Renium has not reached this Studio's main window")?;
    let guard = LaunchModule::load(None)?;
    let missing = guard.entry(c"ReniumLayoutNeed")?;
    let missing = unsafe {
        let missing = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn(i32) -> *const std::ffi::c_char,
        >(missing)(state);
        (!missing.is_null()).then(|| std::ffi::CStr::from_ptr(missing).to_string_lossy())
    };
    match missing {
        Some(name) => bail!("This Studio build lacks {name}"),
        None => Ok(()),
    }
}

// Attach a thread-scoped window guard to an existing Studio UI thread using
// standard Win32 message hooks (no remote memory allocation or remote threads).
fn call_on_ui_thread(
    pid: u32,
    hook: &std::ffi::CStr,
    parameter: usize,
    limit: (u32, u32),
) -> Result<()> {
    answers_on_ui_thread(pid, hook, parameter, limit).map(drop)
}

/// Whether the window took it within the limit: a busy one does not.
fn answers_on_ui_thread(
    pid: u32,
    hook: &std::ffi::CStr,
    parameter: usize,
    (flags, wait_ms): (u32, u32),
) -> Result<bool> {
    let Some((window, thread_id)) = find_process_window(pid) else {
        return Ok(false);
    };
    let guard = LaunchModule::load(None)?;
    let hook_proc = guard.hook(hook)?;
    let hook = unsafe { SetWindowsHookExW(WH_CALLWNDPROC, hook_proc, guard.handle(), thread_id) };
    if hook.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("Could not attach Studio window guard");
    }
    let _unhook = crate::system::files::OnDrop::new(|| unsafe {
        UnhookWindowsHookEx(hook);
    });
    let mut ignored = 0usize;
    let answered =
        unsafe { SendMessageTimeoutW(window, WM_NULL, parameter, 0, flags, wait_ms, &mut ignored) };
    Ok(answered != 0)
}

/// Watches for newly spawned child `RobloxStudioBeta.exe` processes under an
/// Edit Studio (for multi-client `rbx play -n N`) and attaches the thread-scoped
/// `WH_CBT` launch guard from outside Studio without hooking `CreateProcessW`.
pub(crate) struct ChildLaunchGuard {
    stop: Option<mpsc::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ChildLaunchGuard {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn watch_and_protect_children(
    parent_pid: u32,
    baseline: HashSet<u32>,
    early_players: bool,
) -> ChildLaunchGuard {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let _early = early_players.then(|| named_event(&format!("early-players-{parent_pid}")));
        let guard = LaunchModule::load(None).map(std::sync::Arc::new).ok();
        let mut known = baseline;
        known.insert(parent_pid);
        loop {
            let running = processes::running().unwrap_or_default();
            for pid in new_child_studio_pids(&running, &mut known) {
                crate::studio::input::answer_start_of(pid);
                if let Some(guard) = guard.clone() {
                    std::thread::spawn(move || arm_started(pid, &guard));
                }
            }
            match stop_rx.recv_timeout(Duration::from_millis(15)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    });
    ChildLaunchGuard {
        stop: Some(stop_tx),
        worker: Some(worker),
    }
}

fn event_name(what: &str) -> Vec<u16> {
    format!("Local\\renium-{what}\0").encode_utf16().collect()
}

/// Tells Studios something for as long as the result lives.
fn named_event(what: &str) -> impl Sized + use<> {
    let name = event_name(what);
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) } as usize;
    crate::system::files::OnDrop::new(move || unsafe {
        CloseHandle(event as HANDLE);
    })
}

/// Has a Studio that began before they were known read where its panels load.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    call_on_ui_thread(pid, c"ReniumFindPanels", 0, ANSWER)
}

/// While the result lives, the tests of Studio `pid` start without the panels
/// that only a person looks at. Studio loads them once one uses the window.
pub(crate) fn without_panels(pid: u32) -> impl Sized + use<> {
    static WATCHES: AtomicBool = AtomicBool::new(false);
    const LOOK: Duration = Duration::from_secs(4);
    let held = format!("panels-held-{pid}");
    let holds = named_event(&held);
    note_tools();
    if !WATCHES.swap(true, Ordering::AcqRel) {
        std::thread::spawn(move || {
            while is_told(&held) || is_told("panels-missing") {
                std::thread::sleep(LOOK);
                note_tools();
            }
            WATCHES.store(false, Ordering::Release);
        });
    }
    holds
}

/// While the result lives, the game of a test in Studio `pid` gets the user's
/// mouse only once they click into it. Each test that starts begins anew.
pub(crate) fn hold_mouse(pid: u32, starts: bool) -> Result<Held> {
    let name = event_name(&format!("test-{pid}"));
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    if event.is_null() {
        return Err(std::io::Error::last_os_error()).context("Could not mark the test");
    }
    if starts {
        unsafe { ResetEvent(event) };
    }
    let event = event as usize;
    let _by = Box::new(crate::system::files::OnDrop::new(move || unsafe {
        CloseHandle(event as HANDLE);
    }));
    let step = if starts { 1 } else { 2 };
    let told = answers_on_ui_thread(pid, c"ReniumKeepMouse", step, ANSWER)?;
    Ok(Held { told, _by })
}

/// Tells Studios whether an agent uses Studio's own tools. Its Assistant
/// answers them, so a test loads that one then.
fn note_tools() {
    static TOOLS: Mutex<Option<Box<dyn std::any::Any + Send>>> = Mutex::new(None);
    let running = processes::running().unwrap_or_default();
    let runs = (running.iter()).any(|one| one.name.eq_ignore_ascii_case("StudioMCP.exe"));
    let mut tools = TOOLS.lock_recover();
    if runs != tools.is_some() {
        *tools = runs.then(|| Box::new(named_event("studio-tools")) as _);
    }
}

fn is_told(what: &str) -> bool {
    let event = unsafe { OpenEventW(SYNCHRONIZE, 0, event_name(what).as_ptr()) };
    unsafe { CloseHandle(event) != 0 }
}

/// Does so while a test starts, for Renium on Linux.
pub(crate) fn hold_panels(pid: u32, starts: bool) -> Result<()> {
    static HELD: Mutex<Option<Box<dyn std::any::Any + Send>>> = Mutex::new(None);
    *HELD.lock_recover() = starts.then(|| Box::new(without_panels(pid)) as _);
    Ok(())
}

/// Does so while a test starts, for Renium on Linux.
pub(crate) fn protect_children(pid: u32, starts: bool, early_players: bool) -> Result<()> {
    static GUARD: Mutex<Option<ChildLaunchGuard>> = Mutex::new(None);
    *GUARD.lock_recover() = starts.then(|| {
        let mut known = HashSet::from([pid]);
        new_child_studio_pids(&processes::running().unwrap_or_default(), &mut known);
        watch_and_protect_children(pid, known, early_players)
    });
    Ok(())
}

fn new_child_studio_pids(running: &[Process], known: &mut HashSet<u32>) -> Vec<u32> {
    let mut discovered = Vec::new();
    loop {
        let mut added = false;
        for process in running {
            if known.contains(&process.parent) && process.is_studio() && known.insert(process.pid) {
                discovered.push(process.pid);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    discovered
}

fn first_thread_of(pid: u32) -> Option<u32> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return None;
    }
    let _close = crate::system::files::OnDrop::new(|| unsafe {
        CloseHandle(snapshot);
    });
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    if unsafe { Thread32First(snapshot, &mut entry) } != 0 {
        loop {
            if entry.th32OwnerProcessID == pid {
                return Some(entry.th32ThreadID);
            }
            if unsafe { Thread32Next(snapshot, &mut entry) } == 0 {
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, SetEvent};

    use super::apart::Asked;
    use super::*;
    use crate::tests::support::native_test_passes;

    #[test]
    fn a_detached_process_leaves_the_output_of_its_starter() {
        const NAME: &str = concat!(
            "project::workflows::windows_launch::tests::",
            "a_detached_process_leaves_the_output_of_its_starter"
        );
        const PLACE: &str = "RENIUM_TEST_DETACHED";
        let program = std::env::current_exe().unwrap();
        let role = apart::arguments().pop().unwrap();
        assert_ne!(apart::asked(), Asked::ToStart);
        let place = std::env::var_os(PLACE).map(PathBuf::from);
        match (role.to_str().unwrap(), place) {
            ("starter", _) => {
                let arguments = ["--exact", NAME, "detached"].map(OsStr::new);
                spawn_detached_on_visible_desktop(&program, &arguments, None, &[]).unwrap();
            }
            ("detached", Some(place)) => {
                let since = Instant::now();
                while !place.join("read").exists() {
                    if since.elapsed() > Duration::from_secs(10) {
                        std::fs::write(place.join("late"), "").unwrap();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::fs::write(place.join("ended"), "").unwrap();
            }
            _ => {
                let place = crate::tests::support::temp_dir("detached-output");
                let mut starter = crate::system::tools::hidden_command(program);
                let starter = starter.args(["--exact", NAME, "starter"]);
                let told = starter.env(PLACE, &place).output().unwrap();
                assert!(told.status.success(), "{told:?}");
                assert!(!place.join("late").exists());
                std::fs::write(place.join("read"), "").unwrap();
                while !place.join("ended").exists() {
                    assert!(!place.join("late").exists());
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = std::fs::remove_dir_all(place);
            }
        }
    }

    #[test]
    fn a_detached_process_outlives_the_job_and_the_tree_of_its_starter() {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
        };
        const NAME: &str = concat!(
            "project::workflows::windows_launch::tests::",
            "a_detached_process_outlives_the_job_and_the_tree_of_its_starter"
        );
        const PLACE: &str = "RENIUM_TEST_OUTLIVES";
        const ITSELF: &str = "RENIUM_TEST_ITSELF";
        let role = apart::arguments().pop().unwrap();
        assert_ne!(apart::asked(), Asked::ToStart);
        let wait_for = |path: PathBuf| {
            let since = Instant::now();
            while !path.exists() {
                assert!(since.elapsed() < Duration::from_secs(20), "{path:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let write = |path: PathBuf, text: String| {
            std::fs::write(path.with_extension("part"), text).unwrap();
            std::fs::rename(path.with_extension("part"), path).unwrap();
        };
        let place = std::env::var_os(PLACE).map(PathBuf::from);
        if role == "detached" {
            // It knows the place by the environment of its starter alone.
            write(place.unwrap().join("own"), std::process::id().to_string());
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        if let Some(place) = place {
            crate::app::output::log_everything();
            wait_for(place.join("go"));
            let system = std::env::var_os("SystemRoot").unwrap();
            let ping = Path::new(&system).join("System32/ping.exe");
            let (program, arguments) = match std::env::var_os(ITSELF) {
                Some(_) => (
                    std::env::current_exe().unwrap(),
                    ["--exact", NAME, "detached"],
                ),
                None => (ping, ["-n", "60", "127.0.0.1"]),
            };
            let arguments = arguments.map(OsStr::new);
            let pid = spawn_detached_on_visible_desktop(&program, &arguments, None, &[]).unwrap();
            write(place.join("pid"), pid.to_string());
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        let has_explorer = super::apart::tests::has_explorer();
        for (by_job, itself) in [(true, false), (true, true), (false, false), (false, true)] {
            let place = crate::tests::support::temp_dir("outlives");
            let mut starter =
                crate::system::tools::hidden_command(std::env::current_exe().unwrap());
            let starter = starter.args(["--exact", NAME]).env(PLACE, &place);
            if !by_job {
                starter.env("RENIUM_VIA_MCP", "1");
            }
            if itself {
                starter.env(ITSELF, "1");
            }
            let said = std::fs::File::create(place.join("said")).unwrap();
            let starter = starter.stdout(std::process::Stdio::null()).stderr(said);
            let mut starter = starter.spawn().unwrap();
            // SAFETY: the job is a new one without limits, as chats run in, and is closed at last.
            let job = unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                assert_ne!(AssignProcessToJobObject(job, starter.as_raw_handle()), 0);
                OwnedHandle::from_raw_handle(job)
            };
            std::fs::write(place.join("go"), "").unwrap();
            wait_for(place.join("pid"));
            let pid = std::fs::read_to_string(place.join("pid")).unwrap();
            if itself {
                wait_for(place.join("own"));
                assert_eq!(std::fs::read_to_string(place.join("own")).unwrap(), pid);
            }
            let pid = pid.parse::<u32>().unwrap();
            if by_job {
                // SAFETY: the job is open.
                unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            } else {
                let mut kill = crate::system::tools::hidden_command("taskkill");
                let kill = kill.args(["/T", "/F", "/PID", &starter.id().to_string()]);
                assert!(kill.output().unwrap().status.success());
            }
            starter.wait().unwrap();
            std::thread::sleep(Duration::from_millis(100));
            let runs = crate::daemon::is_process_alive(pid);
            // SAFETY: the job is open: what stayed in it ends here at the latest.
            unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            let _ = crate::studio::input::terminate_studio_process(pid);
            let said = std::fs::read_to_string(place.join("said")).unwrap();
            let _ = std::fs::remove_dir_all(place);
            assert!(
                runs || by_job && !has_explorer,
                "by_job: {by_job}, itself: {itself}, {said}"
            );
        }
    }

    #[test]
    fn launch_guard_policy_binary_passes() {
        native_test_passes("renium-launch-policy-test");
    }

    #[test]
    fn layout_is_saved_when_the_user_changes_it_and_only_then() {
        native_test_passes("renium-layout-test");
    }

    #[test]
    fn studios_that_start_together_share_one_renewal() {
        native_test_passes("renium-sign-in-test");
    }

    #[test]
    fn players_that_started_with_their_server_are_handed_to_it() {
        native_test_passes("renium-players-test");
    }

    #[test]
    fn panels_for_people_wait_until_one_comes() {
        native_test_passes("renium-panels-test");
    }

    #[test]
    fn a_task_of_a_test_does_not_wait_for_good_for_a_mesh() {
        native_test_passes("renium-mesh-wait-test");
    }

    #[test]
    fn the_server_of_a_test_waits_for_the_scripts_it_tries() {
        native_test_passes("renium-test-copy-test");
    }

    #[test]
    fn a_simulated_phone_keeps_no_keyboard_and_no_mouse() {
        native_test_passes("renium-player-input-test");
    }

    #[test]
    fn a_large_shader_cache_leaves_the_working_set_and_still_reads_right() {
        native_test_passes("renium-shader-cache-test");
    }

    #[test]
    fn launch_guard_dll_uses_stable_filename_and_has_no_remote_injection_imports() {
        let scratch = std::env::temp_dir().join(format!(
            "renium-launch-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&scratch);
        });
        let path = launch_module_path_in_with_bytes(&scratch, LAUNCH_BYTES)
            .expect("extract launch guard DLL");
        assert_eq!(
            path.file_name().and_then(OsStr::to_str),
            Some("renium-launch.dll")
        );
        for forbidden in [
            b"CreateRemoteThread".as_slice(),
            b"VirtualAllocEx",
            b"WriteProcessMemory",
            b"CreateToolhelp32Snapshot",
            b"OpenProcess",
            b"ResumeThread",
        ] {
            assert!(
                !LAUNCH_BYTES
                    .windows(forbidden.len())
                    .any(|window| window == forbidden),
                "renium-launch.dll unexpectedly references {}",
                String::from_utf8_lossy(forbidden)
            );
        }
        let written = || std::fs::metadata(&path).unwrap().modified().unwrap();
        let before = written();
        let again = launch_module_path_in_with_bytes(&scratch, LAUNCH_BYTES).unwrap();
        assert_eq!((again, written()), (path.clone(), before));
        let loaded = || {
            let name = Vec::from_iter(path.as_os_str().encode_wide().chain([0]));
            // SAFETY: the name ends with a zero.
            !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
        };
        let guard = LaunchModule::at(&path).expect("load launch guard DLL");
        let module = guard.handle();
        for symbol in [
            c"ReniumBootstrapCbtHook",
            c"ReniumBootstrapCallWndProc",
            c"ReniumBootstrapOpened",
            c"ReniumLaunchHook",
            c"ReniumConfigureLaunch",
            c"ReniumKeepLayout",
            c"ReniumKeepBehind",
            c"ReniumRecordingChanged",
            c"ReniumFindPanels",
            c"ReniumLayoutNeed",
            c"ReniumShaderCache",
        ] {
            let address = unsafe { GetProcAddress(module, symbol.as_ptr().cast()) };
            assert!(
                address.is_some(),
                "renium-launch.dll missing export {:?}",
                symbol
            );
        }
        assert!(loaded());
        drop(guard);
        assert!(!loaded());
    }

    #[test]
    fn the_windows_of_a_process_are_found_from_any_desktop() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        };
        use windows_sys::core::w;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateDesktopW(
                name: *const u16,
                device: *const u16,
                mode: *const core::ffi::c_void,
                flags: u32,
                access: u32,
                security: *const core::ffi::c_void,
            ) -> *mut core::ffi::c_void;
            fn SetThreadDesktop(desktop: *mut core::ffi::c_void) -> i32;
        }
        const NAME: &str = concat!(
            "project::workflows::windows_launch::tests::",
            "the_windows_of_a_process_are_found_from_any_desktop"
        );
        if !crate::tests::support::runs_in_its_own_process(NAME) {
            return;
        }
        let (own, none) = (std::process::id(), std::ptr::null_mut());
        let station = object_name(unsafe { GetProcessWindowStation() }).unwrap();
        let is_seen = station.eq_ignore_ascii_case("WinSta0");
        let desktop = visible_desktop_wide().map(|name| String::from_utf16(&name).unwrap());
        assert_eq!(desktop.as_deref(), is_seen.then_some("WinSta0\\Default\0"));
        assert_eq!(object_name(none), None);
        // SAFETY: the name ends with a zero, and nothing else is told.
        let other = unsafe {
            let (any, every) = (std::ptr::null(), 0x1000_0000);
            CreateDesktopW(w!("renium-test"), any, any.cast(), 0, every, any.cast())
        };
        assert_eq!(object_name(other).unwrap(), "renium-test");
        assert_eq!(find_process_window(own), None);
        // The Wine of the tests has no screen and makes no windows.
        if crate::tests::support::is_wine() {
            return;
        }
        let window = |style| {
            let look = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            // SAFETY: both names end with a zero, and the class is Windows' own.
            let window = unsafe {
                let (class, empty) = (w!("STATIC"), std::ptr::null());
                CreateWindowExW(
                    look,
                    class,
                    empty,
                    style,
                    0,
                    0,
                    1,
                    1,
                    none,
                    none,
                    none,
                    empty.cast(),
                )
            };
            assert!(!window.is_null());
            (window, unsafe { GetCurrentThreadId() })
        };
        let hidden = window(WS_POPUP);
        // Windows makes hidden ones of its own beside it.
        assert_eq!(find_process_window(own).unwrap().1, hidden.1);
        let visible = window(WS_POPUP | WS_VISIBLE);
        let _later = window(WS_POPUP);
        // Where nobody is signed in on the screen no window is visible.
        let is_seen = unsafe { IsWindowVisible(visible.0) } != 0;
        assert!(is_seen || visible_desktop_wide().is_none());
        assert!(!is_seen || find_process_window(own) == Some(visible));
        // No process has this number: Windows counts them in fours.
        assert_eq!(find_process_window(own + 1), None);

        assert_eq!(layout_window(own), None);
        unsafe { SetPropW(hidden.0, w!("ReniumLayout"), 3 as HANDLE) };
        assert_eq!(layout_window(own), Some((hidden.0, 3)));
        note_settings_change(own);
        let noted = unsafe { GetPropW(hidden.0, w!("ReniumSettingsChange")) };
        assert!(!noted.is_null());

        let [visible, hidden] = [visible, hidden].map(|(window, by)| (window as usize, by));
        let other = other as usize;
        let elsewhere = move || unsafe {
            assert_ne!(SetThreadDesktop(other as *mut _), 0);
            assert_eq!(thread_desktop_name().unwrap(), "renium-test");
            let (found, by) = find_process_window(own).unwrap();
            assert!(by == visible.1 && (!is_seen || found as usize == visible.0));
            assert_eq!(layout_window(own).unwrap().0 as usize, hidden.0);
        };
        std::thread::spawn(elsewhere).join().unwrap();
    }

    #[test]
    fn studio_hears_of_a_test_until_it_ends_and_of_each_new_one() {
        // No process has this number: Windows counts them in fours.
        let pid = std::process::id() + 1;
        let name = format!("test-{pid}");
        let clicks = |click: bool| unsafe {
            let access = SYNCHRONIZE | EVENT_MODIFY_STATE;
            let event = OpenEventW(access, 0, event_name(&name).as_ptr());
            assert!(!event.is_null());
            if click {
                SetEvent(event);
            }
            let clicked = WaitForSingleObject(event, 0) == WAIT_OBJECT_0;
            CloseHandle(event);
            clicked
        };
        assert!(!is_told(&name));
        let start = hold_mouse(pid, true).unwrap();
        assert!(!start.told && !clicks(false) && clicks(true));
        let connection = hold_mouse(pid, false).unwrap();
        drop(start);
        assert!(clicks(false), "the connection forgets the click");
        let next = hold_mouse(pid, true).unwrap();
        assert!(!clicks(false), "the next test remembers the click");
        drop(connection);
        assert!(is_told(&name));
        drop(next);
        assert!(!is_told(&name));
    }

    #[test]
    fn a_studio_that_cannot_keep_its_sound_on_says_why() {
        let error = hear(std::process::id()).err().unwrap().to_string();
        assert_eq!(error, "Renium has not reached this Studio's main window");
    }

    #[test]
    fn studio_launch_preserves_quoted_unicode_and_trailing_slash_arguments() {
        for (argument, expected) in [
            ("", "\"\""),
            (
                "C:\\places\\terrain test.rbxl",
                "\"C:\\places\\terrain test.rbxl\"",
            ),
            ("雪.rbxl", "\"雪.rbxl\""),
            ("a\\\"b\\", "\"a\\\\\\\"b\\\\\""),
        ] {
            let mut output = Vec::new();
            append_argument(&mut output, OsStr::new(argument)).unwrap();
            assert_eq!(String::from_utf16(&output).unwrap(), expected);
        }
        assert!(append_argument(&mut Vec::new(), OsStr::new("bad\0path")).is_err());
    }

    #[test]
    fn unicode_environment_removes_scoped_variables_case_insensitively() {
        let block = build_unicode_environment(
            [
                ("RENIUM_PLACE", "old.rbxl"),
                ("renium_resource_lease", "lease-1"),
                ("Path", "C:\\Windows"),
                ("beta", "2"),
                ("ALPHA", "1"),
            ],
            &["RENIUM_RESOURCE_LEASE", "RENIUM_PLACE"],
        );
        let decoded = String::from_utf16(&block).unwrap();
        assert_eq!(decoded, "ALPHA=1\0beta=2\0Path=C:\\Windows\0\0");
        let empty = build_unicode_environment([("", ""); 0], &[]);
        assert_eq!(empty, [0, 0]);
    }

    #[test]
    fn child_studio_watcher_finds_only_new_studio_descendants() {
        let running = [
            (100, 1, "RobloxStudioBeta.exe"),
            (106, 105, "RobloxStudioBeta.exe"),
            (101, 100, "RobloxStudioBeta.exe"),
            (102, 100, "RobloxStudioBeta.exe"),
            (103, 102, "RobloxStudioBeta.exe"),
            (104, 100, "cmd.exe"),
            (105, 101, "RobloxStudioBeta.exe"),
            (200, 1, "RobloxStudioBeta.exe"),
            (201, 200, "RobloxStudioBeta.exe"),
        ]
        .map(|(pid, parent, name)| Process {
            pid,
            parent,
            name: name.to_string(),
        });
        let mut known = HashSet::from([100, 101]);
        assert_eq!(
            new_child_studio_pids(&running, &mut known),
            [102, 103, 105, 106]
        );
        assert!(new_child_studio_pids(&running, &mut known).is_empty());
    }
}
