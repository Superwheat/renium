#[cfg(any(windows, target_os = "macos"))]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(any(windows, target_os = "macos"))]
const PACKAGE_CHANGES_MESSAGE: &str =
    "Modifying packages disables auto-update until you publish or revert the changes";

#[cfg(any(windows, target_os = "macos", test))]
fn startup_dialog_button(title: &str) -> Option<&'static str> {
    match title {
        "Auto-Recovery" => Some("Ignore"),
        "Lighting Technology Migration" => Some("Continue"),
        _ => None,
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupNoticeInvoke {
    ButtonNotReady,
    Invoked,
}

#[cfg(any(windows, test))]
fn drive_startup_notice_dismissal<Open, Invoke, Wait>(
    mut is_open: Open,
    mut try_invoke: Invoke,
    mut wait_step: Wait,
    button_wait_steps: usize,
    close_wait_steps: usize,
    max_invokes: usize,
    button_name: &str,
) -> Result<()>
where
    Open: FnMut() -> bool,
    Invoke: FnMut() -> Result<StartupNoticeInvoke>,
    Wait: FnMut(),
{
    let mut invokes = 0usize;
    let mut button_waits = 0usize;
    while is_open() {
        match try_invoke()? {
            StartupNoticeInvoke::ButtonNotReady => {
                if button_waits >= button_wait_steps {
                    return Ok(());
                }
                button_waits += 1;
                wait_step();
            }
            StartupNoticeInvoke::Invoked => {
                invokes += 1;
                for _ in 0..close_wait_steps {
                    if !is_open() {
                        return Ok(());
                    }
                    wait_step();
                }
                if !is_open() {
                    return Ok(());
                }
                if invokes >= max_invokes {
                    bail!(
                        "Studio did not close the startup notice after {button_name}; not invoking it again"
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn startup_notice_dismissal_retries_after_busy_wait_and_caps_attempts() {
    use std::cell::Cell;

    let checks = Cell::new(0usize);
    let invokes = Cell::new(0usize);
    let waits = Cell::new(0usize);
    drive_startup_notice_dismissal(
        || {
            checks.set(checks.get() + 1);
            invokes.get() < 2
        },
        || {
            if waits.get() < 2 {
                return Ok(StartupNoticeInvoke::ButtonNotReady);
            }
            invokes.set(invokes.get() + 1);
            Ok(StartupNoticeInvoke::Invoked)
        },
        || waits.set(waits.get() + 1),
        10,
        4,
        3,
        "Continue",
    )
    .expect("second invoke should close a busy dialog");
    assert_eq!(invokes.get(), 2);
    assert!(checks.get() >= 2);
    assert_eq!(waits.get(), 6);

    let stuck_invokes = Cell::new(0usize);
    let error = drive_startup_notice_dismissal(
        || true,
        || {
            stuck_invokes.set(stuck_invokes.get() + 1);
            Ok(StartupNoticeInvoke::Invoked)
        },
        || {},
        5,
        3,
        3,
        "Continue",
    )
    .expect_err("stuck dialog must stop after max attempts");
    assert_eq!(stuck_invokes.get(), 3);
    assert!(error.to_string().contains("after Continue"));
}

#[cfg(test)]
#[cfg(windows)]
#[test]
fn a_viewport_is_scaled_from_its_engine_widget() {
    let candidate = |hwnd, width, height| platform::CaptureCandidate {
        hwnd,
        width,
        height,
    };
    let emulated = platform::build_viewport_handle(candidate(42, 1621, 913), (1918, 1080))
        .expect("an emulated device fits its viewport into the engine widget");
    assert_eq!((emulated.viewport, emulated.capture), (42, 42));
    assert!((emulated.scale_x - (1621.0 / 1918.0)).abs() < 1e-6);
    assert!((emulated.scale_y - (913.0 / 1080.0)).abs() < 1e-6);
    assert!(platform::build_viewport_handle(candidate(42, 0, 913), (1918, 1080)).is_err());
}

#[cfg(windows)]
#[path = "input/windows_shield.rs"]
mod windows_shield;

#[cfg(windows)]
#[path = "input/recording_capture.rs"]
pub(crate) mod recording_capture;

#[cfg(target_os = "linux")]
pub(crate) mod recording_capture {
    pub(crate) use super::platform::Capture;
}

#[cfg(windows)]
#[path = "input/background_dialog.rs"]
mod background_dialog;

#[cfg(target_os = "macos")]
#[path = "input/macos_shield.rs"]
mod macos_shield;

#[cfg(target_os = "linux")]
#[path = "input/linux.rs"]
mod platform;

#[cfg(windows)]
pub(crate) struct ThreadDpiAwareness {
    previous: isize,
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetThreadDpiAwarenessContext(value: isize) -> isize;
}

#[cfg(windows)]
impl ThreadDpiAwareness {
    pub(crate) fn per_monitor_v2() -> Self {
        let previous = unsafe { SetThreadDpiAwarenessContext(-4) };
        Self { previous }
    }
}

#[cfg(windows)]
impl Drop for ThreadDpiAwareness {
    fn drop(&mut self) {
        if self.previous != 0 {
            unsafe { SetThreadDpiAwarenessContext(self.previous) };
        }
    }
}

pub struct StudioWindow {
    pub label: String,
    shown: Shown,
}

/// Where Studio shows its 3D view.
enum Shown {
    Window(platform::WindowHandle),
    /// Nowhere: the engine draws a picture when one is asked for.
    Engine(crate::studio::headless::View),
}

impl StudioWindow {
    fn handle(&self) -> Result<&platform::WindowHandle> {
        match &self.shown {
            Shown::Window(handle) => Ok(handle),
            Shown::Engine(_) => bail!("Studio runs without a window here"),
        }
    }

    /// The process a recording of this window hears.
    pub(crate) fn recording_pid(&self) -> Option<u32> {
        match &self.shown {
            Shown::Engine(_) => None,
            #[cfg(windows)]
            Shown::Window(handle) => handle.recording_owner.as_ref().map(|(pid, _)| *pid),
            #[cfg(target_os = "linux")]
            Shown::Window(handle) => Some(handle.pid),
            #[cfg(target_os = "macos")]
            Shown::Window(_) => None,
        }
    }

    /// Pictures of this size, where the engine draws them for no window.
    pub(crate) fn drawn_in(mut self, (width, height): (u32, u32)) -> Self {
        if let Shown::Engine(view) = &mut self.shown {
            view.size = Some((width as i32, height as i32));
        }
        self
    }

    /// The recording that the engine makes itself where there is no window.
    pub(crate) fn film(
        &self,
        fps: f64,
        seconds: f64,
        sound: bool,
    ) -> Option<crate::studio::headless::Film> {
        match &self.shown {
            Shown::Engine(view) => Some(view.film(fps, seconds, sound)),
            Shown::Window(_) => None,
        }
    }
}

impl From<(String, platform::WindowHandle)> for StudioWindow {
    fn from((label, handle): (String, platform::WindowHandle)) -> Self {
        Self {
            label,
            shown: Shown::Window(handle),
        }
    }
}

/// What stands for the window of a Studio that runs without one: the 3D view
/// of `pid`, or of the client in it.
pub(crate) fn windowless(pid: u32, client: bool) -> Option<Result<StudioWindow>> {
    let session = crate::studio::headless::of(pid)?;
    Some(session.view(pid, client).map(|view| StudioWindow {
        label: format!("3D view of Studio PID {pid}, which has no window"),
        shown: Shown::Engine(view),
    }))
}

#[cfg(any(windows, target_os = "macos"))]
pub struct InputShield {
    _guard: platform::InputShield,
}

#[cfg(any(windows, target_os = "macos"))]
pub fn input_shield(window: &StudioWindow) -> Result<InputShield> {
    platform::input_shield(window.handle()?).map(|guard| InputShield { _guard: guard })
}

#[cfg(any(windows, target_os = "macos"))]
pub fn window_for_pid(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
    platform::window_for_pid(pid, viewport)
}

#[cfg(windows)]
pub fn verified_studio_window_for_pid<F>(
    pid: u32,
    runtime: &str,
    mut set_probe_phase: F,
) -> Result<StudioWindow>
where
    F: FnMut(u8, &[u32]) -> Result<()>,
{
    platform::verified_studio_window_for_pid(pid, runtime, &mut set_probe_phase)
}

#[cfg(windows)]
pub use platform::restore_minimized;
#[cfg(target_os = "linux")]
pub use platform::{bring_back, open_behind};

#[cfg(target_os = "linux")]
pub fn verified_studio_window_for_pid<F>(
    pid: u32,
    drawn: (i32, i32),
    mut set_probe_phase: F,
) -> Result<StudioWindow>
where
    F: FnMut(u8, &[u32]) -> Result<()>,
{
    platform::verified_studio_window_for_pid(pid, drawn, &mut set_probe_phase)
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn studio_recording_window(pid: u32) -> Result<StudioWindow> {
    platform::studio_recording_window(pid)
}

#[cfg(windows)]
pub(crate) fn client_recording_window(
    pid: u32,
    viewport: Option<(i32, i32)>,
) -> Result<StudioWindow> {
    platform::client_recording_window(pid, viewport)
}

#[cfg(windows)]
pub fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    platform::process_executable_path(pid)
}

pub fn studio_window_title(pid: u32) -> Result<String> {
    platform::studio_window_title(pid).or_else(|error| {
        let place = crate::studio::headless::of(pid).and_then(|session| session.place());
        let place = place.ok_or(error)?;
        let name = match (place.file, place.place_id) {
            (Some(file), _) => file.display().to_string(),
            (None, id) => format!("Place {}", id.unwrap_or_default()),
        };
        Ok(format!("{name} - Roblox Studio"))
    })
}

#[cfg(target_os = "macos")]
pub fn studio_document_path(pid: u32) -> Result<std::path::PathBuf> {
    platform::studio_document_path(pid)
}

#[cfg(windows)]
pub fn recover_stalled_window_for_pid(pid: u32) -> Result<()> {
    platform::recover_stalled_window_for_pid(pid)
}

pub fn enlarge_small_view(pid: u32, view: [f64; 2]) -> Result<()> {
    platform::enlarge_small_view(pid, view)
}

#[cfg(any(windows, target_os = "macos", test))]
const USABLE_VIEW: [f64; 2] = [960.0, 540.0];
#[cfg(any(windows, target_os = "macos", test))]
const DESKTOP_VIEW: [f64; 2] = [1280.0, 720.0];

#[cfg(any(windows, target_os = "macos", test))]
fn roomy_frame(
    window: [f64; 4],
    monitor: [f64; 4],
    view: [f64; 2],
    scale: f64,
) -> Option<[f64; 4]> {
    let mut roomy = window;
    for (axis, shown) in view.into_iter().enumerate() {
        let side = axis + 2;
        let length = (window[side] + (DESKTOP_VIEW[axis] - shown) * scale).min(monitor[side]);
        if shown < USABLE_VIEW[axis] && length > window[side] {
            let last = monitor[axis] + monitor[side] - length;
            roomy[axis] = window[axis].min(last).max(monitor[axis]);
            roomy[side] = length;
        }
    }
    (roomy != window).then_some(roomy)
}

#[cfg(test)]
#[test]
fn a_small_test_window_grows_to_a_desktop_view_on_its_monitor() {
    let monitor = [0.0, 0.0, 2560.0, 1380.0];
    assert_eq!(
        roomy_frame([100.0, 40.0, 1300.0, 712.5], monitor, [751.0, 191.0], 1.25),
        Some([100.0, 6.25, 1961.25, 1373.75])
    );
    assert_eq!(
        roomy_frame(
            [1500.0, 300.0, 1425.0, 1025.0],
            monitor,
            [851.0, 700.0],
            1.25
        ),
        Some([598.75, 300.0, 1961.25, 1025.0])
    );
    assert_eq!(
        roomy_frame(
            [2660.0, 40.0, 1300.0, 700.0],
            [2560.0, 0.0, 1280.0, 680.0],
            [751.0, 191.0],
            1.0
        ),
        None
    );
    for chosen in [[1071.0, 541.0], [1111.0, 671.0]] {
        assert_eq!(
            roomy_frame([100.0, 40.0, 1700.0, 1150.0], monitor, chosen, 1.25),
            None
        );
    }
}

/// Whether Studio's own window shows the place. An engine of Renium Studio has
/// neither its toolbars nor its dialogs.
#[cfg(any(windows, target_os = "macos"))]
fn has_studio_window(pid: u32) -> bool {
    crate::studio::headless::of(pid).is_none()
}

#[cfg(windows)]
pub fn close_device_emulator_toolbar(pid: u32) -> Result<bool> {
    Ok(has_studio_window(pid) && platform::close_device_emulator_toolbar(pid)?)
}

#[cfg(windows)]
pub fn close_device_emulator_toolbar_when_visible(pid: u32) -> Result<bool> {
    Ok(has_studio_window(pid) && platform::close_device_emulator_toolbar_when_visible(pid)?)
}

#[cfg(any(windows, target_os = "macos"))]
pub struct PackageChangesDialogWatcher {
    finished: Arc<AtomicBool>,
    result: std::sync::mpsc::Receiver<Result<bool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(windows, target_os = "macos"))]
impl PackageChangesDialogWatcher {
    pub fn finish(mut self) -> Result<bool> {
        self.finished.store(true, Ordering::Release);
        let result = self
            .result
            .recv_timeout(std::time::Duration::from_secs(10))
            .context("Package dialog watcher did not stop")?;
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Package dialog watcher stopped unexpectedly"))?;
        }
        result
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Drop for PackageChangesDialogWatcher {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.worker.take();
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn watch_package_changes_dialog(pid: u32) -> Result<PackageChangesDialogWatcher> {
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let result = if has_studio_window(pid) {
            platform::watch_package_changes_dialog(pid, worker_finished, ready_tx)
        } else {
            let _ = ready_tx.send(Ok(()));
            Ok(false)
        };
        let _ = result_tx.send(result);
    });
    let setup = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
    match setup {
        Ok(Ok(())) => Ok(PackageChangesDialogWatcher {
            finished,
            result: result_rx,
            worker: Some(worker),
        }),
        Ok(Err(error)) => {
            finished.store(true, Ordering::Release);
            drop(worker);
            bail!(error)
        }
        Err(error) => {
            finished.store(true, Ordering::Release);
            drop(worker);
            Err(error).context("Package dialog watcher did not become ready")
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub struct PackageChangesDialogWatcher;

#[cfg(not(any(windows, target_os = "macos")))]
impl PackageChangesDialogWatcher {
    pub fn finish(self) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn watch_package_changes_dialog(_pid: u32) -> Result<PackageChangesDialogWatcher> {
    Ok(PackageChangesDialogWatcher)
}

#[cfg(windows)]
pub fn watch_studio_windows() {
    platform::watch_studio_windows();
}

pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
    platform::watch_auto_recovery_dialog_for_pid(pid);
}

#[cfg(windows)]
pub fn terminate_studio_process(pid: u32) -> Result<()> {
    platform::terminate_studio_process(pid)
}

#[cfg(unix)]
pub fn terminate_studio_process(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
    if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn frontmost_studio_pid() -> Option<u32> {
    platform::frontmost_studio_pid()
}

/// The text of each macOS system prompt on screen, such as the one that asks
/// whether RobloxStudio may access the Documents folder; None stands for a
/// prompt that could not be read (no Accessibility permission, or it did not
/// answer in time).
#[cfg(target_os = "macos")]
pub fn system_prompts() -> Vec<Option<String>> {
    platform::system_prompts()
}

/// Whether macOS lets this process read other apps' windows (Accessibility).
#[cfg(target_os = "macos")]
pub fn accessibility_granted() -> bool {
    platform::accessibility_granted()
}

#[cfg(windows)]
pub fn post_mouse_move(window: &StudioWindow, x: i32, y: i32) -> Result<()> {
    platform::post_mouse_move(window.handle()?, x, y)
}

#[cfg(windows)]
pub fn post_mouse_button(
    window: &StudioWindow,
    x: i32,
    y: i32,
    right: bool,
    down: bool,
) -> Result<()> {
    platform::post_mouse_button(window.handle()?, x, y, right, down)
}

#[cfg(windows)]
pub fn post_mouse_scroll(window: &StudioWindow, x: i32, y: i32, delta: i32) -> Result<()> {
    platform::post_mouse_scroll(window.handle()?, x, y, delta)
}

#[cfg(windows)]
pub fn post_text(window: &StudioWindow, text: &str) -> Result<()> {
    platform::post_text(window.handle()?, text)
}

/// Waits for the engine to draw some frames and tells the viewport size they
/// all had, or None while the size changes.
pub type DrawnSize<'a> = &'a dyn Fn() -> Option<(i32, i32)>;

#[cfg(target_os = "macos")]
pub fn capture_window_png(window: &StudioWindow, path: &std::path::Path) -> Result<(u32, u32)> {
    platform::capture_window_png(window.handle()?, path)
}

pub fn capture_window_rgba(
    window: &StudioWindow,
    drawn_size: DrawnSize<'_>,
) -> Result<(u32, u32, Vec<u8>)> {
    match &window.shown {
        Shown::Engine(view) => view.picture(view.size.or_else(drawn_size)),
        #[cfg(any(windows, target_os = "linux"))]
        Shown::Window(handle) => platform::capture_window_rgba(handle, drawn_size),
        #[cfg(target_os = "macos")]
        Shown::Window(handle) => platform::capture_window_rgba(handle),
    }
}

/// Refuses where the system lets this process copy no window.
pub(crate) fn preflight_capture_access() -> Result<()> {
    #[cfg(unix)]
    platform::preflight_capture_access()?;
    Ok(())
}

#[cfg(windows)]
pub fn post_mouse_click(
    window: &StudioWindow,
    x: i32,
    y: i32,
    right: bool,
    hold_ms: u64,
) -> Result<()> {
    platform::post_mouse_click(window.handle()?, x, y, right, hold_ms)
}

#[cfg(windows)]
pub fn post_key(window: &StudioWindow, key: &KeySpec, hold_ms: u64) -> Result<()> {
    platform::post_key(window.handle()?, key, hold_ms)
}

#[cfg(windows)]
pub fn post_key_state(window: &StudioWindow, key: &KeySpec, down: bool) -> Result<()> {
    platform::post_key_state(window.handle()?, key, down)
}

pub struct KeySpec {
    #[cfg(windows)]
    platform_code: u16,
    /// The key's `Enum.KeyCode` name, which the plugin looks the key up by.
    pub name: &'static str,
}

pub fn resolve_key(name: &str) -> Result<KeySpec> {
    let trimmed = name.trim();
    let upper = trimmed.to_ascii_uppercase();
    let entry: Option<(u16, u16, &'static str)> = if upper.len() == 1 {
        let ch = upper.as_bytes()[0];
        match ch {
            b'A'..=b'Z' => Some((ch as u16, mac_letter_keycode(ch), letter_name(ch))),
            b'0'..=b'9' => Some((ch as u16, mac_digit_keycode(ch), digit_name(ch))),
            _ => None,
        }
    } else {
        match upper.as_str() {
            "SPACE" => Some((0x20, 49, "Space")),
            "ENTER" | "RETURN" => Some((0x0D, 36, "Return")),
            "ESCAPE" | "ESC" => Some((0x1B, 53, "Escape")),
            "TAB" => Some((0x09, 48, "Tab")),
            "BACKSPACE" => Some((0x08, 51, "Backspace")),
            "DELETE" => Some((0x2E, 117, "Delete")),
            "INSERT" => Some((0x2D, 114, "Insert")),
            "HOME" => Some((0x24, 115, "Home")),
            "END" => Some((0x23, 119, "End")),
            "PAGEUP" => Some((0x21, 116, "PageUp")),
            "PAGEDOWN" => Some((0x22, 121, "PageDown")),
            "UP" => Some((0x26, 126, "Up")),
            "DOWN" => Some((0x28, 125, "Down")),
            "LEFT" => Some((0x25, 123, "Left")),
            "RIGHT" => Some((0x27, 124, "Right")),
            "SHIFT" | "LEFTSHIFT" => Some((0xA0, 56, "LeftShift")),
            "RIGHTSHIFT" => Some((0xA1, 60, "RightShift")),
            "CTRL" | "CONTROL" | "LEFTCONTROL" => Some((0xA2, 59, "LeftControl")),
            "RIGHTCONTROL" => Some((0xA3, 62, "RightControl")),
            "ALT" | "LEFTALT" => Some((0xA4, 58, "LeftAlt")),
            "RIGHTALT" => Some((0xA5, 61, "RightAlt")),
            "LEFTMETA" | "LEFTSUPER" => Some((0x5B, 55, "LeftMeta")),
            "RIGHTMETA" | "RIGHTSUPER" => Some((0x5C, 54, "RightMeta")),
            "CAPSLOCK" => Some((0x14, 57, "CapsLock")),
            "NUMLOCK" => Some((0x90, 71, "NumLock")),
            "SCROLLLOCK" => Some((0x91, 107, "ScrollLock")),
            "PAUSE" | "BREAK" => Some((0x13, 113, "Pause")),
            "PRINT" => Some((0x2C, 105, "Print")),
            "CLEAR" => Some((0x0C, 71, "Clear")),
            "ZERO" => Some((b'0' as u16, 29, "Zero")),
            "ONE" => Some((b'1' as u16, 18, "One")),
            "TWO" => Some((b'2' as u16, 19, "Two")),
            "THREE" => Some((b'3' as u16, 20, "Three")),
            "FOUR" => Some((b'4' as u16, 21, "Four")),
            "FIVE" => Some((b'5' as u16, 23, "Five")),
            "SIX" => Some((b'6' as u16, 22, "Six")),
            "SEVEN" => Some((b'7' as u16, 26, "Seven")),
            "EIGHT" => Some((b'8' as u16, 28, "Eight")),
            "NINE" => Some((b'9' as u16, 25, "Nine")),
            "MINUS" => Some((0xBD, 27, "Minus")),
            "EQUALS" => Some((0xBB, 24, "Equals")),
            "LEFTBRACKET" => Some((0xDB, 33, "LeftBracket")),
            "RIGHTBRACKET" => Some((0xDD, 30, "RightBracket")),
            "BACKSLASH" => Some((0xDC, 42, "BackSlash")),
            "SEMICOLON" => Some((0xBA, 41, "Semicolon")),
            "QUOTE" => Some((0xDE, 39, "Quote")),
            "COMMA" => Some((0xBC, 43, "Comma")),
            "PERIOD" => Some((0xBE, 47, "Period")),
            "SLASH" => Some((0xBF, 44, "Slash")),
            "BACKQUOTE" => Some((0xC0, 50, "Backquote")),
            "F1" => Some((0x70, 122, "F1")),
            "F2" => Some((0x71, 120, "F2")),
            "F3" => Some((0x72, 99, "F3")),
            "F4" => Some((0x73, 118, "F4")),
            "F5" => Some((0x74, 96, "F5")),
            "F6" => Some((0x75, 97, "F6")),
            "F7" => Some((0x76, 98, "F7")),
            "F8" => Some((0x77, 100, "F8")),
            "F9" => Some((0x78, 101, "F9")),
            "F10" => Some((0x79, 109, "F10")),
            "F11" => Some((0x7A, 103, "F11")),
            "F12" => Some((0x7B, 111, "F12")),
            "F13" => Some((0x7C, 105, "F13")),
            "F14" => Some((0x7D, 107, "F14")),
            "F15" => Some((0x7E, 113, "F15")),
            _ => None,
        }
    };
    match entry {
        Some((_windows_vk, _mac_keycode, canonical)) => Ok(KeySpec {
            #[cfg(windows)]
            platform_code: _windows_vk,
            name: canonical,
        }),
        None => bail!(
            "Unsupported keyboard key '{trimmed}'; keys are Enum.KeyCode names (W, Space, LeftShift, Return)"
        ),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GamepadButtonSpec {
    pub name: &'static str,
    #[cfg(any(not(target_os = "macos"), test))]
    pub key_code: i32,
}

pub fn resolve_gamepad_button(name: &str) -> Option<GamepadButtonSpec> {
    let spec = |canonical: &'static str, _code: i32| GamepadButtonSpec {
        name: canonical,
        #[cfg(any(not(target_os = "macos"), test))]
        key_code: _code,
    };
    match name.trim().to_ascii_uppercase().as_str() {
        "BUTTONX" => Some(spec("ButtonX", 1000)),
        "BUTTONY" => Some(spec("ButtonY", 1001)),
        "BUTTONA" => Some(spec("ButtonA", 1002)),
        "BUTTONB" => Some(spec("ButtonB", 1003)),
        "BUTTONR1" => Some(spec("ButtonR1", 1004)),
        "BUTTONL1" => Some(spec("ButtonL1", 1005)),
        "BUTTONR2" => Some(spec("ButtonR2", 1006)),
        "BUTTONL2" => Some(spec("ButtonL2", 1007)),
        "BUTTONR3" => Some(spec("ButtonR3", 1008)),
        "BUTTONL3" => Some(spec("ButtonL3", 1009)),
        "BUTTONSTART" => Some(spec("ButtonStart", 1010)),
        "BUTTONSELECT" => Some(spec("ButtonSelect", 1011)),
        "DPADLEFT" => Some(spec("DPadLeft", 1012)),
        "DPADRIGHT" => Some(spec("DPadRight", 1013)),
        "DPADUP" => Some(spec("DPadUp", 1014)),
        "DPADDOWN" => Some(spec("DPadDown", 1015)),
        _ => None,
    }
}

pub fn resolve_gamepad_stick(name: &str) -> Result<GamepadButtonSpec> {
    let trimmed = name.trim();
    match trimmed.to_ascii_uppercase().as_str() {
        "L" | "LEFT" | "THUMBSTICK1" => Ok(GamepadButtonSpec {
            name: "Thumbstick1",
            #[cfg(any(not(target_os = "macos"), test))]
            key_code: 1016,
        }),
        "R" | "RIGHT" | "THUMBSTICK2" => Ok(GamepadButtonSpec {
            name: "Thumbstick2",
            #[cfg(any(not(target_os = "macos"), test))]
            key_code: 1017,
        }),
        _ => bail!("Unsupported gamepad stick '{trimmed}'; use L or R"),
    }
}

pub fn resolve_gamepad_trigger(name: &str) -> Result<GamepadButtonSpec> {
    let trimmed = name.trim();
    match trimmed.to_ascii_uppercase().as_str() {
        "L2" | "BUTTONL2" => Ok(GamepadButtonSpec {
            name: "ButtonL2",
            #[cfg(any(not(target_os = "macos"), test))]
            key_code: 1007,
        }),
        "R2" | "BUTTONR2" => Ok(GamepadButtonSpec {
            name: "ButtonR2",
            #[cfg(any(not(target_os = "macos"), test))]
            key_code: 1006,
        }),
        _ => bail!("Unsupported gamepad trigger '{trimmed}'; use L2 or R2"),
    }
}

fn letter_name(ch: u8) -> &'static str {
    const NAMES: [&str; 26] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    NAMES[(ch - b'A') as usize]
}

fn digit_name(ch: u8) -> &'static str {
    const NAMES: [&str; 10] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
    ];
    NAMES[(ch - b'0') as usize]
}

fn mac_letter_keycode(ch: u8) -> u16 {
    const CODES: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    CODES[(ch - b'A') as usize]
}

fn mac_digit_keycode(ch: u8) -> u16 {
    const CODES: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    CODES[(ch - b'0') as usize]
}

#[cfg(any(windows, target_os = "linux"))]
struct CaptureProbe<'a, F: FnMut(u8, &[u32]) -> Result<()>> {
    callback: &'a mut F,
    armed: bool,
}

#[cfg(any(windows, target_os = "linux"))]
impl<F: FnMut(u8, &[u32]) -> Result<()>> Drop for CaptureProbe<'_, F> {
    fn drop(&mut self) {
        if self.armed {
            let _ = (self.callback)(2, &[]);
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn with_capture_probe<T, F: FnMut(u8, &[u32]) -> Result<()>>(
    callback: &mut F,
    capture: impl FnOnce(&mut F) -> Result<T>,
) -> Result<T> {
    use anyhow::Context;
    // Arm before start: a lost response does not imply the GUI wasn't created.
    let mut probe = CaptureProbe {
        callback,
        armed: true,
    };
    let result = capture(probe.callback);
    let cleanup = (probe.callback)(2, &[]);
    probe.armed = false;
    if let Err(error) = cleanup {
        return Err(error).context(match result {
            Err(error) => {
                format!("Capture failed ({error:#}); also failed to remove its viewport probe")
            }
            Ok(_) => "Failed to remove the Studio viewport capture probe".to_string(),
        });
    }
    result
}

pub(crate) fn write_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
    view: Option<&str>,
) -> Result<()> {
    use anyhow::Context;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let file = std::fs::File::create(path)
        .with_context(|| format!("Failed to create {}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_filter(crate::studio::CAPTURE_PNG_FILTER);
    let _ = encoder.add_text_chunk(
        "Software".to_string(),
        "capture-rs 0.5.3+build.57".to_string(),
    );
    if let Some(view) = view {
        encoder.add_text_chunk(
            crate::system::picture_diff::VIEW.to_string(),
            view.to_string(),
        )?;
    }
    let mut writer = encoder
        .write_header()
        .context("Failed to write PNG header")?;
    writer
        .write_image_data(rgba)
        .context("Failed to write PNG data")?;
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::background_dialog::BackgroundDialogGuard;
    use super::{
        PACKAGE_CHANGES_MESSAGE, StartupNoticeInvoke, StudioWindow, ThreadDpiAwareness,
        drive_startup_notice_dismissal, roomy_frame, startup_dialog_button, windows_shield,
    };
    use crate::system::LockRecover;
    use anyhow::{Context, Result, anyhow, bail, ensure};

    use windows::Win32::Foundation::{HWND as AutomationHwnd, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
        TreeScope_Children, TreeScope_Descendants, UIA_AutomationIdPropertyId,
        UIA_ClassNamePropertyId, UIA_InvokePatternId, UIA_NamePropertyId,
        UIA_NativeWindowHandlePropertyId, UIA_ProcessIdPropertyId,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EnumChildWindows, EnumWindows,
        GA_PARENT, GA_ROOT, GW_OWNER, GetAncestor, GetClassNameW, GetClientRect, GetMessageW,
        GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsChild, IsIconic,
        IsWindowVisible, IsZoomed, MSG, OBJID_WINDOW, SMTO_ABORTIFHUNG, SW_SHOWNOACTIVATE,
        SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SendMessageTimeoutW, SetWindowPos, ShowWindow, WINEVENT_OUTOFCONTEXT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindowEnabled(hwnd: HWND) -> i32;
        fn GetDpiForWindow(hwnd: HWND) -> u32;
    }

    const MK_LBUTTON: WPARAM = 0x0001;
    const MK_RBUTTON: WPARAM = 0x0002;
    pub struct WindowHandle {
        pub(super) viewport: isize,
        pub(super) capture: isize,
        capture_verified: bool,
        pub(super) recording_owner: Option<(u32, String)>,
        pub(super) settled: std::sync::Mutex<super::recording_capture::Settled>,
        offset_x: i32,
        offset_y: i32,
        pub(super) scale_x: f64,
        pub(super) scale_y: f64,
    }

    pub type InputShield = windows_shield::InputShield;

    pub fn input_shield(handle: &WindowHandle) -> Result<InputShield> {
        windows_shield::input_shield(handle.viewport)
    }

    struct EnumTopState {
        pids: Vec<u32>,
        windows: Vec<(isize, u32, String)>,
    }

    unsafe extern "system" fn enum_top_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = unsafe { &mut *(lparam as *mut EnumTopState) };
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if !state.pids.contains(&pid) {
            return 1;
        }
        let mut title = [0u16; 32768];
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if len <= 0 {
            return 1;
        }
        let text = String::from_utf16_lossy(&title[..len as usize]);
        state.windows.push((hwnd as isize, pid, text));
        1
    }

    struct EnumModalState {
        top: isize,
        dialogs: Vec<(isize, String)>,
    }

    unsafe extern "system" fn enum_modal_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = unsafe { &mut *(lparam as *mut EnumModalState) };
        if unsafe { IsWindowVisible(hwnd) } == 0
            || unsafe { GetWindow(hwnd, GW_OWNER) } as isize != state.top
        {
            return 1;
        }
        let mut title = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if len > 0 {
            state.dialogs.push((
                hwnd as isize,
                String::from_utf16_lossy(&title[..len as usize]),
            ));
        }
        1
    }

    struct EnumRecoveryState {
        target_pid: Option<u32>,
        dialogs: Vec<isize>,
    }

    unsafe extern "system" fn enum_recovery_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = unsafe { &mut *(lparam as *mut EnumRecoveryState) };
        if let Some(target_pid) = state.target_pid {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid != target_pid {
                return 1;
            }
        }
        if startup_notice_candidate(hwnd) {
            state.dialogs.push(hwnd as isize);
        }
        1
    }

    fn studio_window_pid(hwnd: HWND) -> Option<u32> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        process_executable_path(pid)
            .ok()
            .is_some_and(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(crate::studio::is_studio_program)
            })
            .then_some(pid)
    }

    fn startup_notice_window(hwnd: HWND) -> Option<(String, bool)> {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return None;
        }
        let mut title = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if len <= 0 {
            return None;
        }
        let owned = !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null();
        Some((String::from_utf16_lossy(&title[..len as usize]), owned))
    }

    // The package notice carries Studio's generic title, so a window is only a
    // candidate until its message is read; that read stays off the event hook.
    fn startup_notice_candidate(hwnd: HWND) -> bool {
        startup_notice_window(hwnd).is_some_and(|(title, owned)| {
            startup_dialog_button(&title).is_some() || owned && title == "Roblox Studio"
        }) && studio_window_pid(hwnd).is_some()
    }

    fn startup_notice(hwnd: HWND) -> Option<(u32, &'static str)> {
        let (title, owned) = startup_notice_window(hwnd)?;
        let pid = studio_window_pid(hwnd)?;
        if let Some(button) = startup_dialog_button(&title) {
            return Some((pid, button));
        }
        // Studio raises these while it starts or loads a place, before any
        // command is watching for them, and they block the plugin until answered.
        (owned && title == "Roblox Studio")
            .then(|| generic_notice_button(hwnd))
            .flatten()
            .map(|button| (pid, button))
    }

    /// The notices Studio shows under its own name, told apart by their text,
    /// each with the button that acknowledges it: the package notice, and the
    /// warning that the machine is low on memory, which holds a window back
    /// until it is answered.
    const GENERIC_NOTICES: [(&str, &str); 2] = [
        (PACKAGE_CHANGES_MESSAGE, "OK"),
        ("Low System Resources", "Continue"),
    ];

    fn generic_notice_button(hwnd: HWND) -> Option<&'static str> {
        (|| -> Result<Option<&'static str>> {
            let _com = ComGuard::initialize()?;
            let automation: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .context("Could not start Windows UI Automation")?;
            let root = unsafe { automation.ElementFromHandle(AutomationHwnd(hwnd)) }
                .context("Could not inspect a Studio dialog")?;
            for (text, button) in GENERIC_NOTICES {
                let condition = unsafe {
                    automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(text))
                }
                .context("Could not create the Studio notice text query")?;
                let Ok(message) = (unsafe { root.FindFirst(TreeScope_Descendants, &condition) })
                else {
                    continue;
                };
                if unsafe { message.CurrentName() }.is_ok_and(|name| name == text) {
                    return Ok(Some(button));
                }
            }
            Ok(None)
        })()
        .unwrap_or(None)
    }

    const STARTUP_NOTICE_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(25);
    const STARTUP_NOTICE_BUTTON_WAIT_STEPS: usize = 600;
    const STARTUP_NOTICE_CLOSE_WAIT_STEPS: usize = 200;
    const STARTUP_NOTICE_MAX_INVOKES: usize = 3;

    fn dismiss_auto_recovery_until_closed(hwnd: HWND) {
        static DISMISSING: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
        let window = hwnd as isize;
        {
            let mut active = DISMISSING.lock_recover();
            if active.contains(&window) {
                return;
            }
            active.push(window);
        }
        let Some((pid, button)) = startup_notice(hwnd) else {
            DISMISSING.lock_recover().retain(|active| *active != window);
            return;
        };
        let mut background_guard = None;
        let outcome = drive_startup_notice_dismissal(
            || startup_notice_window(hwnd).is_some(),
            || invoke_startup_notice_button(hwnd, pid, button, &mut background_guard),
            || std::thread::sleep(STARTUP_NOTICE_POLL_STEP),
            STARTUP_NOTICE_BUTTON_WAIT_STEPS,
            STARTUP_NOTICE_CLOSE_WAIT_STEPS,
            STARTUP_NOTICE_MAX_INVOKES,
            button,
        );
        drop(background_guard);
        if let Err(error) = outcome {
            crate::app::output::log_global(
                2,
                format_args!("[renium] Studio startup notice: {error:#}"),
            );
        }
        DISMISSING.lock_recover().retain(|active| *active != window);
    }

    /// The Studio that shows its first window here. A starting one shows its
    /// start picture seconds before it reads the user's sign-in.
    fn newly_seen_studio(hwnd: HWND) -> Option<u32> {
        static SEEN: std::sync::Mutex<std::collections::BTreeMap<u32, u32>> =
            std::sync::Mutex::new(std::collections::BTreeMap::new());
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if SEEN.lock_recover().insert(pid, thread) == Some(thread) {
            return None;
        }
        studio_window_pid(hwnd)
    }

    unsafe extern "system" fn recovery_event_proc(
        _hook: *mut core::ffi::c_void,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if !matches!(event, EVENT_OBJECT_SHOW | EVENT_OBJECT_NAMECHANGE)
            || object != OBJID_WINDOW
            || child != CHILDID_SELF as i32
            || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
        {
            return;
        }
        if event == EVENT_OBJECT_SHOW
            && let Some(pid) = newly_seen_studio(hwnd)
        {
            std::thread::spawn(move || {
                let _ = crate::project::workflows::windows_launch::keep_sign_in(pid);
            });
        }
        if startup_notice_candidate(hwnd) {
            let window = hwnd as isize;
            std::thread::spawn(move || dismiss_auto_recovery_until_closed(window as HWND));
        }
    }

    fn modal_dialogs(top: isize) -> Vec<(isize, String)> {
        let mut state = EnumModalState {
            top,
            dialogs: Vec::new(),
        };
        unsafe {
            EnumWindows(
                Some(enum_modal_proc),
                &mut state as *mut EnumModalState as LPARAM,
            );
        }
        state.dialogs
    }

    fn dismiss_auto_recovery_dialogs(target_pid: Option<u32>) {
        let mut state = EnumRecoveryState {
            target_pid,
            dialogs: Vec::new(),
        };
        unsafe {
            EnumWindows(
                Some(enum_recovery_proc),
                &mut state as *mut EnumRecoveryState as LPARAM,
            );
        }
        for dialog in state.dialogs {
            dismiss_auto_recovery_until_closed(dialog as HWND);
        }
    }

    pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
        static WATCHED_PIDS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
            std::sync::OnceLock::new();
        let watched =
            WATCHED_PIDS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        if !watched.lock_recover().insert(pid) {
            return;
        }
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while std::time::Instant::now() < deadline {
                if process_executable_path(pid).is_err() {
                    break;
                }
                dismiss_auto_recovery_dialogs(Some(pid));
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            watched.lock_recover().remove(&pid);
        });
    }

    pub fn watch_studio_windows() {
        std::thread::spawn(|| {
            let hooks = [EVENT_OBJECT_SHOW, EVENT_OBJECT_NAMECHANGE].map(|event| unsafe {
                SetWinEventHook(
                    event,
                    event,
                    std::ptr::null_mut(),
                    Some(recovery_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            });
            if hooks.iter().all(|hook| hook.is_null()) {
                return;
            }
            dismiss_auto_recovery_dialogs(None);
            let mut message = unsafe { std::mem::zeroed::<MSG>() };
            while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {}
            for hook in hooks.into_iter().filter(|hook| !hook.is_null()) {
                unsafe {
                    UnhookWinEvent(hook);
                }
            }
        });
    }

    fn ensure_input_unblocked(viewport: isize) -> Result<()> {
        let top = unsafe { GetAncestor(viewport as HWND, GA_ROOT) };
        if top.is_null() {
            bail!("Studio input window no longer exists")
        }
        if unsafe { IsWindowEnabled(top) } != 0 {
            return Ok(());
        }
        let dialogs = modal_dialogs(top as isize);
        if let Some((dialog, _)) = dialogs
            .iter()
            .find(|(_, title)| startup_dialog_button(title).is_some())
        {
            dismiss_auto_recovery_until_closed(*dialog as HWND);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while unsafe { IsWindowEnabled(top) } == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if unsafe { IsWindowEnabled(top) } != 0 {
                return Ok(());
            }
        }
        let titles = modal_dialogs(top as isize)
            .into_iter()
            .map(|(_, title)| title)
            .collect::<Vec<_>>();
        bail!(
            "Studio input is blocked by {}",
            if titles.is_empty() {
                "an open dialog".to_string()
            } else {
                format!("open dialog: {}", titles.join(", "))
            }
        )
    }

    fn unsettled() -> std::sync::Mutex<super::recording_capture::Settled> {
        std::sync::Mutex::new(super::recording_capture::Settled::new())
    }

    fn ensure_drawn_desktop() -> Result<()> {
        match crate::project::workflows::windows_launch::thread_desktop_name() {
            Some(name) if name != "Default" => bail!(
                "Windows draws no game view on the hidden desktop {name}, so there is nothing to capture. Run Studio and Renium on the normal desktop"
            ),
            _ => Ok(()),
        }
    }

    const DISPLAY_SCALES: [f64; 9] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0];

    pub(super) fn matches_scaled_viewport(
        width: i32,
        height: i32,
        viewport_w: i32,
        viewport_h: i32,
    ) -> bool {
        if viewport_w <= 0 || viewport_h <= 0 {
            return false;
        }
        DISPLAY_SCALES.iter().any(|scale| {
            (width as f64 - viewport_w as f64 * scale).abs() <= 2.0
                && (height as f64 - viewport_h as f64 * scale).abs() <= 2.0
        })
    }

    fn client_size(hwnd: HWND) -> Option<(i32, i32)> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        (unsafe { GetClientRect(hwnd, &mut rect) } != 0)
            .then_some((rect.right - rect.left, rect.bottom - rect.top))
    }

    fn visible_client_size(hwnd: HWND) -> Option<(i32, i32)> {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            None
        } else {
            client_size(hwnd)
        }
    }

    pub(super) fn build_viewport_handle(
        candidate: CaptureCandidate,
        viewport: (i32, i32),
    ) -> Result<WindowHandle> {
        let (viewport_width, viewport_height) = viewport;
        if candidate.width <= 0
            || candidate.height <= 0
            || viewport_width <= 0
            || viewport_height <= 0
        {
            bail!("Studio viewport size is unavailable");
        }
        Ok(WindowHandle {
            viewport: candidate.hwnd,
            capture: candidate.hwnd,
            capture_verified: false,
            recording_owner: None,
            settled: unsettled(),
            offset_x: 0,
            offset_y: 0,
            scale_x: candidate.width as f64 / viewport_width as f64,
            scale_y: candidate.height as f64 / viewport_height as f64,
        })
    }

    const VIEW_COVERED: &str =
        "Studio shows no game view: another tab covers it. Select the viewport tab in Studio";

    /// The game view of a Studio process and a name for the window that shows
    /// it, or None while another tab covers it. Studio replaces the view while
    /// Play starts or stops, and answers late then, so a miss is asked again.
    fn game_view(pid: u32) -> Result<Option<(String, CaptureCandidate)>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut restored = false;
        loop {
            let mut windows = windows_for_pid(pid);
            windows.sort_by_key(|(hwnd, _, title)| {
                (
                    unsafe { IsIconic(*hwnd as HWND) } != 0,
                    !title.ends_with(" - Roblox Studio"),
                )
            });
            let mut missed = Err(anyhow!("No Studio window found for process {pid}"));
            for (hwnd, _, title) in windows {
                if unsafe { IsIconic(hwnd as HWND) } != 0 {
                    restore_window_at_bottom(hwnd)?;
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    restored = true;
                }
                match native_viewport_candidate(hwnd, pid) {
                    Ok(Some(view)) => {
                        return Ok(Some((window_label(pid, &title, restored), view)));
                    }
                    Ok(None) => missed = Ok(None),
                    Err(error) if missed.is_err() => missed = Err(error),
                    Err(_) => {}
                }
            }
            if std::time::Instant::now() >= deadline {
                return missed;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    pub(super) struct CaptureCandidate {
        pub(super) hwnd: isize,
        pub(super) width: i32,
        pub(super) height: i32,
    }

    struct EnumCaptureState {
        candidates: Vec<CaptureCandidate>,
    }

    unsafe extern "system" fn enum_capture_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = unsafe { &mut *(lparam as *mut EnumCaptureState) };
        let Some((width, height)) = visible_client_size(hwnd) else {
            return 1;
        };
        if width > 1 && height > 1 {
            state.candidates.push(CaptureCandidate {
                hwnd: hwnd as isize,
                width,
                height,
            });
        }
        1
    }

    fn capture_candidates(top: isize) -> Vec<CaptureCandidate> {
        let mut state = EnumCaptureState {
            candidates: Vec::new(),
        };
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        if let Some((width, height)) = client_size(top as HWND) {
            state.candidates.push(CaptureCandidate {
                hwnd: top,
                width,
                height,
            });
        }
        unsafe {
            EnumChildWindows(
                top as HWND,
                Some(enum_capture_proc),
                &mut state as *mut EnumCaptureState as LPARAM,
            );
        }
        state.candidates
    }

    /// Which windows there are, whatever their sizes are now.
    fn handles(candidates: &[CaptureCandidate]) -> Vec<isize> {
        candidates.iter().map(|candidate| candidate.hwnd).collect()
    }

    const ENGINE_WIDGET: &str = "RBX::Studio::QEngineWidget";

    // Qt gives every native child the same Win32 class. Its accessibility provider
    // exposes the actual C++ widget class, including the engine's rendering widget.
    // Resolve that identity on each capture: HWNDs and layouts can change after Play.
    fn native_viewport_candidate(top: isize, pid: u32) -> Result<Option<CaptureCandidate>> {
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let _com = ComGuard::initialize()?;
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .context("Could not start Windows UI Automation")?;
        let mut matches = Vec::new();
        let mut named = false;
        let candidates = capture_candidates(top);
        let tree = handles(&candidates);
        type Verified = (u32, isize, String, Vec<isize>, isize);
        static LAST: std::sync::Mutex<Option<Verified>> = std::sync::Mutex::new(None);
        let identity = crate::app::update::process_start_identity(pid);
        let known = LAST.lock().ok().and_then(|cached| {
            cached
                .as_ref()
                .filter(|(p, root, start, known, _)| {
                    *p == pid && *root == top && Some(start) == identity.as_ref() && *known == tree
                })
                .and_then(|v| candidates.iter().find(|c| c.hwnd == v.4).copied())
        });
        // Studio answers each question between two frames of a running game,
        // so all of them go into one.
        let asked = unsafe { automation.CreateCacheRequest() }
            .context("Could not prepare a Windows UI Automation request")?;
        for property in [
            UIA_ClassNamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_NativeWindowHandlePropertyId,
            UIA_ProcessIdPropertyId,
        ] {
            unsafe { asked.AddProperty(property) }
                .context("Could not prepare a Windows UI Automation request")?;
        }
        for candidate in known.into_iter().chain(candidates.iter().copied()) {
            if candidate.hwnd == top {
                continue;
            }
            let hwnd = candidate.hwnd as HWND;
            let mut owner_pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut owner_pid) };
            if owner_pid != pid || unsafe { IsChild(top as HWND, hwnd) } == 0 {
                continue;
            }
            let metadata = (|| -> windows::core::Result<_> {
                let element = unsafe {
                    automation.ElementFromHandleBuildCache(AutomationHwnd(hwnd), &asked)
                }?;
                Ok(unsafe {
                    (
                        element.CachedClassName()?.to_string(),
                        element.CachedAutomationId()?.to_string(),
                        element.CachedNativeWindowHandle()?.0 as isize,
                        element.CachedProcessId()? as u32,
                    )
                })
            })();
            let Ok((class, automation_id, native_hwnd, native_pid)) = metadata else {
                continue;
            };
            named |= class == ENGINE_WIDGET;
            if is_engine_viewport(
                &class,
                &automation_id,
                native_hwnd,
                native_pid,
                candidate.hwnd,
                pid,
            ) && let Some((width, height)) = visible_client_size(hwnd)
            {
                if Some(candidate) == known {
                    return Ok(Some(candidate));
                }
                matches.push(CaptureCandidate {
                    hwnd: candidate.hwnd,
                    width,
                    height,
                });
            }
        }
        match matches.as_slice() {
            [] => {
                // Studio's ribbon and docks are engine widgets too: where none
                // has a name, the tree tells nothing about the view.
                ensure!(
                    named,
                    "Studio does not name its windows to Windows UI Automation"
                );
                Ok(None)
            }
            [candidate] => {
                if let Some(start) = identity
                    && let Ok(mut cache) = LAST.lock()
                {
                    *cache = Some((pid, top, start, tree, candidate.hwnd));
                }
                Ok(Some(*candidate))
            }
            _ => bail!(
                "Studio exposed multiple native engine viewports; refusing to choose a different document"
            ),
        }
    }

    /// Whether the recorded window still is the Studio window the recording
    /// began on, with the viewport where Studio's own widget tree puts it.
    pub(super) fn verify_recording_target(handle: &WindowHandle) -> Result<()> {
        let (pid, identity) = handle
            .recording_owner
            .as_ref()
            .context("Unverified recording owner")?;
        let mut current = 0;
        unsafe { GetWindowThreadProcessId(handle.capture as HWND, &mut current) };
        if current != *pid
            || crate::app::update::process_start_identity(*pid).as_ref() != Some(identity)
        {
            bail!("Studio recording owner ended");
        }
        let root = unsafe { GetAncestor(handle.capture as HWND, GA_ROOT) } as isize;
        unsafe { GetWindowThreadProcessId(root as HWND, &mut current) };
        if current != *pid {
            bail!("The recording root no longer belongs to Studio");
        }
        if root != handle.capture
            && native_viewport_candidate(root, *pid)?.map(|candidate| candidate.hwnd)
                != Some(handle.capture)
        {
            bail!("Studio's recording viewport identity is unavailable or changed");
        }
        Ok(())
    }

    fn is_engine_viewport(
        class: &str,
        automation_id: &str,
        native_hwnd: isize,
        native_pid: u32,
        hwnd: isize,
        pid: u32,
    ) -> bool {
        // The ribbon, Explorer and plugin docks also use QEngineWidget. Only the
        // document renderer has this object identity; dock IDs include their plugin path.
        class == ENGINE_WIDGET
            && automation_id == "QEngineWidget"
            && native_hwnd == hwnd
            && native_pid == pid
    }

    fn print_hwnd_pixels(hwnd: isize, allow_fallback: bool) -> Result<(u32, u32, Vec<u8>)> {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SRCCOPY, SelectObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn PrintWindow(hwnd: HWND, hdc: *mut std::ffi::c_void, flags: u32) -> i32;
        }
        const PW_CLIENTONLY: u32 = 0x1;
        const PW_RENDERFULLCONTENT: u32 = 0x2;

        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let hwnd = hwnd as HWND;
        if unsafe { IsWindow(hwnd) } == 0 {
            bail!("Capture target no longer exists");
        }
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
            bail!("GetClientRect failed for capture target");
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            bail!("Capture target has no client area");
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if !root.is_null()
            && root != hwnd
            && let Some((root_w, root_h)) = client_size(root)
            && let Ok((vis_x, vis_y, vis_w, vis_h)) =
                super::recording_capture::visible_region_in_root(hwnd, root, root_w, root_h)
            && (vis_w < width || vis_h < height)
        {
            let (full_w, _, full_pixels) = print_hwnd_pixels(root as isize, allow_fallback)?;
            let mut cropped = vec![0u8; (vis_w as usize) * (vis_h as usize) * 4];
            for (src, dst) in full_pixels
                .chunks_exact(full_w as usize * 4)
                .skip(vis_y)
                .take(vis_h as usize)
                .zip(cropped.chunks_exact_mut(vis_w as usize * 4))
            {
                dst.copy_from_slice(&src[vis_x * 4..(vis_x + vis_w as usize) * 4]);
            }
            return Ok((vis_w as u32, vis_h as u32, cropped));
        }

        unsafe {
            let window_dc = GetDC(hwnd);
            if window_dc.is_null() {
                bail!("GetDC failed for capture target");
            }
            let memory_dc = CreateCompatibleDC(window_dc);
            if memory_dc.is_null() {
                ReleaseDC(hwnd, window_dc);
                bail!("CreateCompatibleDC failed for capture target");
            }
            let bitmap = CreateCompatibleBitmap(window_dc, width, height);
            if bitmap.is_null() {
                DeleteDC(memory_dc);
                ReleaseDC(hwnd, window_dc);
                bail!("CreateCompatibleBitmap failed for capture target");
            }
            let previous = SelectObject(memory_dc, bitmap as _);
            let printed = PrintWindow(hwnd, memory_dc, PW_CLIENTONLY | PW_RENDERFULLCONTENT);
            if printed == 0 && !allow_fallback {
                SelectObject(memory_dc, previous);
                DeleteObject(bitmap as _);
                DeleteDC(memory_dc);
                ReleaseDC(hwnd, window_dc);
                bail!("PrintWindow rejected the verified capture target");
            }
            if printed == 0 {
                BitBlt(memory_dc, 0, 0, width, height, window_dc, 0, 0, SRCCOPY);
            }

            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
            let copied = GetDIBits(
                memory_dc,
                bitmap,
                0,
                height as u32,
                pixels.as_mut_ptr() as *mut _,
                &mut info,
                DIB_RGB_COLORS,
            );

            SelectObject(memory_dc, previous);
            DeleteObject(bitmap as _);
            DeleteDC(memory_dc);
            ReleaseDC(hwnd, window_dc);
            if copied == 0 {
                bail!("GetDIBits failed for capture target");
            }
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
                pixel[3] = 0xFF;
            }
            Ok((width as u32, height as u32, pixels))
        }
    }

    struct ProbeFrame {
        candidate: CaptureCandidate,
        pixels: Vec<u8>,
    }

    fn matching_probe_frames(
        before: &[ProbeFrame],
        after: Vec<ProbeFrame>,
        first: &[u32; 16],
        second: &[u32; 16],
    ) -> Vec<ProbeFrame> {
        after
            .into_iter()
            .filter(|after| {
                before.iter().any(|before| {
                    before.candidate.hwnd == after.candidate.hwnd
                        && before.candidate.width == after.candidate.width
                        && before.candidate.height == after.candidate.height
                        && probe_transition_matches(before, after, first, second)
                })
            })
            .collect()
    }

    fn capture_probe_frames(candidates: &[CaptureCandidate]) -> Vec<ProbeFrame> {
        candidates
            .iter()
            .filter(|candidate| candidate.width >= 96 && candidate.height >= 96)
            .filter_map(|candidate| {
                let (width, height, pixels) = print_hwnd_pixels(candidate.hwnd, false).ok()?;
                if width as i32 != candidate.width || height as i32 != candidate.height {
                    return None;
                }
                Some(ProbeFrame {
                    candidate: *candidate,
                    pixels,
                })
            })
            .collect()
    }

    fn probe_palette(mut state: u64) -> [u32; 16] {
        let mut colors = [0u32; 16];
        for color in &mut colors {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let red = if state & 1 == 0 { 16 } else { 240 };
            let green = if state & 2 == 0 { 16 } else { 240 };
            let blue = if state & 4 == 0 { 16 } else { 240 };
            *color = ((red as u32) << 16) | ((green as u32) << 8) | blue as u32;
        }
        colors
    }

    fn probe_transition_matches(
        before: &ProbeFrame,
        after: &ProbeFrame,
        first: &[u32; 16],
        second: &[u32; 16],
    ) -> bool {
        let width = before.candidate.width as usize;
        let height = before.candidate.height as usize;
        if before.pixels.len() != width.saturating_mul(height).saturating_mul(4)
            || after.pixels.len() != before.pixels.len()
        {
            return false;
        }
        first
            .iter()
            .zip(second)
            .enumerate()
            .all(|(index, (first_color, second_color))| {
                let column = index % 4;
                let row = index / 4;
                let center_x = ((column * 2 + 1) * width) / 8;
                let center_y = ((row * 2 + 1) * height) / 8;
                let first_rgb = [
                    ((first_color >> 16) & 0xff) as i16,
                    ((first_color >> 8) & 0xff) as i16,
                    (first_color & 0xff) as i16,
                ];
                let second_rgb = [
                    ((second_color >> 16) & 0xff) as i16,
                    ((second_color >> 8) & 0xff) as i16,
                    (second_color & 0xff) as i16,
                ];
                let mut matching = 0usize;
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        let x = center_x.saturating_add_signed(dx).min(width - 1);
                        let y = center_y.saturating_add_signed(dy).min(height - 1);
                        let offset = (y * width + x) * 4;
                        let channels_match = (0..3).all(|channel| {
                            let expected = second_rgb[channel] - first_rgb[channel];
                            let actual = after.pixels[offset + channel] as i16
                                - before.pixels[offset + channel] as i16;
                            actual.signum() == expected.signum() && (2..=8).contains(&actual.abs())
                        });
                        if channels_match {
                            matching += 1;
                        }
                    }
                }
                matching >= 20
            })
    }

    fn windows_for_pid(pid: u32) -> Vec<(isize, u32, String)> {
        let mut state = EnumTopState {
            pids: vec![pid],
            windows: Vec::new(),
        };
        unsafe {
            EnumWindows(
                Some(enum_top_proc),
                &mut state as *mut EnumTopState as LPARAM,
            );
        }
        state.windows
    }

    fn window_class(hwnd: isize) -> String {
        let mut class = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd as HWND, class.as_mut_ptr(), class.len() as i32) };
        if len <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&class[..len as usize])
        }
    }

    // Windows sometimes cannot express a running image as a drive-letter path
    // (QueryFullProcessImageNameW fails with ERROR_GEN_FAILURE) even though the
    // native \Device\HarddiskVolumeN form is available, so that form is the
    // fallback, mapped back to a drive letter when one is known.
    pub fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            bail!("Could not open Studio process {pid}");
        }
        let query = |flags: u32| {
            let mut buffer = vec![0u16; 32768];
            let mut length = buffer.len() as u32;
            let ok = unsafe {
                QueryFullProcessImageNameW(handle, flags, buffer.as_mut_ptr(), &mut length)
            };
            (ok != 0 && length > 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
        };
        let win32 = query(0);
        let native = if win32.is_none() {
            query(PROCESS_NAME_NATIVE)
        } else {
            None
        };
        unsafe { CloseHandle(handle) };
        if let Some(path) = win32 {
            return Ok(std::path::PathBuf::from(path));
        }
        let native = native.with_context(|| {
            format!("Could not read the executable path for Studio process {pid}")
        })?;
        Ok(std::path::PathBuf::from(device_path_to_drive_path(
            &native,
            &drive_device_targets(),
        )))
    }

    fn drive_device_targets() -> Vec<(String, String)> {
        let mask = unsafe { GetLogicalDrives() };
        (0..26u32)
            .filter(|bit| mask & (1 << bit) != 0)
            .filter_map(|bit| {
                let letter = char::from(b'A' + bit as u8);
                let name: Vec<u16> = format!("{letter}:")
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let mut target = vec![0u16; 1024];
                let length = unsafe {
                    QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32)
                };
                if length == 0 {
                    return None;
                }
                let end = target.iter().position(|value| *value == 0).unwrap_or(0);
                Some((
                    String::from_utf16_lossy(&target[..end]),
                    format!("{letter}:"),
                ))
            })
            .collect()
    }

    pub(crate) fn device_path_to_drive_path(native: &str, drives: &[(String, String)]) -> String {
        drives
            .iter()
            .filter(|(device, _)| !device.is_empty())
            .find_map(|(device, drive)| {
                native
                    .strip_prefix(device.as_str())
                    .filter(|rest| rest.starts_with('\\'))
                    .map(|rest| format!("{drive}{rest}"))
            })
            .unwrap_or_else(|| native.to_owned())
    }

    pub fn studio_window_title(pid: u32) -> Result<String> {
        let titles = windows_for_pid(pid)
            .into_iter()
            .filter(|(hwnd, _, title)| {
                window_class(*hwnd).starts_with("Qt") && title.ends_with(" - Roblox Studio")
            })
            .map(|(_, _, title)| title)
            .collect::<Vec<_>>();
        if titles.len() != 1 {
            bail!("Studio process exposed {} document windows", titles.len());
        }
        Ok(titles.into_iter().next().unwrap())
    }

    fn main_studio_window(pid: u32) -> Result<(isize, u32, String)> {
        windows_for_pid(pid)
            .into_iter()
            .find(|(hwnd, _, title)| {
                window_class(*hwnd).starts_with("Qt") && title.ends_with(" - Roblox Studio")
            })
            .or_else(|| {
                windows_for_pid(pid)
                    .into_iter()
                    .find(|(hwnd, _, _)| window_class(*hwnd).starts_with("Qt"))
            })
            .with_context(|| format!("No Studio window found for process {pid}"))
    }

    struct ComGuard(bool);

    impl ComGuard {
        fn initialize() -> Result<Self> {
            // SAFETY: this initializes COM for the current thread with no reserved pointer.
            let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if result.is_err() && result != RPC_E_CHANGED_MODE {
                result
                    .ok()
                    .context("Could not initialize Windows UI Automation")?;
            }
            Ok(Self(result.is_ok()))
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: this thread successfully initialized COM in ComGuard::initialize.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn invoke_startup_notice_button(
        hwnd: HWND,
        pid: u32,
        button_name: &str,
        background_guard: &mut Option<BackgroundDialogGuard>,
    ) -> Result<StartupNoticeInvoke> {
        let _com = ComGuard::initialize()?;
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .context("Could not start Windows UI Automation")?;
        let root = unsafe { automation.ElementFromHandle(AutomationHwnd(hwnd)) }
            .context("Could not inspect the Studio startup notice")?;
        let condition = unsafe {
            automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(button_name))
        }
        .context("Could not create the startup notice button query")?;
        let Ok(button) = (unsafe { root.FindFirst(TreeScope_Descendants, &condition) }) else {
            return Ok(StartupNoticeInvoke::ButtonNotReady);
        };
        let invoke: IUIAutomationInvokePattern =
            unsafe { button.GetCurrentPatternAs(UIA_InvokePatternId) }
                .context("The startup notice button is not invokable")?;
        if background_guard.is_none() {
            *background_guard = Some(BackgroundDialogGuard::new(hwnd, pid)?);
        }
        unsafe { invoke.Invoke() }.context("Could not acknowledge the Studio startup notice")?;
        Ok(StartupNoticeInvoke::Invoked)
    }

    /// The toolbar stands beside the view, so the windows around that are
    /// searched from the inside out: all of Studio takes seconds beside a
    /// running game.
    fn device_emulator_close_button(
        automation: &IUIAutomation,
        top: isize,
        pid: u32,
    ) -> Result<Option<IUIAutomationElement>> {
        let identified = |id: &str| {
            unsafe {
                automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id))
            }
            .context("Could not create the device toolbar query")
        };
        let device_list_condition = identified("DeviceList")?;
        let mut size = None;
        let mut around = Vec::new();
        let mut window = native_viewport_candidate(top, pid)
            .ok()
            .flatten()
            .map_or(top, |view| view.hwnd);
        while window != top && window != 0 {
            let now = client_size(window as HWND);
            if size.replace(now).is_some_and(|inner| inner != now) {
                around.push(window);
            }
            window = unsafe { GetAncestor(window as HWND, GA_PARENT) } as isize;
        }
        around.push(top);
        let all = unsafe { automation.CreateTrueCondition()? };
        let cache = unsafe { automation.CreateCacheRequest()? };
        unsafe {
            cache.SetTreeScope(TreeScope_Children)?;
            cache.AddProperty(UIA_AutomationIdPropertyId)?;
        }
        let Some(device_list) = around.into_iter().find_map(|window| unsafe {
            let root = automation
                .ElementFromHandle(AutomationHwnd(window as HWND))
                .ok()?;
            if let Ok(list) = root.FindFirst(TreeScope_Children, &device_list_condition) {
                return Some(list);
            }
            let bars = root
                .FindAllBuildCache(TreeScope_Children, &all, &cache)
                .ok()?;
            (0..bars.Length().ok()?).find_map(|i| {
                let items = bars.GetElement(i).ok()?.GetCachedChildren().ok()?;
                (0..items.Length().ok()?).find_map(|j| {
                    let item = items.GetElement(j).ok()?;
                    (item.CachedAutomationId().ok()? == "DeviceList").then_some(item)
                })
            })
        }) else {
            return Ok(None);
        };
        let walker = unsafe { automation.ControlViewWalker() }
            .context("Could not inspect the device toolbar")?;
        let toolbar = unsafe { walker.GetParentElement(&device_list) }
            .context("Could not locate the device toolbar")?;
        unsafe { toolbar.FindFirst(TreeScope_Children, &identified("CloseButton")?) }
            .map(Some)
            .context("Device toolbar has no close button")
    }

    fn package_changes_ok_button(
        automation: &IUIAutomation,
        top: isize,
    ) -> Result<Option<(isize, IUIAutomationElement)>> {
        let message_condition = unsafe {
            automation.CreatePropertyCondition(
                UIA_NamePropertyId,
                &VARIANT::from(PACKAGE_CHANGES_MESSAGE),
            )
        }
        .context("Could not create the package dialog message query")?;
        let ok_condition =
            unsafe { automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from("OK")) }
                .context("Could not create the package dialog button query")?;
        for (dialog, title) in modal_dialogs(top) {
            if title != "Roblox Studio" {
                continue;
            }
            let root = unsafe {
                automation.ElementFromHandle(AutomationHwnd(dialog as *mut core::ffi::c_void))
            }
            .context("Could not inspect a Studio dialog")?;
            let Ok(message) =
                (unsafe { root.FindFirst(TreeScope_Descendants, &message_condition) })
            else {
                continue;
            };
            let Ok(message) = (unsafe { message.CurrentName() }) else {
                continue;
            };
            if message != PACKAGE_CHANGES_MESSAGE {
                continue;
            }
            let Ok(button) = (unsafe { root.FindFirst(TreeScope_Descendants, &ok_condition) })
            else {
                continue;
            };
            return Ok(Some((dialog, button)));
        }
        Ok(None)
    }

    pub fn close_device_emulator_toolbar(pid: u32) -> Result<bool> {
        let (top, _, _) = main_studio_window(pid)?;
        let _com = ComGuard::initialize()?;
        // SAFETY: COM is initialized for this thread and CUIAutomation is an in-process COM class.
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .context("Could not start Windows UI Automation")?;
        let Some(button) = device_emulator_close_button(&automation, top, pid)? else {
            return Ok(false);
        };
        // SAFETY: the queried element advertises the Invoke pattern for its close action.
        let invoke: IUIAutomationInvokePattern =
            unsafe { button.GetCurrentPatternAs(UIA_InvokePatternId) }
                .context("The device emulator close button is not invokable")?;
        // SAFETY: invoking the accessibility action is equivalent to pressing the visible button.
        unsafe { invoke.Invoke() }.context("Could not close the device emulator toolbar")?;
        use windows::Win32::UI::Accessibility::UIA_E_ELEMENTNOTAVAILABLE;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match unsafe { button.CurrentIsOffscreen() } {
                Ok(hidden) if hidden.as_bool() => return Ok(true),
                Err(e) if e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE => return Ok(true),
                Err(e) => return Err(e.into()),
                _ if std::time::Instant::now() >= until => bail!("Device toolbar still visible"),
                _ => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
    }

    pub fn close_device_emulator_toolbar_when_visible(pid: u32) -> Result<bool> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if close_device_emulator_toolbar(pid)? {
                return Ok(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(false)
    }

    pub fn watch_package_changes_dialog(
        pid: u32,
        finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ready: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
    ) -> Result<bool> {
        let setup = (|| -> Result<_> {
            crate::project::workflows::windows_launch::protect_process(pid)?;
            let (top, _, _) = main_studio_window(pid)?;
            let com = ComGuard::initialize()?;
            let automation: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .context("Could not start Windows UI Automation")?;
            Ok((top, com, automation))
        })();
        let (top, _com, automation) = match setup {
            Ok(setup) => {
                let _ = ready.send(Ok(()));
                setup
            }
            Err(error) => {
                let message = format!("{error:#}");
                let _ = ready.send(Err(message));
                return Err(error);
            }
        };
        let mut accepted = false;
        let mut final_pass = false;
        loop {
            if let Some((dialog, button)) = package_changes_ok_button(&automation, top)? {
                let _background = BackgroundDialogGuard::new(dialog as HWND, pid)?;
                let invoke: IUIAutomationInvokePattern =
                    unsafe { button.GetCurrentPatternAs(UIA_InvokePatternId) }
                        .context("The package changes OK button is not invokable")?;
                unsafe { invoke.Invoke() }.context("Could not accept package changes")?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
                let mut closed = false;
                while std::time::Instant::now() < deadline {
                    if package_changes_ok_button(&automation, top)?.is_none() {
                        closed = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if !closed {
                    bail!("Studio did not close the package changes dialog");
                }
                accepted = true;
            }
            // Studio raises the notice synchronously while the package mutates,
            // so one more pass after the transaction settles is sufficient.
            if finished.load(std::sync::atomic::Ordering::Acquire) {
                if final_pass {
                    return Ok(accepted);
                }
                final_pass = true;
                continue;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    pub fn enlarge_small_view(pid: u32, view: [f64; 2]) -> Result<()> {
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let hwnd = main_studio_window(pid)?.0 as HWND;
        if unsafe { IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 } {
            return Ok(());
        }
        let mut window = unsafe { std::mem::zeroed::<RECT>() };
        let mut monitor = unsafe { std::mem::zeroed::<MONITORINFO>() };
        monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let read = unsafe {
            GetWindowRect(hwnd, &raw mut window) != 0
                && GetMonitorInfoW(
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                    &raw mut monitor,
                ) != 0
        };
        ensure!(read, "Could not read the size of the Studio window");
        let frame = |rect: RECT| {
            [
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ]
            .map(f64::from)
        };
        let scale = f64::from(unsafe { GetDpiForWindow(hwnd) }) / 96.0;
        let Some(roomy) = roomy_frame(frame(window), frame(monitor.rcWork), view, scale) else {
            return Ok(());
        };
        let [x, y, width, height] = roomy.map(|length| length as i32);
        let moved = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS,
            )
        };
        ensure!(moved != 0, "Could not enlarge the Studio window");
        Ok(())
    }

    fn send_window_to_bottom(hwnd: isize) -> Result<()> {
        let bottom = 1usize as HWND;
        if unsafe {
            SetWindowPos(
                hwnd as HWND,
                bottom,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        } == 0
        {
            bail!("Could not restore the Studio window behind other applications");
        }
        Ok(())
    }

    /// A window Renium had to restore from the taskbar says so in its label:
    /// a minimized window renders throttled, and the capture that follows
    /// may still be catching up.
    fn window_label(pid: u32, title: &str, restored: bool) -> String {
        if restored {
            format!("pid {pid}: {title} (restored from minimized, kept behind other windows)")
        } else {
            format!("pid {pid}: {title}")
        }
    }

    fn restore_window_at_bottom(hwnd: isize) -> Result<()> {
        if unsafe { IsIconic(hwnd as HWND) } != 0 {
            unsafe { ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE) };
        }
        send_window_to_bottom(hwnd)
    }

    /// Brings the minimized windows of a Studio in Wine back. Wine gives the focus
    /// to a window it restores, unless that takes no input, and a game in first
    /// person would lock the pointer with it.
    pub fn restore_minimized(pid: u32) -> Result<()> {
        for (hwnd, _, _) in windows_for_pid(pid) {
            if unsafe { IsIconic(hwnd as HWND) } != 0 {
                let took_input = unsafe { EnableWindow(hwnd as HWND, 0) } == 0;
                let restored = restore_window_at_bottom(hwnd);
                if took_input {
                    unsafe { EnableWindow(hwnd as HWND, 1) };
                }
                restored?;
            }
        }
        Ok(())
    }

    pub fn recover_stalled_window_for_pid(pid: u32) -> Result<()> {
        let (hwnd, _, _) = main_studio_window(pid)?;
        if unsafe { IsIconic(hwnd as HWND) } != 0 {
            restore_window_at_bottom(hwnd)?;
        }
        Ok(())
    }

    pub fn terminate_studio_process(pid: u32) -> Result<()> {
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            // The process may already have exited (ERROR_INVALID_PARAMETER).
            if error.raw_os_error() == Some(87) {
                return Ok(());
            }
            bail!("Could not end process {pid}: {error}");
        }
        if unsafe { TerminateProcess(handle, 0) } == 0 {
            let error = std::io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            bail!("Could not end process {pid}: {error}");
        }
        if unsafe { WaitForSingleObject(handle, 30_000) } != 0 {
            unsafe { CloseHandle(handle) };
            bail!("Process {pid} is still ending after 30 seconds");
        }
        unsafe { CloseHandle(handle) };
        Ok(())
    }

    /// A client's window as a recording follows it: tied to the process that
    /// owns it now, so a later frame never comes from a window that reused
    /// its handle.
    pub fn client_recording_window(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
        let mut window = client_window(pid, viewport)?;
        window.1.recording_owner = Some((
            pid,
            crate::app::update::process_start_identity(pid)
                .context("Studio recording owner ended")?,
        ));
        Ok(window.into())
    }

    pub fn window_for_pid(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
        Ok(client_window(pid, viewport)?.into())
    }

    fn client_window(pid: u32, viewport: Option<(i32, i32)>) -> Result<(String, WindowHandle)> {
        let viewport = viewport.context("Client viewport size is unavailable")?;
        let (label, view) = game_view(pid)?.context(VIEW_COVERED)?;
        ensure_input_unblocked(view.hwnd)?;
        Ok((label, build_viewport_handle(view, viewport)?))
    }

    // The document renderer is replaced during Play transitions. A Studio
    // recording follows its owning window so it also captures the handoff and
    // never follows a destroyed renderer HWND reused by another Qt widget.
    pub fn studio_recording_window(pid: u32) -> Result<StudioWindow> {
        let (hwnd, pid, title) = main_studio_window(pid)?;
        let restored = unsafe { IsIconic(hwnd as HWND) } != 0;
        if restored {
            restore_window_at_bottom(hwnd)?;
        }
        let handle = WindowHandle {
            viewport: hwnd,
            capture: hwnd,
            capture_verified: true,
            recording_owner: Some((
                pid,
                crate::app::update::process_start_identity(pid)
                    .context("Studio recording owner ended")?,
            )),
            settled: unsettled(),
            offset_x: 0,
            offset_y: 0,
            scale_x: 1.0,
            scale_y: 1.0,
        };
        Ok((window_label(pid, &title, restored), handle).into())
    }

    pub fn verified_studio_window_for_pid<F>(
        pid: u32,
        runtime: &str,
        set_probe_phase: &mut F,
    ) -> Result<StudioWindow>
    where
        F: FnMut(u8, &[u32]) -> Result<()>,
    {
        let (hwnd, pid, title) = main_studio_window(pid)?;
        let restored = unsafe { IsIconic(hwnd as HWND) } != 0;
        if restored {
            restore_window_at_bottom(hwnd)?;
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        type Probe = (String, String, String, Vec<isize>, CaptureCandidate);
        static LAST_PROBE: std::sync::Mutex<Option<Probe>> = std::sync::Mutex::new(None);
        let identity = crate::app::update::process_start_identity(pid);
        let layout = handles(&capture_candidates(hwnd));
        let cached = LAST_PROBE.lock().ok().and_then(|entry| {
            entry
                .as_ref()
                .filter(|(start, session, name, tree, candidate)| {
                    let mut owner = 0;
                    unsafe { GetWindowThreadProcessId(candidate.hwnd as HWND, &mut owner) };
                    Some(start) == identity.as_ref()
                        && session == runtime
                        && name == &title
                        && tree == &layout
                        && owner == pid
                        && unsafe { IsChild(hwnd as HWND, candidate.hwnd as HWND) } != 0
                })
                .map(|proof| proof.4)
        });
        let seen = match cached {
            Some(candidate) => Ok(Some((window_label(pid, &title, restored), candidate))),
            None => game_view(pid),
        };
        let missed = match seen {
            Ok(seen) => {
                let (label, candidate) = seen.context(VIEW_COVERED)?;
                let handle = WindowHandle {
                    viewport: candidate.hwnd,
                    capture: candidate.hwnd,
                    capture_verified: true,
                    recording_owner: None,
                    settled: unsettled(),
                    offset_x: 0,
                    offset_y: 0,
                    scale_x: 1.0,
                    scale_y: 1.0,
                };
                return Ok((format!("verified engine viewport for {label}"), handle).into());
            }
            Err(missed) => missed,
        };
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
            ^ ((pid as u64) << 32)
            ^ hwnd as u64;
        let mut first_colors = probe_palette(seed ^ 0x4f1b_7ca3_8d25_e691);
        let mut second_colors = first_colors.map(|color| 0x00ff_ffff ^ color);
        let contenders = super::with_capture_probe(set_probe_phase, |set_probe_phase| {
            set_probe_phase(0, &first_colors)?;
            let candidates = capture_candidates(hwnd);
            if candidates.is_empty() {
                bail!("Studio exposed no capturable windows for viewport verification");
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
            let mut first = capture_probe_frames(&candidates);
            // Background rendering can lag the bridge response. Observe a transition
            // until its deadline, rather than requiring the very first frame to match.
            // Reverse once if the initial palette itself had not rendered yet.
            for _ in 0..2 {
                set_probe_phase(1, &second_colors)?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(750);
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    let contenders = matching_probe_frames(
                        &first,
                        capture_probe_frames(&candidates),
                        &first_colors,
                        &second_colors,
                    );
                    if !contenders.is_empty() {
                        return Ok(contenders);
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                }
                first = capture_probe_frames(&candidates);
                std::mem::swap(&mut first_colors, &mut second_colors);
            }
            Err(missed)
        })?;
        std::thread::sleep(std::time::Duration::from_millis(80));
        let baseline = capture_probe_frames(
            &contenders
                .iter()
                .map(|frame| frame.candidate)
                .collect::<Vec<_>>(),
        );
        let leaves = baseline
            .iter()
            .filter(|host| {
                !baseline.iter().any(|other| {
                    other.candidate.hwnd != host.candidate.hwnd
                        && unsafe {
                            IsChild(host.candidate.hwnd as HWND, other.candidate.hwnd as HWND)
                        } != 0
                })
            })
            .collect::<Vec<_>>();
        if leaves.len() != 1 || leaves[0].candidate.hwnd == hwnd {
            bail!("Studio exposed no unique probe-verified viewport child; refusing to guess");
        }
        let root = leaves[0];
        let candidate = root.candidate;
        if let Some(start) = identity
            && layout.contains(&candidate.hwnd)
            && let Ok(mut entry) = LAST_PROBE.lock()
        {
            *entry = Some((start, runtime.to_owned(), title.clone(), layout, candidate));
        }
        let handle = WindowHandle {
            viewport: candidate.hwnd,
            capture: candidate.hwnd,
            capture_verified: true,
            recording_owner: None,
            settled: unsettled(),
            offset_x: 0,
            offset_y: 0,
            scale_x: 1.0,
            scale_y: 1.0,
        };
        Ok((format!("verified viewport for pid {pid}: {title}"), handle).into())
    }

    fn mouse_position(handle: &WindowHandle, x: i32, y: i32) -> (i32, i32) {
        (
            (x as f64 * handle.scale_x).round() as i32 + handle.offset_x,
            (y as f64 * handle.scale_y).round() as i32 + handle.offset_y,
        )
    }

    fn mouse_lparam(handle: &WindowHandle, x: i32, y: i32) -> LPARAM {
        let (x, y) = mouse_position(handle, x, y);
        (((y as u32) << 16) | (x as u32 & 0xFFFF)) as i32 as LPARAM
    }

    fn send(hwnd: isize, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<()> {
        ensure_input_unblocked(hwnd)?;
        let _yield = windows_shield::yield_mouse(hwnd, msg);
        let mut result = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd as HWND,
                msg,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG,
                500,
                &mut result,
            )
        };
        if ok == 0 {
            bail!("Studio did not accept input message {msg:#x}");
        }
        Ok(())
    }

    pub fn post_mouse_move(handle: &WindowHandle, x: i32, y: i32) -> Result<()> {
        send(handle.viewport, WM_MOUSEMOVE, 0, mouse_lparam(handle, x, y))
    }

    pub fn post_mouse_button(
        handle: &WindowHandle,
        x: i32,
        y: i32,
        right: bool,
        down: bool,
    ) -> Result<()> {
        let (message, state) = match (right, down) {
            (false, true) => (WM_LBUTTONDOWN, MK_LBUTTON),
            (false, false) => (WM_LBUTTONUP, 0),
            (true, true) => (WM_RBUTTONDOWN, MK_RBUTTON),
            (true, false) => (WM_RBUTTONUP, 0),
        };
        send(handle.viewport, message, state, mouse_lparam(handle, x, y))
    }

    pub fn post_mouse_scroll(handle: &WindowHandle, x: i32, y: i32, delta: i32) -> Result<()> {
        let (x, y) = mouse_position(handle, x, y);
        let mut point = POINT { x, y };
        if unsafe { ClientToScreen(handle.viewport as HWND, &raw mut point) } == 0 {
            bail!("ClientToScreen failed for the target Studio window");
        }
        let position = (((point.y as u32) << 16) | (point.x as u32 & 0xFFFF)) as i32 as LPARAM;
        let wheel_delta = delta.clamp(-10, 10) * 120;
        let wheel = ((wheel_delta as u16 as usize) << 16) as WPARAM;
        send(handle.viewport, WM_MOUSEWHEEL, wheel, position)
    }

    pub fn post_mouse_click(
        handle: &WindowHandle,
        x: i32,
        y: i32,
        right: bool,
        hold_ms: u64,
    ) -> Result<()> {
        let hold = std::time::Duration::from_millis(hold_ms.clamp(10, 2000));
        post_mouse_move(handle, x, y)?;
        post_mouse_button(handle, x, y, right, true)?;
        std::thread::sleep(hold);
        post_mouse_button(handle, x, y, right, false)
    }

    pub fn post_key_state(handle: &WindowHandle, key: &super::KeySpec, down: bool) -> Result<()> {
        let vk = key.platform_code as usize;
        let scan = unsafe { MapVirtualKeyW(key.platform_code as u32, MAPVK_VK_TO_VSC) } as usize;
        let mut state = if down {
            1usize
        } else {
            1usize | (1 << 30) | (1 << 31)
        };
        if matches!(
            key.platform_code,
            0x21 | 0x22
                | 0x23
                | 0x24
                | 0x25
                | 0x26
                | 0x27
                | 0x28
                | 0x2C
                | 0x2D
                | 0x2E
                | 0x5B
                | 0x5C
                | 0x90
                | 0xA3
                | 0xA5
        ) {
            state |= 1 << 24;
        }
        let message = if down { WM_KEYDOWN } else { WM_KEYUP };
        send(
            handle.viewport,
            message,
            vk as WPARAM,
            (state | (scan << 16)) as isize as LPARAM,
        )
    }

    pub fn post_key(handle: &WindowHandle, key: &super::KeySpec, hold_ms: u64) -> Result<()> {
        post_key_state(handle, key, true)?;
        std::thread::sleep(std::time::Duration::from_millis(hold_ms.clamp(10, 2000)));
        post_key_state(handle, key, false)
    }

    pub fn post_text(handle: &WindowHandle, text: &str) -> Result<()> {
        const WM_CHAR: u32 = 0x0102;
        for unit in text.encode_utf16() {
            send(handle.viewport, WM_CHAR, unit as WPARAM, 1)?;
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Ok(())
    }

    pub fn capture_window_rgba(
        handle: &WindowHandle,
        drawn_size: super::DrawnSize<'_>,
    ) -> Result<(u32, u32, Vec<u8>)> {
        ensure_drawn_desktop()?;
        if let Some((pid, identity)) = &handle.recording_owner {
            let mut current = 0;
            unsafe { GetWindowThreadProcessId(handle.capture as HWND, &mut current) };
            if current != *pid
                || crate::app::update::process_start_identity(*pid).as_ref() != Some(identity)
            {
                bail!("Studio recording owner ended");
            }
        }
        handle
            .settled
            .lock_recover()
            .picture(handle.capture as HWND, drawn_size, || {
                print_hwnd_pixels(handle.capture, !handle.capture_verified)
            })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{PACKAGE_CHANGES_MESSAGE, StudioWindow, roomy_frame};
    use crate::system::LockRecover;
    use anyhow::{Context, Result, bail, ensure};
    use std::ffi::{OsString, c_void};
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    const PLUGIN_ASSET_DETAILS_ERROR: &str = "HttpRequest \"BulkPluginAssetDetailsFetcher::sendRequest()\": got network error status: 500";

    type CFTypeRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;
    type AXUIElementRef = *const c_void;
    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    const K_CF_NUMBER_INT_TYPE: isize = 9;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_BITMAP_BYTE_ORDER_32_BIG: u32 = 4 << 12;
    const K_AX_VALUE_CG_POINT_TYPE: u32 = 1;
    const K_AX_VALUE_CG_SIZE_TYPE: u32 = 2;
    const MENU_BAR_HEIGHT: f64 = 40.0;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max_displays: u32,
            displays: *mut u32,
            count: *mut u32,
        ) -> i32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFArrayRef;
        fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect)
        -> bool;
        fn CGWindowListCreateImage(
            screen_bounds: CGRect,
            options: u32,
            window_id: u32,
            image_options: u32,
        ) -> *mut c_void;
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGImageRelease(image: *mut c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: *const c_void);
        fn CGContextRelease(context: *mut c_void);
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        fn CGImageDestinationCreateWithURL(
            url: CFTypeRef,
            type_identifier: CFStringRef,
            count: usize,
            options: *const c_void,
        ) -> *mut c_void;
        fn CGImageDestinationAddImage(
            destination: *mut c_void,
            image: *const c_void,
            properties: *const c_void,
        );
        fn CGImageDestinationFinalize(destination: *mut c_void) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            buffer_length: isize,
            is_directory: bool,
        ) -> CFTypeRef;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const CFTypeRef,
            count: isize,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFArrayGetCount(array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFArrayRef, index: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFStringRef) -> CFTypeRef;
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            c_str: *const u8,
            encoding: u32,
        ) -> CFStringRef;
        fn CFStringGetCString(
            string: CFStringRef,
            buffer: *mut u8,
            buffer_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFStringGetLength(string: CFStringRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
        fn CFGetTypeID(value: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetValue(number: CFNumberRef, number_type: isize, value: *mut c_void) -> bool;
        fn CFRetain(value: CFTypeRef) -> CFTypeRef;
        fn CFRelease(value: CFTypeRef);
        fn CFEqual(first: CFTypeRef, second: CFTypeRef) -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_seconds: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementCopyMultipleAttributeValues(
            element: AXUIElementRef,
            attributes: CFArrayRef,
            options: u32,
            values: *mut CFArrayRef,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
        fn AXValueCreate(value_type: u32, value: *const c_void) -> CFTypeRef;
        fn AXValueGetValue(value: CFTypeRef, value_type: u32, result: *mut c_void) -> bool;
    }

    pub struct WindowHandle {
        pid: i32,
        window_number: u32,
    }

    pub type InputShield = super::macos_shield::InputShield;

    pub fn input_shield(handle: &WindowHandle) -> Result<InputShield> {
        super::macos_shield::input_shield(handle.pid, handle.window_number)
    }

    fn cf_string(text: &str) -> CFStringRef {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        unsafe {
            CFStringCreateWithCString(std::ptr::null(), bytes.as_ptr(), K_CF_STRING_ENCODING_UTF8)
        }
    }

    struct WindowRecord {
        owner: String,
        pid: i32,
        window_number: u32,
        rect: CGRect,
    }

    fn cf_number_i32(value: CFTypeRef) -> Option<i32> {
        if value.is_null() {
            return None;
        }
        let mut number = 0;
        unsafe {
            CFNumberGetValue(
                value,
                K_CF_NUMBER_INT_TYPE,
                (&raw mut number).cast::<c_void>(),
            )
            .then_some(number)
        }
    }

    fn cf_string_value(value: CFTypeRef) -> Option<String> {
        if value.is_null() {
            return None;
        }
        // SAFETY: value is a valid Core Foundation object returned by a copy/query API.
        if unsafe { CFGetTypeID(value) != CFStringGetTypeID() } {
            return None;
        }
        // SAFETY: the type check above proves that value is a CFString.
        let length = unsafe { CFStringGetLength(value) };
        // SAFETY: length came from this CFString and UTF-8 is a valid Core Foundation encoding.
        let capacity =
            unsafe { CFStringGetMaximumSizeForEncoding(length, K_CF_STRING_ENCODING_UTF8) }
                .checked_add(1)?;
        let mut bytes = vec![0u8; usize::try_from(capacity).ok()?];
        // SAFETY: the type check above proves that value is a CFString.
        unsafe {
            if !CFStringGetCString(
                value,
                bytes.as_mut_ptr(),
                capacity,
                K_CF_STRING_ENCODING_UTF8,
            ) {
                return None;
            }
        }
        let length = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        Some(String::from_utf8_lossy(&bytes[..length]).into_owned())
    }

    fn ax_attribute(element: AXUIElementRef, name: &str) -> Option<CFTypeRef> {
        let attribute = cf_string(name);
        let mut value = std::ptr::null();
        // SAFETY: element is a retained accessibility element and attribute is a valid CFString.
        let result = unsafe { AXUIElementCopyAttributeValue(element, attribute, &raw mut value) };
        // SAFETY: cf_string returned an owned Core Foundation object.
        unsafe { CFRelease(attribute) };
        (result == 0 && !value.is_null()).then_some(value)
    }

    fn ax_string_attribute(element: AXUIElementRef, name: &str) -> Option<String> {
        let value = ax_attribute(element, name)?;
        let string = cf_string_value(value);
        // SAFETY: AXUIElementCopyAttributeValue returned an owned Core Foundation object.
        unsafe { CFRelease(value) };
        string
    }

    fn ax_pair(element: AXUIElementRef, name: &str, value_type: u32) -> Result<[f64; 2]> {
        let value = ax_attribute(element, name)
            .with_context(|| format!("The Studio window does not report its {name}"))?;
        let mut pair = [0.0; 2];
        // SAFETY: value is owned here, and a CGPoint or CGSize holds two f64.
        let read = unsafe {
            let read = AXValueGetValue(value, value_type, (&raw mut pair).cast::<c_void>());
            CFRelease(value);
            read
        };
        ensure!(read, "The Studio window reports an unknown {name}");
        Ok(pair)
    }

    fn set_ax_pair(
        element: AXUIElementRef,
        name: &str,
        value_type: u32,
        pair: [f64; 2],
    ) -> Result<()> {
        let attribute = cf_string(name);
        // SAFETY: a CGPoint or CGSize holds two f64; both created objects are released here.
        let result = unsafe {
            let value = AXValueCreate(value_type, (&raw const pair).cast::<c_void>());
            let result = AXUIElementSetAttributeValue(element, attribute, value);
            CFRelease(value);
            CFRelease(attribute);
            result
        };
        ensure!(
            result == 0,
            "Could not change {name} of the Studio window (AXError {result})"
        );
        Ok(())
    }

    fn enlarge_window(window: AXUIElementRef, view: [f64; 2]) -> Result<()> {
        let [x, y] = ax_pair(window, "AXPosition", K_AX_VALUE_CG_POINT_TYPE)?;
        let [width, height] = ax_pair(window, "AXSize", K_AX_VALUE_CG_SIZE_TYPE)?;
        let center = CGPoint {
            x: x + width / 2.0,
            y: y + height / 2.0,
        };
        let (mut display, mut count) = (0, 0);
        // SAFETY: both outputs are valid for one display.
        let bounds = unsafe {
            CGGetDisplaysWithPoint(center, 1, &raw mut display, &raw mut count);
            CGDisplayBounds(display)
        };
        ensure!(count > 0, "The Studio window is on no display");
        let monitor = [
            bounds.origin.x,
            bounds.origin.y + MENU_BAR_HEIGHT,
            bounds.size.width,
            bounds.size.height - MENU_BAR_HEIGHT,
        ];
        let Some([x, y, width, height]) = roomy_frame([x, y, width, height], monitor, view, 1.0)
        else {
            return Ok(());
        };
        set_ax_pair(window, "AXPosition", K_AX_VALUE_CG_POINT_TYPE, [x, y])?;
        set_ax_pair(window, "AXSize", K_AX_VALUE_CG_SIZE_TYPE, [width, height])
    }

    pub fn enlarge_small_view(pid: u32, view: [f64; 2]) -> Result<()> {
        let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
        let application = ax_application(pid)?;
        let window = find_ax_element(application, 1, &|element| {
            ax_string_attribute(element, "AXSubrole").as_deref() == Some("AXStandardWindow")
        });
        // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
        unsafe { CFRelease(application) };
        let window = window.context("Studio shows no window")?;
        let enlarged = enlarge_window(window, view);
        // SAFETY: find_ax_element returned a retained accessibility element.
        unsafe { CFRelease(window) };
        enlarged
    }

    fn find_ax_element(
        element: AXUIElementRef,
        depth: usize,
        matches: &impl Fn(AXUIElementRef) -> bool,
    ) -> Option<AXUIElementRef> {
        if matches(element) {
            // SAFETY: element remains valid while retained for the caller.
            return Some(unsafe { CFRetain(element) });
        }
        if depth == 0 {
            return None;
        }
        let children = ax_attribute(element, "AXChildren")? as CFArrayRef;
        // SAFETY: AXChildren is an owned CFArray whose entries remain valid while it is retained.
        let count = unsafe { CFArrayGetCount(children) };
        for index in 0..count {
            // SAFETY: index is within the CFArray count read above.
            let child = unsafe { CFArrayGetValueAtIndex(children, index) };
            if let Some(found) = find_ax_element(child, depth - 1, matches) {
                // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
                unsafe { CFRelease(children) };
                return Some(found);
            }
        }
        // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
        unsafe { CFRelease(children) };
        None
    }

    fn find_ax_text(element: AXUIElementRef, target: &str, depth: usize) -> Option<AXUIElementRef> {
        find_ax_element(element, depth, &|element| {
            ax_string_attribute(element, "AXValue").as_deref() == Some(target)
                || ax_string_attribute(element, "AXTitle").as_deref() == Some(target)
                || ax_string_attribute(element, "AXDescription").as_deref() == Some(target)
        })
    }

    fn find_ax_button(
        element: AXUIElementRef,
        title: &str,
        depth: usize,
    ) -> Option<AXUIElementRef> {
        find_ax_element(element, depth, &|element| {
            ax_string_attribute(element, "AXRole").as_deref() == Some("AXButton")
                && ax_string_attribute(element, "AXTitle").as_deref() == Some(title)
        })
    }

    const AX_ANSWER_SECONDS: f32 = 1.0;

    fn ax_application(pid: i32) -> Result<AXUIElementRef> {
        // SAFETY: this read-only system query has no preconditions.
        if !unsafe { AXIsProcessTrusted() } {
            bail!(
                "macOS Accessibility permission is disabled for the app launching Renium; enable it in System Settings > Privacy & Security > Accessibility (for SSH, sshd-keygen-wrapper/Remote Login)"
            );
        }
        // SAFETY: pid belongs to the connected Studio process.
        let application = unsafe { AXUIElementCreateApplication(pid) };
        if application.is_null() {
            bail!("Could not inspect the Studio accessibility tree");
        }
        // A Studio that is starting or loading a place does not answer
        // accessibility messages for seconds; without a timeout every status
        // that lists windows waits that long per Studio.
        // SAFETY: application is the owned element created above.
        unsafe { AXUIElementSetMessagingTimeout(application, AX_ANSWER_SECONDS) };
        Ok(application)
    }

    /// What one window of a Studio is called and which file it shows.
    #[derive(Clone, Default)]
    struct ShownWindow {
        title: Option<String>,
        file: Option<String>,
        standard: bool,
    }

    impl ShownWindow {
        fn title(&self) -> Option<&String> {
            let studio = |title: &&String| self.standard && title.contains("Roblox Studio");
            self.title.as_ref().filter(studio)
        }
    }

    /// The document window of a Studio, held by its accessibility element.
    struct DocumentWindow {
        element: usize,
        shown: ShownWindow,
        read: std::time::Instant,
    }

    impl Drop for DocumentWindow {
        fn drop(&mut self) {
            // SAFETY: the element was retained for this value.
            unsafe { CFRelease(self.element as AXUIElementRef) };
        }
    }

    type DocumentWindows = std::collections::HashMap<i32, std::sync::Arc<DocumentWindow>>;
    static DOCUMENT_WINDOWS: std::sync::LazyLock<std::sync::Mutex<DocumentWindows>> =
        std::sync::LazyLock::new(Default::default);
    /// Studio answers accessibility between two of its frames, so each question
    /// can take 30 ms. Those one command asks within this time get one answer.
    const SAME_LOOK: std::time::Duration = std::time::Duration::from_millis(250);

    fn ax_shown_window(window: AXUIElementRef) -> Option<ShownWindow> {
        let names = ["AXTitle", "AXDocument", "AXSubrole"].map(cf_string);
        let mut values = std::ptr::null();
        // SAFETY: the names outlive the array that lists them, and window is a
        // retained accessibility element.
        let result = unsafe {
            let list = CFArrayCreate(std::ptr::null(), names.as_ptr(), 3, std::ptr::null());
            let result = AXUIElementCopyMultipleAttributeValues(window, list, 0, &raw mut values);
            CFRelease(list);
            for name in names {
                CFRelease(name);
            }
            result
        };
        if result != 0 || values.is_null() {
            return None;
        }
        // SAFETY: values is an owned array with an entry for each name.
        let value = |at| cf_string_value(unsafe { CFArrayGetValueAtIndex(values, at) });
        let shown = ShownWindow {
            title: value(0),
            file: value(1),
            standard: value(2).as_deref() == Some("AXStandardWindow"),
        };
        // SAFETY: the array was returned owned.
        unsafe { CFRelease(values) };
        Some(shown)
    }

    fn known_document_window(pid: i32) -> Option<ShownWindow> {
        let known = DOCUMENT_WINDOWS.lock_recover().get(&pid)?.clone();
        if known.read.elapsed() < SAME_LOOK {
            return Some(known.shown.clone());
        }
        let shown = ax_shown_window(known.element as AXUIElementRef)
            .filter(|shown| shown.title().is_some())?;
        // SAFETY: known holds the element while it is retained again.
        keep_document_window(
            pid,
            unsafe { CFRetain(known.element as AXUIElementRef) },
            &shown,
        );
        Some(shown)
    }

    fn keep_document_window(pid: i32, element: AXUIElementRef, shown: &ShownWindow) {
        let window = DocumentWindow {
            element: element as usize,
            shown: shown.clone(),
            read: std::time::Instant::now(),
        };
        (DOCUMENT_WINDOWS.lock_recover()).insert(pid, std::sync::Arc::new(window));
    }

    fn shown_windows(pid: i32) -> Result<Vec<ShownWindow>> {
        let application = ax_application(pid)?;
        if let Some(known) = known_document_window(pid) {
            // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
            unsafe { CFRelease(application) };
            return Ok(vec![known]);
        }
        let windows = ax_attribute(application, "AXWindows");
        // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
        unsafe { CFRelease(application) };
        let windows = windows.context("Studio exposed no accessibility windows")?;
        // SAFETY: AXWindows is an owned CFArray whose entries remain valid while it is retained.
        let count = unsafe { CFArrayGetCount(windows) };
        let mut shown = Vec::new();
        for index in 0..count {
            // SAFETY: index is within the CFArray count read above.
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) };
            // SAFETY: window is an accessibility element that windows holds.
            unsafe { AXUIElementSetMessagingTimeout(window, AX_ANSWER_SECONDS) };
            shown.extend(ax_shown_window(window).map(|shown| (window, shown)));
        }
        let mut documents = shown.iter().filter(|(_, shown)| shown.title().is_some());
        if let (Some((window, document)), None) = (documents.next(), documents.next()) {
            // SAFETY: windows still holds the element.
            keep_document_window(pid, unsafe { CFRetain(*window) }, document);
        }
        // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
        unsafe { CFRelease(windows) };
        Ok(shown.into_iter().map(|(_, shown)| shown).collect())
    }

    fn accessibility_document_path(pid: i32) -> Result<PathBuf> {
        let document = (shown_windows(pid)?.into_iter())
            .find_map(|window| window.file)
            .context("Studio did not expose its local document path")?;
        let url = url::Url::parse(&document).context("Studio returned an invalid document URL")?;
        url.to_file_path()
            .map_err(|_| anyhow::anyhow!("Studio document is not a local file: {document}"))
    }

    fn parse_process_arguments(buffer: &[u8]) -> Result<Vec<OsString>> {
        let argc = buffer
            .get(..size_of::<i32>())
            .and_then(|bytes| bytes.try_into().ok())
            .map(i32::from_ne_bytes)
            .filter(|count| (1..=4096).contains(count))
            .context("Studio returned an invalid process argument count")?;
        let mut cursor = size_of::<i32>();
        let executable_end = buffer[cursor..]
            .iter()
            .position(|byte| *byte == 0)
            .map(|offset| cursor + offset)
            .context("Studio returned no executable path")?;
        cursor = executable_end + 1;
        while buffer.get(cursor) == Some(&0) {
            cursor += 1;
        }
        let mut arguments = Vec::with_capacity(argc as usize);
        for _ in 0..argc {
            let end = buffer[cursor..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|offset| cursor + offset)
                .context("Studio returned an incomplete process argument list")?;
            arguments.push(OsString::from_vec(buffer[cursor..end].to_vec()));
            cursor = end + 1;
        }
        Ok(arguments)
    }

    fn process_arguments(pid: i32) -> Result<Vec<OsString>> {
        let mut argmax = 0i32;
        let mut argmax_size = size_of_val(&argmax);
        let mut argmax_mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: the MIB and output pointers refer to initialized, correctly sized values.
        if unsafe {
            libc::sysctl(
                argmax_mib.as_mut_ptr(),
                argmax_mib.len() as u32,
                (&raw mut argmax).cast::<c_void>(),
                &raw mut argmax_size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .context("Could not read the macOS process argument limit");
        }
        let argmax = usize::try_from(argmax)
            .ok()
            .filter(|size| *size >= size_of::<i32>())
            .context("macOS returned an invalid process argument limit")?;
        let mut buffer = vec![0u8; argmax];
        let mut buffer_size = buffer.len();
        let mut arguments_mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: the MIB identifies this user's Studio process and buffer is writable for buffer_size bytes.
        if unsafe {
            libc::sysctl(
                arguments_mib.as_mut_ptr(),
                arguments_mib.len() as u32,
                buffer.as_mut_ptr().cast::<c_void>(),
                &raw mut buffer_size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .context("Could not read Studio's process arguments");
        }
        buffer.truncate(buffer_size);
        parse_process_arguments(&buffer)
    }

    fn process_document_candidates(arguments: &[OsString]) -> Vec<PathBuf> {
        let mut paths = arguments
            .iter()
            .skip(1)
            .map(PathBuf::from)
            .filter(|path| {
                path.extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| {
                        matches!(value.to_ascii_lowercase().as_str(), "rbxl" | "rbxlx")
                    })
            })
            .collect::<Vec<_>>();
        for pair in arguments.windows(2) {
            if pair[0].to_str() != Some("-launchIntentString") {
                continue;
            }
            let Some(intent) = pair[1].to_str() else {
                continue;
            };
            let Some(file) = serde_json::from_str::<serde_json::Value>(intent)
                .ok()
                .and_then(|value| value.get("localplacefile")?.as_str().map(str::to_owned))
            else {
                continue;
            };
            paths.push(PathBuf::from(file));
        }
        paths
    }

    fn process_document_path(pid: i32) -> Result<PathBuf> {
        let arguments = process_arguments(pid)?;
        let mut paths = process_document_candidates(&arguments)
            .into_iter()
            .filter(|path| path.is_absolute() && path.is_file())
            .map(|path| fs::canonicalize(&path).unwrap_or(path))
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        if paths.len() != 1 {
            bail!(
                "Studio has {} absolute local place arguments; expected one",
                paths.len()
            );
        }
        Ok(paths.remove(0))
    }

    pub fn studio_document_path(pid: u32) -> Result<PathBuf> {
        let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
        accessibility_document_path(pid).or_else(|accessibility_error| {
            process_document_path(pid).with_context(|| {
                format!("Studio did not expose its document path: {accessibility_error:#}")
            })
        })
    }

    pub fn studio_window_title(pid: u32) -> Result<String> {
        let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
        let mut titles = (shown_windows(pid)?.iter())
            .filter_map(|window| window.title().cloned())
            .collect::<Vec<_>>();
        titles.sort();
        titles.dedup();
        if titles.len() != 1 {
            bail!("Studio process exposed {} document windows", titles.len());
        }
        Ok(titles.remove(0))
    }

    fn package_changes_message(application: AXUIElementRef) -> Option<AXUIElementRef> {
        let windows = ax_attribute(application, "AXWindows")? as CFArrayRef;
        // SAFETY: AXWindows is an owned CFArray whose entries remain valid while it is retained.
        let count = unsafe { CFArrayGetCount(windows) };
        let mut message = None;
        for index in 0..count {
            // SAFETY: index is within the CFArray count read above.
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) };
            // The document window is a deep Qt tree that takes seconds to walk.
            // The notice is either a separate shallow alert or a sheet on it.
            let document = ax_string_attribute(window, "AXTitle")
                .is_some_and(|title| title.ends_with(" - Roblox Studio"));
            if document {
                if let Some(sheets) = ax_attribute(window, "AXSheets") {
                    let sheets = sheets as CFArrayRef;
                    // SAFETY: AXSheets is an owned CFArray whose entries remain valid while it is retained.
                    let sheet_count = unsafe { CFArrayGetCount(sheets) };
                    for sheet_index in 0..sheet_count {
                        // SAFETY: sheet_index is within the CFArray count read above.
                        let sheet = unsafe { CFArrayGetValueAtIndex(sheets, sheet_index) };
                        message = find_ax_text(sheet, PACKAGE_CHANGES_MESSAGE, 6);
                        if message.is_some() {
                            break;
                        }
                    }
                    // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
                    unsafe { CFRelease(sheets) };
                }
            } else {
                message = find_ax_text(window, PACKAGE_CHANGES_MESSAGE, 8);
            }
            if message.is_some() {
                break;
            }
        }
        // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
        unsafe { CFRelease(windows) };
        message
    }

    fn auto_recovery_ignore_button(pid: i32) -> Result<Option<AXUIElementRef>> {
        let application = ax_application(pid)?;
        let Some(windows) = ax_attribute(application, "AXWindows") else {
            // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
            unsafe { CFRelease(application) };
            return Ok(None);
        };
        let windows = windows as CFArrayRef;
        // SAFETY: AXWindows is an owned CFArray whose entries remain valid while it is retained.
        let count = unsafe { CFArrayGetCount(windows) };
        let mut button = None;
        for index in 0..count {
            // SAFETY: index is within the CFArray count read above.
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) };
            let title = ax_string_attribute(window, "AXTitle").unwrap_or_default();
            if let Some(name) = super::startup_dialog_button(&title) {
                button = find_ax_button(window, name, 16);
            } else if title.is_empty()
                && let Some(message) = find_ax_text(window, PLUGIN_ASSET_DETAILS_ERROR, 2)
            {
                // This Qt alert has no window title. Match its complete message;
                // a generic HTTP error or an unrelated OK dialog needs attention.
                unsafe { CFRelease(message) };
                button = find_ax_button(window, "OK", 2);
            }
            if button.is_some() {
                break;
            }
        }
        // SAFETY: these Core Foundation objects are owned by this function.
        unsafe {
            CFRelease(windows);
            CFRelease(application);
        }
        if button.is_none() {
            // Studio raises the package notice while it loads a place, before
            // any push is watching for it, and it blocks the plugin until answered.
            return package_changes_ok_button(pid);
        }
        Ok(button)
    }

    fn dismiss_auto_recovery_dialog(pid: i32) -> Result<bool> {
        let Some(button) = auto_recovery_ignore_button(pid)? else {
            return Ok(false);
        };
        let outcome = (|| {
            let action = cf_string("AXPress");
            // SAFETY: button and action are valid retained accessibility objects.
            let result = unsafe { AXUIElementPerformAction(button, action) };
            unsafe { CFRelease(action) };
            if result != 0 {
                bail!("Could not acknowledge the Studio startup notice (AXError {result})");
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while std::time::Instant::now() < deadline {
                let same_button = auto_recovery_ignore_button(pid)?.is_some_and(|current| {
                    // SAFETY: both elements are retained; the fresh query is released here.
                    let same = unsafe { CFEqual(button, current) };
                    unsafe { CFRelease(current) };
                    same
                });
                if !same_button {
                    return Ok(true);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            bail!("Studio did not close the startup notice; not invoking it again")
        })();
        unsafe { CFRelease(button) };
        outcome
    }

    pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
        static WATCHED_PIDS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
            std::sync::OnceLock::new();
        let Ok(platform_pid) = i32::try_from(pid) else {
            return;
        };
        let watched =
            WATCHED_PIDS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        if !watched.lock_recover().insert(pid) {
            return;
        }
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while std::time::Instant::now() < deadline {
                match dismiss_auto_recovery_dialog(platform_pid) {
                    Ok(_) => {}
                    Err(error) => {
                        eprintln!(
                            "[renium] Could not dismiss Studio {pid}'s startup notice: {error:#}"
                        );
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            watched.lock_recover().remove(&pid);
        });
    }

    fn package_changes_ok_button(pid: i32) -> Result<Option<AXUIElementRef>> {
        let application = ax_application(pid)?;
        let Some(message) = package_changes_message(application) else {
            // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
            unsafe { CFRelease(application) };
            return Ok(None);
        };
        let mut ancestor = ax_attribute(message, "AXParent");
        // SAFETY: find_ax_text returned a retained accessibility element.
        unsafe { CFRelease(message) };
        let mut button = None;
        for _ in 0..8 {
            let Some(current) = ancestor.take() else {
                break;
            };
            let role = ax_string_attribute(current, "AXRole");
            let dialog_root = matches!(role.as_deref(), Some("AXDialog" | "AXSheet" | "AXWindow"));
            button = find_ax_button(current, "OK", 12);
            if button.is_none() && !dialog_root {
                ancestor = ax_attribute(current, "AXParent");
            }
            // SAFETY: AXUIElementCopyAttributeValue returned an owned accessibility element.
            unsafe { CFRelease(current) };
            if button.is_some() || dialog_root {
                break;
            }
        }
        if let Some(ancestor) = ancestor {
            // SAFETY: AXUIElementCopyAttributeValue returned an owned accessibility element.
            unsafe { CFRelease(ancestor) };
        }
        // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
        unsafe { CFRelease(application) };
        Ok(button)
    }

    pub fn watch_package_changes_dialog(
        pid: u32,
        finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ready: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
    ) -> Result<bool> {
        let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
        let application = match ax_application(pid) {
            Ok(application) => application,
            Err(error) => {
                let _ = ready.send(Err(format!("{error:#}")));
                return Err(error);
            }
        };
        // SAFETY: AXUIElementCreateApplication returned an owned accessibility element.
        unsafe { CFRelease(application) };
        let _ = ready.send(Ok(()));
        let mut accepted = false;
        let mut final_pass = false;
        loop {
            if let Some(button) = package_changes_ok_button(pid)? {
                let action = cf_string("AXPress");
                // SAFETY: button and action are valid retained accessibility objects.
                let result = unsafe { AXUIElementPerformAction(button, action) };
                // SAFETY: these Core Foundation objects are owned by this function.
                unsafe {
                    CFRelease(action);
                    CFRelease(button);
                }
                if result != 0 {
                    bail!("Could not accept package changes (AXError {result})");
                }
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
                let mut closed = false;
                while std::time::Instant::now() < deadline {
                    let Some(button) = package_changes_ok_button(pid)? else {
                        closed = true;
                        break;
                    };
                    // SAFETY: package_changes_ok_button returned a retained accessibility element.
                    unsafe { CFRelease(button) };
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if !closed {
                    bail!("Studio did not close the package changes dialog");
                }
                accepted = true;
            }
            // Walking Studio's accessibility tree takes long enough that the
            // finish signal is honored after one final pass instead of a timed
            // grace period.
            if finished.load(std::sync::atomic::Ordering::Acquire) {
                if final_pass {
                    return Ok(accepted);
                }
                final_pass = true;
                continue;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn cf_rect(value: CFTypeRef) -> Option<CGRect> {
        if value.is_null() {
            return None;
        }
        let mut rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        unsafe {
            CGRectMakeWithDictionaryRepresentation(value.cast(), &raw mut rect).then_some(rect)
        }
    }

    fn is_studio_owner(owner: &str) -> bool {
        owner.contains("RobloxStudio") || owner.contains("Roblox Studio")
    }

    fn studio_window_records(on_screen_only: bool) -> Result<Vec<WindowRecord>> {
        unsafe {
            let options = K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS
                | if on_screen_only {
                    K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY
                } else {
                    0
                };
            let list = CGWindowListCopyWindowInfo(options, 0);
            if list.is_null() {
                bail!("CGWindowListCopyWindowInfo failed");
            }
            let owner_name_key = cf_string("kCGWindowOwnerName");
            let owner_pid_key = cf_string("kCGWindowOwnerPID");
            let bounds_key = cf_string("kCGWindowBounds");
            let layer_key = cf_string("kCGWindowLayer");
            let number_key = cf_string("kCGWindowNumber");
            let mut records = Vec::new();
            for index in 0..CFArrayGetCount(list) {
                let dict = CFArrayGetValueAtIndex(list, index) as CFDictionaryRef;
                if dict.is_null() || cf_number_i32(CFDictionaryGetValue(dict, layer_key)) != Some(0)
                {
                    continue;
                }
                let Some(owner) = cf_string_value(CFDictionaryGetValue(dict, owner_name_key))
                else {
                    continue;
                };
                let Some(pid) = cf_number_i32(CFDictionaryGetValue(dict, owner_pid_key)) else {
                    continue;
                };
                let Some(rect) = cf_rect(CFDictionaryGetValue(dict, bounds_key)) else {
                    continue;
                };
                let window_number = cf_number_i32(CFDictionaryGetValue(dict, number_key))
                    .and_then(|number| u32::try_from(number).ok())
                    .unwrap_or(0);
                records.push(WindowRecord {
                    owner,
                    pid,
                    window_number,
                    rect,
                });
            }
            CFRelease(list);
            CFRelease(owner_name_key);
            CFRelease(owner_pid_key);
            CFRelease(bounds_key);
            CFRelease(layer_key);
            CFRelease(number_key);
            Ok(records)
        }
    }

    /// What one reading of the system prompts may spend on accessibility
    /// messages: the deadline is checked before each message, and a message
    /// waits at most PROMPT_MESSAGE_TIMEOUT_SECONDS for its element.
    const PROMPT_READING_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);
    const PROMPT_MESSAGE_TIMEOUT_SECONDS: f32 = 0.5;
    const PROMPT_ELEMENT_BUDGET: usize = 48;
    /// Polls a few hundred milliseconds apart share one reading.
    const PROMPT_READING_AGE: std::time::Duration = std::time::Duration::from_secs(2);

    /// macOS shows its permission prompts as windows of UserNotificationCenter.
    /// One entry per prompt on screen: its lines in reading order, or None
    /// when they could not be read.
    pub fn system_prompts() -> Vec<Option<String>> {
        type Reading = (std::time::Instant, Vec<Option<String>>);
        static RECENT: std::sync::Mutex<Option<Reading>> = std::sync::Mutex::new(None);
        let mut recent = RECENT.lock_recover();
        if let Some((read, prompts)) = recent.as_ref()
            && read.elapsed() < PROMPT_READING_AGE
        {
            return prompts.clone();
        }
        let prompts = read_system_prompts();
        *recent = Some((std::time::Instant::now(), prompts.clone()));
        prompts
    }

    pub fn accessibility_granted() -> bool {
        // SAFETY: this read-only system query has no preconditions.
        unsafe { AXIsProcessTrusted() }
    }

    fn read_system_prompts() -> Vec<Option<String>> {
        let mut owners: Vec<(i32, usize)> = Vec::new();
        // SAFETY: the window list and both keys are owned here and released
        // below; the dictionaries stay valid while the list is retained.
        unsafe {
            let list = CGWindowListCopyWindowInfo(K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0);
            if list.is_null() {
                return Vec::new();
            }
            let owner_name_key = cf_string("kCGWindowOwnerName");
            let owner_pid_key = cf_string("kCGWindowOwnerPID");
            for index in 0..CFArrayGetCount(list) {
                let dict = CFArrayGetValueAtIndex(list, index);
                if dict.is_null()
                    || cf_string_value(CFDictionaryGetValue(dict, owner_name_key)).as_deref()
                        != Some("UserNotificationCenter")
                {
                    continue;
                }
                let Some(pid) = cf_number_i32(CFDictionaryGetValue(dict, owner_pid_key)) else {
                    continue;
                };
                match owners.iter_mut().find(|(owner, _)| *owner == pid) {
                    Some((_, windows)) => *windows += 1,
                    None => owners.push((pid, 1)),
                }
            }
            CFRelease(list);
            CFRelease(owner_name_key);
            CFRelease(owner_pid_key);
        }
        let deadline = std::time::Instant::now() + PROMPT_READING_BUDGET;
        let mut prompts = Vec::new();
        for (pid, windows) in owners {
            let mut texts = system_prompt_texts(pid, deadline);
            if texts.len() < windows {
                texts.resize(windows, None);
            }
            prompts.extend(texts);
        }
        prompts
    }

    /// One entry per prompt window of the process; none when its windows
    /// could not be listed.
    fn system_prompt_texts(pid: i32, deadline: std::time::Instant) -> Vec<Option<String>> {
        let Ok(application) = ax_application(pid) else {
            return Vec::new();
        };
        let mut reading = PromptReading {
            deadline,
            elements: PROMPT_ELEMENT_BUDGET,
            complete: true,
            lines: Vec::new(),
        };
        let windows = reading.attribute(application, "AXWindows");
        // SAFETY: ax_application returned an owned accessibility element.
        unsafe { CFRelease(application) };
        let Some(windows) = windows else {
            return Vec::new();
        };
        let mut texts = Vec::new();
        // SAFETY: AXWindows is an owned CFArray whose entries stay valid while it is retained.
        let count = unsafe { CFArrayGetCount(windows) };
        for index in 0..count {
            // SAFETY: index is within the CFArray count read above.
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) };
            reading.complete = true;
            reading.lines.clear();
            reading.collect(window);
            texts.push(
                (reading.complete && !reading.lines.is_empty()).then(|| reading.lines.join("\n")),
            );
        }
        // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
        unsafe { CFRelease(windows) };
        texts
    }

    /// A bounded walk over the static texts of a prompt window.
    struct PromptReading {
        deadline: std::time::Instant,
        elements: usize,
        complete: bool,
        lines: Vec<String>,
    }

    impl PromptReading {
        /// An attribute's value, or None when the element has none; a read
        /// that fails, or that would start after the deadline, leaves the
        /// walk incomplete.
        fn attribute(&mut self, element: AXUIElementRef, name: &str) -> Option<CFTypeRef> {
            const K_AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
            const K_AX_ERROR_NO_VALUE: i32 = -25212;
            if std::time::Instant::now() >= self.deadline {
                self.complete = false;
                return None;
            }
            let attribute = cf_string(name);
            let mut value = std::ptr::null();
            // SAFETY: element is a valid accessibility element and attribute a
            // valid CFString; a messaging timeout applies to its element only.
            let result = unsafe {
                AXUIElementSetMessagingTimeout(element, PROMPT_MESSAGE_TIMEOUT_SECONDS);
                AXUIElementCopyAttributeValue(element, attribute, &raw mut value)
            };
            // SAFETY: cf_string returned an owned Core Foundation object.
            unsafe { CFRelease(attribute) };
            match result {
                0 if !value.is_null() => Some(value),
                0 | K_AX_ERROR_ATTRIBUTE_UNSUPPORTED | K_AX_ERROR_NO_VALUE => None,
                _ => {
                    self.complete = false;
                    None
                }
            }
        }

        fn text(&mut self, element: AXUIElementRef, name: &str) -> Option<String> {
            let value = self.attribute(element, name)?;
            let text = cf_string_value(value);
            // SAFETY: AXUIElementCopyAttributeValue returned an owned Core Foundation object.
            unsafe { CFRelease(value) };
            text
        }

        fn collect(&mut self, element: AXUIElementRef) {
            if self.elements == 0 {
                self.complete = false;
                return;
            }
            self.elements -= 1;
            if self.text(element, "AXRole").as_deref() == Some("AXStaticText")
                && let Some(text) = self.text(element, "AXValue")
                && !text.trim().is_empty()
            {
                self.lines.push(text.trim().to_string());
            }
            if !self.complete {
                return;
            }
            let Some(children) = self.attribute(element, "AXChildren") else {
                return;
            };
            // SAFETY: AXChildren is an owned CFArray whose entries stay valid while it is retained.
            let count = unsafe { CFArrayGetCount(children) };
            for index in 0..count {
                // SAFETY: index is within the CFArray count read above.
                let child = unsafe { CFArrayGetValueAtIndex(children, index) };
                self.collect(child);
            }
            // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
            unsafe { CFRelease(children) };
        }
    }

    pub fn frontmost_studio_pid() -> Option<u32> {
        studio_window_records(true)
            .ok()?
            .into_iter()
            .find_map(|record| {
                if record.pid > 0
                    && record.rect.size.width >= 160.0
                    && record.rect.size.height >= 120.0
                    && is_studio_owner(&record.owner)
                {
                    u32::try_from(record.pid).ok()
                } else {
                    None
                }
            })
    }

    pub fn window_for_pid(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
        let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
        let mut records = studio_window_records(false)?
            .into_iter()
            .filter(|record| {
                record.pid == pid
                    && record.rect.size.width >= 320.0
                    && record.rect.size.height >= 240.0
            })
            .collect::<Vec<_>>();
        if records.is_empty() {
            bail!("No visible Roblox Studio window belongs to PID {pid}");
        }
        records.sort_by(|left, right| {
            let score = |record: &WindowRecord| match viewport {
                Some((width, height)) => {
                    (record.rect.size.width - width as f64).abs()
                        + (record.rect.size.height - height as f64).abs()
                }
                None => -(record.rect.size.width * record.rect.size.height),
            };
            score(left).total_cmp(&score(right))
        });
        let record = records.remove(0);
        let handle = WindowHandle {
            pid: record.pid,
            window_number: record.window_number,
        };
        Ok((format!("pid {}: {}", record.pid, record.owner), handle).into())
    }

    pub fn preflight_capture_access() -> Result<()> {
        // Never open a TCC prompt from a compatibility probe or an unattended capture.
        anyhow::ensure!(
            unsafe { CGPreflightScreenCaptureAccess() },
            "macOS Screen Recording permission is not granted to this Renium process; only the owner can allow it"
        );
        Ok(())
    }

    pub fn capture_window_png(handle: &WindowHandle, path: &std::path::Path) -> Result<(u32, u32)> {
        preflight_capture_access()?;
        const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
        const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
        let null_rect = CGRect {
            origin: CGPoint {
                x: f64::INFINITY,
                y: f64::INFINITY,
            },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        unsafe {
            let image = CGWindowListCreateImage(
                null_rect,
                K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
                handle.window_number,
                K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING,
            );
            if image.is_null() {
                bail!(
                    "CGWindowListCreateImage failed; grant the Screen Recording permission to \
                     the terminal running renium (System Settings > Privacy & Security)"
                );
            }
            let width = CGImageGetWidth(image) as u32;
            let height = CGImageGetHeight(image) as u32;
            let path_text = path.to_string_lossy();
            let path_bytes = path_text.as_bytes();
            let url = CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                path_bytes.as_ptr(),
                path_bytes.len() as isize,
                false,
            );
            let png_type = cf_string("public.png");
            let destination = CGImageDestinationCreateWithURL(url, png_type, 1, std::ptr::null());
            let mut finalized = false;
            if !destination.is_null() {
                CGImageDestinationAddImage(destination, image, std::ptr::null());
                finalized = CGImageDestinationFinalize(destination);
                CFRelease(destination as CFTypeRef);
            }
            CFRelease(png_type);
            if !url.is_null() {
                CFRelease(url);
            }
            CGImageRelease(image);
            if !finalized {
                bail!("Failed to write PNG to {}", path.display());
            }
            Ok((width, height))
        }
    }

    pub fn capture_window_rgba(handle: &WindowHandle) -> Result<(u32, u32, Vec<u8>)> {
        preflight_capture_access()?;
        const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
        const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
        let null_rect = CGRect {
            origin: CGPoint {
                x: f64::INFINITY,
                y: f64::INFINITY,
            },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        unsafe {
            let image = CGWindowListCreateImage(
                null_rect,
                K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
                handle.window_number,
                K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING,
            );
            if image.is_null() {
                bail!(
                    "CGWindowListCreateImage failed; grant the Screen Recording permission to the terminal running renium (System Settings > Privacy & Security)"
                );
            }
            let width = CGImageGetWidth(image);
            let height = CGImageGetHeight(image);
            let mut pixels = vec![0u8; width.saturating_mul(height).saturating_mul(4)];
            let color_space = CGColorSpaceCreateDeviceRGB();
            let context = CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                width,
                height,
                8,
                width * 4,
                color_space,
                K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CG_BITMAP_BYTE_ORDER_32_BIG,
            );
            if !context.is_null() {
                CGContextDrawImage(
                    context,
                    CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize {
                            width: width as f64,
                            height: height as f64,
                        },
                    },
                    image,
                );
                CGContextRelease(context);
            }
            if !color_space.is_null() {
                CGColorSpaceRelease(color_space);
            }
            CGImageRelease(image);
            if context.is_null() {
                bail!("CGBitmapContextCreate failed for Studio recording");
            }
            Ok((width as u32, height as u32, pixels))
        }
    }
}

#[cfg(test)]
#[test]
fn startup_dialogs_only_acknowledge_known_notices() {
    assert_eq!(startup_dialog_button("Auto-Recovery"), Some("Ignore"));
    assert_eq!(
        startup_dialog_button("Lighting Technology Migration"),
        Some("Continue")
    );
    for title in [
        "Roblox Studio",
        "Save Changes",
        "Publish",
        "Delete",
        "Lighting Technology Migration - Confirm",
    ] {
        assert_eq!(startup_dialog_button(title), None);
    }
}
