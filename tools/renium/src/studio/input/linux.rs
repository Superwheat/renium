//! Pictures of a Studio window as the X server keeps it, also of one that
//! stands behind others.
use super::StudioWindow;
pub(super) use crate::studio::native::serializer::{
    enlarge_small_view, restore_minimized, studio_window_title,
};
use crate::system::LockRecover;
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
    ImageFormat, MapState, PropMode, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub struct WindowHandle {
    pub(super) pid: u32,
    shown: Box<Shown>,
}

/// A Studio window and the part of it that is the 3D view, with Roblox's own
/// interface. Wine gives the view no X window of its own.
struct Shown {
    x: RustConnection,
    window: Window,
    view: Area,
}

#[derive(Clone, Debug, PartialEq)]
struct Area {
    across: Range<usize>,
    down: Range<usize>,
}

struct Picture {
    width: usize,
    pixels: Vec<u8>,
}

fn connect() -> Result<(RustConnection, usize)> {
    x11rb::connect(None).context(
        "Studio needs the desktop of this computer, and Renium cannot reach it. Log in to it, run `rbx dm stop` in a terminal there, then retry",
    )
}

pub fn preflight_capture_access() -> Result<()> {
    connect().map(drop)
}

/// The view of the Studio `pid`, found by what changes in its window while
/// `set_probe_phase` tints the view. `drawn` is the size the view has inside.
pub fn verified_studio_window_for_pid<F>(
    pid: u32,
    drawn: (i32, i32),
    set_probe_phase: &mut F,
) -> Result<StudioWindow>
where
    F: FnMut(u8, &[u32]) -> Result<()>,
{
    type Known = BTreeMap<Window, ((i32, i32), Area, Vec<u8>, Option<RustConnection>)>;
    static KNOWN: Mutex<Known> = Mutex::new(BTreeMap::new());
    let (x, screen) = connect()?;
    let window = window_of(&x, x.setup().roots[screen].root, pid)?;
    let now = picture(&x, window, None)?;
    let known = (KNOWN.lock_recover().get(&window))
        .filter(|(size, view, edge, _)| *size == drawn && now.around(view) == *edge)
        .map(|(_, view, ..)| view.clone());
    let view = match known {
        Some(view) => view,
        None => {
            let kept = keep_covered(&x, screen, window)?;
            let (view, edge) = super::with_capture_probe(set_probe_phase, |set_probe_phase| {
                find_view(|| picture(&x, window, None), drawn, set_probe_phase)
            })?;
            let stands = |window| Some(x.get_window_attributes(window).ok()?.reply().is_ok());
            let mut known = KNOWN.lock_recover();
            known.retain(|window, _| stands(*window) == Some(true));
            known.insert(window, (drawn, view.clone(), edge, kept));
            view
        }
    };
    let shown = Box::new(Shown { x, window, view });
    Ok((format!("Studio PID {pid}"), WindowHandle { pid, shown }).into())
}

/// Without a compositor the X server has no pixels of what other windows cover,
/// unless a client asks for them, for as long as it stays connected.
fn keep_covered(
    x: &RustConnection,
    screen: usize,
    window: Window,
) -> Result<Option<RustConnection>> {
    let compositor = format!("_NET_WM_CM_S{screen}");
    let compositor = x.intern_atom(false, compositor.as_bytes())?.reply()?.atom;
    if x.get_selection_owner(compositor)?.reply()?.owner != 0 {
        return Ok(None);
    }
    let (keeper, _) = connect()?;
    keeper.composite_query_version(0, 4)?.reply()?;
    (keeper.composite_redirect_window(window, Redirect::AUTOMATIC)?).check()?;
    Ok(Some(keeper))
}

/// The windows of a process on the desktop. Wine tells its windows the process
/// number it has inside Vinegar's sandbox; the X server knows the one outside.
fn windows_of(x: &RustConnection, root: Window, pid: u32) -> Result<Vec<Window>> {
    let every = ClientIdSpec {
        client: 0,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let clients = x.res_query_client_ids(&[every])?.reply()?.ids;
    let client = !x.setup().resource_id_mask;
    let own = (clients.iter().filter(|known| known.value == [pid]))
        .map(|known| known.spec.client & client)
        .collect::<HashSet<_>>();
    let mut windows = listed(x, root)?;
    windows.retain(|window| own.contains(&(window & client)));
    Ok(windows)
}

/// The windows on the desktop.
fn listed(x: &RustConnection, root: Window) -> Result<Vec<Window>> {
    let list = x.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
    let list = (x.get_property(false, root, list, AtomEnum::WINDOW, 0, u32::MAX)?).reply()?;
    Ok(list.value32().into_iter().flatten().collect())
}

/// Puts the next window that `program`, which runs in Wine, opens behind all
/// others.
pub fn open_behind(program: &'static str) -> Result<()> {
    let (x, screen) = connect()?;
    let root = x.setup().roots[screen].root;
    let changes = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    x.change_window_attributes(root, &changes)?.check()?;
    let before = listed(&x, root)?;
    std::thread::spawn(move || {
        loop {
            for window in listed(&x, root)? {
                // Wine names the class of a window after its program.
                let class =
                    x.get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?;
                let is_new = !before.contains(&window);
                if is_new && class.reply()?.value.starts_with(program.as_bytes()) {
                    put_behind(&x, root, window)?;
                    return anyhow::Ok(x.flush()?);
                }
            }
            x.wait_for_event()?;
        }
    });
    Ok(())
}

/// Asks the desktop as a taskbar does. KDE lets a program move its window only
/// between its own.
fn put_behind(x: &RustConnection, root: Window, window: Window) -> Result<()> {
    const FROM_TOOL: u32 = 2;
    let restack = x.intern_atom(false, b"_NET_RESTACK_WINDOW")?.reply()?.atom;
    let below = [FROM_TOOL, 0, StackMode::BELOW.into(), 0, 0];
    let event = ClientMessageEvent::new(32, window, restack, below);
    let to = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    x.send_event(false, root, to, event)?;
    Ok(())
}

/// Studio draws no world while it is minimized. Its window comes back behind
/// all others and without the focus. Until Wine draws in it, the X server
/// leaves there what other windows show, or the color it is told. Whoever needs
/// the window itself says when the desktop cannot be reached.
pub fn bring_back(pid: u32) -> Result<()> {
    const NORMAL: u32 = 1;
    const ICONIC: u32 = 3;
    const UNDRAWN: [u8; 4] = [3, 2, 1, 0];
    let Ok((x, screen)) = connect() else {
        return Ok(());
    };
    let atom = |name: &[u8]| anyhow::Ok(x.intern_atom(false, name)?.reply()?.atom);
    let (state, hints) = (atom(b"WM_STATE")?, atom(b"WM_HINTS")?);
    let (protocols, takes_focus) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_TAKE_FOCUS")?);
    let read = |window: Window, name: u32| {
        let property = x.get_property(false, window, name, AtomEnum::ANY, 0, 64)?;
        let property = property.reply()?;
        anyhow::Ok(property.value32().into_iter().flatten().collect::<Vec<_>>())
    };
    let root = x.setup().roots[screen].root;
    for window in windows_of(&x, root, pid)? {
        if read(window, state)?.first() != Some(&ICONIC) {
            continue;
        }
        // Wine says in the hints when it has minimized or restored a window.
        // To the desktop a restored one is new. It is next in line when the user
        // closes the window in front, unless it takes no focus as it appears.
        let within = |ready: &dyn Fn() -> Result<bool>| {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(2) && !ready().unwrap_or(false) {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let says = |wanted| Ok(read(window, hints)?.get(2) == Some(&wanted));
        within(&|| says(ICONIC));
        let own = read(window, protocols)?;
        let mut quiet = own.clone();
        quiet.retain(|protocol| *protocol != takes_focus);
        let speaks = |list: &[u32]| {
            x.change_property32(PropMode::REPLACE, window, protocols, AtomEnum::ATOM, list)?;
            anyhow::Ok(x.sync()?)
        };
        let colored = ChangeWindowAttributesAux::new();
        let color = colored.background_pixel(u32::from_le_bytes(UNDRAWN));
        x.change_window_attributes(window, &color)?;
        speaks(&quiet)?;
        let ready = || {
            let picture = drawn(&x, window, &whole(&x, window)?)?;
            let undrawn = picture.pixels.as_chunks::<4>().0.contains(&UNDRAWN);
            Ok(!undrawn && says(NORMAL)?)
        };
        let restored = restore_minimized(pid).and_then(|()| {
            put_behind(&x, root, window)?;
            within(&ready);
            Ok(())
        });
        let uncolored = colored.background_pixmap(x11rb::NONE);
        x.change_window_attributes(window, &uncolored)?;
        speaks(&own)?;
        restored.context("Studio is minimized, and its window could not be brought back")?;
    }
    Ok(())
}

/// The largest window of a process that has a picture.
fn window_of(x: &RustConnection, root: Window, pid: u32) -> Result<Window> {
    let mut largest = None;
    for window in windows_of(x, root, pid)? {
        if x.get_window_attributes(window)?.reply()?.map_state != MapState::VIEWABLE {
            continue;
        }
        let size = x.get_geometry(window)?.reply()?;
        largest = largest.max(Some((
            u32::from(size.width) * u32::from(size.height),
            window,
        )));
    }
    let (_, window) = largest.with_context(|| {
        format!("The window of Studio (pid {pid}) is on another virtual desktop, where it has no picture")
    })?;
    Ok(window)
}

fn picture(x: &RustConnection, window: Window, area: Option<&Area>) -> Result<Picture> {
    let area = match area {
        Some(area) => area.clone(),
        None => whole(x, window)?,
    };
    let mut taken = drawn(x, window, &area)?;
    for pixel in taken.pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Ok(taken)
}

/// The pixels as the X server has them: blue, green, red and one without a
/// meaning.
fn drawn(x: &RustConnection, window: Window, area: &Area) -> Result<Picture> {
    let size = area.across.len() * area.down.len() * 4;
    let shared = x.generate_id()?;
    let memory = (x.shm_create_segment(shared, size as u32, false)?.reply())
        .context("The X11 desktop shares no memory, which pictures need (MIT-SHM)")?;
    let taken = (x.shm_get_image(
        window,
        area.across.start as i16,
        area.down.start as i16,
        area.across.len() as u16,
        area.down.len() as u16,
        !0,
        ImageFormat::Z_PIXMAP.into(),
        shared,
        0,
    )?)
    .reply()
    .ok()
    .context("Studio's window has no picture now: it closed, changed its size or went to another virtual desktop")?;
    x.shm_detach(shared)?;
    ensure!(
        taken.size as usize == size,
        "Pictures need a desktop with 24 bits of color"
    );
    let mut pixels = Vec::with_capacity(size);
    File::from(memory.shm_fd)
        .take(size as u64)
        .read_to_end(&mut pixels)?;
    Ok(Picture {
        width: area.across.len(),
        pixels,
    })
}

fn find_view(
    look: impl Fn() -> Result<Picture>,
    drawn: (i32, i32),
    set_probe_phase: &mut impl FnMut(u8, &[u32]) -> Result<()>,
) -> Result<(Area, Vec<u8>)> {
    let mut tints = [0x10_1010, 0xf0_f0f0];
    let mut part = None;
    set_probe_phase(0, &[tints[0]; 16])?;
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(60));
        let before = look()?;
        tints.reverse();
        set_probe_phase(1, &[tints[0]; 16])?;
        let deadline = Instant::now() + Duration::from_millis(750);
        let mut changed = None;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            let now = look()?;
            match before.changed(&now) {
                Some(view) if view.has_the_shape_of(drawn) => {
                    let edge = now.around(&view);
                    return Ok((view, edge));
                }
                other => changed = other,
            }
        }
        if changed.is_some() && changed == part {
            bail!(
                "Studio's window shows only a part of the screen; `rbx dev set DEVICE --scaling fit` shows all of a device"
            );
        }
        part = changed;
    }
    bail!("Studio's window does not show the 3D view: another tab, such as a script, is in front")
}

impl Area {
    fn has_the_shape_of(&self, drawn: (i32, i32)) -> bool {
        let scale = |pixels: &Range<usize>, drawn: i32| pixels.len() as f64 / f64::from(drawn);
        let shape = scale(&self.across, drawn.0) / scale(&self.down, drawn.1);
        (shape - 1.).abs() < 0.02
    }
}

impl Picture {
    /// What changed as a whole. The notch and the corners of a phone cover most
    /// of its outermost columns.
    fn changed(&self, now: &Self) -> Option<Area> {
        let mut across = vec![0; self.width];
        let mut down = vec![0; self.pixels.len() / 4 / self.width];
        let pixels = self.pixels.chunks_exact(4).zip(now.pixels.chunks_exact(4));
        for (at, (before, now)) in pixels.enumerate() {
            if before != now {
                across[at % self.width] += 1;
                *down.get_mut(at / self.width)? += 1;
            }
        }
        let whole = |changed: &[usize]| {
            let most = changed.iter().max().copied().filter(|most| *most > 0)?;
            let full = |count: &usize| *count * 4 > most;
            Some(changed.iter().position(full)?..changed.iter().rposition(full)? + 1)
        };
        Some(Area {
            across: whole(&across)?,
            down: whole(&down)?,
        })
    }

    /// The pixels next to an area, which change when the view moves or when
    /// something else stands there.
    fn around(&self, area: &Area) -> Vec<u8> {
        let row = |y: usize| {
            let start = (y * self.width + area.across.start) * 4;
            self.pixels.get(start..start + area.across.len() * 4)
        };
        let sides = [area.across.start.checked_sub(1), Some(area.across.end)];
        let side = |x: usize| {
            (area.down.clone())
                .filter(move |_| x < self.width)
                .filter_map(move |y| self.pixels.get((y * self.width + x) * 4..)?.get(..4))
        };
        let ends = [area.down.start.checked_sub(1), Some(area.down.end)];
        (ends.into_iter().flatten().filter_map(row))
            .chain(sides.into_iter().flatten().flat_map(side))
            .flatten()
            .copied()
            .collect()
    }
}

/// The whole Studio window.
pub fn studio_recording_window(pid: u32) -> Result<StudioWindow> {
    bring_back(pid)?;
    let (x, screen) = connect()?;
    let window = window_of(&x, x.setup().roots[screen].root, pid)?;
    let view = whole(&x, window)?;
    let shown = Box::new(Shown { x, window, view });
    Ok((format!("Studio PID {pid}"), WindowHandle { pid, shown }).into())
}

fn whole(x: &RustConnection, window: Window) -> Result<Area> {
    let size = x.get_geometry(window)?.reply()?;
    Ok(Area {
        across: 0..size.width.into(),
        down: 0..size.height.into(),
    })
}

/// The frames of a recording. What it shows keeps its distance to the right
/// and lower side when the window changes its size.
pub(crate) struct Capture<'a> {
    pid: u32,
    shown: &'a Shown,
    beside: (usize, usize),
}

impl<'a> Capture<'a> {
    pub(crate) fn new(window: &'a StudioWindow) -> Result<Self> {
        let WindowHandle { pid, shown } = window.handle()?;
        let size = whole(&shown.x, shown.window)?;
        Ok(Self {
            pid: *pid,
            shown,
            beside: (
                size.across.end.saturating_sub(shown.view.across.end),
                size.down.end.saturating_sub(shown.view.down.end),
            ),
        })
    }

    pub(crate) fn next(&mut self, _stop: &AtomicBool) -> Result<(u32, u32, Vec<u8>)> {
        self.look().inspect_err(|_| drop(bring_back(self.pid)))
    }

    fn look(&self) -> Result<(u32, u32, Vec<u8>)> {
        let mut area = whole(&self.shown.x, self.shown.window)?;
        area.across = self.shown.view.across.start..area.across.end - self.beside.0;
        area.down = self.shown.view.down.start..area.down.end - self.beside.1;
        let taken = drawn(&self.shown.x, self.shown.window, &area)?;
        Ok((taken.width as u32, area.down.len() as u32, taken.pixels))
    }
}

pub fn capture_window_rgba(
    handle: &WindowHandle,
    drawn_size: super::DrawnSize<'_>,
) -> Result<(u32, u32, Vec<u8>)> {
    let shown = &handle.shown;
    drawn_size();
    let taken = picture(&shown.x, shown.window, Some(&shown.view))?;
    let height = shown.view.down.len();
    Ok((taken.width as u32, height as u32, taken.pixels))
}

pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
    std::thread::spawn(move || crate::studio::native::serializer::watch_auto_recovery_dialog(pid));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(tint: u8, clock: u8) -> Picture {
        let mut pixels = vec![50; 40 * 30 * 4];
        for y in 6..16 {
            for x in 8..28 {
                pixels[(y * 40 + x) * 4] = tint;
            }
        }
        for x in 30..35 {
            pixels[(2 * 40 + x) * 4] = clock;
        }
        Picture { width: 40, pixels }
    }

    #[test]
    fn the_view_is_what_a_tint_changes_as_a_whole() {
        let view = Area {
            across: 8..28,
            down: 6..16,
        };
        assert_eq!(window(1, 1).changed(&window(5, 9)), Some(view.clone()));
        assert_eq!(window(1, 1).changed(&window(1, 1)), None);
        assert!(view.has_the_shape_of((20, 10)));
        assert!(view.has_the_shape_of((40, 20)), "drawn at half size");
        assert!(!view.has_the_shape_of((20, 20)));

        let phone = |tint| {
            let mut phone = window(tint, 1);
            for y in 7..14 {
                phone.pixels[(y * 40 + 8) * 4] = 0;
            }
            phone
        };
        let notched = phone(1).changed(&phone(5));
        assert_eq!(notched, Some(view.clone()), "a phone with a notch");

        let edge = window(1, 1).around(&view);
        assert_eq!(edge.len(), (2 * 20 + 2 * 10) * 4);
        assert_eq!(edge, window(5, 9).around(&view));
        let moved = Area {
            across: 9..29,
            down: 6..16,
        };
        assert_ne!(edge, window(1, 1).around(&moved));
    }
}
