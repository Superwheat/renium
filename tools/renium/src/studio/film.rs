//! The pictures of a recording, and single ones, taken where the engine hands
//! them to its window: at the size it draws them in, whatever the window shows
//! of that. Studio turns those of a recording into NV12 on the graphics card and
//! leaves them in memory that it shares with Renium. native/renium_film.h
//! describes that memory.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::input::{COVERED, Pixels, Place, StudioWindow};
use super::native::serializer::FilmHook;

pub(crate) const VERSION: u32 = 1;
/// Studio's flag for how many pictures it draws a second at most.
#[cfg(any(test, not(target_os = "linux")))]
pub(crate) const FRAME_LIMIT: &str = "TaskSchedulerTargetFps";

/// What Studio is asked for: a recording, one picture with all its colors, or
/// that its window goes on showing the picture it has while others are taken.
#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, serde::Serialize)]
pub(crate) enum Kind {
    Film,
    Whole,
    Still,
}

const SLOTS: usize = 120;
const PICTURES: usize = 8192;
/// The number of a picture that is asked for.
const ASKED: u64 = u64::MAX;
/// What waits here while the encoder is behind.
const WAITING_BYTES: usize = 256 << 20;
/// How long nothing is drawn before the view is looked for again.
const STILL: Duration = Duration::from_millis(500);

#[repr(C)]
struct Slot {
    number: AtomicU64,
    ticks: i64,
    width: u32,
    height: u32,
    pitch: u32,
    reserved: u32,
}

#[repr(C)]
struct Header {
    version: u32,
    slots: u32,
    slot_bytes: u64,
    window: AtomicU64,
    active: AtomicU32,
    lost: AtomicU32,
    wanted: AtomicU64,
    error: [u8; 216],
    slot: [Slot; SLOTS],
}

const _: () = assert!(std::mem::offset_of!(Header, slot) == 256);
const _: () = assert!(std::mem::size_of::<Header>() <= PICTURES);

struct Shared {
    memory: memory::Memory,
}

// SAFETY: a picture is written before its number is stored and read after that
// is loaded, and everything else both sides change is atomic.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn new(pid: u32, window: i64, slot_bytes: usize) -> Result<Self> {
        let slots = (WAITING_BYTES / slot_bytes).clamp(4, SLOTS);
        Self::with(pid, window, (slots, slot_bytes))
    }

    fn with(pid: u32, window: i64, (slots, slot_bytes): (usize, usize)) -> Result<Self> {
        let memory = memory::Memory::new(pid, PICTURES + slots * slot_bytes)?;
        let header = memory.start.cast::<Header>();
        // SAFETY: the memory is new, zeroed and larger than the header.
        unsafe {
            (*header).version = VERSION;
            (*header).slots = slots as u32;
            (*header).slot_bytes = slot_bytes as u64;
            (*header).window.store(window as u64, Ordering::Relaxed);
            (*header).active.store(1, Ordering::Release);
        }
        Ok(Self { memory })
    }

    fn header(&self) -> &Header {
        // SAFETY: it was written in `new` and stays as long as the memory.
        unsafe { &*self.memory.start.cast::<Header>() }
    }

    fn is_active(&self) -> bool {
        self.header().active.load(Ordering::Acquire) != 0
    }

    /// The single picture, once its number is not `before` any more. None where
    /// it has no room, or Studio has ended this.
    fn single(&self, before: u64, asked: Instant) -> Result<Option<Pixels>> {
        let header = self.header();
        let slot = &header.slot[0];
        while slot.number.load(Ordering::Acquire) == before {
            if !self.is_active() || header.wanted.load(Ordering::Acquire) > header.slot_bytes {
                return Ok(None);
            }
            ensure!(asked.elapsed() < LIMIT, "Studio drew nothing");
            std::thread::sleep(Duration::from_millis(1));
        }
        let size = slot.width as usize * slot.height as usize * 4;
        ensure!(
            size <= header.slot_bytes as usize,
            "Studio handed over a picture that does not fit its place"
        );
        // SAFETY: the memory has this room behind the header, and Studio leaves
        // the picture alone while it has a number.
        let start = unsafe { self.memory.start.add(PICTURES) };
        let pixels = unsafe { std::slice::from_raw_parts(start, size) }.to_vec();
        Ok(Some((slot.width, slot.height, pixels)))
    }

    /// The next picture that Studio draws from now on.
    fn ask(&self) -> Result<Option<Pixels>> {
        let number = &self.header().slot[0].number;
        number.store(ASKED, Ordering::Release);
        self.single(ASKED, Instant::now())
    }

    fn error(&self) -> String {
        let text = &self.header().error;
        let end = text.iter().position(|byte| *byte == 0);
        String::from_utf8_lossy(&text[..end.unwrap_or(text.len())]).into_owned()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.header().active.store(0, Ordering::Release);
    }
}

/// One picture in NV12, whose place is free again once this is dropped.
pub(crate) struct Drawn {
    shared: Arc<Shared>,
    slot: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// The bytes from one row to the next.
    pub(crate) pitch: usize,
}

impl Deref for Drawn {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        let header = self.shared.header();
        let at = PICTURES + self.slot * header.slot_bytes as usize;
        // SAFETY: `Tap::take` checked that the picture lies in its place, and
        // Studio leaves that alone until its number is 0 again.
        unsafe {
            std::slice::from_raw_parts(
                self.shared.memory.start.add(at),
                self.pitch * self.height / 2 * 3,
            )
        }
    }
}

impl Drop for Drawn {
    fn drop(&mut self) {
        let slot = &self.shared.header().slot[self.slot];
        slot.number.store(0, Ordering::Release);
    }
}

/// The time both sides know: ticks there, and the moment here they stand for.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
    pub(crate) ticks: i64,
    pub(crate) a_second: f64,
    pub(crate) now: Instant,
}

impl Clock {
    #[cfg(windows)]
    pub(crate) fn now() -> Self {
        Self {
            ticks: crate::studio::sound::qpc_now(),
            a_second: crate::studio::sound::qpc_frequency() as f64,
            now: Instant::now(),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn now() -> Self {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: it writes the clock's time where it is told to.
        unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) };
        Self {
            ticks: time.tv_sec * 1_000_000_000 + time.tv_nsec,
            a_second: 1e9,
            now: Instant::now(),
        }
    }

    fn moment(&self, ticks: i64) -> Instant {
        let apart = (ticks - self.ticks) as f64 / self.a_second;
        let length = Duration::from_secs_f64(apart.abs());
        match apart < 0.0 {
            true => self.now.checked_sub(length).unwrap_or(self.now),
            false => self.now + length,
        }
    }
}

/// How long Studio has for a single picture.
const LIMIT: Duration = Duration::from_secs(5);

/// The next picture that Studio draws of the view at `place`, with all its
/// colors.
pub(crate) fn whole(pid: u32, place: &Place) -> Result<Pixels> {
    let asked = Instant::now();
    let (width, height) = place.size;
    let mut bytes = width.max(1) as usize * height.max(1) as usize * 4;
    loop {
        let room = (1, bytes.next_multiple_of(4096));
        let shared = Shared::with(pid, place.view, room)?;
        let _hook = FilmHook::single(pid, shared.memory.name(), Kind::Whole)?;
        if let Some(pixels) = shared.single(0, asked)? {
            return Ok(pixels);
        }
        ensure!(shared.is_active(), "{}", shared.error());
        bytes = shared.header().wanted.load(Ordering::Acquire) as usize;
    }
}

/// As long as this lives the window goes on showing the picture it had, for who
/// works in that Studio, while another view is drawn and its pictures are taken.
pub(crate) struct Still {
    // Ends before its memory goes.
    _hook: FilmHook,
    shared: Shared,
}

impl Still {
    /// None where Studio draws nothing just now, as nobody sees a change then, or
    /// cannot do it.
    pub(crate) fn start(pid: u32, place: &Place) -> Result<Option<Self>> {
        const LIMIT: Duration = Duration::from_millis(500);
        let bytes = place.size.0.max(1) as usize * place.size.1.max(1) as usize * 4;
        let shared = Shared::with(pid, place.view, (1, bytes.next_multiple_of(4096)))?;
        let hook = FilmHook::single(pid, shared.memory.name(), Kind::Still)?;
        let still = Self {
            _hook: hook,
            shared,
        };
        let asked = Instant::now();
        while still.shown() == 0 {
            ensure!(still.shared.is_active(), "{}", still.shared.error());
            // The helper of a Studio that was open before an update takes a
            // picture without being asked.
            let header = still.shared.header();
            let is_old = header.slot[0].number.load(Ordering::Acquire) != 0
                || header.wanted.load(Ordering::Acquire) != 0;
            if is_old || asked.elapsed() >= LIMIT {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Some(still))
    }

    /// How often the window showed the picture it keeps.
    fn shown(&self) -> u32 {
        self.shared.header().lost.load(Ordering::Acquire)
    }

    /// The next picture that Studio draws, with all its colors. None where the
    /// window does not keep its own any more.
    pub(crate) fn picture(&self) -> Result<Option<Pixels>> {
        self.shared.ask()
    }

    /// Ends it once Studio has shown its window a few times more: a picture of
    /// the other view can still be on its way. Nobody has to wait for that.
    pub(crate) fn end_soon(self) {
        const PICTURES_ON_THEIR_WAY: u32 = 3;
        const LIMIT: Duration = Duration::from_millis(250);
        std::thread::spawn(move || {
            let (last, asked) = (self.shown() + PICTURES_ON_THEIR_WAY, Instant::now());
            while self.shown() < last && asked.elapsed() < LIMIT {
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }
}

/// Studio hands over its pictures for as long as this lives.
pub(crate) struct Tap {
    // Ends before its memory goes.
    hook: Option<FilmHook>,
    shared: Arc<Shared>,
    clock: Clock,
    pid: u32,
    fps: f64,
    next: u64,
    last: Instant,
    lost: u32,
    still: Duration,
}

impl Tap {
    /// Waits for the first picture too, up to `limit`.
    pub(crate) fn start(
        window: &StudioWindow,
        fps: f64,
        limit: Duration,
    ) -> Result<(Self, (Arc<Drawn>, Instant))> {
        let place = window.place()?.context(COVERED)?;
        let (width, height) = place.size;
        let bytes = (width.max(2) as usize).next_multiple_of(4) * (height.max(2) as usize) / 2 * 3;
        let pid = window.pid()?;
        let shared = Arc::new(Shared::new(pid, place.view, bytes.next_multiple_of(4096))?);
        let (hook, clock) = FilmHook::start(pid, shared.memory.name(), fps)?;
        let mut tap = Self {
            hook: Some(hook),
            shared,
            clock,
            pid,
            fps,
            next: 1,
            last: Instant::now(),
            lost: 0,
            still: Duration::ZERO,
        };
        let first = tap.next(window, limit)?;
        Ok((tap, first.context("Studio drew nothing")?))
    }

    /// What was not taken until now is before the recording.
    pub(crate) fn begin(&mut self) {
        self.shared.header().lost.store(0, Ordering::Relaxed);
        (self.lost, self.still, self.last) = (0, Duration::ZERO, Instant::now());
    }

    /// How long Studio drew nothing.
    pub(crate) fn still(&self) -> Duration {
        let now = self.last.elapsed();
        self.still + if now >= STILL { now } else { Duration::ZERO }
    }

    /// Pictures that were drawn and did not get here, since the encoder was
    /// behind.
    pub(crate) fn lost(&self) -> u32 {
        self.lost + self.shared.header().lost.load(Ordering::Relaxed)
    }

    /// The next picture and when it was drawn, or None if there is none within
    /// `limit`.
    pub(crate) fn next(
        &mut self,
        window: &StudioWindow,
        limit: Duration,
    ) -> Result<Option<(Arc<Drawn>, Instant)>> {
        let asked = Instant::now();
        loop {
            if let Some(picture) = self.take()? {
                let at = self.clock.moment(picture.1);
                let still = self.last.elapsed();
                if still >= STILL {
                    self.still += still;
                }
                self.last = Instant::now();
                return Ok(Some((Arc::new(picture.0), at)));
            }
            let header = self.shared.header();
            if header.active.load(Ordering::Acquire) == 0 {
                bail!("{}", self.shared.error());
            }
            let wanted = header.wanted.load(Ordering::Acquire) as usize;
            if wanted > header.slot_bytes as usize {
                self.grow(wanted)?;
                continue;
            }
            if self.last.elapsed() >= STILL {
                self.follow(window)?;
            }
            if asked.elapsed() >= limit {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn take(&mut self) -> Result<Option<(Drawn, i64)>> {
        let header = self.shared.header();
        let slots = &header.slot[..header.slots as usize];
        let ready = |slot: &Slot| slot.number.load(Ordering::Acquire) == self.next;
        let Some(slot) = slots.iter().position(ready) else {
            return Ok(None);
        };
        self.next += 1;
        let ticks = slots[slot].ticks;
        let side = |side: u32| side as usize;
        let picture = Drawn {
            shared: Arc::clone(&self.shared),
            slot,
            width: side(slots[slot].width),
            height: side(slots[slot].height),
            pitch: side(slots[slot].pitch),
        };
        ensure!(
            picture.pitch >= picture.width
                && picture.pitch * picture.height / 2 * 3 <= header.slot_bytes as usize,
            "Studio handed over a picture that does not fit its place"
        );
        Ok(Some((picture, ticks)))
    }

    /// Goes on in memory with room for the larger view.
    fn grow(&mut self, bytes: usize) -> Result<()> {
        let old = self.shared.header();
        let window = old.window.load(Ordering::Relaxed) as i64;
        self.lost = self.lost();
        self.hook = None;
        self.shared = Arc::new(Shared::new(self.pid, window, bytes.next_multiple_of(4096))?);
        let (hook, clock) = FilmHook::start(self.pid, self.shared.memory.name(), self.fps)?;
        (self.hook, self.clock, self.next) = (Some(hook), clock, 1);
        Ok(())
    }

    /// The view gets another window when Play starts or stops.
    fn follow(&mut self, window: &StudioWindow) -> Result<()> {
        ensure!(
            crate::app::update::process_start_identity(self.pid).is_some(),
            "Studio has closed"
        );
        if let Ok(Some(place)) = window.place() {
            let known = &self.shared.header().window;
            known.store(place.view as u64, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Memory that another process opens by its name.
#[cfg(windows)]
pub(crate) use memory::Opened;
#[cfg(windows)]
mod memory {
    use anyhow::{Result, ensure};
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READWRITE, UnmapViewOfFile,
    };

    /// Memory of a name, which stays as long as this does.
    pub(crate) struct Opened {
        pub(crate) name: String,
        mapping: HANDLE,
    }

    impl Opened {
        /// The memory Renium on Linux made under this name.
        pub(crate) fn new(name: &str) -> Result<Self> {
            let path = format!(r"Z:\dev\shm\{name}");
            let file = std::fs::File::options().read(true).write(true).open(path)?;
            Self::of(file.as_raw_handle(), format!("Local\\{name}"), 0)
        }

        fn of(file: HANDLE, name: String, bytes: u64) -> Result<Self> {
            let wide = name.encode_utf16().chain([0]).collect::<Vec<_>>();
            let (high, low) = ((bytes >> 32) as u32, bytes as u32);
            // SAFETY: the name ends with 0, and the handle is closed in `drop`.
            let mapping = unsafe {
                CreateFileMappingW(file, null(), PAGE_READWRITE, high, low, wide.as_ptr())
            };
            let failed = std::io::Error::last_os_error();
            ensure!(!mapping.is_null(), "No memory for pictures: {failed}");
            Ok(Self { name, mapping })
        }
    }

    impl Drop for Opened {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.mapping) };
        }
    }

    pub(super) struct Memory {
        pub(super) start: *mut u8,
        opened: Opened,
    }

    impl Memory {
        pub(super) fn new(pid: u32, bytes: usize) -> Result<Self> {
            static MADE: AtomicU32 = AtomicU32::new(0);
            let own = (std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
            let name = format!("Local\\renium-film-{pid}-{}-{}", own.0, own.1);
            let opened = Opened::of(INVALID_HANDLE_VALUE, name, bytes as u64)?;
            // SAFETY: a new view, undone in `drop`.
            let view = unsafe { MapViewOfFile(opened.mapping, FILE_MAP_ALL_ACCESS, 0, 0, 0) };
            let failed = std::io::Error::last_os_error();
            ensure!(!view.Value.is_null(), "No memory for pictures: {failed}");
            Ok(Self {
                start: view.Value.cast(),
                opened,
            })
        }

        pub(super) fn name(&self) -> &str {
            &self.opened.name
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            // SAFETY: nothing that reads it outlives its `Shared`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.start.cast(),
                });
            }
        }
    }
}

/// Memory that another process opens by its name, on Linux within the sandbox
/// of Studio.
#[cfg(unix)]
mod memory {
    use anyhow::{Context, Result, ensure};
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(super) struct Memory {
        pub(super) start: *mut u8,
        name: String,
        pid: u32,
        bytes: usize,
    }

    #[cfg(target_os = "linux")]
    fn path(pid: u32, name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/proc/{pid}/root/dev/shm")).join(name)
    }

    #[cfg(target_os = "linux")]
    fn make(pid: u32, name: &str) -> std::io::Result<File> {
        let mut options = File::options();
        let options = options.read(true).write(true).create_new(true);
        options.open(path(pid, name))
    }

    #[cfg(target_os = "linux")]
    fn remove(pid: u32, name: &str) {
        let _ = std::fs::remove_file(path(pid, name));
    }

    #[cfg(target_os = "macos")]
    fn make(_: u32, name: &str) -> std::io::Result<File> {
        use std::os::fd::FromRawFd;
        let name = std::ffi::CString::new(name)?;
        let how = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
        // SAFETY: the name ends with 0, and the file is new and only this one's.
        unsafe {
            match libc::shm_open(name.as_ptr(), how, 0o600) {
                -1 => Err(std::io::Error::last_os_error()),
                file => Ok(File::from_raw_fd(file)),
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn remove(_: u32, name: &str) {
        if let Ok(name) = std::ffi::CString::new(name) {
            // SAFETY: the name ends with 0.
            unsafe { libc::shm_unlink(name.as_ptr()) };
        }
    }

    impl Memory {
        pub(super) fn new(pid: u32, bytes: usize) -> Result<Self> {
            static MADE: AtomicU32 = AtomicU32::new(0);
            let own = (std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
            let name = match cfg!(target_os = "macos") {
                // It takes 30 letters there.
                true => format!("/renium-{}-{}", own.0, own.1),
                false => format!("renium-film-{pid}-{}-{}", own.0, own.1),
            };
            remove(pid, &name);
            let opened = make(pid, &name).context("No memory for pictures")?;
            let mut made = Self {
                start: null_mut(),
                name,
                pid,
                bytes,
            };
            opened.set_len(bytes as u64)?;
            // SAFETY: a new mapping of a file of that length, undone in `drop`.
            let start = unsafe {
                libc::mmap(
                    null_mut(),
                    bytes,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    opened.as_raw_fd(),
                    0,
                )
            };
            let failed = std::io::Error::last_os_error();
            ensure!(
                start != libc::MAP_FAILED,
                "No memory for pictures: {failed}"
            );
            made.start = start.cast();
            Ok(made)
        }

        pub(super) fn name(&self) -> &str {
            &self.name
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            remove(self.pid, &self.name);
            if !self.start.is_null() {
                // SAFETY: nothing that reads it outlives its `Shared`.
                unsafe { libc::munmap(self.start.cast(), self.bytes) };
            }
        }
    }

    #[test]
    fn the_memory_of_a_film_goes_with_it() {
        let pid = std::process::id();
        let memory = Memory::new(pid, 4096).unwrap();
        let name = memory.name.clone();
        assert!(make(pid, &name).is_err(), "it is there");
        drop(memory);
        assert!(make(pid, &name).is_ok(), "it went");
        remove(pid, &name);
    }
}

#[test]
fn a_picture_that_is_asked_for_is_drawn_after_that() {
    // What stands for Studio draws the next number every millisecond.
    let shared = Shared::with(std::process::id(), 0, (1, 4096)).unwrap();
    let drawn = AtomicU32::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let (header, slot) = (shared.header(), &shared.header().slot[0]);
            let start = unsafe { shared.memory.start.add(PICTURES) };
            while shared.is_active() {
                let now = drawn.fetch_add(1, Ordering::SeqCst) + 1;
                if slot.number.load(Ordering::Acquire) == ASKED {
                    unsafe {
                        start.cast::<u32>().write(now);
                        let slot = std::ptr::from_ref(slot).cast_mut();
                        (&raw mut (*slot).width).write(1);
                        (&raw mut (*slot).height).write(1);
                    }
                    slot.number.store(now.into(), Ordering::Release);
                }
                if now == 200 {
                    header.active.store(0, Ordering::Release);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        for _ in 0..5 {
            let before = drawn.load(Ordering::SeqCst);
            let (width, height, pixels) = shared.ask().unwrap().unwrap();
            let shown = u32::from_ne_bytes(pixels.try_into().unwrap());
            assert!((width, height) == (1, 1) && shown > before);
            std::thread::sleep(Duration::from_millis(5));
        }
        while shared.is_active() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(shared.ask().unwrap().is_none(), "Studio has ended it");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const BYTES: usize = 4096;

    fn tap() -> Tap {
        let pid = std::process::id();
        Tap {
            hook: None,
            shared: Arc::new(Shared::with(pid, 7, (4, BYTES)).unwrap()),
            clock: Clock {
                ticks: 5000,
                a_second: 1000.0,
                now: Instant::now(),
            },
            pid,
            fps: 60.0,
            next: 1,
            last: Instant::now(),
            lost: 0,
            still: Duration::ZERO,
        }
    }

    /// Hands over a picture as Studio does.
    fn draw(tap: &Tap, slot: usize, number: u64, (width, height, pitch): (u32, u32, u32)) {
        let start = tap.shared.memory.start;
        // SAFETY: nothing reads the slot before it has its number.
        unsafe {
            let drawn = &raw mut (*start.cast::<Header>()).slot[slot];
            (*drawn).ticks = 4000 + number as i64;
            (*drawn).width = width;
            (*drawn).height = height;
            (*drawn).pitch = pitch;
            start
                .add(PICTURES + slot * BYTES)
                .write_bytes(number as u8, BYTES);
            (*drawn).number.store(number, Ordering::Release);
        }
    }

    #[test]
    fn pictures_come_in_the_order_they_were_drawn_and_give_their_place_back() {
        let mut tap = tap();
        let header = tap.shared.header();
        assert_eq!(
            (header.version, header.slots, header.slot_bytes),
            (VERSION, 4, BYTES as u64)
        );
        assert_eq!(header.active.load(Ordering::Relaxed), 1);
        assert_eq!(header.window.load(Ordering::Relaxed), 7);
        assert!(tap.take().unwrap().is_none());
        draw(&tap, 0, 2, (16, 8, 20));
        draw(&tap, 3, 1, (16, 8, 20));
        let (first, ticks) = tap.take().unwrap().unwrap();
        assert_eq!((ticks, first.width, first.height), (4001, 16, 8));
        assert_eq!(*first, [1; 20 * 12]);
        let (second, _) = tap.take().unwrap().unwrap();
        assert!(second.iter().all(|byte| *byte == 2));
        let number = |slot: usize| {
            let number = &tap.shared.header().slot[slot].number;
            number.load(Ordering::Relaxed)
        };
        assert_eq!((number(0), number(3)), (2, 1));
        drop(first);
        assert_eq!((number(0), number(3)), (2, 0));
        drop(second);
        assert_eq!(number(0), 0);

        for (at, size) in [(3, (16, 400, 16)), (4, (16, 8, 12))] {
            draw(&tap, 1, at, size);
            let refused = tap.take().err().unwrap().to_string();
            assert!(refused.contains("does not fit its place"), "{refused}");
        }
    }

    #[test]
    fn a_film_counts_only_what_it_misses_itself() {
        let mut tap = tap();
        let second = Duration::from_secs(1);
        assert_eq!(tap.clock.moment(6000), tap.clock.now + second);
        assert_eq!(tap.clock.moment(5000), tap.clock.now);
        let lose =
            |tap: &Tap, pictures| tap.shared.header().lost.store(pictures, Ordering::Relaxed);
        lose(&tap, 3);
        tap.lost = 2;
        tap.still = second;
        assert_eq!((tap.lost(), tap.still()), (5, second));
        tap.last = Instant::now().checked_sub(STILL).unwrap();
        assert!(tap.still() >= second + STILL);
        tap.begin();
        assert_eq!((tap.lost(), tap.still()), (0, Duration::ZERO));
        lose(&tap, 1);
        assert_eq!(tap.lost(), 1);
    }

    #[test]
    fn studio_learns_that_nobody_takes_its_pictures_any_more() {
        let shared = Shared::new(std::process::id(), 7, WAITING_BYTES / 2).unwrap();
        assert_eq!(shared.header().slots, 4, "never fewer");
        // SAFETY: as above.
        unsafe {
            let error = &raw mut (*shared.memory.start.cast::<Header>()).error;
            error.cast::<u8>().copy_from(b"gone".as_ptr(), 4);
        }
        assert_eq!(shared.error(), "gone");
        let name = shared.memory.name().to_string();
        #[cfg(target_os = "linux")]
        {
            let held = std::fs::File::open(format!("/dev/shm/{name}")).unwrap();
            drop(shared);
            use std::os::unix::fs::FileExt;
            let mut active = [9; 4];
            let at = std::mem::offset_of!(Header, active) as u64;
            held.read_exact_at(&mut active, at).unwrap();
            assert_eq!(active, [0; 4]);
            assert!(!std::path::Path::new("/dev/shm").join(&name).exists());
        }
        #[cfg(target_os = "macos")]
        assert!(name.len() <= 30, "{name}");
        #[cfg(windows)]
        assert!(name.starts_with("Local\\renium-film-"), "{name}");
    }
}
