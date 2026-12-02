//! Start Studio without activating its first window. Rust's stable Command API
//! does not expose STARTUPINFO.wShowWindow (including our Rust 1.89 minimum).
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FreeLibrary, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, OpenEventW, OpenProcess,
    PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW, WaitForMultipleObjects,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_STYLE, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HHOOK, HOOKPROC, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SW_HIDE, SW_SHOWNA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SendMessageTimeoutW, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_CALLWNDPROC, WH_CBT, WM_NULL, WS_MAXIMIZE,
};

const UOI_NAME: u32 = 2;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const DESKTOP_ENUMERATE: u32 = 0x0040;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetProcessWindowStation() -> *mut core::ffi::c_void;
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

pub(crate) fn visible_desktop_wide() -> Option<Vec<u16>> {
    let station = unsafe { GetProcessWindowStation() };
    if station.is_null() {
        return None;
    }
    let mut name = [0u16; 256];
    let mut needed = 0u32;
    let ok = unsafe {
        GetUserObjectInformationW(
            station,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * std::mem::size_of::<u16>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    let station_name = String::from_utf16_lossy(&name[..len]);
    station_name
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
    detach_job: bool,
) -> std::io::Result<()> {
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
    let mut environment = build_unicode_environment(std::env::vars_os(), removed_env);
    let mut desktop = visible_desktop_wide();
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESHOWWINDOW;
    startup.wShowWindow = SW_HIDE as u16;
    if let Some(desktop) = desktop.as_mut() {
        startup.lpDesktop = desktop.as_mut_ptr();
    }
    let base_flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    let mut try_spawn = |flags: u32, cmd: &mut Vec<u16>| -> std::io::Result<()> {
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe {
            CreateProcessW(
                executable_wide.as_ptr(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                environment.as_mut_ptr().cast(),
                std::ptr::null(),
                &startup,
                &mut process,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        unsafe {
            CloseHandle(process.hThread);
            CloseHandle(process.hProcess);
        }
        Ok(())
    };
    if detach_job {
        let mut retry_cmd = command_line.clone();
        match try_spawn(base_flags | CREATE_BREAKAWAY_FROM_JOB, &mut command_line) {
            Ok(()) => Ok(()),
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                try_spawn(base_flags, &mut retry_cmd)
            }
            Err(error) => Err(error),
        }
    } else {
        try_spawn(base_flags, &mut command_line)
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

fn launch_module_for(studio_executable: Option<&Path>) -> Result<HMODULE> {
    let path = launch_module_path_for(studio_executable)?;
    load_launch_module(&path)
}

fn launch_module() -> Result<HMODULE> {
    launch_module_for(None)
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

fn find_process_window(pid: u32) -> Option<(HWND, u32)> {
    struct Search {
        pid: u32,
        visible: Option<(HWND, u32)>,
        fallback: Option<(HWND, u32)>,
    }
    unsafe extern "system" fn visit(
        window: HWND,
        parameter: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::BOOL {
        let search = unsafe { &mut *(parameter as *mut Search) };
        let mut owner = 0u32;
        let thread_id = unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if owner != search.pid || thread_id == 0 {
            return 1;
        }
        if unsafe { IsWindowVisible(window) } != 0 {
            search.visible = Some((window, thread_id));
            return 0;
        }
        if search.fallback.is_none() {
            search.fallback = Some((window, thread_id));
        }
        1
    }
    let mut search = Search {
        pid,
        visible: None,
        fallback: None,
    };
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
            EnumDesktopWindows(desktop, Some(visit), &mut search as *mut Search as isize);
            CloseDesktop(desktop);
        }
    } else {
        unsafe { EnumWindows(Some(visit), &mut search as *mut Search as isize) };
    }
    search.visible.or(search.fallback)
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

pub(super) fn spawn(executable: &Path, arguments: &[&OsStr]) -> Result<u32> {
    let mut command_line = Vec::new();
    append_argument(&mut command_line, executable.as_os_str())?;
    for argument in arguments {
        command_line.push(b' ' as u16);
        append_argument(&mut command_line, argument)?;
    }
    command_line.push(0);
    let executable_wide = executable
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let mut desktop = visible_desktop_wide();
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESHOWWINDOW;
    if let Some(desktop) = desktop.as_mut() {
        startup.lpDesktop = desktop.as_mut_ptr();
    }
    startup.wShowWindow = SW_SHOWNA as u16;
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            executable_wide.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_PROCESS_GROUP,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        )
    } == 0
    {
        let error = std::io::Error::last_os_error();
        return Err(error).with_context(|| {
            format!(
                "Failed to launch {} in the background",
                executable.display()
            )
        });
    }
    let pid = process.dwProcessId;
    let main_thread_id = process.dwThreadId;
    unsafe { CloseHandle(process.hThread) };
    attach_new_process_guard(pid, main_thread_id, process.hProcess, Some(executable));
    // Only ordinary Edit launches restore the Edit window's maximized state.
    // Test tasks restore their own instance-specific Studio layout.
    if studio_remembers_maximized() {
        std::thread::spawn(move || maximize_without_activation(pid));
    }
    Ok(pid)
}

fn attach_new_process_guard(
    pid: u32,
    main_thread_id: u32,
    process_handle: HANDLE,
    studio_executable: Option<&Path>,
) {
    let process_raw = process_handle as usize;
    let studio_exe = studio_executable.map(Path::to_path_buf);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
    std::thread::spawn(move || {
        let process_handle = process_raw as HANDLE;
        let _close_process = crate::system::files::OnDrop::new(|| unsafe {
            CloseHandle(process_handle);
        });
        let _ = wait_and_arm_thread(
            pid,
            main_thread_id,
            process_handle,
            Duration::from_secs(20),
            studio_exe.as_deref(),
        );
        let _ = done_tx.try_send(());
    });
    let _ = done_rx.recv_timeout(Duration::from_secs(4));
}

fn wait_and_arm_thread(
    pid: u32,
    main_thread_id: u32,
    process_handle: HANDLE,
    timeout: Duration,
    studio_executable: Option<&Path>,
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
    let module = launch_module_for(studio_executable)?;
    let _free_module = crate::system::files::OnDrop::new(|| unsafe {
        FreeLibrary(module);
    });
    let proc_address = unsafe { GetProcAddress(module, c"ReniumBootstrapCbtHook".as_ptr().cast()) }
        .context("Studio launch guard omitted CBT hook entry")?;
    let hook_proc: HOOKPROC = Some(unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(i32, usize, isize) -> isize,
        >(proc_address)
    });

    let handles = [armed_event, process_handle];
    let deadline = Instant::now() + timeout;
    let mut hook: HHOOK = std::ptr::null_mut();
    let result = (|| -> Result<()> {
        while Instant::now() < deadline {
            if hook.is_null() {
                hook = unsafe { SetWindowsHookExW(WH_CBT, hook_proc, module, main_thread_id) };
            }
            let wait_ms = if hook.is_null() { 10 } else { 200 };
            let status = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if status == WAIT_OBJECT_0 || status == WAIT_OBJECT_0 + 1 {
                return Ok(());
            }
            if let Some((_, window_tid)) = find_process_window(pid)
                && window_tid != main_thread_id
            {
                let _ = protect_process(pid);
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

/// Studio saves its main window geometry the Qt way (`@ByteArray(...)` in
/// UTF-16 around a saveGeometry blob). The blob's maximized byte carries
/// Qt::WindowMaximized when the window was maximized. Showing a new window
/// without activation gives it the normal size, so that state is reapplied.
fn studio_remembers_maximized() -> bool {
    let subkey = "Software\\Roblox\\RobloxStudio\\LayoutSettings\0"
        .encode_utf16()
        .collect::<Vec<_>>();
    let value = "window_geometry_ribbon\0"
        .encode_utf16()
        .collect::<Vec<_>>();
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status != 0 || size == 0 || size > 4096 {
        return false;
    }
    let mut bytes = vec![0u8; size as usize];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return false;
    }
    let prefix = "@ByteArray("
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let geometry = if bytes.starts_with(&prefix) {
        bytes[prefix.len()..]
            .chunks_exact(2)
            .map(|unit| unit[0])
            .collect::<Vec<_>>()
    } else {
        bytes
    };
    geometry.starts_with(&[0x01, 0xD9, 0xD0, 0xCB])
        && geometry.get(44).is_some_and(|flags| flags & 2 != 0)
}

fn maximize_without_activation(pid: u32) {
    struct Search {
        pid: u32,
        found: windows_sys::Win32::Foundation::HWND,
    }
    unsafe extern "system" fn visit(
        window: windows_sys::Win32::Foundation::HWND,
        parameter: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::BOOL {
        let search = unsafe { &mut *(parameter as *mut Search) };
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if owner != search.pid || unsafe { IsWindowVisible(window) } == 0 {
            return 1;
        }
        // The splash window is titled too; the main window ends with the
        // application name after a separator.
        let length = unsafe { GetWindowTextLengthW(window) };
        if length <= 0 {
            return 1;
        }
        let mut title = vec![0u16; length as usize + 1];
        let copied = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
        let title = String::from_utf16_lossy(&title[..copied.max(0) as usize]);
        if title.ends_with("Roblox Studio") && title.contains(" - ") {
            search.found = window;
            return 0;
        }
        1
    }
    let started = std::time::Instant::now();
    let default_desktop_name: Vec<u16> = "Default\0".encode_utf16().collect();
    while started.elapsed() < std::time::Duration::from_secs(60) {
        let mut search = Search {
            pid,
            found: std::ptr::null_mut(),
        };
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
                EnumDesktopWindows(desktop, Some(visit), &mut search as *mut Search as isize);
                CloseDesktop(desktop);
            }
        } else {
            unsafe { EnumWindows(Some(visit), &mut search as *mut Search as isize) };
        }
        if !search.found.is_null() {
            let window = search.found;
            let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) };
            if style & WS_MAXIMIZE as isize != 0 {
                return;
            }
            unsafe { SetWindowLongPtrW(window, GWL_STYLE, style | WS_MAXIMIZE as isize) };
            let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                let work = info.rcWork;
                unsafe {
                    SetWindowPos(
                        window,
                        std::ptr::null_mut(),
                        work.left,
                        work.top,
                        work.right - work.left,
                        work.bottom - work.top,
                        SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER,
                    )
                };
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

// Attach a thread-scoped window guard to an existing Studio UI thread using
// standard Win32 message hooks (no remote memory allocation or remote threads).
pub(crate) fn protect_process(pid: u32) -> Result<()> {
    if is_process_armed(pid) {
        return Ok(());
    }
    let Some((window, thread_id)) = find_process_window(pid) else {
        return Ok(());
    };
    let module = launch_module()?;
    let _free_module = crate::system::files::OnDrop::new(|| unsafe {
        FreeLibrary(module);
    });
    let proc_address =
        unsafe { GetProcAddress(module, c"ReniumBootstrapCallWndProc".as_ptr().cast()) }
            .context("Studio launch guard omitted CallWndProc hook entry")?;
    let hook_proc: HOOKPROC = Some(unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(i32, usize, isize) -> isize,
        >(proc_address)
    });
    let hook = unsafe { SetWindowsHookExW(WH_CALLWNDPROC, hook_proc, module, thread_id) };
    if hook.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("Could not attach Studio window guard");
    }
    let _unhook = crate::system::files::OnDrop::new(|| unsafe {
        UnhookWindowsHookEx(hook);
    });
    let mut ignored = 0usize;
    unsafe {
        SendMessageTimeoutW(
            window,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            2000,
            &mut ignored,
        );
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
) -> ChildLaunchGuard {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let mut seen = baseline;
        seen.insert(parent_pid);
        let mut tracked_parents = HashSet::from([parent_pid]);
        loop {
            let entries = snapshot_process_entries();
            for pid in new_child_studio_pids(&entries, &mut tracked_parents, &mut seen) {
                if let Some(thread_id) = first_thread_of(pid) {
                    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
                    if !handle.is_null() {
                        let handle_raw = handle as usize;
                        std::thread::spawn(move || {
                            let handle = handle_raw as HANDLE;
                            let _close = crate::system::files::OnDrop::new(|| unsafe {
                                CloseHandle(handle);
                            });
                            let _ = wait_and_arm_thread(
                                pid,
                                thread_id,
                                handle,
                                Duration::from_secs(20),
                                None,
                            );
                        });
                    }
                } else {
                    let _ = protect_process(pid);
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

fn snapshot_process_entries() -> Vec<(u32, u32, String)> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return Vec::new();
    }
    let _close = crate::system::files::OnDrop::new(|| unsafe {
        CloseHandle(snapshot);
    });
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut out = Vec::new();
    if unsafe { Process32FirstW(snapshot, &mut entry) } != 0 {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            out.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                break;
            }
        }
    }
    out
}

fn new_child_studio_pids(
    entries: &[(u32, u32, String)],
    tracked_parents: &mut HashSet<u32>,
    seen: &mut HashSet<u32>,
) -> Vec<u32> {
    let mut discovered = Vec::new();
    loop {
        let mut added = false;
        for (pid, parent_pid, name) in entries {
            if !tracked_parents.contains(parent_pid) || seen.contains(pid) {
                continue;
            }
            if name.eq_ignore_ascii_case("RobloxStudioBeta.exe") {
                seen.insert(*pid);
                tracked_parents.insert(*pid);
                discovered.push(*pid);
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
    fn launch_guard_policy_binary_passes() {
        use std::os::windows::process::CommandExt;
        let test_exe = Path::new(env!("OUT_DIR")).join("renium-launch-policy-test.exe");
        let output = std::process::Command::new(&test_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("run renium-launch-policy-test.exe");
        assert!(
            output.status.success(),
            "renium-launch-policy-test.exe failed with {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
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
            b"CreateProcessW",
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
            c"ReniumLaunchHook",
            c"ReniumConfigureLaunch",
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
    fn child_studio_watcher_finds_only_new_studio_descendants() {
        let entries = vec![
            (100, 1, "RobloxStudioBeta.exe".to_string()),
            (101, 100, "RobloxStudioBeta.exe".to_string()),
            (102, 100, "RobloxStudioBeta.exe".to_string()),
            (103, 102, "RobloxStudioBeta.exe".to_string()),
            (104, 100, "cmd.exe".to_string()),
            (200, 1, "RobloxStudioBeta.exe".to_string()),
            (201, 200, "RobloxStudioBeta.exe".to_string()),
        ];
        let mut parents = HashSet::from([100]);
        let mut seen = HashSet::from([100, 101]);
        let found = new_child_studio_pids(&entries, &mut parents, &mut seen);
        assert_eq!(found, vec![102, 103]);
        assert!(new_child_studio_pids(&entries, &mut parents, &mut seen).is_empty());
    }
}
