//! The 3D view of a Studio, with Roblox's own interface and nothing of the
//! window around it.
#[cfg(not(windows))]
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(windows))]
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{DrawnSize, StudioWindow, platform};
use crate::studio::film;
use crate::system::LockRecover;

/// Width, height and four bytes a pixel: blue, green, red and one without a
/// meaning.
pub(crate) type Pixels = (u32, u32, Vec<u8>);

pub(crate) const COVERED: &str = "Studio shows no 3D view: another tab covers it. Unless the user writes in that one, `rbx sp \"PLACE\"` with the name of the place shows the view, and the tab stays open";

const CUT: &str = "Studio's window shows only a part of this screen, and all of it could not be taken. `rbx dev set DEVICE --scaling fit` fits a device into the window";

/// Where a view stands in its window, both as the desktop numbers them.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Place {
    pub view: i64,
    pub window: i64,
    pub size: (i32, i32),
    /// How many pixels of the screen stand for one of Studio's.
    pub scale: f64,
    /// The part of it that the window shows: left, top, width and height.
    pub shown: (i32, i32, i32, i32),
}

/// Where the content of a window begins in it, and its size with the frame.
#[cfg(not(target_os = "macos"))]
pub(crate) type Frame = [(i32, i32); 2];

impl Place {
    /// How many rows at the top of a view Studio's buttons may cover.
    pub(super) fn edge(scale: f64) -> i32 {
        (8.0 * scale) as i32
    }

    /// Whether the window has no room for all of it.
    fn is_cut(&self) -> bool {
        let (_, _, width, height) = self.shown;
        width < self.size.0 || height + Self::edge(self.scale) < self.size.1
    }

    /// Videos have even sides.
    fn even(self) -> Self {
        let (left, top, width, height) = self.shown;
        Self {
            shown: (left, top, width & !1, height & !1),
            ..self
        }
    }
}

const DISPLAY_SCALES: [f64; 9] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0];

fn is_scaled(view: (i32, i32), drawn: (i32, i32)) -> bool {
    let near = |side: i32, drawn: i32, scale: f64| {
        (f64::from(side) - f64::from(drawn) * scale).abs() <= 2.0
    };
    drawn.0 > 0
        && drawn.1 > 0
        && DISPLAY_SCALES
            .iter()
            .any(|scale| near(view.0, drawn.0, *scale) && near(view.1, drawn.1, *scale))
}

/// Runs `work` and says whether the view stayed in the place it had just
/// before: a panel that opens and closes again leaves its picture in the view.
fn while_standing<T>(stands: impl Fn() -> bool + Sync, work: impl FnOnce() -> T) -> (T, bool) {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            loop {
                std::thread::park_timeout(Duration::from_millis(10));
                let last = done.load(Ordering::Acquire);
                if !stands() {
                    return false;
                }
                if last {
                    return true;
                }
            }
        });
        let result = work();
        done.store(true, Ordering::Release);
        watch.thread().unpark();
        (result, watch.join().unwrap_or(false))
    })
}

/// How long a view has to stand before its picture is trusted: where the
/// engine draws at another size than its window has, as for an emulated
/// device, and where the engine was not asked.
const STANDS_DRAWN: Duration = Duration::from_millis(150);
const STANDS_UNASKED: Duration = Duration::from_millis(500);
/// Studio is asked for its view between two frames of the game.
const SEARCH_AGAIN: Duration = Duration::from_millis(500);

/// The view and the place its last picture was taken in. A moved panel's old
/// picture stays inside the view until the engine draws over it, and no panel
/// paints there once the view has its place. So a view is photographed after
/// the engine drew whole frames in its place, while it stands there.
#[derive(Clone)]
pub(super) struct View {
    pub(super) pid: u32,
    id: i64,
    place_of: fn(u32, i64) -> Result<Option<Place>>,
    find: fn(u32, Duration) -> Result<Option<i64>>,
    searched: Option<Instant>,
    /// Why the last search found none.
    missed: Option<String>,
    /// Whether the last picture was refused.
    refused: bool,
    place: Option<Place>,
    since: Instant,
    drawn: bool,
}

impl View {
    pub(super) fn new(pid: u32, id: i64) -> Self {
        Self {
            pid,
            id,
            place_of: platform::place_of,
            find: platform::find,
            searched: None,
            missed: None,
            refused: false,
            place: None,
            since: Instant::now(),
            drawn: false,
        }
    }

    /// Where the view stands, or None while Studio shows none or a panel lies
    /// over it. Studio gives it another window when Play starts or stops, and a
    /// search brings back a window that was minimized.
    pub(super) fn look(&mut self) -> Result<Option<Place>> {
        let place = (self.place_of)(self.pid, self.id)?;
        if (place.is_some() && !self.refused)
            || self.searched.is_some_and(|at| at.elapsed() < SEARCH_AGAIN)
        {
            return Ok(place);
        }
        let found = (self.find)(self.pid, Duration::ZERO);
        self.searched = Some(Instant::now());
        self.refused = false;
        match found {
            Ok(Some(view)) => {
                self.id = view;
                return (self.place_of)(self.pid, view);
            }
            Ok(None) => {}
            Err(error) => self.missed = Some(format!("{error:#}")),
        }
        Ok(None)
    }

    /// Where the view stood when it was last asked for, or stands now if that
    /// is not known any more.
    fn standing(&mut self) -> Result<Option<Place>> {
        if self.place.is_none() || self.refused {
            let place = self.look()?;
            if place != self.place {
                (self.place, self.since, self.drawn) = (place, Instant::now(), false);
            }
        }
        Ok(self.place)
    }

    /// What `take` makes of the view, or None when it did not stand still for
    /// that within `limit`. Where it stands is asked after each picture, which
    /// also tells it for the next one.
    fn picture<T>(
        &mut self,
        drawn_size: DrawnSize<'_>,
        limit: Duration,
        mut take: impl FnMut(&Place) -> Result<T>,
    ) -> Result<Option<T>> {
        let started = Instant::now();
        loop {
            let known = self.place.is_some() && !self.refused;
            let place = self.standing()?;
            if let Some(place) = place {
                let (pid, place_of) = (self.pid, self.place_of);
                let stands = || matches!(place_of(pid, place.view), Ok(now) if now == Some(place));
                let (taken, stood) = while_standing(stands, || {
                    self.drawn = self.drawn || self.is_drawn(&place, drawn_size);
                    self.drawn.then(|| take(&place))
                });
                match taken {
                    Some(taken) if stood => {
                        self.missed = None;
                        self.refused = taken.is_err();
                        return taken.map(Some);
                    }
                    _ if !stood => {
                        self.place = None;
                        if known {
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            if started.elapsed() >= limit {
                return self.missed.take().map_or(Ok(None), |why| bail!(why));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn is_drawn(&self, place: &Place, drawn_size: DrawnSize<'_>) -> bool {
        match drawn_size() {
            Some(drawn) => is_scaled(place.size, drawn) || self.since.elapsed() >= STANDS_DRAWN,
            None => self.since.elapsed() >= STANDS_UNASKED,
        }
    }
}

/// One picture of the view, all of it where the window shows a part. Where that
/// goes on showing another one, which `still` tells, the plugin has waited until
/// this one was drawn. An interface `opened` in it was drawn once or twice, and
/// gets a frame more.
pub(super) fn picture(
    view: &Mutex<View>,
    drawn_size: DrawnSize<'_>,
    (still, opened): (Option<&film::Still>, bool),
) -> Result<Pixels> {
    const LIMIT: Duration = Duration::from_secs(3);
    if let Some(still) = still {
        if opened {
            still.picture()?;
        }
        if let Some(pixels) = still.picture()? {
            return Ok(pixels);
        }
    }
    let mut view = view.lock_recover();
    let pid = view.pid;
    let taken = view.picture(drawn_size, LIMIT, |place| match place.is_cut() {
        true => film::whole(pid, place).context(CUT),
        false => platform::rendered(pid, place),
    })?;
    taken.context("Studio's panels kept moving or lay over the viewport while it was captured")
}

/// The frames of a recording, which follow the view. None stands for a moment
/// in which Studio did not show it, or was still moving it.
pub(crate) struct Capture {
    view: View,
    paper: platform::Paper,
    #[cfg(not(windows))]
    ahead: Ahead,
}

/// What a recording does not wait for.
#[cfg(not(windows))]
#[derive(Default)]
struct Ahead {
    asked: VecDeque<(Moment, Option<Question>)>,
    search: Option<JoinHandle<(View, Result<Option<Place>>)>>,
}
/// Where a view stood for its picture, and the answer where it did after it.
#[cfg(not(windows))]
type Question = (Place, JoinHandle<Result<Option<Place>>>);
#[cfg(not(windows))]
pub(crate) type Moment = (Instant, Result<Option<Pixels>>);

impl Capture {
    pub(crate) fn new(window: &StudioWindow) -> Result<Self> {
        let view = window.handle()?.view.lock_recover().clone();
        Ok(Self {
            paper: platform::Paper::new(view.pid)?,
            view,
            #[cfg(not(windows))]
            ahead: Ahead::default(),
        })
    }

    /// Whether the Studio still runs.
    pub(crate) fn runs(&self) -> bool {
        crate::app::update::process_start_identity(self.view.pid).is_some()
    }

    #[cfg(windows)]
    pub(crate) fn next(&mut self) -> Result<Option<Pixels>> {
        let paper = &mut self.paper;
        (self.view).picture(&|| None, Duration::ZERO, |place| paper.draw(&place.even()))
    }

    /// The window's own rendering, which is always right and takes longer.
    #[cfg(windows)]
    pub(crate) fn rendered(&mut self) -> Result<Option<Pixels>> {
        let pid = self.view.pid;
        (self.view).picture(&|| None, Duration::ZERO, |place| {
            platform::rendered(pid, place)
        })
    }

    /// Takes one more picture and returns those that are known to be right.
    #[cfg(not(windows))]
    pub(crate) fn next(&mut self) -> Vec<Moment> {
        let paper = &mut self.paper;
        (self.view).go_on(&mut self.ahead, |place| paper.draw(&place.even()))
    }
}

#[cfg(not(windows))]
impl View {
    /// A picture is taken sooner than Studio says where its view stands, on a
    /// busy computer much sooner, so the next ones do not wait for the answer.
    fn go_on(
        &mut self,
        ahead: &mut Ahead,
        take: impl FnOnce(&Place) -> Result<Pixels>,
    ) -> Vec<Moment> {
        const AHEAD: usize = 12;
        let place = if self.place.is_some() && !self.refused {
            Ok(self.place)
        } else {
            let search = ahead.search.take().unwrap_or_else(|| {
                let mut view = self.clone();
                std::thread::spawn(move || {
                    let place = view.standing();
                    (view, place)
                })
            });
            if search.is_finished() {
                let (view, place) = search.join().unwrap_or_else(|_| (self.clone(), Ok(None)));
                *self = view;
                place
            } else {
                ahead.search = Some(search);
                Ok(None)
            }
        };
        if let Ok(Some(place)) = &place {
            self.drawn = self.drawn || self.is_drawn(place, &|| None);
        }
        let (taken, asked) = match place {
            Ok(Some(place)) if self.drawn => {
                let (pid, place_of) = (self.pid, self.place_of);
                let taken = take(&place).map(Some);
                let asked = std::thread::spawn(move || place_of(pid, place.view));
                (taken, Some((place, asked)))
            }
            Ok(_) => (self.missed.take().map_or(Ok(None), |why| bail!(why)), None),
            Err(error) => (Err(error), None),
        };
        let waiting = &mut ahead.asked;
        waiting.push_back(((Instant::now(), taken), asked));
        let mut known = Vec::new();
        while let Some((_, asked)) = waiting.front()
            && (waiting.len() > AHEAD
                || asked.as_ref().is_none_or(|(_, asked)| asked.is_finished()))
            && let Some(((at, taken), asked)) = waiting.pop_front()
        {
            let stood = asked.is_none_or(|(place, asked)| {
                let stood = matches!(asked.join(), Ok(Ok(Some(now))) if now == place);
                if !stood && self.place == Some(place) {
                    self.place = None;
                }
                stood
            });
            self.refused |= stood && taken.is_err() && self.place.is_some();
            known.push((at, if stood { taken } else { Ok(None) }));
        }
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The view that stands on a desktop and the one a search finds there.
    static DESKTOP: Mutex<(i64, Option<i64>)> = Mutex::new((1, None));

    fn view() -> View {
        View {
            place_of: |_, view| {
                Ok((DESKTOP.lock_recover().0 == view).then_some(Place {
                    view,
                    window: 7,
                    size: (400, 300),
                    scale: 1.0,
                    shown: (0, 0, 400, 300),
                }))
            },
            find: |_, _| match DESKTOP.lock_recover().1 {
                Some(0) => bail!("Studio is busy"),
                found => Ok(found),
            },
            ..View::new(0, 1)
        }
    }

    #[test]
    fn a_screen_larger_than_its_window_is_cut() {
        let place = |size, shown, scale| Place {
            view: 1,
            window: 7,
            size,
            scale,
            shown,
        };
        for (size, shown, scale, cut) in [
            ((400, 300), (0, 0, 400, 300), 1.0, false),
            ((400, 300), (0, 0, 399, 300), 1.0, true),
            // Studio's buttons cover a few rows at the top.
            ((400, 300), (0, 8, 400, 292), 1.0, false),
            ((400, 300), (0, 9, 400, 291), 1.0, true),
            ((800, 600), (0, 16, 800, 584), 2.0, false),
        ] {
            let place = place(size, shown, scale);
            assert_eq!(place.is_cut(), cut, "{place:?}");
        }
        let even = place((401, 301), (3, 5, 401, 301), 1.0).even();
        assert_eq!((even.shown, even.size), ((3, 5, 400, 300), (401, 301)));
    }

    #[test]
    fn a_picture_follows_the_view_that_play_replaces() {
        let mut view = view();
        let drawn = || Some((400, 300));
        let mut look = |limit| view.picture(&drawn, limit, |place| Ok(place.view));
        let (now, soon) = (Duration::ZERO, SEARCH_AGAIN * 3);
        assert_eq!(look(now).unwrap(), Some(1));
        *DESKTOP.lock_recover() = (2, Some(0));
        assert_eq!(look(now).unwrap_err().to_string(), "Studio is busy");
        assert_eq!(look(now).unwrap(), None, "it was asked a moment ago");
        *DESKTOP.lock_recover() = (2, Some(2));
        assert_eq!(look(soon).unwrap(), Some(2));
        *DESKTOP.lock_recover() = (3, None);
        assert_eq!(look(soon).unwrap(), None, "another tab covers it");
        *DESKTOP.lock_recover() = (2, None);
        assert_eq!(look(now).unwrap(), Some(2), "it is back");

        let refuse = |_: &Place| -> Result<()> { bail!("it was minimized") };
        assert!(view.picture(&drawn, now, refuse).is_err());
        std::thread::sleep(SEARCH_AGAIN);
        *DESKTOP.lock_recover() = (2, Some(4));
        let mut look = |limit| view.picture(&drawn, limit, |place| Ok(place.view));
        assert_eq!(
            look(now).unwrap(),
            None,
            "a search goes on in another window"
        );
        *DESKTOP.lock_recover() = (4, None);
        assert_eq!(look(now).unwrap(), Some(4));
    }

    #[test]
    #[cfg(not(windows))]
    fn a_recording_goes_on_while_it_is_asked_where_the_view_stands() {
        static ANSWER: Mutex<Option<i32>> = Mutex::new(Some(0));
        let place = |left| Place {
            view: 1,
            window: 7,
            size: (2, 2),
            scale: 1.0,
            shown: (left, 0, 2, 2),
        };
        let mut view = View {
            place_of: |_, view| {
                std::thread::sleep(Duration::from_millis(40));
                Ok(ANSWER.lock_recover().map(|left| Place {
                    view,
                    window: 7,
                    size: (2, 2),
                    scale: 1.0,
                    shown: (left, 0, 2, 2),
                }))
            },
            find: |_, _| Ok(Some(1)),
            place: Some(place(0)),
            drawn: true,
            ..View::new(0, 1)
        };
        let mut ahead = Ahead::default();
        let mut go_on = |view: &mut View, count: usize| {
            let mut known = Vec::new();
            for number in 0..count {
                known.extend(view.go_on(&mut ahead, |_| Ok((number as u32, 0, Vec::new()))));
                std::thread::sleep(Duration::from_millis(5));
            }
            let shown = |(_, taken): &Moment| taken.as_ref().unwrap().as_ref().map(|it| it.0);
            let times = known.iter().map(|(at, _)| *at).collect::<Vec<_>>();
            assert!(times.is_sorted());
            known.iter().map(shown).collect::<Vec<_>>()
        };
        let unanswered = ANSWER.lock_recover();
        assert_eq!(go_on(&mut view, 12), []);
        drop(unanswered);
        let numbers = go_on(&mut view, 24);
        assert!(numbers.len() >= 24, "{numbers:?}");
        assert!(
            (0..12)
                .chain(0..)
                .zip(&numbers)
                .all(|(number, shown)| *shown == Some(number))
        );

        *ANSWER.lock_recover() = Some(9);
        std::thread::sleep(Duration::from_millis(60));
        let numbers = go_on(&mut view, 60);
        assert!(numbers.contains(&None), "it moved: {numbers:?}");
        assert_eq!(view.place, Some(place(9)));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_studio_that_gives_no_picture_says_why_also_in_a_recording() {
        let view = View {
            pid: std::process::id(),
            place_of: |_, view| {
                Ok(Some(Place {
                    view,
                    window: 7,
                    size: (400, 300),
                    scale: 1.0,
                    shown: (0, 0, 400, 300),
                }))
            },
            find: |_, _| Ok(Some(1)),
            ..View::new(0, 1)
        };
        let view = Mutex::new(view);
        let window = StudioWindow::from(("a view".to_string(), platform::WindowHandle { view }));
        assert_eq!(window.place().unwrap().unwrap().size, (400, 300));
        let view = &window.handle().unwrap().view;
        let refused = picture(view, &|| Some((400, 300)), (None, false)).unwrap_err();
        let mut recording = Capture::new(&window).unwrap();
        assert!(recording.runs());
        let error = (0..1000).find_map(|_| {
            std::thread::sleep(Duration::from_millis(5));
            let known = recording.next().into_iter();
            known.filter_map(|(_, taken)| taken.err()).next()
        });
        assert_eq!(error.unwrap().to_string(), refused.to_string());
    }

    #[test]
    #[cfg(windows)]
    fn a_panel_that_opens_during_a_capture_is_never_in_the_picture() {
        use std::ptr::null_mut;
        use std::sync::atomic::AtomicI32;
        use windows_sys::Win32::Foundation::HWND;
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
        let _dpi = super::super::ThreadDpiAwareness::per_monitor_v2();
        let root = window(null_mut(), WS_POPUP | WS_VISIBLE, -30000, -30000, 300);
        let panel = window(root, WS_CHILD, 0, 150, 150);
        let buttons = window(root, WS_CHILD, 0, -27, 30);
        let view = window(root, WS_CHILD | WS_VISIBLE, 0, 0, 300);
        let (pid, id) = (std::process::id(), view as i64);
        let height = || Some(platform::place_of(pid, id).unwrap()?.size.1);
        assert_eq!(height(), Some(300));
        let region = || Some(super::super::view_place(pid, id).unwrap()?.0.shown);
        let shown = platform::place_of(pid, id).unwrap().unwrap().shown;
        // Not every desktop gives a window outside of its screens a region.
        let drawn = region().is_some();
        assert!(!drawn || region() == Some(shown));
        unsafe { ShowWindow(buttons, SW_SHOWNA) };
        let below = platform::place_of(pid, id).unwrap().unwrap();
        assert_eq!(below.size, (400, 300));
        assert_eq!(below.shown, (shown.0, shown.1 + 3, 400, 297));
        let (_, rows, pixels) = platform::rendered(pid, &below).unwrap();
        assert_eq!((rows, pixels.len()), (297, 400 * 297 * 4));
        assert!(!below.is_cut());
        unsafe { ShowWindow(buttons, SW_HIDE) };
        for (width, height) in [(900, 300), (400, 700), (400, 300)] {
            unsafe { MoveWindow(view, 0, 0, width, height, 0) };
            let place = platform::place_of(pid, id).unwrap().unwrap();
            assert_eq!(place.is_cut(), (width, height) != (400, 300));
        }

        let mut settled = View {
            find: |_, _| Ok(None),
            ..View::new(pid, id)
        };
        let fresh = settled.clone();
        const LONG: Duration = Duration::from_secs(3);
        let engine = std::cell::Cell::new(300);
        let mut pictures = Vec::new();
        let taken = settled.picture(
            &|| {
                let drawn = engine.get();
                engine.set(height().unwrap());
                Some((400, drawn))
            },
            LONG,
            |_| {
                if pictures.is_empty() {
                    unsafe { ShowWindow(panel, SW_SHOWNA) };
                    unsafe { MoveWindow(view, 0, 0, 400, 150, 0) };
                }
                pictures.push((engine.get(), height()));
                Ok(pictures.len())
            },
        );
        assert_eq!(taken.unwrap(), Some(2));
        assert_eq!(pictures, [(300, Some(150)), (150, Some(150))]);

        unsafe { MoveWindow(view, 0, 0, 400, 200, 0) };
        assert_eq!(height(), None);
        assert!(!drawn || region() == Some((shown.0, shown.1, 400, 150)));
        let covered = settled.picture(&|| Some((400, 200)), STANDS_UNASKED, |_| Ok(()));
        assert_eq!(covered.unwrap(), None);
        unsafe { ShowWindow(panel, SW_HIDE) };
        let started = Instant::now();
        assert!(
            settled
                .picture(&|| None, LONG, |_| Ok(()))
                .unwrap()
                .is_some()
        );
        assert!(started.elapsed() >= STANDS_UNASKED);

        static SEEN: AtomicI32 = AtomicI32::new(0);
        fn place_of(pid: u32, id: i64) -> Result<Option<Place>> {
            let place = platform::place_of(pid, id)?;
            SEEN.store(place.map_or(0, |place| place.size.1), Ordering::Release);
            Ok(place)
        }
        let flips = std::cell::Cell::new(0);
        let flipped = View { place_of, ..fresh }.picture(
            &|| {
                if flips.get() < 2 {
                    SEEN.store(200, Ordering::Release);
                    unsafe { MoveWindow(view, 0, 0, 400, 100, 0) };
                    while SEEN.load(Ordering::Acquire) == 200 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    unsafe { MoveWindow(view, 0, 0, 400, 200, 0) };
                    flips.set(flips.get() + 1);
                }
                Some((400, 200))
            },
            LONG,
            |_| Ok(flips.get()),
        );
        assert_eq!(flipped.unwrap(), Some(2));

        let candidate = platform::CaptureCandidate {
            hwnd: view as isize,
            width: 400,
            height: 200,
        };
        let handle = platform::verified_handle(pid, candidate);
        let window = StudioWindow::from(("a view".to_string(), handle));
        assert_eq!(window.place().unwrap().unwrap().size, (400, 200));
        let handle = window.handle().unwrap();
        let taken = super::picture(&handle.view, &|| Some((400, 200)), (None, false)).unwrap();
        assert_eq!((taken.0, taken.1), (400, 200));
        let mut recording = Capture::new(&window).unwrap();
        assert!(recording.runs());
        let started = Instant::now();
        let recorded = loop {
            if let Some(recorded) = recording.next().unwrap() {
                break recorded;
            }
            assert!(started.elapsed() < LONG);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!((recorded.0, recorded.1), (400, 200));
        let rendered = recording.rendered().unwrap().unwrap();
        assert_eq!((rendered.0, rendered.1), (400, 200));
        assert_eq!(rendered.2.len(), 400 * 200 * 4);
        unsafe { DestroyWindow(root) };
    }
}
