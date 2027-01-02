//! Pictures of a Studio window as the X server keeps it, also of one that
//! stands behind others.
use super::view::View;
use super::{COVERED, Frame, Pixels, Place, StudioWindow};
pub(super) use crate::studio::native::serializer::{
    enlarge_small_view, restore_minimized, studio_window_title,
};
use crate::studio::native::serializer::{find_view, view_place};
use crate::system::LockRecover;
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
    ImageFormat, PropMode, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub struct WindowHandle {
    pub(super) view: Mutex<View>,
}

struct Area {
    across: Range<usize>,
    down: Range<usize>,
}

fn connect() -> Result<(RustConnection, usize)> {
    x11rb::connect(None).context(
        "Studio needs the desktop of this computer, and Renium cannot reach it. Log in to it, run `rbx dm stop` in a terminal there, then retry",
    )
}

pub fn preflight_capture_access() -> Result<()> {
    connect().map(drop)
}

/// The view that was found last in each Studio. To hear whether it still stands
/// takes a small part of the time of a search.
static FOUND: Mutex<BTreeMap<u32, i64>> = Mutex::new(BTreeMap::new());

/// The 3D view in the window of a Studio.
pub fn studio_window(pid: u32) -> Result<StudioWindow> {
    bring_back(pid)?;
    let found = FOUND.lock_recover().get(&pid).copied();
    let view = match found.filter(|view| matches!(place_of(pid, *view), Ok(Some(_)))) {
        Some(view) => view,
        None => find(pid, Duration::ZERO)?.context(COVERED)?,
    };
    let view = Mutex::new(View::new(pid, view));
    Ok((format!("Studio PID {pid}"), WindowHandle { view }).into())
}

pub(super) fn find(pid: u32, _: Duration) -> Result<Option<i64>> {
    bring_back(pid)?;
    let view = find_view(pid)?;
    if let Some(view) = view {
        FOUND.lock_recover().insert(pid, view);
    }
    Ok(view)
}

/// Wine gives the view no X window of its own, and says where it stands.
pub(super) fn place_of(pid: u32, view: i64) -> Result<Option<Place>> {
    let Some((mut place, frame)) = view_place(pid, view)? else {
        return Ok(None);
    };
    let (left, top) = begins(frame, &kept_whole(place.window as Window)?);
    place.shown.0 += left;
    place.shown.1 += top;
    Ok(Some(place))
}

/// Where the content begins in the X window `held`: Wine leaves out of it what
/// the desktop draws of the frame, and keeps what the window draws itself.
fn begins([inset, framed]: Frame, held: &Area) -> (i32, i32) {
    let side = |inset, framed, held: &Range<usize>| match held.len() == framed as usize {
        true => inset,
        false => 0,
    };
    (
        side(inset.0, framed.0, &held.across),
        side(inset.1, framed.1, &held.down),
    )
}

/// Without a compositor the X server has no pixels of what other windows cover,
/// unless a client asks for them, for as long as it stays connected.
fn kept_whole(window: Window) -> Result<Area> {
    static KEPT: Mutex<BTreeMap<Window, RustConnection>> = Mutex::new(BTreeMap::new());
    let mut kept = KEPT.lock_recover();
    // A desktop that started anew has closed the connection.
    if let Some(Ok(whole)) = kept.get(&window).map(|x| whole(x, window)) {
        return Ok(whole);
    }
    let (x, screen) = connect()?;
    kept.retain(|window, _| {
        let known = x.get_window_attributes(*window).ok();
        known.is_some_and(|asked| asked.reply().is_ok())
    });
    let compositor = format!("_NET_WM_CM_S{screen}");
    let compositor = x.intern_atom(false, compositor.as_bytes())?.reply()?.atom;
    let composed = x.get_selection_owner(compositor)?.reply()?.owner != 0;
    if !composed {
        x.composite_query_version(0, 4)?.reply()?;
        (x.composite_redirect_window(window, Redirect::AUTOMATIC)?).check()?;
    }
    let whole = whole(&x, window);
    kept.insert(window, x);
    whole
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
                let class = class.reply().map(|class| class.value).unwrap_or_default();
                if !before.contains(&window) && class.starts_with(program.as_bytes()) {
                    put_behind(&x, root, window)?;
                    // The X server drops what a client asked just before it left.
                    return anyhow::Ok(x.sync()?);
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
/// leaves there what other windows show, or the color it is told.
pub fn bring_back(pid: u32) -> Result<()> {
    const NORMAL: u32 = 1;
    const ICONIC: u32 = 3;
    const UNDRAWN: [u8; 4] = [3, 2, 1, 0];
    let (x, screen) = connect()?;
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
            let pixels = drawn(&x, window, &whole(&x, window)?)?;
            let undrawn = pixels.as_chunks::<4>().0.contains(&UNDRAWN);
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

/// The pixels as the X server has them: blue, green, red and one without a
/// meaning.
fn drawn(x: &RustConnection, window: Window, area: &Area) -> Result<Vec<u8>> {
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
    .context("Studio's window has no picture now: it was minimized or closed, changed its size or went to another virtual desktop")?;
    x.shm_detach(shared)?;
    ensure!(
        taken.size as usize == size,
        "Pictures need a desktop with 24 bits of color"
    );
    let mut pixels = Vec::with_capacity(size);
    File::from(memory.shm_fd)
        .take(size as u64)
        .read_to_end(&mut pixels)?;
    Ok(pixels)
}

fn whole(x: &RustConnection, window: Window) -> Result<Area> {
    let size = x.get_geometry(window)?.reply()?;
    Ok(Area {
        across: 0..size.width.into(),
        down: 0..size.height.into(),
    })
}

pub(crate) struct Paper {
    x: RustConnection,
}

impl Paper {
    pub(super) fn new(_: u32) -> Result<Self> {
        Ok(Self { x: connect()?.0 })
    }

    pub(super) fn draw(&mut self, place: &Place) -> Result<Pixels> {
        let (left, top, width, height) = place.shown;
        let area = Area {
            across: left as usize..(left + width) as usize,
            down: top as usize..(top + height) as usize,
        };
        let pixels = drawn(&self.x, place.window as Window, &area)?;
        Ok((width as u32, height as u32, pixels))
    }
}

pub(super) fn rendered(pid: u32, place: &Place) -> Result<Pixels> {
    Paper::new(pid)?.draw(place)
}

pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
    std::thread::spawn(move || crate::studio::native::serializer::watch_auto_recovery_dialog(pid));
}

#[cfg(test)]
#[path = "x_server.rs"]
mod x_server;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::x_server::{Desktop, PROGRAM, ROOT, Shown, serve};
    use super::*;
    use crate::studio::input::view::{Capture, picture};
    use crate::studio::native::serializer::stand_in;
    use crate::tests::support::{runs_alone_with, temp_dir};

    const STUDIO: Window = PROGRAM + 1;
    const OTHER: Window = 2 * PROGRAM + 1;
    const VIEW: i64 = 77;
    const ICONIC: u32 = 3;

    /// Those of a window 6 wide and 5 high, each with its place in it.
    fn pixels() -> Vec<u8> {
        let rows = (0..5).flat_map(|y| (0..6).map(move |x| [x, y, 9, 0]));
        rows.flatten().collect()
    }

    /// What the helper in Studio's Wine does to its window, or says of it.
    fn wine(desktop: &Mutex<Desktop>, name: &str, arguments: &Value) -> Value {
        match name {
            "restore_minimized" => {
                let mut desktop = desktop.lock_recover();
                desktop.asked.push((STUDIO, "restored".into()));
                desktop.draws = Some((2, STUDIO, pixels()));
                let studio = desktop.windows.get_mut(&STUDIO).unwrap();
                studio.set("WM_STATE", &[1]);
                studio.set("WM_HINTS", &[2, 1, 1]);
                // What the X server leaves there until Wine draws.
                studio.pixels = [3, 2, 1, 0].repeat(30);
                Value::Null
            }
            "find_view" => json!(VIEW),
            "view_place" if arguments[0] == VIEW => {
                let place = Place {
                    view: VIEW,
                    window: STUDIO.into(),
                    size: (4, 3),
                    scale: 1.0,
                    shown: (0, 0, 4, 3),
                };
                json!([place, [[1, 2], [6, 5]]])
            }
            _ => Value::Null,
        }
    }

    #[test]
    fn a_studio_is_pictured_as_the_desktop_keeps_it_and_stays_behind_others() {
        let display = format!("unix/:{}", 1000 + std::process::id() % 50_000);
        if !runs_alone_with(
            "studio::input::platform::tests::a_studio_is_pictured_as_the_desktop_keeps_it_and_stays_behind_others",
            &[("DISPLAY", &display)],
        ) {
            return;
        }
        let (display, folder) = (std::env::var("DISPLAY").unwrap(), temp_dir("x"));
        let display = display.rsplit(':').next().unwrap().parse().unwrap();
        let access = crate::studio::input::preflight_capture_access;
        let refused = access().unwrap_err().to_string();
        assert!(refused.starts_with("Studio needs the desktop of this computer"));

        let desktop = Arc::new(Mutex::new(Desktop::default()));
        serve(display, folder.clone(), &desktop);
        access().unwrap();
        let pid = std::process::id();
        {
            let mut desktop = desktop.lock_recover();
            desktop.processes = vec![(PROGRAM, pid), (2 * PROGRAM, pid + 1)];
            let [focus, close] =
                ["WM_TAKE_FOCUS", "WM_DELETE_WINDOW"].map(|name| desktop.atom(name));
            for window in [STUDIO, OTHER] {
                let mut shown = Shown {
                    size: (6, 5),
                    ..Shown::default()
                };
                shown.set("WM_STATE", &[ICONIC]);
                shown.set("WM_HINTS", &[2, 1, ICONIC]);
                shown.set("WM_PROTOCOLS", &[close, focus]);
                desktop.windows.insert(window, shown);
            }
            desktop.list(&[STUDIO, OTHER]);
        }
        let of_wine = Arc::clone(&desktop);
        let helper = stand_in(pid, &folder, Vec::new(), move |name, arguments, _| {
            wine(&of_wine, name, arguments)
        });
        let asked = || std::mem::take(&mut desktop.lock_recover().asked);
        let of_studio = |asked: &[&str]| {
            let asked = asked.iter().map(|asked| (STUDIO, asked.to_string()));
            asked.collect::<Vec<_>>()
        };
        let below = format!("_NET_RESTACK_WINDOW: [2, 0, 1, 0, 0] to {ROOT} as 180000");

        // Minimized, it comes back behind all others and takes no focus.
        let window = studio_window(pid).unwrap();
        assert_eq!(
            asked(),
            of_studio(&[
                "color 00010203",
                "WM_PROTOCOLS: WM_DELETE_WINDOW",
                "restored",
                &below,
                "no color",
                "WM_PROTOCOLS: WM_DELETE_WINDOW, WM_TAKE_FOCUS",
            ])
        );
        let drawn = desktop.lock_recover().draws.is_none();
        assert!(drawn, "it was waited until Studio had drawn");

        // The picture is that of the view, whatever covers it.
        assert_eq!(window.place().unwrap().unwrap().shown, (1, 2, 4, 3));
        assert_eq!(asked(), of_studio(&["kept whole"]));
        let size = || Some((4, 3));
        let (width, height, taken) =
            crate::studio::input::capture_window_rgba(&window, &size, false).unwrap();
        let wanted = (2..5).flat_map(|y| (1..5).map(move |x| [9, y, x, 255]));
        assert_eq!((width, height), (4, 3));
        assert_eq!(taken, wanted.flatten().collect::<Vec<u8>>());

        let mut recording = Capture::new(&window).unwrap();
        assert!(recording.runs());
        let (width, height, taken) = (0..1000)
            .find_map(|_| {
                std::thread::sleep(Duration::from_millis(5));
                let known = recording.next().into_iter();
                known.filter_map(|(_, taken)| taken.unwrap()).next()
            })
            .expect("the recording has a picture");
        assert_eq!((width, height), (4, 2), "with even sides");
        let wanted = (2..4).flat_map(|y| (1..5).map(move |x| [x, y, 9, 0]));
        assert_eq!(taken, wanted.flatten().collect::<Vec<u8>>());

        // It is looked for only once.
        drop(studio_window(pid).unwrap());
        assert_eq!(asked(), [], "nothing is changed in a window that is shown");

        // Studio was minimized while the picture was taken.
        desktop
            .lock_recover()
            .windows
            .get_mut(&STUDIO)
            .unwrap()
            .pixels = Vec::new();
        let none = picture(&window.handle().unwrap().view, &size, (None, false));
        assert!(
            none.unwrap_err()
                .to_string()
                .starts_with("Studio's window has no picture now")
        );

        // The next window of a program goes behind, and no other one does.
        open_behind("robloxstudio").unwrap();
        let [studio, editor] = [PROGRAM + 9, 2 * PROGRAM + 9];
        for (window, class) in [(editor, "kate\0kate\0"), (studio, "robloxstudiobeta.exe\0")] {
            let mut desktop = desktop.lock_recover();
            desktop.windows.entry(window).or_default().name(class);
            let mut listed = vec![STUDIO, OTHER, editor];
            listed.extend((window == studio).then_some(studio));
            desktop.list(&listed);
        }
        let started = Instant::now();
        let behind = loop {
            let asked = asked();
            if !asked.is_empty() {
                break asked;
            }
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(behind, [(studio, below)]);

        let (end, nothing) = (("the end", ""), Value::Null);
        let post = crate::studio::native::serializer::studio_post;
        assert!(post(pid, "", end, b"", &nothing).is_err());
        let (all, _) = helper.join().unwrap();
        let count = |name: &str| all.iter().filter(|(asked, ..)| asked == name).count();
        assert_eq!((count("find_view"), count("restore_minimized")), (1, 1));
        std::fs::remove_file(format!("/tmp/.X11-unix/X{display}")).unwrap();
    }

    /// As measured with Studio, maximized and as a dialog, and one without a frame.
    #[test]
    fn a_picture_begins_at_the_content_of_the_window() {
        for (inset, framed, held, begin) in [
            ((4, 4), (1920, 1036), (1920, 1036), (4, 4)),
            ((4, 30), (660, 164), (652, 130), (0, 0)),
            ((0, 0), (1280, 891), (1280, 891), (0, 0)),
        ] {
            let held = Area {
                across: 0..held.0,
                down: 0..held.1,
            };
            assert_eq!(begins([inset, framed], &held), begin);
        }
    }
}
