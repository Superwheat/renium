use super::ThreadDpiAwareness;
use crate::system::LockRecover;
use anyhow::{Result, bail};
use std::cell::OnceCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateSolidBrush, DEFAULT_GUI_FONT, DT_CENTER, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetStockObject,
    InflateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LWIN, VK_MENU, VK_RWIN, VK_TAB};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOT,
    GW_HWNDNEXT, GW_HWNDPREV, GetAncestor, GetClientRect, GetForegroundWindow, GetSystemMetrics,
    GetWindow, IsIconic, IsWindow, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED,
    LLMHF_INJECTED, LWA_ALPHA, LWA_COLORKEY, MSG, MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

const OUTLINE_KEY: COLORREF = 0x00ff00ff;
const OUTLINE_COLOR: COLORREF = 0x000b9ef5;
const OUTLINE_WIDTH: usize = 3;
const PLACEMENT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
const BADGE_TEXT: &str = concat!("Renium ", env!("CARGO_PKG_VERSION"));

/// A shield that is up, over the `viewport` of the Studio window `top`.
struct Shield {
    viewport: isize,
    top: isize,
    window: isize,
    yielding: AtomicBool,
}

static SHIELDS: Mutex<Vec<Arc<Shield>>> = Mutex::new(Vec::new());

thread_local! {
    /// The shield this thread keeps up. Windows calls its hooks on it.
    static OWN: OnceCell<Arc<Shield>> = const { OnceCell::new() };
}

impl Shield {
    /// None where the window has one already.
    fn raise(viewport: isize, top: isize, window: isize) -> Option<Arc<Self>> {
        let mut shields = SHIELDS.lock_recover();
        if shields.iter().any(|shield| shield.top == top) {
            return None;
        }
        let shield = Arc::new(Self {
            viewport,
            top,
            window,
            yielding: AtomicBool::new(false),
        });
        shields.push(Arc::clone(&shield));
        OWN.with(|own| _ = own.set(Arc::clone(&shield)));
        Some(shield)
    }

    fn is_up(&self) -> bool {
        (SHIELDS.lock_recover().iter()).any(|shield| shield.window == self.window)
    }

    fn lower(&self) {
        SHIELDS
            .lock_recover()
            .retain(|shield| shield.window != self.window);
    }

    fn rect(&self) -> Option<RECT> {
        viewport_rect(self.viewport as HWND, self.top as HWND)
    }

    fn is_in_front(&self) -> bool {
        unsafe { GetForegroundWindow() as isize == self.top }
    }
}

pub(super) struct InputShield {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for InputShield {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) struct MouseYield {
    shield: Option<Arc<Shield>>,
}

impl Drop for MouseYield {
    fn drop(&mut self) {
        let Some(shield) = &self.shield else {
            return;
        };
        if shield.is_up() && shield.rect().is_some() {
            unsafe { ShowWindow(shield.window as HWND, SW_SHOWNOACTIVATE) };
        }
        shield.yielding.store(false, Ordering::Release);
    }
}

pub(super) fn yield_mouse(viewport: isize, message: u32) -> MouseYield {
    let is_mouse = matches!(
        message,
        WM_MOUSEMOVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MOUSEWHEEL
    );
    let shields = SHIELDS.lock_recover();
    let of_viewport = |shield: &&Arc<Shield>| is_mouse && shield.viewport == viewport;
    let shield = shields.iter().find(of_viewport).cloned();
    drop(shields);
    if let Some(shield) = &shield {
        shield.yielding.store(true, Ordering::Release);
        unsafe { ShowWindow(shield.window as HWND, SW_HIDE) };
    }
    MouseYield { shield }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if code >= 0 {
        let input = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let system_key = input.vkCode == VK_MENU as u32
            || input.vkCode == VK_LWIN as u32
            || input.vkCode == VK_RWIN as u32
            || input.vkCode == VK_TAB as u32 && input.flags & LLKHF_ALTDOWN != 0;
        if input.flags & LLKHF_INJECTED == 0
            && !system_key
            && OWN.with(|own| own.get().is_some_and(|shield| shield.is_in_front()))
        {
            return 1;
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> isize {
    let message = wparam as u32;
    if code >= 0
        && matches!(
            message,
            WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_MBUTTONDOWN
                | WM_MBUTTONUP
                | WM_XBUTTONDOWN
                | WM_XBUTTONUP
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        )
    {
        let input = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let front = OWN.with(|own| own.get().filter(|shield| shield.is_in_front()).cloned());
        if input.flags & LLMHF_INJECTED == 0
            && front.and_then(|shield| shield.rect()).is_some_and(|rect| {
                input.pt.x >= rect.left
                    && input.pt.x < rect.right
                    && input.pt.y >= rect.top
                    && input.pt.y < rect.bottom
            })
        {
            return 1;
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn viewport_rect(viewport: HWND, top: HWND) -> Option<RECT> {
    if unsafe { IsWindow(viewport) } == 0
        || unsafe { IsWindowVisible(viewport) } == 0
        || unsafe { IsWindowVisible(top) } == 0
        || unsafe { IsIconic(top) } != 0
    {
        return None;
    }
    let mut client: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(viewport, &mut client) } == 0 {
        return None;
    }
    let mut start = POINT {
        x: client.left,
        y: client.top,
    };
    let mut end = POINT {
        x: client.right,
        y: client.bottom,
    };
    if unsafe { ClientToScreen(viewport, &mut start) } == 0
        || unsafe { ClientToScreen(viewport, &mut end) } == 0
    {
        return None;
    }
    let screen_left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let screen_top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let screen_right = screen_left + unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let screen_bottom = screen_top + unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    (start.x < end.x
        && start.y < end.y
        && start.x < screen_right
        && end.x > screen_left
        && start.y < screen_bottom
        && end.y > screen_top)
        .then_some(RECT {
            left: start.x,
            top: start.y,
            right: end.x,
            bottom: end.y,
        })
}

unsafe extern "system" fn outline_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_ERASEBKGND {
        return 1;
    }
    if message != WM_PAINT {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let dc = unsafe { BeginPaint(window, &mut paint) };
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(window, &mut rect) };
    let background = unsafe { CreateSolidBrush(OUTLINE_KEY) };
    unsafe {
        FillRect(dc, &rect, background);
        DeleteObject(background as _);
    }
    let border = unsafe { CreateSolidBrush(OUTLINE_COLOR) };
    for _ in 0..OUTLINE_WIDTH {
        unsafe {
            FrameRect(dc, &rect, border);
            InflateRect(&mut rect, -1, -1);
        }
    }
    let mut badge = RECT {
        left: (rect.right - 124).max(rect.left),
        top: rect.top,
        right: rect.right,
        bottom: (rect.top + 28).min(rect.bottom),
    };
    let text = BADGE_TEXT.encode_utf16().collect::<Vec<_>>();
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    unsafe {
        FillRect(dc, &badge, border);
        let previous = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00ffffff);
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut badge,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );
        SelectObject(dc, previous);
        DeleteObject(border as _);
        EndPaint(window, &paint);
    }
    0
}

fn create_outline(module: isize) -> std::result::Result<HWND, String> {
    let class_name = "ReniumInputOutline\0".encode_utf16().collect::<Vec<_>>();
    let class = WNDCLASSW {
        lpfnWndProc: Some(outline_window_proc),
        hInstance: module as _,
        lpszClassName: class_name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { RegisterClassW(&class) } == 0
        && std::io::Error::last_os_error().raw_os_error() != Some(1410)
    {
        return Err(format!(
            "Could not register the viewport outline: {}",
            std::io::Error::last_os_error()
        ));
    }
    let outline = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module as _,
            std::ptr::null(),
        )
    };
    if outline.is_null() {
        return Err(format!(
            "Could not create the viewport outline: {}",
            std::io::Error::last_os_error()
        ));
    }
    if unsafe { SetLayeredWindowAttributes(outline, OUTLINE_KEY, 255, LWA_COLORKEY) } == 0 {
        let error = std::io::Error::last_os_error();
        unsafe { DestroyWindow(outline) };
        return Err(format!("Could not display the viewport outline: {error}"));
    }
    Ok(outline)
}

fn place_above(shield: HWND, top: HWND, rect: RECT) -> bool {
    let above = unsafe { GetWindow(top, GW_HWNDPREV) };
    let (insert_after, flags) = if above == shield {
        (
            std::ptr::null_mut(),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING | SWP_NOZORDER | SWP_SHOWWINDOW,
        )
    } else {
        (
            above,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING | SWP_SHOWWINDOW,
        )
    };
    unsafe {
        SetWindowPos(
            shield,
            insert_after,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            flags,
        ) != 0
    }
}

fn run(
    viewport: isize,
    top: isize,
    stop: Arc<AtomicBool>,
    ready: mpsc::SyncSender<std::result::Result<(), String>>,
) {
    let _dpi = ThreadDpiAwareness::per_monitor_v2();
    let module = unsafe { GetModuleHandleW(std::ptr::null()) } as isize;
    let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
    let shield = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module as _,
            std::ptr::null(),
        )
    };
    if shield.is_null() {
        let _ = ready.send(Err(format!(
            "Could not create the viewport input shield: {}",
            std::io::Error::last_os_error()
        )));
        return;
    }
    if unsafe { SetLayeredWindowAttributes(shield, 0, 1, LWA_ALPHA) } == 0 {
        let error = std::io::Error::last_os_error();
        unsafe { DestroyWindow(shield) };
        let _ = ready.send(Err(format!(
            "Could not make the viewport input shield transparent: {error}"
        )));
        return;
    }
    let outline = match create_outline(module) {
        Ok(outline) => outline,
        Err(error) => {
            unsafe { DestroyWindow(shield) };
            let _ = ready.send(Err(error));
            return;
        }
    };
    let Some(own) = Shield::raise(viewport, top, shield as isize) else {
        unsafe {
            DestroyWindow(outline);
            DestroyWindow(shield);
        }
        let _ = ready.send(Err("Another viewport input shield is active".to_string()));
        return;
    };
    let keyboard = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            GetModuleHandleW(std::ptr::null()),
            0,
        )
    };
    let mouse = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(mouse_hook),
            GetModuleHandleW(std::ptr::null()),
            0,
        )
    };
    if keyboard.is_null() || mouse.is_null() {
        if !keyboard.is_null() {
            unsafe { UnhookWindowsHookEx(keyboard) };
        }
        if !mouse.is_null() {
            unsafe { UnhookWindowsHookEx(mouse) };
        }
        own.lower();
        unsafe {
            DestroyWindow(outline);
            DestroyWindow(shield);
        }
        let _ = ready.send(Err(format!(
            "Could not shield physical input: {}",
            std::io::Error::last_os_error()
        )));
        return;
    }
    let mut shown = false;
    let mut previous = None;
    if let Some(rect) = viewport_rect(viewport as HWND, top as HWND) {
        if !place_above(shield, top as HWND, rect) || !place_above(outline, shield, rect) {
            let error = std::io::Error::last_os_error();
            unsafe {
                UnhookWindowsHookEx(mouse);
                UnhookWindowsHookEx(keyboard);
            }
            own.lower();
            unsafe {
                DestroyWindow(outline);
                DestroyWindow(shield);
            }
            let _ = ready.send(Err(format!(
                "Could not align the viewport input shield: {error}"
            )));
            return;
        }
        previous = Some((rect.left, rect.top, rect.right, rect.bottom));
        shown = true;
    }
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::Acquire) && unsafe { IsWindow(viewport as HWND) } != 0 {
        if !own.yielding.load(Ordering::Acquire) {
            if let Some(rect) = viewport_rect(viewport as HWND, top as HWND) {
                let next = unsafe { GetWindow(shield, GW_HWNDNEXT) };
                let outline_next = unsafe { GetWindow(outline, GW_HWNDNEXT) };
                let bounds = (rect.left, rect.top, rect.right, rect.bottom);
                if previous != Some(bounds)
                    || next != top as HWND
                    || outline_next != shield
                    || !shown
                {
                    place_above(shield, top as HWND, rect);
                    place_above(outline, shield, rect);
                    previous = Some(bounds);
                    shown = true;
                }
            } else if shown {
                unsafe {
                    ShowWindow(outline, SW_HIDE);
                    ShowWindow(shield, SW_HIDE);
                }
                shown = false;
                previous = None;
            }
        }
        let placed = std::time::Instant::now();
        loop {
            let mut message: MSG = unsafe { std::mem::zeroed() };
            while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0
            {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let left = PLACEMENT_INTERVAL.saturating_sub(placed.elapsed());
            if left.is_zero() {
                break;
            }
            unsafe {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    (left.as_millis() as u32).max(1),
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
    }
    unsafe {
        UnhookWindowsHookEx(mouse);
        UnhookWindowsHookEx(keyboard);
    }
    own.lower();
    unsafe {
        DestroyWindow(outline);
        DestroyWindow(shield);
    }
}

pub(super) fn input_shield(viewport: isize) -> Result<InputShield> {
    let top = unsafe { GetAncestor(viewport as HWND, GA_ROOT) };
    if top.is_null() || viewport_rect(viewport as HWND, top).is_none() {
        return Ok(InputShield {
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        });
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let worker_stop = Arc::clone(&stop);
    let top = top as isize;
    let worker = std::thread::spawn(move || run(viewport, top, worker_stop, ready_tx));
    match ready_rx.recv_timeout(std::time::Duration::from_millis(500)) {
        Ok(Ok(())) => Ok(InputShield {
            stop,
            worker: Some(worker),
        }),
        Ok(Err(error)) => {
            let _ = worker.join();
            bail!(error)
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            let _ = worker.join();
            bail!("Timed out creating the viewport input shield")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::input::windows_of_studio::{is_below, wide, window};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowRect, SWP_NOSIZE, SetForegroundWindow,
    };

    /// The outline of a shield, where it is over this window.
    fn outline_over(window: HWND) -> Option<HWND> {
        let class = wide("ReniumInputOutline");
        let mut outline = null_mut();
        loop {
            outline = unsafe { FindWindowExW(null_mut(), outline, class.as_ptr(), null()) };
            if outline.is_null() {
                return None;
            }
            let bounds = |window| {
                let mut rect = unsafe { std::mem::zeroed::<RECT>() };
                unsafe { GetWindowRect(window, &mut rect) };
                (rect.left, rect.top, rect.right, rect.bottom)
            };
            if bounds(outline) == bounds(window) && is_below(window, outline) {
                return Some(outline);
            }
        }
    }

    #[test]
    fn a_shield_keeps_the_users_own_input_from_the_game_in_front() {
        let Some(studio) = window(&wide("STATIC"), "played") else {
            return;
        };
        let on_screen = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER;
        unsafe { SetWindowPos(studio, null_mut(), 10, 10, 0, 0, on_screen) };
        let mut in_front = unsafe { GetForegroundWindow() };
        if in_front.is_null() {
            unsafe { SetForegroundWindow(studio) };
            in_front = unsafe { GetForegroundWindow() };
        }
        assert!(!in_front.is_null());
        let key = |code: i32, key: u16, flags| {
            let typed = KBDLLHOOKSTRUCT {
                vkCode: key.into(),
                flags,
                ..unsafe { std::mem::zeroed() }
            };
            unsafe { keyboard_hook(code, 0, &raw const typed as LPARAM) == 1 }
        };
        let mouse = |code: i32, message: u32, x: i32, flags| {
            let moved = MSLLHOOKSTRUCT {
                pt: POINT { x, y: 20 },
                flags,
                ..unsafe { std::mem::zeroed() }
            };
            unsafe { mouse_hook(code, message as WPARAM, &raw const moved as LPARAM) == 1 }
        };
        let w = b'W'.into();
        assert!(!key(0, w, 0) && !mouse(0, WM_LBUTTONDOWN, 20, 0));
        let viewport = studio as isize;
        let shield = Shield::raise(viewport, in_front as isize, viewport).unwrap();
        assert!(shield.is_up() && shield.is_in_front());
        assert!(Shield::raise(viewport, in_front as isize, 1).is_none());
        assert!(key(0, w, 0));
        for (code, pressed, flags) in [
            (-1, w, 0),
            (0, w, LLKHF_INJECTED),
            (0, VK_LWIN, 0),
            (0, VK_MENU, 0),
            (0, VK_TAB, LLKHF_ALTDOWN),
        ] {
            assert!(!key(code, pressed, flags), "{code} {pressed} {flags}");
        }
        assert!(key(0, VK_TAB, 0));
        let is_seen = unsafe { IsWindowVisible(in_front) != 0 && IsIconic(in_front) == 0 };
        assert_eq!(
            shield.rect().map(|rect| (rect.left, rect.top)),
            is_seen.then_some((10, 10))
        );
        assert_eq!(mouse(0, WM_LBUTTONDOWN, 20, 0), is_seen);
        assert_eq!(mouse(0, WM_MOUSEWHEEL, 20, 0), is_seen);
        assert!(!mouse(0, WM_LBUTTONDOWN, 2000, 0));
        assert!(!mouse(0, WM_MOUSEMOVE, 20, 0));
        assert!(!mouse(0, WM_LBUTTONDOWN, 20, LLMHF_INJECTED));
        assert!(!mouse(-1, WM_LBUTTONDOWN, 20, 0));
        shield.lower();
        assert!(!shield.is_up());
        unsafe { DestroyWindow(studio) };
    }

    #[test]
    fn the_shield_outlines_the_viewport_and_lets_input_pass_at_once() {
        let Some(studio) = window(&wide("STATIC"), "viewport") else {
            return;
        };
        let in_front = unsafe { GetForegroundWindow() };
        let on_screen = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER;
        unsafe { SetWindowPos(studio, null_mut(), 10, 10, 0, 0, on_screen) };
        let shield = input_shield(studio as isize).unwrap();
        assert!(
            outline_over(studio).is_some(),
            "the viewport has no outline"
        );
        assert_eq!(unsafe { GetForegroundWindow() }, in_front);
        // No program knows this key. Each of its events waits for the shield's hook.
        let event = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0xe8,
                    dwFlags: flags,
                    ..unsafe { std::mem::zeroed() }
                },
            },
        };
        // Each comes alone: of several at once the hook answers all in one round.
        let events = [0, KEYEVENTF_KEYUP].repeat(20).into_iter();
        let mut waits = events
            .map(|flags| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                let began = std::time::Instant::now();
                let size = size_of::<INPUT>() as i32;
                assert_eq!(unsafe { SendInput(1, &event(flags), size) }, 1);
                began.elapsed()
            })
            .collect::<Vec<_>>();
        waits.sort();
        let half = waits[waits.len() / 2];
        assert!(half < std::time::Duration::from_millis(5), "{waits:?}");
        drop(shield);
        assert!(outline_over(studio).is_none());
        unsafe { DestroyWindow(studio) };
    }
}
