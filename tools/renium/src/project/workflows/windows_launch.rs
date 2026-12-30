//! Start Studio without activating its first window. Rust's stable Command API
//! does not expose STARTUPINFO.wShowWindow (including our Rust 1.89 minimum).
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetCurrentThreadId, InitializeProcThreadAttributeList, OpenEventW,
    OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, PROCESS_CREATE_PROCESS,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, GetWindowThreadProcessId, HHOOK, HOOKPROC, IsWindowVisible,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_HIDE, SW_SHOWNA, SendMessageTimeoutW, SetPropW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_CALLWNDPROC, WH_CBT, WM_NULL,
};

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

pub(crate) fn spawn_detached_on_visible_desktop(
    executable: &Path,
    arguments: &[&OsStr],
    removed_env: &[&str],
) -> std::io::Result<u32> {
    let environment = build_unicode_environment(std::env::vars_os(), removed_env);
    let process = create_process(
        executable,
        arguments,
        SW_HIDE,
        CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
        Some(&environment),
    )?;
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(process.dwProcessId)
}

/// Starts what outlives the command that asks for it, such as Studio and the
/// daemon, as Explorer starts what the user opens: as its child. An agent's
/// program ends a chat with every program below it, or in a job that none may
/// leave, and a Studio of that chat would end with it.
fn create_process(
    executable: &Path,
    arguments: &[&OsStr],
    show: i32,
    flags: u32,
    environment: Option<&[u16]>,
) -> std::io::Result<PROCESS_INFORMATION> {
    let mut command_line = Vec::new();
    append_argument(&mut command_line, executable.as_os_str())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    for argument in arguments {
        command_line.push(b' ' as u16);
        append_argument(&mut command_line, argument)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    }
    command_line.push(0);
    let executable_wide: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
    let mut desktop = visible_desktop_wide();
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    // Without handles of its own the new process may keep the output of the
    // caller open: Wine copies that even where nothing is inherited.
    startup.StartupInfo.dwFlags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
    startup.StartupInfo.wShowWindow = show as u16;
    if let Some(desktop) = desktop.as_mut() {
        startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    }
    let base_flags = CREATE_NEW_PROCESS_GROUP | EXTENDED_STARTUPINFO_PRESENT | flags;
    let try_spawn = |parent: Option<&OwnedHandle>, flags: u32| {
        // CreateProcessW may change its command line.
        let mut command_line = command_line.clone();
        let mut startup = startup;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let parent = parent.map_or(std::ptr::null_mut(), AsRawHandle::as_raw_handle);
        let mut list = [0u64; 16];
        // SAFETY: the list has the length given, and it and `parent` outlive the call.
        let is_told = parent.is_null()
            || unsafe {
                startup.lpAttributeList = list.as_mut_ptr().cast();
                let mut length = size_of_val(&list);
                InitializeProcThreadAttributeList(startup.lpAttributeList, 1, 0, &mut length) != 0
                    && UpdateProcThreadAttribute(
                        startup.lpAttributeList,
                        0,
                        PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                        (&raw const parent).cast(),
                        size_of_val(&parent),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    ) != 0
            };
        let is_started = is_told
            && unsafe {
                CreateProcessW(
                    executable_wide.as_ptr(),
                    command_line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    base_flags | flags,
                    environment.map_or(std::ptr::null(), |env| env.as_ptr().cast()),
                    std::ptr::null(),
                    (&raw const startup).cast(),
                    &mut process,
                )
            } != 0;
        match is_started {
            true => Ok(process),
            false => Err(std::io::Error::last_os_error()),
        }
    };
    explorers()
        .find_map(|explorer| try_spawn(Some(&explorer), 0).ok())
        .map_or_else(
            || try_spawn(None, CREATE_BREAKAWAY_FROM_JOB).or_else(|_| try_spawn(None, 0)),
            Ok,
        )
}

/// The Explorers of the logon that this program runs in.
fn explorers() -> impl Iterator<Item = OwnedHandle> {
    // SAFETY: the handle always stands for this process.
    let own = logon(unsafe { GetCurrentProcess() });
    let running = processes::running().unwrap_or_default().into_iter();
    running
        .filter(|process| process.name.eq_ignore_ascii_case("explorer.exe"))
        .filter_map(|process| {
            let rights = PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION;
            // SAFETY: a handle that is not null is new and belongs to the caller.
            unsafe {
                let handle = OpenProcess(rights, 0, process.pid);
                (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
            }
        })
        .filter(move |explorer| own.is_some() && logon(explorer.as_raw_handle()) == own)
}

/// The number of the logon of a process. Programs with an administrator's
/// rights have another one than the desktop of the same user.
fn logon(process: HANDLE) -> Option<(u32, i32)> {
    // SAFETY: the handles are open, and Windows writes no more than the size given.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut told: TOKEN_STATISTICS = std::mem::zeroed();
        let read = GetTokenInformation(
            token.as_raw_handle(),
            TokenStatistics,
            (&raw mut told).cast(),
            size_of_val(&told) as u32,
            &mut 0,
        );
        let number = told.AuthenticationId;
        (read != 0).then_some((number.LowPart, number.HighPart))
    }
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
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("renium-launch.dll");
    if std::fs::read(&path).ok().as_deref() != Some(bytes) {
        crate::system::files::atomic_write_file(&path, bytes)?;
    }
    Ok(path)
}

fn launch_module_path_for(studio_executable: Option<&Path>) -> Result<PathBuf> {
    let base = crate::app::update::user_data_dir()
        .map(|dir| dir.join("native"))
        .unwrap_or_else(|_| std::env::temp_dir().join("renium-native"));
    let bytes = launch_module_bytes(studio_executable);
    launch_module_path_in_with_bytes(&base, &bytes)
}

/// The launch guard, loaded before a Studio starts: its first window comes
/// as soon as the process has read its settings.
struct LaunchModule(usize);

impl LaunchModule {
    fn load(studio_executable: Option<&Path>) -> Result<Self> {
        let path = launch_module_path_for(studio_executable)?;
        Ok(Self(load_launch_module(&path)? as usize))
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
    if event.is_null() {
        return false;
    }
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
    let process = create_process(executable, arguments, SW_SHOWNA, 0, None).with_context(|| {
        format!(
            "Failed to launch {} in the background",
            executable.display()
        )
    })?;
    let pid = process.dwProcessId;
    let main_thread_id = process.dwThreadId;
    unsafe { CloseHandle(process.hThread) };
    attach_new_process_guard(pid, main_thread_id, process.hProcess, guard);
    Ok(pid)
}

fn attach_new_process_guard(
    pid: u32,
    main_thread_id: u32,
    process_handle: HANDLE,
    guard: Result<LaunchModule>,
) {
    let process_raw = process_handle as usize;
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    std::thread::spawn(move || {
        let process_handle = process_raw as HANDLE;
        let _close_process = crate::system::files::OnDrop::new(|| unsafe {
            CloseHandle(process_handle);
        });
        let armed = guard.and_then(|guard| {
            let timeout = Duration::from_secs(20);
            wait_and_arm_thread(pid, main_thread_id, process_handle, timeout, &guard)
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
    (flags, wait_ms): (u32, u32),
) -> Result<()> {
    let Some((window, thread_id)) = find_process_window(pid) else {
        return Ok(());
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
    unsafe {
        SendMessageTimeoutW(window, WM_NULL, parameter, 0, flags, wait_ms, &mut ignored);
    }
    Ok(())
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
    !event.is_null() && unsafe { CloseHandle(event) } != 0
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
    use super::*;

    fn native_test_passes(name: &str) {
        let output = crate::system::tools::hidden_command(Path::new(env!("OUT_DIR")).join(name))
            .output()
            .unwrap_or_else(|error| panic!("run {name}: {error}"));
        assert!(
            output.status.success(),
            "{name} failed with {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_detached_process_leaves_the_output_of_its_starter() {
        const NAME: &str = concat!(
            "project::workflows::windows_launch::tests::",
            "a_detached_process_leaves_the_output_of_its_starter"
        );
        const PLACE: &str = "RENIUM_TEST_DETACHED";
        let program = std::env::current_exe().unwrap();
        let role = std::env::args().next_back().unwrap();
        let place = std::env::var_os(PLACE).map(PathBuf::from);
        match (role.as_str(), place) {
            ("starter", _) => {
                let arguments = ["--exact", NAME, "detached"].map(OsStr::new);
                spawn_detached_on_visible_desktop(&program, &arguments, &[]).unwrap();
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
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
        };
        const NAME: &str = concat!(
            "project::workflows::windows_launch::tests::",
            "a_detached_process_outlives_the_job_and_the_tree_of_its_starter"
        );
        const PLACE: &str = "RENIUM_TEST_OUTLIVES";
        let wait_for = |path: PathBuf| {
            let since = Instant::now();
            while !path.exists() {
                assert!(since.elapsed() < Duration::from_secs(20), "{path:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        if let Some(place) = std::env::var_os(PLACE).map(PathBuf::from) {
            wait_for(place.join("go"));
            let system = std::env::var_os("SystemRoot").unwrap();
            let ping = Path::new(&system).join("System32/ping.exe");
            let arguments = ["-n", "60", "127.0.0.1"].map(OsStr::new);
            let pid = spawn_detached_on_visible_desktop(&ping, &arguments, &[]).unwrap();
            std::fs::write(place.join("pid.part"), pid.to_string()).unwrap();
            std::fs::rename(place.join("pid.part"), place.join("pid")).unwrap();
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        for by_job in [true, false] {
            let has_explorer = explorers().next().is_some();
            let place = crate::tests::support::temp_dir("outlives");
            let mut starter =
                crate::system::tools::hidden_command(std::env::current_exe().unwrap());
            let starter = starter.args(["--exact", NAME]).env(PLACE, &place);
            let mut starter = starter.stdout(std::process::Stdio::null()).spawn().unwrap();
            // SAFETY: the job is a new one without limits, as chats run in, and is closed at last.
            let job = unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                assert_ne!(AssignProcessToJobObject(job, starter.as_raw_handle()), 0);
                OwnedHandle::from_raw_handle(job)
            };
            std::fs::write(place.join("go"), "").unwrap();
            wait_for(place.join("pid"));
            let pid = std::fs::read_to_string(place.join("pid")).unwrap();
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
            let _ = std::fs::remove_dir_all(place);
            assert!(runs || !has_explorer, "by_job: {by_job}");
        }
    }

    #[test]
    fn launch_guard_policy_binary_passes() {
        native_test_passes("renium-launch-policy-test.exe");
    }

    #[test]
    fn layout_is_saved_when_the_user_changes_it_and_only_then() {
        native_test_passes("renium-layout-test.exe");
    }

    #[test]
    fn studios_that_start_together_share_one_renewal() {
        native_test_passes("renium-sign-in-test.exe");
    }

    #[test]
    fn players_that_started_with_their_server_are_handed_to_it() {
        native_test_passes("renium-players-test.exe");
    }

    #[test]
    fn panels_for_people_wait_until_one_comes() {
        native_test_passes("renium-panels-test.exe");
    }

    #[test]
    fn a_task_of_a_test_does_not_wait_for_good_for_a_mesh() {
        native_test_passes("renium-mesh-wait-test.exe");
    }

    #[test]
    fn the_server_of_a_test_waits_for_the_scripts_it_tries() {
        native_test_passes("renium-test-copy-test.exe");
    }

    #[test]
    fn a_large_shader_cache_leaves_the_working_set_and_still_reads_right() {
        native_test_passes("renium-shader-cache-test.exe");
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
        let module = load_launch_module(&path).expect("load launch guard DLL");
        let _free = crate::system::files::OnDrop::new(|| unsafe {
            FreeLibrary(module);
        });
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
                ("ALPHA", "1"),
            ],
            &["RENIUM_RESOURCE_LEASE", "RENIUM_PLACE"],
        );
        let decoded = String::from_utf16(&block).unwrap();
        let entries: Vec<&str> = decoded
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .collect();
        assert_eq!(entries, vec!["ALPHA=1", "Path=C:\\Windows"]);
        assert!(block.ends_with(&[0, 0]));
    }

    #[test]
    fn child_studio_watcher_finds_only_new_studio_descendants() {
        let running = [
            (100, 1, "RobloxStudioBeta.exe"),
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
        assert_eq!(new_child_studio_pids(&running, &mut known), [102, 103, 105]);
        assert!(new_child_studio_pids(&running, &mut known).is_empty());
    }
}
