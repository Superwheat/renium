//! Pictures of a Studio window as the X server keeps it, also of one that
//! stands behind others.
use super::StudioWindow;
pub(super) use crate::studio::native::serializer::{enlarge_small_view, studio_window_title};
use crate::system::LockRecover;
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, EventMask, GrabMode, ImageFormat, MapState, PROPERTY_NOTIFY_EVENT,
    PropMode, Property, PropertyNotifyEvent, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

pub struct WindowHandle(Box<Shown>);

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
    let handle = WindowHandle(Box::new(Shown { x, window, view }));
    Ok((format!("Studio PID {pid}"), handle).into())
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
    let list = x.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
    let list = (x.get_property(false, root, list, AtomEnum::WINDOW, 0, u32::MAX)?).reply()?;
    let windows = list.value32().into_iter().flatten();
    Ok(windows
        .filter(|window| own.contains(&(window & client)))
        .collect())
}

/// Studio draws no world while it is minimized. Its window comes back behind
/// all others and without the focus.
pub fn bring_back(pid: u32) -> Result<()> {
    const NORMAL: u32 = 1;
    const ICONIC: u32 = 3;
    let (x, screen) = connect()?;
    let atom = |name: &[u8]| anyhow::Ok(x.intern_atom(false, name)?.reply()?.atom);
    let (state, hints) = (atom(b"WM_STATE")?, atom(b"WM_HINTS")?);
    let (protocols, takes_focus) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_TAKE_FOCUS")?);
    let (active, ping) = (atom(b"_NET_ACTIVE_WINDOW")?, atom(b"_NET_WM_PING")?);
    let root = x.setup().roots[screen].root;
    let hears = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
    x.change_window_attributes(root, &hears)?;
    let read = |window: Window, name: u32| {
        let property = x.get_property(false, window, name, AtomEnum::ANY, 0, 64)?;
        let property = property.reply()?;
        anyhow::Ok(property.value32().into_iter().flatten().collect::<Vec<_>>())
    };
    for window in windows_of(&x, root, pid)? {
        if read(window, state)?.first() != Some(&ICONIC) {
            continue;
        }
        // Wine asks for the focus as it restores a window, and says in the
        // hints when it has. A window that takes none is not given it.
        let own = read(window, protocols)?;
        let mut quiet = own.clone();
        quiet.retain(|protocol| *protocol != takes_focus);
        let speaks = |list: &[u32]| {
            x.change_property32(PropMode::REPLACE, window, protocols, AtomEnum::ATOM, list)?;
            anyhow::Ok(x.sync()?)
        };
        let below = ConfigureWindowAux::new().stack_mode(StackMode::BELOW);
        x.configure_window(window, &below)?;
        speaks(&quiet)?;
        // Within Studio, Wine makes it the active window all the same, and a game
        // in first person would lock the user's pointer. Wine moves no pointer that
        // another client holds; what the user does meanwhile is only put off. Told
        // that another window came to the front, Wine looks which one it is.
        let tell = |event: [u8; 32]| {
            x.send_event(false, window, EventMask::NO_EVENT, event)?;
            anyhow::Ok(x.flush()?)
        };
        let changed = PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 0,
            window,
            atom: active,
            time: CURRENT_TIME,
            state: Property::NEW_VALUE,
        };
        let asked = ClientMessageEvent::new(32, window, protocols, [ping, 0, window, 0, 0]);
        let until = |done: &dyn Fn() -> Result<bool>| {
            let started = Instant::now();
            while !done()? && started.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(4));
            }
            anyhow::Ok(())
        };
        let (none, sync) = (EventMask::NO_EVENT, GrabMode::SYNC);
        x.grab_pointer(
            false,
            root,
            none,
            sync,
            GrabMode::ASYNC,
            NONE,
            NONE,
            CURRENT_TIME,
        )?;
        let restored = (|| {
            x.map_window(window)?;
            until(&|| Ok(read(window, hints)?.get(2) == Some(&NORMAL)))?;
            tell(changed.into())?;
            // Wine hears it, then acts on it.
            for _ in 0..2 {
                tell(asked.into())?;
                until(&|| {
                    let events = std::iter::from_fn(|| x.poll_for_event().transpose());
                    let heard = events.collect::<Result<Vec<_>, _>>()?;
                    Ok(heard.iter().any(|event| {
                        matches!(event, Event::ClientMessage(echo) if echo.data.as_data32()[..3] == [ping, 0, window])
                    }))
                })?;
            }
            anyhow::Ok(())
        })();
        x.ungrab_pointer(CURRENT_TIME)?;
        speaks(&own)?;
        restored?;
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
        None => {
            let size = x.get_geometry(window)?.reply()?;
            Area {
                across: 0..size.width.into(),
                down: 0..size.height.into(),
            }
        }
    };
    let mut pixels = (x.get_image(
        ImageFormat::Z_PIXMAP,
        window,
        area.across.start as i16,
        area.down.start as i16,
        area.across.len() as u16,
        area.down.len() as u16,
        !0,
    )?)
    .reply()
    .context("Studio's window changed or closed while its picture was taken")?
    .data;
    ensure!(
        pixels.len() == area.across.len() * area.down.len() * 4,
        "Pictures need a desktop with 24 bits of color"
    );
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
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

pub fn capture_window_rgba(
    handle: &WindowHandle,
    drawn_size: super::DrawnSize<'_>,
) -> Result<(u32, u32, Vec<u8>)> {
    let WindowHandle(shown) = handle;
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
