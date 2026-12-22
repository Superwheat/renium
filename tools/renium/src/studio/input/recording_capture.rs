//! Reuse a top-down DIB for recording. Only documented client-window capture;
//! no desktop fallback, activation, window manipulation or Studio memory writes.
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    RestoreDC, SaveDC, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_HWNDPREV, GetAncestor, GetClientRect, GetParent, GetWindow,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
};

use super::{StudioWindow, ThreadDpiAwareness};
use crate::system::LockRecover;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, dc: HDC, flags: u32) -> i32;
}

const PW_CLIENTONLY: u32 = 1;

pub(crate) struct Capture {
    target: isize,
    root: isize,
    pid: u32,
    identity: String,
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
    length: usize,
    settled: Settled,
}

impl Capture {
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn in_background(&self) -> bool {
        let front = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(front, &mut owner) };
        owner != self.pid
    }

    pub(crate) fn new(window: &StudioWindow) -> Result<Self> {
        super::platform::verify_recording_target(&window.handle)?;
        let (pid, identity) = window
            .handle
            .recording_owner
            .clone()
            .context("Unverified recording owner")?;
        let target = window.handle.capture;
        let root = unsafe { GetAncestor(target as HWND, GA_ROOT) } as isize;
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(root as HWND, &mut owner) };
        ensure!(
            owner == pid,
            "The recording root no longer belongs to Studio"
        );
        let dc = unsafe {
            let source = GetDC(root as HWND);
            ensure!(!source.is_null(), "GetDC failed for capture target");
            let dc = CreateCompatibleDC(source);
            ReleaseDC(root as HWND, source);
            dc
        };
        ensure!(
            !dc.is_null(),
            "CreateCompatibleDC failed for capture target"
        );
        Ok(Self {
            target,
            root,
            pid,
            identity,
            dc,
            bitmap: null_mut(),
            original: null_mut(),
            bits: null_mut(),
            width: 0,
            height: 0,
            length: 0,
            settled: window.handle.settled.lock_recover().clone(),
        })
    }

    fn resize(&mut self, width: i32, height: i32) -> Result<()> {
        let length = frame_length(width, height)?;
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        ensure!(
            !bitmap.is_null(),
            "CreateDIBSection failed for capture target"
        );
        if bits.is_null() {
            unsafe { DeleteObject(bitmap as _) };
            anyhow::bail!("CreateDIBSection omitted the capture pixels");
        }
        let previous = unsafe { SelectObject(self.dc, bitmap as _) };
        if previous.is_null() || previous as isize == -1 {
            unsafe { DeleteObject(bitmap as _) };
            anyhow::bail!("SelectObject failed for capture target");
        }
        if self.original.is_null() {
            self.original = previous;
        } else {
            unsafe { DeleteObject(self.bitmap as _) };
        }
        self.bitmap = bitmap;
        self.bits = bits.cast();
        self.width = width;
        self.height = height;
        self.length = length;
        Ok(())
    }

    /// Native BGRA pixels of the verified target's client area, with odd
    /// sizes cropped to even ones. The owning window is captured and the
    /// viewport cropped from it: client-only PrintWindow on the viewport
    /// child itself returns stale pixels.
    pub(crate) fn next(&mut self, stop: &AtomicBool) -> Result<(u32, u32, Vec<u8>)> {
        ensure!(!stop.load(Ordering::Relaxed), "Recording stopped");
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(self.target as HWND, &mut owner) };
        ensure!(
            owner == self.pid
                && crate::app::update::process_start_identity(self.pid).as_ref()
                    == Some(&self.identity),
            "Studio recording owner ended"
        );
        unsafe { GetWindowThreadProcessId(self.root as HWND, &mut owner) };
        ensure!(
            owner == self.pid,
            "The recording root no longer belongs to Studio"
        );
        ensure!(
            unsafe { GetAncestor(self.target as HWND, GA_ROOT) } as isize == self.root
                && unsafe { IsIconic(self.root as HWND) } == 0,
            "Recording window changed or minimized"
        );
        let mut settled = self.settled.clone();
        let picture = settled.picture(self.target as HWND, &|| None, || self.print());
        self.settled = settled;
        picture
    }

    fn print(&mut self) -> Result<(u32, u32, Vec<u8>)> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetClientRect(self.root as HWND, &mut rect) } != 0,
            "GetClientRect failed for capture target"
        );
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if (width, height) != (self.width, self.height) {
            self.resize(width, height)?;
        }
        let saved = unsafe { SaveDC(self.dc) };
        ensure!(saved != 0, "Could not save the capture DC");
        let printed = unsafe { PrintWindow(self.root as HWND, self.dc, PW_CLIENTONLY) };
        let restored = unsafe { RestoreDC(self.dc, saved) };
        ensure!(
            printed != 0 && restored != 0,
            "PrintWindow rejected the recording target or changed its DC"
        );
        ensure!(unsafe { GdiFlush() } != 0, "GDI capture did not finish");
        let source = unsafe { std::slice::from_raw_parts(self.bits, self.length) };
        let (x, y, even_width, even_height) = self.region()?;
        let mut pixels = vec![0; frame_length(even_width, even_height)?];
        for (source, target) in source
            .chunks_exact(width as usize * 4)
            .skip(y)
            .take(even_height as usize)
            .zip(pixels.chunks_exact_mut(even_width as usize * 4))
        {
            target.copy_from_slice(&source[x * 4..(x + even_width as usize) * 4]);
        }
        Ok((even_width as u32, even_height as u32, pixels))
    }

    fn region(&self) -> Result<(usize, usize, i32, i32)> {
        if self.target == self.root {
            return Ok((0, 0, self.width & !1, self.height & !1));
        }
        let (x, y, width, height) = visible_region_in_root(
            self.target as HWND,
            self.root as HWND,
            self.width,
            self.height,
        )?;
        let (even_width, even_height) = (width & !1, height & !1);
        ensure!(
            even_width > 0 && even_height > 0,
            "Recording viewport is outside its window"
        );
        Ok((x, y, even_width, even_height))
    }
}

fn screen_client_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    let mut origin: POINT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0
        || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
    {
        return None;
    }
    Some((
        origin.x,
        origin.y,
        origin.x.checked_add(rect.right - rect.left)?,
        origin.y.checked_add(rect.bottom - rect.top)?,
    ))
}

pub(super) fn clip_rect_to_ancestors(
    target: (i32, i32, i32, i32),
    ancestors: &[(i32, i32, i32, i32)],
    root_origin: (i32, i32),
    root_size: (i32, i32),
) -> Result<(usize, usize, i32, i32)> {
    let (mut left, mut top, mut right, mut bottom) = target;
    for &(a_left, a_top, a_right, a_bottom) in ancestors {
        left = left.max(a_left);
        top = top.max(a_top);
        right = right.min(a_right);
        bottom = bottom.min(a_bottom);
    }
    let x = left
        .checked_sub(root_origin.0)
        .context("Viewport is outside its window")?;
    let y = top
        .checked_sub(root_origin.1)
        .context("Viewport is outside its window")?;
    let width = right
        .checked_sub(left)
        .context("Recording viewport is outside its window")?;
    let height = bottom
        .checked_sub(top)
        .context("Recording viewport is outside its window")?;
    ensure!(
        x >= 0
            && y >= 0
            && x < root_size.0
            && y < root_size.1
            && width > 0
            && height > 0
            && width <= root_size.0 - x
            && height <= root_size.1 - y,
        "Recording viewport is outside its window"
    );
    Ok((x as usize, y as usize, width, height))
}

pub(super) fn visible_region_in_root(
    target: HWND,
    root: HWND,
    root_width: i32,
    root_height: i32,
) -> Result<(usize, usize, i32, i32)> {
    let target_rect =
        screen_client_rect(target).context("Could not locate the recording viewport")?;
    let root_rect = screen_client_rect(root).context("Could not locate the recording viewport")?;
    let mut ancestors = Vec::new();
    let mut current = unsafe { GetParent(target) };
    for _ in 0..64 {
        if current.is_null() {
            break;
        }
        if let Some(rect) = screen_client_rect(current) {
            ancestors.push(rect);
        }
        if current == root {
            break;
        }
        current = unsafe { GetParent(current) };
    }
    ancestors.push(root_rect);
    clip_rect_to_ancestors(
        target_rect,
        &ancestors,
        (root_rect.0, root_rect.1),
        (root_width, root_height),
    )
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    root: (i32, i32),
    view: (i32, i32),
    shown: (usize, usize, i32, i32),
}

/// Where `target` stands in its window, or None while a panel lies over it.
fn layout(target: HWND) -> Option<Layout> {
    let root = unsafe { GetAncestor(target, GA_ROOT) };
    let (left, top, right, bottom) = screen_client_rect(target)?;
    let frame = screen_client_rect(root)?;
    let size = (frame.2 - frame.0, frame.3 - frame.1);
    let shown = visible_region_in_root(target, root, size.0, size.1).ok()?;
    let (x, y) = (frame.0 + shown.0 as i32, frame.1 + shown.1 as i32);
    let mut branch = target;
    while !branch.is_null() && branch != root {
        let mut above = unsafe { GetWindow(branch, GW_HWNDPREV) };
        while !above.is_null() {
            if unsafe { IsWindowVisible(above) } != 0
                && let Some((l, t, r, b)) = screen_client_rect(above)
                && l < x + shown.2
                && r > x
                && t < y + shown.3
                && b > y
            {
                return None;
            }
            above = unsafe { GetWindow(above, GW_HWNDPREV) };
        }
        branch = unsafe { GetParent(branch) };
    }
    Some(Layout {
        root: size,
        view: (right - left, bottom - top),
        shown,
    })
}

/// Runs `work` and says whether `target` stood in `expected` all the while: a
/// panel that opens and closes again leaves its picture in the view.
fn while_standing<T>(target: HWND, expected: Layout, work: impl FnOnce() -> T) -> (T, bool) {
    let window = target as isize;
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let _dpi = ThreadDpiAwareness::per_monitor_v2();
            loop {
                let last = done.load(Ordering::Acquire);
                if layout(window as HWND) != Some(expected) {
                    return false;
                }
                if last {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let result = work();
        done.store(true, Ordering::Release);
        (result, watch.join().unwrap_or(false))
    })
}

/// How long a layout has to stand before its picture is trusted: where the
/// engine draws at another size than its window has, as for an emulated
/// device, and where the engine was not asked.
const STANDS_DRAWN: Duration = Duration::from_millis(150);
const STANDS_UNASKED: Duration = Duration::from_millis(500);

/// The layout the last picture of a window was taken in. Windows keeps a
/// moved panel's old picture inside the view until the engine draws over it,
/// and lets no panel paint there once the view has its place. So a layout is
/// photographed after the engine drew whole frames in it, while it stands.
#[derive(Clone)]
pub(super) struct Settled {
    layout: Option<Layout>,
    since: Instant,
    drawn: bool,
}

impl Settled {
    pub(super) fn new() -> Self {
        Self {
            layout: None,
            since: Instant::now(),
            drawn: false,
        }
    }

    pub(super) fn picture<T>(
        &mut self,
        target: HWND,
        drawn_size: super::DrawnSize<'_>,
        mut take: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let started = Instant::now();
        while unsafe { IsWindow(target) } != 0 {
            let now = layout(target);
            if now != self.layout {
                *self = Self {
                    layout: now,
                    ..Self::new()
                };
            }
            if let Some(now) = now {
                let (taken, stood) = while_standing(target, now, || {
                    self.drawn = self.drawn || self.is_drawn(now, drawn_size);
                    self.drawn.then(&mut take)
                });
                match taken {
                    Some(taken) if stood => return taken,
                    _ if !stood => *self = Self::new(),
                    _ => {}
                }
            }
            ensure!(
                started.elapsed() < Duration::from_secs(3),
                "Studio's panels kept moving or lay over the viewport while it was captured"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        take()
    }

    fn is_drawn(&self, now: Layout, drawn_size: super::DrawnSize<'_>) -> bool {
        now.view == now.root
            || match drawn_size() {
                Some((width, height)) => {
                    super::platform::matches_scaled_viewport(now.view.0, now.view.1, width, height)
                        || self.since.elapsed() >= STANDS_DRAWN
                }
                None => self.since.elapsed() >= STANDS_UNASKED,
            }
    }
}

fn frame_length(width: i32, height: i32) -> Result<usize> {
    ensure!(width > 0 && height > 0, "Capture target has no client area");
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .context("Capture frame is too large")
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            if !self.original.is_null() {
                SelectObject(self.dc, self.original);
            }
            DeleteDC(self.dc);
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap as _);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::{BITMAP, GetObjectW};

    #[test]
    fn a_resized_capture_frees_the_bitmap_it_replaces_and_drop_frees_the_rest() {
        let live = |bitmap: HBITMAP| {
            let mut described: BITMAP = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<BITMAP>() as i32;
            unsafe { GetObjectW(bitmap as _, size, (&raw mut described).cast()) != 0 }
        };
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        assert!(!dc.is_null());
        let mut capture = Capture {
            target: 0,
            root: 0,
            pid: 0,
            identity: String::new(),
            dc,
            bitmap: null_mut(),
            original: null_mut(),
            bits: null_mut(),
            width: 0,
            height: 0,
            length: 0,
            settled: Settled::new(),
        };
        for (width, height) in [(64, 32), (97, 65), (128, 128), (64, 32)] {
            let replaced = capture.bitmap;
            capture.resize(width, height).unwrap();
            assert!(!capture.bits.is_null());
            assert!(live(capture.bitmap));
            assert!(replaced.is_null() || !live(replaced));
        }
        let bitmap = capture.bitmap;
        assert!(capture.resize(0, 32).is_err());
        assert_eq!(capture.bitmap, bitmap);
        assert!(live(bitmap));
        assert!(capture.next(&AtomicBool::new(true)).is_err());
        assert!(capture.next(&AtomicBool::new(false)).is_err());
        assert!(live(bitmap));
        drop(capture);
        assert!(!live(bitmap));
        assert_eq!(unsafe { SaveDC(dc) }, 0, "the capture's DC is deleted");
    }

    #[test]
    fn a_panel_that_opens_during_a_capture_is_never_in_the_picture() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, MoveWindow, SW_HIDE, SW_SHOWNA, ShowWindow, WS_CHILD,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        };
        let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
        let window = |parent: HWND, style: u32, x: i32, y: i32, height: i32| {
            let handle = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    std::ptr::null(),
                    style,
                    x,
                    y,
                    400,
                    height,
                    parent,
                    null_mut(),
                    null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!handle.is_null());
            handle
        };
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let root = window(null_mut(), WS_POPUP | WS_VISIBLE, -30000, -30000, 300);
        let panel = window(root, WS_CHILD, 0, 150, 150);
        let view = window(root, WS_CHILD | WS_VISIBLE, 0, 0, 300);
        let height = || layout(view).map(|now| now.view.1);
        assert_eq!(height(), Some(300));

        let engine = std::cell::Cell::new(300);
        let mut settled = Settled::new();
        let mut pictures = Vec::new();
        let taken = settled
            .picture(
                view,
                &|| {
                    let drawn = engine.get();
                    engine.set(height().unwrap());
                    Some((400, drawn))
                },
                || {
                    if pictures.is_empty() {
                        unsafe { ShowWindow(panel, SW_SHOWNA) };
                        unsafe { MoveWindow(view, 0, 0, 400, 150, 0) };
                    }
                    pictures.push((engine.get(), height()));
                    Ok(pictures.len())
                },
            )
            .unwrap();
        assert_eq!(pictures, [(300, Some(150)), (150, Some(150))]);
        assert_eq!(taken, 2);

        unsafe { MoveWindow(view, 0, 0, 400, 200, 0) };
        assert_eq!(height(), None);
        assert!(
            settled
                .picture(view, &|| Some((400, 200)), || Ok(()))
                .is_err()
        );
        unsafe { ShowWindow(panel, SW_HIDE) };
        let started = Instant::now();
        assert!(settled.picture(view, &|| None, || Ok(())).is_ok());
        assert!(started.elapsed() >= STANDS_UNASKED);

        let flips = std::cell::Cell::new(0);
        let flipped = Settled::new().picture(
            view,
            &|| {
                if flips.get() < 2 {
                    unsafe { MoveWindow(view, 0, 0, 400, 100, 0) };
                    std::thread::sleep(Duration::from_millis(30));
                    unsafe { MoveWindow(view, 0, 0, 400, 200, 0) };
                    flips.set(flips.get() + 1);
                }
                Some((400, 200))
            },
            || Ok(flips.get()),
        );
        assert_eq!(flipped.unwrap(), 2);
        unsafe { DestroyWindow(root) };
    }

    #[test]
    fn viewport_region_clips_to_scroll_area_ancestors_without_overflowing_root() {
        let root_origin = (0, 29);
        let root_size = (2560, 1351);
        let root_rect = (0, 29, 2560, 1380);
        let scroll_viewport = (4, 187, 2194, 1115);

        let fit = clip_rect_to_ancestors(
            (288, 206, 1909, 1119),
            &[scroll_viewport, root_rect],
            root_origin,
            root_size,
        )
        .unwrap();
        assert_eq!(fit, (288, 177, 1621, 909));

        let actual_overflow = clip_rect_to_ancestors(
            (23, 206, 2423, 1556),
            &[(4, 187, 2442, 1575), scroll_viewport, root_rect],
            root_origin,
            root_size,
        )
        .unwrap();
        assert_eq!(actual_overflow, (23, 177, 2171, 909));

        let scrolled = clip_rect_to_ancestors(
            (-100, 80, 2300, 1430),
            &[scroll_viewport, root_rect],
            root_origin,
            root_size,
        )
        .unwrap();
        assert_eq!(scrolled, (4, 158, 2190, 928));

        assert!(
            clip_rect_to_ancestors(
                (2300, 1200, 2500, 1350),
                &[scroll_viewport, root_rect],
                root_origin,
                root_size,
            )
            .is_err()
        );
    }
}
