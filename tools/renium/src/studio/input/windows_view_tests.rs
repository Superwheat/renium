use super::platform::{self, CaptureCandidate};
use super::windows_of_studio::{STUDIO, wide, window};
use super::{COVERED, StudioWindow};
use crate::system::LockRecover;
use crate::tests::support::{is_wine, runs_in_its_own_process};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
    ProviderOptions_ServerSideProvider, UIA_AutomationIdPropertyId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID, UiaHostProviderFromHwnd, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
    RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

type Answers = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize;

const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;

/// A window of Studio with these views in it, on a thread that answers for
/// them as Studio's own does.
struct Studio {
    top: isize,
    views: Vec<isize>,
    thread: u32,
    answers: Option<std::thread::JoinHandle<()>>,
}

impl Studio {
    /// None where nobody could see a window.
    fn with(class: &'static str, answer: Answers, ids: &'static [i32]) -> Option<Self> {
        let (say, said) = mpsc::channel();
        let answers = std::thread::spawn(move || {
            let class = wide(class);
            let mut described: WNDCLASSW = unsafe { std::mem::zeroed() };
            described.lpfnWndProc = Some(answer);
            described.lpszClassName = class.as_ptr();
            assert_ne!(unsafe { RegisterClassW(&described) }, 0);
            let Some(top) = window(&STUDIO, "Place - Roblox Studio") else {
                say.send(None).unwrap();
                return;
            };
            let views = ids.iter().map(|id| unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    WS_CHILD | WS_VISIBLE,
                    0,
                    0,
                    WIDTH,
                    HEIGHT,
                    top,
                    *id as usize as _,
                    null_mut(),
                    null(),
                ) as isize
            });
            let views = views.collect::<Vec<_>>();
            let shown = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER;
            unsafe { SetWindowPos(top, null_mut(), 10, 10, 0, 0, shown) };
            let thread = unsafe { GetCurrentThreadId() };
            say.send(Some((top as isize, views, thread))).unwrap();
            let mut message = unsafe { std::mem::zeroed::<MSG>() };
            while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
                unsafe { DispatchMessageW(&message) };
            }
            unsafe { DestroyWindow(top) };
        });
        let (top, views, thread) = said.recv().unwrap()?;
        Some(Self {
            top,
            views,
            thread,
            answers: Some(answers),
        })
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
        if let Some(answers) = self.answers.take() {
            let _ = answers.join();
        }
    }
}

const VIEW: i32 = 1;
const DOCK: i32 = 2;

/// Tells Windows the name a widget of Qt has, as Qt does.
#[windows::core::implement(IRawElementProviderSimple)]
struct Widget(HWND);

impl IRawElementProviderSimple_Impl for Widget_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(
        &self,
        _: UIA_PATTERN_ID,
    ) -> windows::core::Result<windows::core::IUnknown> {
        Err(windows::core::Error::empty())
    }

    fn GetPropertyValue(
        &self,
        property: UIA_PROPERTY_ID,
    ) -> windows::core::Result<windows::Win32::System::Variant::VARIANT> {
        let name = match unsafe { GetDlgCtrlID(self.0) } {
            VIEW => "QEngineWidget",
            _ => "Plugin/Dock",
        };
        Ok(if property == UIA_AutomationIdPropertyId {
            name.into()
        } else {
            Default::default()
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(windows::Win32::Foundation::HWND(self.0)) }
    }
}

unsafe extern "system" fn named(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    use windows::Win32::Foundation as of_windows;
    if message == WM_GETOBJECT && lparam as i32 == UiaRootObjectId {
        let widget = IRawElementProviderSimple::from(Widget(window));
        return unsafe {
            UiaReturnRawElementProvider(
                of_windows::HWND(window),
                of_windows::WPARAM(wparam),
                of_windows::LPARAM(lparam),
                &widget,
            )
        }
        .0;
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[test]
fn the_view_is_the_widget_that_windows_knows_by_its_name() {
    if !runs_in_its_own_process(
        "studio::input::windows_view_tests::the_view_is_the_widget_that_windows_knows_by_its_name",
    ) || is_wine()
    {
        return;
    }
    let engine = "RBX::Studio::QEngineWidget";
    let Some(studio) = Studio::with(engine, named, &[DOCK, VIEW, VIEW]) else {
        return;
    };
    let pid = std::process::id();
    let find = || platform::find(pid, Duration::ZERO);
    let show = |view: isize, how| unsafe { ShowWindow(view as HWND, how) };
    let [_, view, other] = studio.views[..] else {
        unreachable!()
    };
    let told = find().unwrap_err().to_string();
    assert!(told.contains("multiple native engine viewports"), "{told}");
    show(other, SW_HIDE);
    assert_eq!(find().unwrap(), Some(view as i64));
    assert_eq!(find().unwrap(), Some(view as i64), "as it was known");

    let of_client = || super::window_for_pid(pid, Some((WIDTH / 2, HEIGHT / 4)));
    let found = of_client().unwrap();
    let handle = found.handle().unwrap();
    assert_eq!(handle.viewport, view);
    assert_eq!((handle.scale_x, handle.scale_y), (2.0, 4.0));
    unsafe { EnableWindow(studio.top as HWND, 0) };
    let told = of_client().err().unwrap().to_string();
    assert_eq!(told, "Studio input is blocked by an open dialog");
    unsafe { EnableWindow(studio.top as HWND, 1) };

    show(view, SW_HIDE);
    assert_eq!(find().unwrap(), None, "a dock is no view");
    assert_eq!(of_client().err().unwrap().to_string(), COVERED);
}

static COLORS: Mutex<Option<Vec<u32>>> = Mutex::new(None);

/// Draws the colors almost unseen, as the game does with those of a probe.
unsafe extern "system" fn drawn(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message != WM_PAINT {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let colors = COLORS.lock_recover();
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let screen = unsafe { BeginPaint(window, &mut paint) };
    for cell in 0..16 {
        let shown = if unsafe { GetDlgCtrlID(window) } == VIEW {
            cell
        } else {
            0
        };
        let color = colors.as_ref().map_or(0, |colors| colors[shown]);
        let [blue, green, red, _] = color
            .to_le_bytes()
            .map(|part| 120 + u32::from(part > 128) * 4);
        let (left, top) = (
            cell as i32 % 4 * (WIDTH / 4),
            cell as i32 / 4 * (HEIGHT / 4),
        );
        let place = RECT {
            left,
            top,
            right: left + WIDTH / 4,
            bottom: top + HEIGHT / 4,
        };
        unsafe {
            let brush = CreateSolidBrush(red | green << 8 | blue << 16);
            FillRect(screen, &place, brush);
            DeleteObject(brush as _);
        }
    }
    unsafe { EndPaint(window, &paint) };
    0
}

#[test]
fn a_view_without_a_name_is_the_one_that_shows_what_the_game_draws() {
    if !runs_in_its_own_process(
        "studio::input::windows_view_tests::a_view_without_a_name_is_the_one_that_shows_what_the_game_draws",
    ) || is_wine()
    {
        return;
    }
    let Some(studio) = Studio::with("ReniumDrawnView", drawn, &[VIEW, DOCK]) else {
        return;
    };
    // The dock beside the view flickers with it, all of it in one color.
    let [view, dock] = studio.views[..] else {
        unreachable!()
    };
    let wide = SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER;
    unsafe {
        SetWindowPos(
            studio.top as HWND,
            null_mut(),
            0,
            0,
            2 * WIDTH,
            HEIGHT,
            wide,
        );
        MoveWindow(dock as HWND, WIDTH, 0, WIDTH, HEIGHT, 1);
    }
    let find = |runtime: &str, draws: bool| {
        let mut phases = Vec::new();
        let found =
            super::verified_studio_window_for_pid(std::process::id(), runtime, |phase, colors| {
                phases.push(phase);
                if draws {
                    *COLORS.lock_recover() = (phase != 2).then(|| colors.to_vec());
                    let now = RDW_INVALIDATE | RDW_UPDATENOW;
                    for window in [view, dock] {
                        unsafe { RedrawWindow(window as HWND, null(), null_mut(), now) };
                    }
                }
                Ok(())
            });
        let found = found.map(|found| found.handle().unwrap().viewport);
        (found.map_err(|error| error.to_string()), phases)
    };
    let (found, phases) = find("first", true);
    assert_eq!(found, Ok(view));
    assert_eq!((phases.first(), phases.last()), (Some(&0), Some(&2)));
    assert_eq!(find("first", true), (Ok(view), vec![]), "as it was known");
    let unseen = "Studio does not name its windows to Windows UI Automation".to_string();
    assert_eq!(find("second", false), (Err(unseen), vec![0, 1, 1, 2]));
}

/// A message that was sent, and whether the shield was up as it came.
type Sent = (u32, WPARAM, LPARAM, bool);
static SENT: Mutex<Vec<Sent>> = Mutex::new(Vec::new());

fn shield_is_up() -> bool {
    let class = wide("STATIC");
    let next = |after| unsafe { FindWindowExW(null_mut(), after, class.as_ptr(), null()) };
    std::iter::successors(Some(next(null_mut())), |at| Some(next(*at)))
        .take_while(|window| !window.is_null())
        .any(|window| {
            let mut owner = 0;
            unsafe { GetWindowThreadProcessId(window, &mut owner) };
            let style = unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32;
            owner == std::process::id()
                && style & WS_EX_LAYERED != 0
                && unsafe { IsWindowVisible(window) } != 0
        })
}

unsafe extern "system" fn noted(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    let is_input = (WM_KEYFIRST..=WM_KEYLAST).contains(&message)
        || (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&message);
    if !is_input || unsafe { InSendMessage() } == 0 {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let sent = (message, wparam, lparam, shield_is_up());
    SENT.lock_recover().push(sent);
    0
}

#[test]
fn what_is_sent_to_a_players_window_arrives_under_its_shield() {
    if !runs_in_its_own_process(
        "studio::input::windows_view_tests::what_is_sent_to_a_players_window_arrives_under_its_shield",
    ) {
        return;
    }
    let Some(studio) = Studio::with("ReniumPlayedView", noted, &[VIEW]) else {
        return;
    };
    let view = CaptureCandidate {
        hwnd: studio.views[0],
        width: WIDTH,
        height: HEIGHT,
    };
    let pid = std::process::id();
    let half = (WIDTH / 2, HEIGHT / 2);
    let handle = platform::build_viewport_handle(pid, view, half).unwrap();
    let window = StudioWindow::from(("a player".to_string(), handle));
    let in_front = unsafe { GetForegroundWindow() };
    let shield = super::input_shield(&window).unwrap();
    assert!(shield_is_up());
    let sent = |send: &dyn Fn() -> anyhow::Result<()>| {
        send().unwrap();
        std::mem::take(&mut *SENT.lock_recover())
    };
    let at = |x: i32, y: i32| (y << 16 | x) as LPARAM;
    let to = at(60, 40);
    assert_eq!(
        sent(&|| super::post_mouse_move(&window, 30, 20)),
        [(WM_MOUSEMOVE, 0, to, false)]
    );
    for (right, down, message, held) in [
        (false, true, WM_LBUTTONDOWN, 1),
        (false, false, WM_LBUTTONUP, 0),
        (true, true, WM_RBUTTONDOWN, 2),
        (true, false, WM_RBUTTONUP, 0),
    ] {
        assert_eq!(
            sent(&|| super::post_mouse_button(&window, 30, 20, right, down)),
            [(message, held, to, false)]
        );
    }
    assert_eq!(
        sent(&|| super::post_mouse_click(&window, 30, 20, false, 0)),
        [
            (WM_MOUSEMOVE, 0, to, false),
            (WM_LBUTTONDOWN, 1, to, false),
            (WM_LBUTTONUP, 0, to, false)
        ]
    );
    let mut corner = POINT { x: 60, y: 40 };
    unsafe { ClientToScreen(studio.views[0] as HWND, &mut corner) };
    assert_eq!(
        sent(&|| super::post_mouse_scroll(&window, 30, 20, -2)),
        [(
            WM_MOUSEWHEEL,
            (-240i16 as u16 as usize) << 16,
            at(corner.x, corner.y),
            false
        )]
    );
    let [w, right] = ["W", "Right"].map(|key| super::resolve_key(key).unwrap());
    const LET_GO: LPARAM = 0b11 << 30;
    const ARROW: LPARAM = 1 << 24;
    let keys = sent(&|| super::post_key(&window, &w, 0));
    let keys = keys.into_iter().chain(sent(&|| {
        super::post_key_state(&window, &right, true)?;
        super::post_key_state(&window, &right, false)
    }));
    const SCANNED: LPARAM = 0xff << 16;
    let keys = keys.map(|(message, key, state, up)| (message, key, state & !SCANNED, up));
    assert_eq!(
        keys.collect::<Vec<_>>(),
        [
            (WM_KEYDOWN, 0x57, 1, true),
            (WM_KEYUP, 0x57, 1 | LET_GO, true),
            (WM_KEYDOWN, 0x27, 1 | ARROW, true),
            (WM_KEYUP, 0x27, 1 | ARROW | LET_GO, true)
        ]
    );
    let text = sent(&|| super::post_text(&window, "a\u{e9}"));
    assert_eq!(text, [(WM_CHAR, 0x61, 1, true), (WM_CHAR, 0xe9, 1, true)]);

    assert!(shield_is_up(), "it stays away after a click");
    drop(shield);
    assert!(!shield_is_up());
    assert_eq!(unsafe { GetForegroundWindow() }, in_front);
    unsafe { EnableWindow(studio.top as HWND, 0) };
    let told = super::post_mouse_move(&window, 1, 1)
        .unwrap_err()
        .to_string();
    assert_eq!(told, "Studio input is blocked by an open dialog");
}

#[test]
fn the_colors_of_a_probe_go_whatever_becomes_of_it() {
    let mut phases = Vec::new();
    let mut set = |phase: u8, _: &[u32]| {
        phases.push(phase);
        Ok(())
    };
    let seen = super::with_capture_probe(&mut set, |set| {
        set(0, &[])?;
        Ok(7)
    });
    assert_eq!(seen.unwrap(), 7);
    let missed = super::with_capture_probe(&mut set, |_| -> anyhow::Result<()> {
        anyhow::bail!("no view")
    });
    assert_eq!(missed.unwrap_err().to_string(), "no view");
    let broke = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_capture_probe(&mut set, |_| -> anyhow::Result<()> {
            std::panic::resume_unwind(Box::new(()))
        })
    }));
    assert!(broke.is_err());
    assert_eq!(phases, [0, 2, 2, 2]);

    let mut stays = |_: u8, _: &[u32]| anyhow::bail!("Studio is gone");
    let both = super::with_capture_probe(&mut stays, |_| -> anyhow::Result<()> {
        anyhow::bail!("no view")
    });
    assert_eq!(
        format!("{:#}", both.unwrap_err()),
        "Capture failed (no view); also failed to remove its viewport probe: Studio is gone"
    );
}
