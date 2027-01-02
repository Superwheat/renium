use crate::system::LockRecover;
use anyhow::{Context, Result, bail};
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
    let emulated = platform::build_viewport_handle(1, candidate(42, 1621, 913), (1918, 1080))
        .expect("an emulated device fits its viewport into the engine widget");
    assert_eq!(emulated.viewport, 42);
    assert!((emulated.scale_x - (1621.0 / 1918.0)).abs() < 1e-6);
    assert!((emulated.scale_y - (913.0 / 1080.0)).abs() < 1e-6);
    assert!(platform::build_viewport_handle(1, candidate(42, 0, 913), (1918, 1080)).is_err());
}

#[cfg(windows)]
#[path = "input/windows_shield.rs"]
mod windows_shield;

#[path = "input/view.rs"]
mod view;
#[cfg(any(target_os = "linux", windows))]
pub(crate) use view::Frame;
pub(crate) use view::{COVERED, Capture, Pixels, Place};

#[cfg(windows)]
#[path = "input/recording_capture.rs"]
mod recording_capture;

#[cfg(windows)]
#[path = "input/background_dialog.rs"]
mod background_dialog;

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
    still: Option<super::film::Still>,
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

    fn view(&self) -> Result<std::sync::MutexGuard<'_, view::View>> {
        use crate::system::LockRecover;
        Ok(self.handle()?.view.lock_recover())
    }

    pub(crate) fn pid(&self) -> Result<u32> {
        Ok(self.view()?.pid)
    }

    /// Where its view stands now, or None while Studio shows none.
    pub(crate) fn place(&self) -> Result<Option<Place>> {
        self.view()?.look()
    }

    /// The size in Studio's pixels that is this one in those of the screen.
    pub(crate) fn in_view(&self, (width, height): (u32, u32)) -> Result<(u32, u32)> {
        let scale = match &self.shown {
            Shown::Engine(_) => 1.0,
            Shown::Window(_) => self.place()?.context(COVERED)?.scale,
        };
        let side = |side: u32| (f64::from(side) / scale).round() as u32;
        Ok((side(width), side(height)))
    }

    /// Has the window go on showing what it shows, so that who works there does
    /// not see the other views that pictures are taken of until `let_go`.
    pub(crate) fn keep_still(&mut self) -> Result<()> {
        if matches!(self.shown, Shown::Window(_))
            && let Some(place) = self.place()?
        {
            self.still = super::film::Still::start(self.pid()?, &place)?;
        }
        Ok(())
    }

    pub(crate) fn let_go(&mut self) {
        if let Some(still) = self.still.take() {
            still.end_soon();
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
            still: None,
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
        still: None,
    }))
}

#[cfg(windows)]
pub struct InputShield {
    _guard: platform::InputShield,
}

#[cfg(windows)]
pub fn input_shield(window: &StudioWindow) -> Result<InputShield> {
    platform::input_shield(window.handle()?).map(|guard| InputShield { _guard: guard })
}

#[cfg(windows)]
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

#[cfg(target_os = "macos")]
pub(crate) use platform::process_arguments;
#[cfg(windows)]
pub use platform::restore_minimized;
#[cfg(not(windows))]
pub use platform::studio_window;
#[cfg(windows)]
pub(crate) use platform::window_titles;
#[cfg(target_os = "linux")]
pub use platform::{bring_back, open_behind};
/// For the Renium outside of Wine.
#[cfg(windows)]
pub(crate) use recording_capture::on_desktop as view_place;

#[cfg(target_os = "macos")]
pub(crate) use crate::studio::native::serializer::process_executable_path;
#[cfg(windows)]
pub use platform::process_executable_path;

pub fn studio_window_title(pid: u32) -> Result<String> {
    platform::studio_window_title(pid).or_else(|error| headless_title(pid).ok_or(error))
}

/// The title a Studio without a window would have.
pub(crate) fn headless_title(pid: u32) -> Option<String> {
    crate::studio::headless::of(pid)?.title()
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

#[test]
fn a_key_has_its_code_and_its_name_in_studio() {
    for (given, code, mac, name, extended) in [
        ("5", 0x35, 23, "Five", false),
        ("0", 0x30, 29, "Zero", false),
        (" e ", 0x45, 14, "E", false),
        ("Delete", 0x2E, 117, "Delete", true),
        ("return", 0x0D, 36, "Return", false),
    ] {
        let key = resolve_key(given).unwrap();
        let on_mac = cfg!(target_os = "macos");
        let wanted = if on_mac { mac } else { code };
        assert_eq!((key.platform_code, key.name), (wanted, name));
        assert_eq!(key.is_extended(), extended && !on_mac, "{given}");
    }
    let mut pixels = [1, 2, 3, 0, 4, 5, 6, 7];
    swap_red_and_blue(&mut pixels);
    assert_eq!(pixels, [3, 2, 1, 255, 6, 5, 4, 255]);
}

/// Whether Studio's own window shows the place. An engine of Renium Studio has
/// neither its toolbars nor its dialogs.
pub(crate) fn has_studio_window(pid: u32) -> bool {
    crate::studio::headless::of(pid).is_none()
}

/// Closes the toolbar that the device emulator shows above the view, where it
/// is open.
pub fn close_device_emulator_toolbar(pid: u32) -> Result<bool> {
    use crate::studio::native::serializer;
    if !has_studio_window(pid) {
        return Ok(false);
    }
    let shown = |request: &str| -> Result<bool> {
        let said = serializer::studio_plugins(pid, request);
        Ok(serializer::optional_native(said)?.as_deref() == Some("true"))
    };
    if !shown("device-toolbar\nclose")? {
        return Ok(false);
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while shown("device-toolbar")? {
        anyhow::ensure!(
            std::time::Instant::now() < until,
            "Device toolbar still visible"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(true)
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

/// The Studios that Renium started, each held so that no other program gets its
/// number. What another Studio asks, as whether to recover a place, its user
/// answers.
static STARTED: std::sync::Mutex<Vec<(u32, super::ending::Process)>> =
    std::sync::Mutex::new(Vec::new());

/// Answers what this Studio, which Renium started, asks before it opens.
pub(crate) fn answer_start_of(pid: u32) {
    {
        let mut started = STARTED.lock_recover();
        started.retain(|(other, process)| *other != pid && process.why().is_none());
        started.push((pid, super::ending::Process::of(pid)));
    }
    platform::watch_auto_recovery_dialog_for_pid(pid);
}

pub(crate) fn is_started_here(pid: u32) -> bool {
    STARTED
        .lock_recover()
        .iter()
        .any(|(other, _)| *other == pid)
}

#[cfg(windows)]
pub fn terminate_studio_process(pid: u32) -> Result<()> {
    platform::terminate_studio_process(pid)
}

#[cfg(unix)]
pub fn terminate_studio_process(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid).map_err(|_| anyhow::anyhow!("Studio PID is out of range"))?;
    if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
        let error = std::io::Error::last_os_error();
        // The process may already have exited.
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error.into());
        }
    }
    Ok(())
}

/// Stops a Studio process where it stands, or lets it go on. Says whether it
/// could: one that is ending goes on whatever it is told.
#[cfg(windows)]
pub fn hold_studio_process(pid: u32, held: bool) -> bool {
    platform::hold_studio_process(pid, held)
}

#[cfg(unix)]
pub fn hold_studio_process(pid: u32, held: bool) -> bool {
    #[cfg(target_os = "linux")]
    let ends = || {
        const PF_EXITING: u32 = 4;
        let flags = crate::daemon::linux_stat(pid).and_then(|stat| stat[6].parse::<u32>().ok());
        flags.is_none_or(|flags| flags & PF_EXITING != 0)
    };
    #[cfg(target_os = "macos")]
    let ends = || !crate::daemon::is_process_alive(pid);
    let signal = if held { libc::SIGSTOP } else { libc::SIGCONT };
    // SAFETY: a signal to a process touches no memory of this one.
    i32::try_from(pid).is_ok_and(|id| unsafe { libc::kill(id, signal) } == 0) && !ends()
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

/// The view of the window, or the one drawn instead of it, and whether an
/// interface was `opened` in that since it was first drawn.
pub fn capture_window_rgba(
    window: &StudioWindow,
    drawn_size: DrawnSize<'_>,
    opened: bool,
) -> Result<Pixels> {
    match &window.shown {
        Shown::Engine(view) => view.picture(view.size.or_else(drawn_size)),
        Shown::Window(handle) => {
            #[cfg(windows)]
            platform::ensure_drawn_desktop()?;
            let mut taken =
                view::picture(&handle.view, drawn_size, (window.still.as_ref(), opened))?;
            swap_red_and_blue(&mut taken.2);
            Ok(taken)
        }
    }
}

/// Desktops give blue, green and red, and pictures hold red, green and blue.
pub(crate) fn swap_red_and_blue(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
}

/// Refuses where the system lets this process copy no window.
pub(crate) fn preflight_capture_access() -> Result<()> {
    #[cfg(target_os = "linux")]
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
    /// What the system calls it that Studio runs on, which is Windows' name in Wine.
    pub platform_code: u16,
    /// The key's `Enum.KeyCode` name, which the plugin looks the key up by.
    pub name: &'static str,
}

impl KeySpec {
    /// Whether Windows tells it from a key of the keypad, as with the arrows.
    pub fn is_extended(&self) -> bool {
        cfg!(not(target_os = "macos"))
            && matches!(
                self.platform_code,
                0x21..=0x28 | 0x2C..=0x2E | 0x5B | 0x5C | 0x90 | 0xA3 | 0xA5
            )
    }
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
            "SPACE" | "SPACEBAR" => Some((0x20, 49, "Space")),
            "ENTER" | "RETURN" => Some((0x0D, 36, "Return")),
            "ESCAPE" | "ESC" => Some((0x1B, 53, "Escape")),
            "TAB" => Some((0x09, 48, "Tab")),
            "BACKSPACE" => Some((0x08, 51, "Backspace")),
            "DELETE" | "DEL" => Some((0x2E, 117, "Delete")),
            "INSERT" | "INS" => Some((0x2D, 114, "Insert")),
            "HOME" => Some((0x24, 115, "Home")),
            "END" => Some((0x23, 119, "End")),
            "PAGEUP" | "PGUP" => Some((0x21, 116, "PageUp")),
            "PAGEDOWN" | "PGDN" => Some((0x22, 121, "PageDown")),
            "UP" | "ARROWUP" => Some((0x26, 126, "Up")),
            "DOWN" | "ARROWDOWN" => Some((0x28, 125, "Down")),
            "LEFT" | "ARROWLEFT" => Some((0x25, 123, "Left")),
            "RIGHT" | "ARROWRIGHT" => Some((0x27, 124, "Right")),
            "SHIFT" | "LEFTSHIFT" | "LSHIFT" => Some((0xA0, 56, "LeftShift")),
            "RIGHTSHIFT" | "RSHIFT" => Some((0xA1, 60, "RightShift")),
            "CTRL" | "CONTROL" | "LEFTCONTROL" | "LCTRL" => Some((0xA2, 59, "LeftControl")),
            "RIGHTCONTROL" | "RCTRL" => Some((0xA3, 62, "RightControl")),
            "ALT" | "LEFTALT" | "LALT" => Some((0xA4, 58, "LeftAlt")),
            "RIGHTALT" | "RALT" => Some((0xA5, 61, "RightAlt")),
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
        Some((windows, mac, canonical)) => Ok(KeySpec {
            platform_code: if cfg!(target_os = "macos") {
                mac
            } else {
                windows
            },
            name: canonical,
        }),
        None => bail!(
            "Unsupported key '{trimmed}'; keys are Enum.KeyCode names (W, Space, LeftShift, Return, ButtonA, DPadUp). A stick is `stick L 0,1`, a trigger `trigger R2 0.7`, a mouse button `click` or `right-click`"
        ),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GamepadButtonSpec {
    pub name: &'static str,
    pub key_code: i32,
}

pub fn resolve_gamepad_button(name: &str) -> Option<GamepadButtonSpec> {
    let spec = |name: &'static str, key_code: i32| GamepadButtonSpec { name, key_code };
    match name.trim().to_ascii_uppercase().as_str() {
        "BUTTONX" => Some(spec("ButtonX", 1000)),
        "BUTTONY" => Some(spec("ButtonY", 1001)),
        "BUTTONA" => Some(spec("ButtonA", 1002)),
        "BUTTONB" => Some(spec("ButtonB", 1003)),
        "BUTTONR1" | "RB" => Some(spec("ButtonR1", 1004)),
        "BUTTONL1" | "LB" => Some(spec("ButtonL1", 1005)),
        "BUTTONR2" | "RT" => Some(spec("ButtonR2", 1006)),
        "BUTTONL2" | "LT" => Some(spec("ButtonL2", 1007)),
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
            key_code: 1016,
        }),
        "R" | "RIGHT" | "THUMBSTICK2" => Ok(GamepadButtonSpec {
            name: "Thumbstick2",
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
            key_code: 1007,
        }),
        "R2" | "BUTTONR2" => Ok(GamepadButtonSpec {
            name: "ButtonR2",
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

#[cfg(windows)]
struct CaptureProbe<'a, F: FnMut(u8, &[u32]) -> Result<()>> {
    callback: &'a mut F,
    armed: bool,
}

#[cfg(windows)]
impl<F: FnMut(u8, &[u32]) -> Result<()>> Drop for CaptureProbe<'_, F> {
    fn drop(&mut self) {
        if self.armed {
            let _ = (self.callback)(2, &[]);
        }
    }
}

#[cfg(windows)]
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
    pub(super) use super::recording_capture::{Paper, place_of};
    use super::view::View;
    use super::{
        COVERED, PACKAGE_CHANGES_MESSAGE, Pixels, Place, StartupNoticeInvoke, StudioWindow,
        ThreadDpiAwareness, drive_startup_notice_dismissal, roomy_frame, startup_dialog_button,
        windows_shield,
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
        TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId,
        UIA_InvokePatternId, UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId,
        UIA_ProcessIdPropertyId,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
        TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Accessibility::{
        HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent, WINEVENTPROC,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EnumChildWindows, EnumWindows,
        GA_ROOT, GW_OWNER, GetAncestor, GetClassNameW, GetClientRect, GetMessageW, GetWindow,
        GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsChild, IsIconic,
        IsWindowVisible, IsZoomed, MSG, OBJID_WINDOW, SMTO_ABORTIFHUNG, SW_SHOWNOACTIVATE,
        SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SendMessageTimeoutW, SetWindowPos, ShowWindow, WINEVENT_OUTOFCONTEXT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindowEnabled(hwnd: HWND) -> i32;
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: HANDLE) -> i32;
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    const MK_LBUTTON: WPARAM = 0x0001;
    const MK_RBUTTON: WPARAM = 0x0002;
    pub struct WindowHandle {
        pub(super) viewport: isize,
        pub(super) view: std::sync::Mutex<View>,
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
            .is_some_and(|path| crate::studio::is_studio(&path))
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
        }) && studio_window_pid(hwnd).is_some_and(super::is_started_here)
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
            .then(|| generic_notice_button(hwnd).ok().flatten())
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

    fn generic_notice_button(hwnd: HWND) -> Result<Option<&'static str>> {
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
            let Ok(message) = (unsafe { root.FindFirst(TreeScope_Descendants, &condition) }) else {
                continue;
            };
            if unsafe { message.CurrentName() }.is_ok_and(|name| name == text) {
                return Ok(Some(button));
            }
        }
        Ok(None)
    }

    #[cfg(test)]
    #[test]
    #[ignore = "a_notice_under_studio_s_own_name_is_told_by_its_text runs it as the notice"]
    fn a_notice_stands_open() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW};

        let text = std::env::args().next_back().unwrap() + "\0";
        let text = text.encode_utf16().collect::<Vec<_>>();
        let title = windows_sys::w!("Roblox Studio");
        // SAFETY: both texts end with a zero and outlive the call.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title, MB_OK) };
    }

    #[cfg(test)]
    #[test]
    fn a_notice_under_studio_s_own_name_is_told_by_its_text() {
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowExW;

        let none = std::ptr::null_mut();
        for (text, button) in [
            ("Low System Resources", Some("Continue")),
            (PACKAGE_CHANGES_MESSAGE, Some("OK")),
            ("Do you want to save your changes?", None),
        ] {
            let program = std::env::current_exe().unwrap();
            let mut studio = crate::system::tools::hidden_command(program)
                .args(["studio::input::platform::a_notice_stands_open", "--exact"])
                .args(["--ignored", text])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let started = std::time::Instant::now();
            let notice = loop {
                let mut window = none;
                let mut pid = 0;
                // SAFETY: the title ends with a zero, and `pid` outlives the call.
                unsafe {
                    while pid != studio.id() {
                        let title = windows_sys::w!("Roblox Studio");
                        window = FindWindowExW(none, window, std::ptr::null(), title);
                        if window.is_null() {
                            break;
                        }
                        GetWindowThreadProcessId(window, &mut pid);
                    }
                }
                if !window.is_null() && unsafe { IsWindowVisible(window) } != 0 {
                    break window;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            let told = generic_notice_button(notice);
            studio.kill().unwrap();
            studio.wait().unwrap();
            assert_eq!(told.unwrap(), button, "{text}");
        }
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
                dismiss_auto_recovery_dialogs(Some(pid));
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            watched.lock_recover().remove(&pid);
        });
    }

    /// Tells `hear` of windows that are shown or renamed, and of nothing else: of
    /// each event it asks for, Windows wakes this process for the whole desktop,
    /// also while somebody only moves the pointer.
    pub(super) fn window_events(hear: WINEVENTPROC) -> [HWINEVENTHOOK; 2] {
        [EVENT_OBJECT_SHOW, EVENT_OBJECT_NAMECHANGE].map(|event| unsafe {
            SetWinEventHook(
                event,
                event,
                std::ptr::null_mut(),
                hear,
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        })
    }

    pub fn watch_studio_windows() {
        std::thread::spawn(|| {
            let hooks = window_events(Some(recovery_event_proc));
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
            .find(|(dialog, _)| startup_notice_candidate(*dialog as HWND))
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

    pub(super) fn ensure_drawn_desktop() -> Result<()> {
        match crate::project::workflows::windows_launch::thread_desktop_name() {
            Some(name) if name != "Default" => bail!(
                "Windows draws no game view on the hidden desktop {name}, so there is nothing to capture. Run Studio and Renium on the normal desktop"
            ),
            _ => Ok(()),
        }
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
        pid: u32,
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
            scale_x: candidate.width as f64 / viewport_width as f64,
            scale_y: candidate.height as f64 / viewport_height as f64,
            ..verified_handle(pid, candidate)
        })
    }

    pub(super) fn verified_handle(pid: u32, view: CaptureCandidate) -> WindowHandle {
        WindowHandle {
            viewport: view.hwnd,
            view: std::sync::Mutex::new(View::new(pid, view.hwnd as i64)),
            offset_x: 0,
            offset_y: 0,
            scale_x: 1.0,
            scale_y: 1.0,
        }
    }

    /// How long the first search for the view waits for a busy Studio.
    const FIRST_LOOK: std::time::Duration = std::time::Duration::from_secs(1);

    /// The game view of a Studio process and a name for the window that shows
    /// it, or None while another tab covers it. Studio replaces the view while
    /// Play starts or stops, and answers late then, so a miss is asked again.
    fn game_view(
        pid: u32,
        patience: std::time::Duration,
    ) -> Result<Option<(String, CaptureCandidate)>> {
        let deadline = std::time::Instant::now() + patience;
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
                match viewport_candidate((hwnd, &title), pid) {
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

    /// The 3D view in this window of Studio. The helper inside Studio tells it in
    /// one request. Only where that cannot be asked, Windows UI Automation asks
    /// window after window, and Studio answers each between two of its frames.
    fn viewport_candidate(
        (top, title): (isize, &str),
        pid: u32,
    ) -> Result<Option<CaptureCandidate>> {
        let view = match crate::studio::native::serializer::view_in(pid, title) {
            Ok(view) => view,
            Err(error) => {
                crate::app::output::log_global(
                    5,
                    format_args!("[renium] the helper does not tell the view: {error:#}"),
                );
                return native_viewport_candidate(top, pid);
            }
        };
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        Ok(view.and_then(|view| {
            let (width, height) = visible_client_size(view as HWND)?;
            Some(CaptureCandidate {
                hwnd: view as isize,
                width,
                height,
            })
        }))
    }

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
        type Verified = (isize, String, Vec<isize>, isize);
        static LAST: std::sync::Mutex<std::collections::BTreeMap<u32, Verified>> =
            std::sync::Mutex::new(std::collections::BTreeMap::new());
        let identity = crate::app::update::process_start_identity(pid);
        let known = LAST.lock().ok().and_then(|cached| {
            cached
                .get(&pid)
                .filter(|(root, start, known, _)| {
                    *root == top && Some(start) == identity.as_ref() && *known == tree
                })
                .and_then(|v| candidates.iter().find(|c| c.hwnd == v.3).copied())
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
                    cache.insert(pid, (top, start, tree, candidate.hwnd));
                }
                Ok(Some(*candidate))
            }
            _ => bail!(
                "Studio exposed multiple native engine viewports; refusing to choose a different document"
            ),
        }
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

    /// The window's own rendering of the view, without the rows at its top
    /// that Studio's buttons reach into: a window does not draw them.
    pub(super) fn rendered(_: u32, place: &Place) -> Result<Pixels> {
        let (width, height, mut pixels) = print_hwnd_pixels(place.view as isize)?;
        let shown = height.min(place.shown.3 as u32);
        pixels.drain(..((height - shown) * width * 4) as usize);
        Ok((width, shown, pixels))
    }

    fn print_hwnd_pixels(hwnd: isize) -> Result<Pixels> {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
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
            let (full_w, _, full_pixels) = print_hwnd_pixels(root as isize)?;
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
            if printed == 0 {
                SelectObject(memory_dc, previous);
                DeleteObject(bitmap as _);
                DeleteDC(memory_dc);
                ReleaseDC(hwnd, window_dc);
                bail!("PrintWindow rejected the verified capture target");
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
                let (width, height, mut pixels) = print_hwnd_pixels(candidate.hwnd).ok()?;
                super::swap_red_and_blue(&mut pixels);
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

    pub(crate) fn window_titles(pid: u32) -> impl Iterator<Item = String> {
        windows_for_pid(pid).into_iter().map(|(_, _, title)| title)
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

    #[test]
    fn a_process_that_has_ended_counts_as_ended() {
        let mut running = crate::tests::support::sleeper();
        let pid = running.id();
        assert!(process_executable_path(pid).is_ok());
        terminate_studio_process(pid).unwrap();
        assert!(running.try_wait().unwrap().is_some());
        terminate_studio_process(u32::MAX - 3).unwrap();
    }

    #[test]
    fn a_thread_counts_pixels_as_before_after_a_look_at_a_window() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDpiAwarenessContext() -> isize;
            fn AreDpiAwarenessContextsEqual(one: isize, other: isize) -> i32;
            fn SetThreadDpiAwarenessContext(value: isize) -> isize;
        }
        const UNAWARE: isize = -1;
        const PER_MONITOR_V2: isize = -4;
        // SAFETY: the calls take no pointers.
        let is = |context| unsafe {
            AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), context) != 0
        };
        unsafe { SetThreadDpiAwarenessContext(UNAWARE) };
        assert!(is(UNAWARE));
        let looking = super::ThreadDpiAwareness::per_monitor_v2();
        assert!(is(PER_MONITOR_V2));
        drop(looking);
        assert!(is(UNAWARE));
    }

    #[test]
    fn a_program_without_a_drive_letter_gets_the_one_of_its_volume() {
        let drives = [
            (r"\Device\HarddiskVolume1", "D:"),
            (r"\Device\HarddiskVolume12", "C:"),
        ];
        let drives = drives.map(|(device, drive)| (device.to_owned(), drive.to_owned()));
        for (native, path) in [
            (r"\Device\HarddiskVolume12\Studio.exe", r"C:\Studio.exe"),
            (
                r"\Device\HarddiskVolume3\Studio.exe",
                r"\Device\HarddiskVolume3\Studio.exe",
            ),
        ] {
            assert_eq!(device_path_to_drive_path(native, &drives), path);
        }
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
        let scale = super::recording_capture::scale(hwnd);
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
        // Windows refuses it for a process that is already ending.
        unsafe { TerminateProcess(handle, 0) };
        if unsafe { WaitForSingleObject(handle, 30_000) } != 0 {
            unsafe { CloseHandle(handle) };
            bail!("Process {pid} is still ending after 30 seconds");
        }
        unsafe { CloseHandle(handle) };
        Ok(())
    }

    pub fn hold_studio_process(pid: u32, held: bool) -> bool {
        // SAFETY: the calls take a handle this function opened, and no pointer.
        unsafe {
            let handle = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
            if handle.is_null() {
                return false;
            }
            let status = if held {
                NtSuspendProcess(handle)
            } else {
                NtResumeProcess(handle)
            };
            CloseHandle(handle);
            status >= 0 && crate::daemon::is_process_alive(pid)
        }
    }

    pub fn window_for_pid(pid: u32, viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
        let viewport = viewport.context("Client viewport size is unavailable")?;
        let (label, view) = game_view(pid, FIRST_LOOK)?.context(COVERED)?;
        ensure_input_unblocked(view.hwnd)?;
        Ok((label, build_viewport_handle(pid, view, viewport)?).into())
    }

    /// The window that shows the view of `pid` now.
    pub fn find(pid: u32, patience: std::time::Duration) -> Result<Option<i64>> {
        Ok(game_view(pid, patience)?.map(|(_, view)| view.hwnd as i64))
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
        static LAST_PROBE: std::sync::Mutex<std::collections::BTreeMap<u32, Probe>> =
            std::sync::Mutex::new(std::collections::BTreeMap::new());
        let identity = crate::app::update::process_start_identity(pid);
        let layout = handles(&capture_candidates(hwnd));
        let cached = LAST_PROBE.lock().ok().and_then(|entry| {
            entry
                .get(&pid)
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
            None => game_view(pid, FIRST_LOOK),
        };
        let missed = match seen {
            Ok(seen) => {
                let (label, view) = seen.context(COVERED)?;
                let label = format!("verified engine viewport for {label}");
                return Ok((label, verified_handle(pid, view)).into());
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
            entry.insert(
                pid,
                (start, runtime.to_owned(), title.clone(), layout, candidate),
            );
        }
        let label = format!("verified viewport for pid {pid}: {title}");
        Ok((label, verified_handle(pid, candidate)).into())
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
        if key.is_extended() {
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
}

#[cfg(target_os = "macos")]
mod platform {
    use super::view::View;
    use super::{COVERED, PACKAGE_CHANGES_MESSAGE, Pixels, Place, StudioWindow, roomy_frame};
    use crate::studio::native::serializer::studio_view;
    use crate::system::LockRecover;
    use anyhow::{Context, Result, bail, ensure};
    use std::ffi::{OsString, c_void};
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    pub(super) const PLUGIN_ASSET_DETAILS_ERROR: &str = "HttpRequest \"BulkPluginAssetDetailsFetcher::sendRequest()\": got network error status: 500";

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
    const K_AX_VALUE_CG_POINT_TYPE: u32 = 1;
    const K_AX_VALUE_CG_SIZE_TYPE: u32 = 2;
    const MENU_BAR_HEIGHT: f64 = 40.0;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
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
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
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
        pub(super) view: std::sync::Mutex<View>,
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

    /// Whether the window of `pid` has the button OK and one nobody gave it,
    /// and where it stood before and after it was moved.
    #[cfg(test)]
    pub(super) fn tried_window(pid: i32) -> Result<(bool, bool, [[f64; 2]; 2])> {
        let application = ax_application(pid)?;
        let has = |title| find_ax_button(application, title, 12).is_some();
        let found = (has("OK"), has("Cancel"));
        let window = find_ax_element(application, 1, &|element| {
            ax_string_attribute(element, "AXRole").as_deref() == Some("AXWindow")
        })
        .context("it shows no window")?;
        let place = || ax_pair(window, "AXPosition", K_AX_VALUE_CG_POINT_TYPE);
        let [x, y] = place()?;
        let to = [x + 20.0, y + 30.0];
        set_ax_pair(window, "AXPosition", K_AX_VALUE_CG_POINT_TYPE, to)?;
        Ok((found.0, found.1, [[x, y], place()?]))
    }

    /// Whether the window of a place is known, so that its next look is short.
    #[cfg(test)]
    pub(super) fn knows_window(pid: u32) -> bool {
        known_document_window(pid as i32).is_some()
    }

    /// Has macOS itself show a prompt for some seconds.
    #[cfg(test)]
    pub(super) fn show_prompt(text: &str, seconds: f64) {
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFUserNotificationDisplayNotice(
                seconds: f64,
                flags: usize,
                icon: CFTypeRef,
                sound: CFTypeRef,
                words: CFTypeRef,
                header: CFTypeRef,
                message: CFTypeRef,
                button: CFTypeRef,
            ) -> i32;
        }
        let (text, none) = (cf_string(text), std::ptr::null());
        // SAFETY: the text lives until the call is over, and the rest is left out.
        let failed = unsafe {
            let failed =
                CFUserNotificationDisplayNotice(seconds, 0, none, none, none, text, none, none);
            CFRelease(text);
            failed
        };
        assert_eq!(failed, 0);
    }

    /// The title of each window of `pid`, its position and its size.
    #[cfg(test)]
    pub(super) fn windows_of(pid: i32) -> Result<Vec<(String, [[f64; 2]; 2])>> {
        let windows = ax_attribute(ax_application(pid)?, "AXWindows");
        let windows = windows.context("it tells no windows")?;
        // SAFETY: the array and what it holds are kept until the test ends.
        let count = unsafe { CFArrayGetCount(windows) };
        let read = |index| {
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) };
            let title = ax_string_attribute(window, "AXTitle").unwrap_or_default();
            let place = ax_pair(window, "AXPosition", K_AX_VALUE_CG_POINT_TYPE)?;
            let size = ax_pair(window, "AXSize", K_AX_VALUE_CG_SIZE_TYPE)?;
            Ok((title, [place, size]))
        };
        (0..count).map(read).collect()
    }

    #[cfg(test)]
    #[test]
    fn a_text_goes_to_macos_and_comes_back() {
        for text in ["", "Ä place – 1", &"x".repeat(300)] {
            let made = cf_string(text);
            assert_eq!(cf_string_value(made).as_deref(), Some(text));
            // SAFETY: cf_string returned an owned Core Foundation object.
            unsafe { CFRelease(made) };
        }
        let point = [1.0, 2.0];
        // SAFETY: a CGPoint holds two f64, and the made object is released here.
        unsafe {
            let made = AXValueCreate(K_AX_VALUE_CG_POINT_TYPE, (&raw const point).cast());
            assert_eq!(cf_string_value(made), None);
            CFRelease(made);
        }
        assert_eq!(cf_string_value(std::ptr::null()), None);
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

    pub(crate) fn process_arguments(pid: i32) -> Result<Vec<OsString>> {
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
                if let Some(children) = ax_attribute(window, "AXChildren") {
                    let children = children as CFArrayRef;
                    // SAFETY: AXChildren is an owned CFArray whose entries remain valid while it is retained.
                    let child_count = unsafe { CFArrayGetCount(children) };
                    for child_index in 0..child_count {
                        // SAFETY: child_index is within the CFArray count read above.
                        let child = unsafe { CFArrayGetValueAtIndex(children, child_index) };
                        if ax_string_attribute(child, "AXRole").as_deref() == Some("AXSheet") {
                            message = find_ax_text(child, PACKAGE_CHANGES_MESSAGE, 6);
                        }
                        if message.is_some() {
                            break;
                        }
                    }
                    // SAFETY: AXUIElementCopyAttributeValue returned an owned CFArray.
                    unsafe { CFRelease(children) };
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

    pub(super) fn is_studio_owner(owner: &str) -> bool {
        owner.contains("RobloxStudio") || owner.contains("Roblox Studio")
    }

    fn window_records(on_screen_only: bool) -> Result<Vec<WindowRecord>> {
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
                records.push(WindowRecord { owner, pid, rect });
            }
            CFRelease(list);
            CFRelease(owner_name_key);
            CFRelease(owner_pid_key);
            CFRelease(bounds_key);
            CFRelease(layer_key);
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
        prompts_of("UserNotificationCenter")
    }

    /// What the windows on screen ask that programs of this name show.
    pub(super) fn prompts_of(program: &str) -> Vec<Option<String>> {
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
                        != Some(program)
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
    pub(super) fn system_prompt_texts(
        pid: i32,
        deadline: std::time::Instant,
    ) -> Vec<Option<String>> {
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
        frontmost_pid(is_studio_owner)
    }

    /// Whose large window is in front of those of the programs that `is_meant`
    /// takes by their names.
    pub(super) fn frontmost_pid(is_meant: impl Fn(&str) -> bool) -> Option<u32> {
        window_records(true).ok()?.into_iter().find_map(|record| {
            if record.pid > 0
                && record.rect.size.width >= 160.0
                && record.rect.size.height >= 120.0
                && is_meant(&record.owner)
            {
                u32::try_from(record.pid).ok()
            } else {
                None
            }
        })
    }

    fn handle(pid: u32, view: i64) -> WindowHandle {
        let view = std::sync::Mutex::new(View::new(pid, view));
        WindowHandle { view }
    }

    /// The 3D view in the window of a Studio.
    pub fn studio_window(pid: u32) -> Result<StudioWindow> {
        let place = studio_view(pid, true)?.context(COVERED)?;
        Ok((format!("Studio PID {pid}"), handle(pid, place.view)).into())
    }

    pub(super) fn find(pid: u32, _: std::time::Duration) -> Result<Option<i64>> {
        Ok(studio_view(pid, true)?.map(|place| place.view))
    }

    pub(super) fn place_of(pid: u32, view: i64) -> Result<Option<Place>> {
        Ok(studio_view(pid, false)?.filter(|place| place.view == view))
    }

    pub(crate) struct Paper(u32);

    impl Paper {
        pub(super) fn new(pid: u32) -> Result<Self> {
            Ok(Self(pid))
        }

        pub(super) fn draw(&mut self, place: &Place) -> Result<Pixels> {
            rendered(self.0, place)
        }
    }

    pub(super) fn rendered(pid: u32, place: &Place) -> Result<Pixels> {
        crate::studio::film::whole(pid, place)
    }

    /// As a Studio that is starting does.
    #[cfg(test)]
    #[test]
    fn a_program_that_answers_nothing_is_waited_for_a_second() {
        use std::time::{Duration, Instant};
        // SAFETY: this read-only system query has no preconditions.
        if !unsafe { AXIsProcessTrusted() } {
            eprintln!("not run: macOS lets this program ask no other for its windows");
            return;
        }
        // It has no window and no icon in the Dock.
        let script = "ObjC.import('Cocoa'); const app = $.NSApplication.sharedApplication; app.setActivationPolicy(2); app.run;";
        let mut program = std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", script])
            .spawn()
            .unwrap();
        let pid = program.id() as i32;
        let ask = || {
            let asked = Instant::now();
            (shown_windows(pid).is_ok(), asked.elapsed())
        };
        let begun = Instant::now();
        let mut answers = false;
        while !answers && begun.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
            answers = ask().0;
        }
        // SAFETY: pid is the process started above, which was not waited for.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        // macOS by itself waits half a second longer. A busy computer can add to one of them.
        let waits: Vec<_> = (0..4).map(|_| ask()).collect();
        program.kill().unwrap();
        program.wait().unwrap();
        assert!(answers, "the program never told its windows");
        let second = Duration::from_millis(900)..Duration::from_millis(1300);
        assert!(waits.iter().all(|(told, _)| !told), "{waits:?}");
        assert!(
            waits.iter().any(|(_, wait)| second.contains(wait)),
            "{waits:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn what_a_studio_of_somebody_else_asks_is_left_to_its_user() {
    let pid = std::process::id();
    assert!(!is_started_here(pid));
    answer_start_of(pid);
    assert!(is_started_here(pid));
    STARTED.lock_recover().retain(|(other, _)| *other != pid);
    assert!(!is_started_here(pid));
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

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_studio_without_the_package_notice_has_none_accepted() {
    let watcher = watch_package_changes_dialog(std::process::id());
    if accessibility_granted() {
        assert!(!watcher.unwrap().finish().unwrap());
    } else {
        let told = watcher.err().unwrap().to_string();
        assert!(told.contains("Accessibility permission"), "{told}");
    }
}

#[cfg(all(test, windows))]
mod windows_view_tests;

#[cfg(all(test, target_os = "macos"))]
mod macos_window_tests;

#[cfg(all(test, windows))]
mod windows_of_studio {
    use super::platform;
    use std::ptr::{null, null_mut};
    use std::sync::{LazyLock, Mutex};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, UnhookWinEvent};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetActiveWindow, IsWindowEnabled, SetActiveWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub(super) fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The windows of Studio leave a new title to Windows, which tells of it. Of
    /// one of a `STATIC` it does not.
    pub(super) static STUDIO: LazyLock<Vec<u16>> = LazyLock::new(|| {
        let class = wide("QtReniumTest");
        let mut described: WNDCLASSW = unsafe { std::mem::zeroed() };
        described.lpfnWndProc = Some(DefWindowProcW);
        described.lpszClassName = class.as_ptr();
        assert_ne!(unsafe { RegisterClassW(&described) }, 0);
        class
    });

    /// A window outside of every screen that never takes the focus by itself.
    /// None where nobody could see one: on a service's desktop, or in Wine
    /// without a display.
    pub(super) fn window(class: &[u16], title: &str) -> Option<HWND> {
        let handle = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                wide(title).as_ptr(),
                WS_POPUP | WS_MINIMIZEBOX,
                -30000,
                -30000,
                400,
                300,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if handle.is_null() || unsafe { IsWindowVisible(GetDesktopWindow()) } == 0 {
            return None;
        }
        // Whoever started this program hidden has its first ShowWindow do nothing.
        place(handle, null_mut(), SWP_SHOWWINDOW);
        Some(handle)
    }

    fn place(window: HWND, after: HWND, also: SET_WINDOW_POS_FLAGS) {
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(window, after, 0, 0, 0, 0, keep | also) };
        assert_ne!(unsafe { IsWindowVisible(window) }, 0);
    }

    pub(super) fn is_below(window: HWND, other: HWND) -> bool {
        std::iter::successors(Some(other), |at| {
            Some(unsafe { GetWindow(*at, GW_HWNDNEXT) }).filter(|next| !next.is_null())
        })
        .any(|at| at == window)
    }

    #[test]
    fn a_minimized_studio_comes_back_behind_the_window_in_use_without_the_focus() {
        let Some(own) = window(&wide("STATIC"), "own work") else {
            return;
        };
        let studio = window(&STUDIO, "Place - Roblox Studio").unwrap();
        unsafe { SetActiveWindow(own) };
        let pid = std::process::id();
        let ways: [fn(u32) -> anyhow::Result<()>; 2] = [
            platform::restore_minimized,
            platform::recover_stalled_window_for_pid,
        ];
        // In Wine only the first one runs.
        let count = 2 - usize::from(crate::tests::support::is_wine());
        for restore in &ways[..count] {
            unsafe { ShowWindow(studio, SW_SHOWMINNOACTIVE) };
            place(studio, null_mut(), 0);
            assert_ne!(unsafe { IsIconic(studio) }, 0);
            assert!(!is_below(studio, own));
            restore(pid).unwrap();
            assert_eq!(unsafe { IsIconic(studio) }, 0);
            assert!(is_below(studio, own), "it came in front of the own work");
            assert_eq!(unsafe { GetActiveWindow() }, own, "it took the focus");
            assert_ne!(unsafe { IsWindowEnabled(studio) }, 0);
        }
        unsafe { DestroyWindow(studio) };
        unsafe { DestroyWindow(own) };
    }

    #[test]
    fn the_package_notice_is_accepted_while_it_is_watched_for() {
        if !crate::tests::support::runs_in_its_own_process(
            "studio::input::windows_of_studio::the_package_notice_is_accepted_while_it_is_watched_for",
        ) {
            return;
        }
        let (say, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let studio = window(&STUDIO, "Place - Roblox Studio");
            say.send(studio.is_some()).unwrap();
            let Some(studio) = studio else { return };
            let [text, title] = [super::PACKAGE_CHANGES_MESSAGE, "Roblox Studio"].map(wide);
            unsafe { MessageBoxW(studio, text.as_ptr(), title.as_ptr(), MB_OK) };
            say.send(true).unwrap();
            unsafe { DestroyWindow(studio) };
        });
        if !said.recv().unwrap() {
            return;
        }
        let watcher = super::watch_package_changes_dialog(std::process::id()).unwrap();
        let accepted = said.recv_timeout(std::time::Duration::from_secs(30));
        assert!(accepted.is_ok(), "the notice stays open");
        assert!(watcher.finish().unwrap());
        let gone = super::watch_package_changes_dialog(std::process::id());
        let error = gone.err().expect("the window is closed").to_string();
        assert!(error.starts_with("No Studio window found"), "{error}");
    }

    #[test]
    fn the_background_process_hears_of_shown_and_renamed_windows_only() {
        static HEARD: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn hear(
            _: HWINEVENTHOOK,
            event: u32,
            window: HWND,
            _: i32,
            _: i32,
            _: u32,
            _: u32,
        ) {
            HEARD.lock().unwrap().push((event, window as isize));
        }
        let hooks = platform::window_events(Some(hear));
        let Some(moved) = window(&STUDIO, "before") else {
            return;
        };
        for x in 0..20 {
            unsafe { MoveWindow(moved, x - 30000, -30000, 400, 300 + x, 0) };
        }
        unsafe { SetWindowTextW(moved, wide("after").as_ptr()) };
        unsafe { ShowWindow(moved, SW_HIDE) };
        let heard = || {
            let all = HEARD.lock().unwrap();
            let of_it = all.iter().filter(|(_, window)| *window == moved as isize);
            of_it.map(|(event, _)| *event).collect::<Vec<_>>()
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !heard().contains(&EVENT_OBJECT_NAMECHANGE) && std::time::Instant::now() < end {
            let mut message = unsafe { std::mem::zeroed::<MSG>() };
            while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe { DispatchMessageW(&message) };
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(heard(), [EVENT_OBJECT_SHOW, EVENT_OBJECT_NAMECHANGE]);
        for hook in hooks {
            unsafe { UnhookWinEvent(hook) };
        }
        unsafe { DestroyWindow(moved) };
    }
}
