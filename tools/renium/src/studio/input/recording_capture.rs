//! Where the view stands among the windows of Studio, and its quick picture:
//! only documented client-window capture into one kept bitmap, no desktop
//! fallback, activation, window manipulation or Studio memory writes.
use std::ptr::null_mut;

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    DCX_CACHE, DCX_CLIPSIBLINGS, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetClipBox,
    GetDCEx, HBITMAP, HDC, HGDIOBJ, ReleaseDC, RestoreDC, SIMPLEREGION, SaveDC, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_HWNDPREV, GetAncestor, GetClientRect, GetParent, GetPropW, GetWindow,
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
};

use super::ThreadDpiAwareness;
use super::view::{Frame, Pixels, Place};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn PrintWindow(hwnd: HWND, dc: HDC, flags: u32) -> i32;
}

const PW_CLIENTONLY: u32 = 1;

pub(crate) struct Paper {
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
    length: usize,
}

impl Paper {
    pub(super) fn new(_: u32) -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        ensure!(
            !dc.is_null(),
            "CreateCompatibleDC failed for capture target"
        );
        Ok(Self {
            dc,
            bitmap: null_mut(),
            original: null_mut(),
            bits: null_mut(),
            width: 0,
            height: 0,
            length: 0,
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

    /// The window is captured and the view cut out of it: client-only
    /// PrintWindow on the view itself returns stale pixels.
    pub(super) fn draw(&mut self, place: &Place) -> Result<Pixels> {
        let _dpi = ThreadDpiAwareness::per_monitor_v2();
        let root = place.window as isize as HWND;
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetClientRect(root, &mut rect) } != 0,
            "GetClientRect failed for capture target"
        );
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if (width, height) != (self.width, self.height) {
            self.resize(width, height)?;
        }
        let saved = unsafe { SaveDC(self.dc) };
        ensure!(saved != 0, "Could not save the capture DC");
        let printed = unsafe { PrintWindow(root, self.dc, PW_CLIENTONLY) };
        let restored = unsafe { RestoreDC(self.dc, saved) };
        ensure!(
            printed != 0 && restored != 0,
            "PrintWindow rejected the recording target or changed its DC"
        );
        ensure!(unsafe { GdiFlush() } != 0, "GDI capture did not finish");
        let (left, top, across, down) = place.shown;
        ensure!(
            left >= 0 && top >= 0 && left + across <= width && top + down <= height,
            "Recording viewport is outside its window"
        );
        let source = unsafe { std::slice::from_raw_parts(self.bits, self.length) };
        let mut pixels = Vec::with_capacity(frame_length(across, down)?);
        for row in source
            .chunks_exact(width as usize * 4)
            .skip(top as usize)
            .take(down as usize)
        {
            pixels.extend_from_slice(&row[left as usize * 4..][..across as usize * 4]);
        }
        Ok((across as u32, down as u32, pixels))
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

/// Where the window `view` of this process shows a view, or None while it is
/// hidden or a panel lies over it.
pub(super) fn place_of(pid: u32, view: i64) -> Result<Option<Place>> {
    let _dpi = ThreadDpiAwareness::per_monitor_v2();
    let target = view as isize as HWND;
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(target, &mut owner) };
    Ok((owner == pid && unsafe { IsWindowVisible(target) } != 0)
        .then(|| standing(target))
        .flatten())
}

fn standing(target: HWND) -> Option<Place> {
    let root = unsafe { GetAncestor(target, GA_ROOT) };
    let (left, top, right, bottom) = screen_client_rect(target)?;
    let frame = screen_client_rect(root)?;
    let (inside_x, inside_y, width, mut height) =
        visible_region_in_root(target, root, frame.2 - frame.0, frame.3 - frame.1).ok()?;
    let (inside_x, inside_y) = (inside_x as i32, inside_y as i32);
    let (x, mut y) = (frame.0 + inside_x, frame.1 + inside_y);
    let scale = scale(target);
    let edge = Place::edge(scale);
    let mut branch = target;
    while !branch.is_null() && branch != root {
        let mut above = unsafe { GetWindow(branch, GW_HWNDPREV) };
        while !above.is_null() {
            if unsafe { IsWindowVisible(above) } != 0
                && let Some((l, t, r, b)) = screen_client_rect(above)
                && l < x + width
                && r > x
                && t < y + height
                && b > y
            {
                // The buttons that close a test's window reach into its view.
                if t > y || b - y > edge {
                    return None;
                }
                (y, height) = (b, height - (b - y));
            }
            above = unsafe { GetWindow(above, GW_HWNDPREV) };
        }
        branch = unsafe { GetParent(branch) };
    }
    Some(Place {
        view: target as i64,
        window: root as i64,
        size: (right - left, bottom - top),
        scale,
        shown: (inside_x, y - frame.1, width, height),
    })
}

pub(super) fn scale(window: HWND) -> f64 {
    f64::from(unsafe { GetDpiForWindow(window) }) / 96.0
}

/// The same as `place_of`, in the window that the desktop around Wine
/// knows. Wine asks its server about every window around a view, which
/// takes longer than a frame of a recording, but only once about the
/// region the view draws in, which leaves out what lies over it.
pub(crate) fn on_desktop(pid: u32, view: i64) -> Result<Option<(Place, Frame)>> {
    let _dpi = ThreadDpiAwareness::per_monitor_v2();
    let target = view as isize as HWND;
    let mut owner = 0;
    let mut region: RECT = unsafe { std::mem::zeroed() };
    let mut framed: RECT = unsafe { std::mem::zeroed() };
    let (root, kind, known_as) = unsafe {
        GetWindowThreadProcessId(target, &mut owner);
        let dc = GetDCEx(target, null_mut(), DCX_CACHE | DCX_CLIPSIBLINGS);
        let kind = GetClipBox(dc, &mut region);
        ReleaseDC(target, dc);
        let root = GetAncestor(target, GA_ROOT);
        GetWindowRect(root, &mut framed);
        let known_as = windows_sys::core::w!("__wine_x11_whole_window");
        (root, kind, GetPropW(root, known_as))
    };
    if owner != pid || kind != SIMPLEREGION {
        return Ok(None);
    }
    let place = screen_client_rect(target).zip(screen_client_rect(root));
    Ok(place.map(|((left, top, right, bottom), (x, y, ..))| {
        let place = Place {
            view,
            window: known_as as i64,
            size: (right - left, bottom - top),
            scale: scale(target),
            shown: (
                left - x + region.left,
                top - y + region.top,
                region.right - region.left,
                region.bottom - region.top,
            ),
        };
        let size = (framed.right - framed.left, framed.bottom - framed.top);
        (place, [(x - framed.left, y - framed.top), size])
    }))
}

fn frame_length(width: i32, height: i32) -> Result<usize> {
    ensure!(width > 0 && height > 0, "Capture target has no client area");
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .context("Capture frame is too large")
}

impl Drop for Paper {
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
        let mut capture = Paper::new(0).unwrap();
        let dc = capture.dc;
        for (width, height) in [(64, 32), (97, 65), (128, 128), (64, 32)] {
            let replaced = capture.bitmap;
            capture.resize(width, height).unwrap();
            assert!(!capture.bits.is_null());
            assert!(live(capture.bitmap));
            assert!(replaced.is_null() || !live(replaced));
            let size = (capture.width, capture.height, capture.length as i32);
            assert_eq!(size, (width, height, width * height * 4));
        }
        let bitmap = capture.bitmap;
        assert!(capture.resize(0, 32).is_err());
        assert_eq!(capture.bitmap, bitmap);
        assert!(live(bitmap));
        drop(capture);
        assert!(!live(bitmap));
        assert_eq!(unsafe { SaveDC(dc) }, 0, "the capture's DC is deleted");
    }

    #[test]
    fn a_window_without_an_area_has_no_picture() {
        assert_eq!(frame_length(64, 32).unwrap(), 64 * 32 * 4);
        for (width, height) in [(0, 32), (64, 0), (-64, -32)] {
            assert!(frame_length(width, height).is_err());
        }
        let window = (0, 0, 800, 600);
        for view in [(100, 100, 100, 200), (100, 100, 200, 100)] {
            assert!(clip_rect_to_ancestors(view, &[window], (0, 0), (800, 600)).is_err());
        }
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
