//! H.264 from the encoder of an NVIDIA graphics card, whose driver brings the
//! library on Windows and on Linux. The layouts are those of nvEncodeAPI.h
//! 11.1, which every driver since 471 understands.
use std::ffi::{CStr, c_void};
use std::ptr::null_mut;

use anyhow::{Context, Result, ensure};

use super::recording::{Coded, Coder};

type Handle = *mut c_void;
/// Most functions take the encoder and one structure or buffer.
type With = unsafe extern "system" fn(Handle, Handle) -> i32;

const API: u32 = 0x0100_000B;
const INITIALIZE: usize = 96;
const CREATE_INPUT: usize = 104;
const DESTROY_INPUT: usize = 112;
const CREATE_OUTPUT: usize = 120;
const DESTROY_OUTPUT: usize = 128;
const ENCODE: usize = 136;
const LOCK_OUTPUT: usize = 144;
const UNLOCK_OUTPUT: usize = 152;
const LOCK_INPUT: usize = 160;
const UNLOCK_INPUT: usize = 168;
const DESTROY: usize = 224;
const OPEN: usize = 240;
const PRESET_OF: usize = 320;

const H264: Guid = Guid(0x4CA4_4E63_6BC8_2762, 0xBFF6_21F3_501E_85AA);
const HIGH_PROFILE: Guid = Guid(0x4B89_4F7A_E7CB_C309, 0x10E3_2BC9_37D5_2AAF);
/// The fourth of seven presets: the ones after it take twice as long and gain
/// nothing that is seen.
const PRESET: Guid = Guid(0x4862_DF06_90A7_B826, 0x8186_A073_6DCD_D2B9);
const FOR_QUALITY: u32 = 1;
const NV12: u32 = 1;
/// Three pictures between two others refer to both, which saves a fifth. The
/// middle one goes before the first, as the first refers to it too.
const TO_THE_NEXT: usize = 4;
const AHEAD: usize = 2;
/// So many pictures are looked at before one is coded: a new scene then starts
/// with a keyframe and as sharp as it goes on.
const LOOKED_AT: usize = 8;
/// The card works on some pictures while the next one is handed over.
const AT_ONCE: usize = LOOKED_AT + TO_THE_NEXT + 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u64, u64);

/// A structure of the library: 0 but for what is put at its places, of which
/// the first is its version.
#[repr(C, align(8))]
struct Layout<const SIZE: usize>([u8; SIZE]);

impl<const SIZE: usize> Layout<SIZE> {
    fn new(version: u32) -> Box<Self> {
        let mut made = Box::new(Self([0; SIZE]));
        made.put(0, version);
        made
    }

    fn put<T: Copy>(&mut self, at: usize, value: T) {
        let place = &mut self.0[at..at + size_of::<T>()];
        // SAFETY: the place is as large as the value.
        unsafe { place.as_mut_ptr().cast::<T>().write_unaligned(value) };
    }

    /// `T` is a number or a pointer.
    fn get<T: Copy>(&self, at: usize) -> T {
        let place = &self.0[at..at + size_of::<T>()];
        // SAFETY: the place is as large as the value, which has no wrong bits.
        unsafe { place.as_ptr().cast::<T>().read_unaligned() }
    }

    fn all(&mut self) -> Handle {
        self.0.as_mut_ptr().cast()
    }
}

#[cfg(windows)]
fn function(library: &CStr, name: &CStr) -> Option<Handle> {
    super::recording_media::function(library.to_str().ok()?, name)
}

#[cfg(target_os = "linux")]
fn function(library: &CStr, name: &CStr) -> Option<Handle> {
    // SAFETY: both names end with 0, and the library stays loaded.
    let found = unsafe {
        let library = libc::dlopen(library.as_ptr(), libc::RTLD_NOW);
        (!library.is_null()).then(|| libc::dlsym(library, name.as_ptr()))
    };
    found.filter(|found| !found.is_null())
}

const CUDA: &CStr = if cfg!(windows) {
    c"nvcuda.dll"
} else {
    c"libcuda.so.1"
};
const ENCODER: &CStr = if cfg!(windows) {
    c"nvEncodeAPI64.dll"
} else {
    c"libnvidia-encode.so.1"
};

/// A place on the card that encodes.
struct Card(Handle);

impl Card {
    fn new() -> Result<Self> {
        const WAIT_WITHOUT_SPINNING: u32 = 4;
        let named = |name| function(CUDA, name).context("No NVIDIA card");
        let mut card = null_mut();
        let mut device = 0;
        // SAFETY: the types are those of cuda.h.
        unsafe {
            let start: unsafe extern "system" fn(u32) -> i32 =
                std::mem::transmute(named(c"cuInit")?);
            let device_of: unsafe extern "system" fn(*mut i32, i32) -> i32 =
                std::mem::transmute(named(c"cuDeviceGet")?);
            let create: unsafe extern "system" fn(*mut Handle, u32, i32) -> i32 =
                std::mem::transmute(named(c"cuCtxCreate_v2")?);
            let done = start(0) == 0
                && device_of(&mut device, 0) == 0
                && create(&mut card, WAIT_WITHOUT_SPINNING, device) == 0;
            ensure!(done, "The NVIDIA card gives no room to encode");
        }
        Ok(Self(card))
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let destroy = (!self.0.is_null()).then(|| function(CUDA, c"cuCtxDestroy_v2"));
        if let Some(destroy) = destroy.flatten() {
            // SAFETY: the type is that of cuda.h, and the encoder is gone.
            unsafe {
                let destroy: unsafe extern "system" fn(Handle) -> i32 =
                    std::mem::transmute(destroy);
                destroy(self.0);
            }
        }
    }
}

/// The encoder, open for a recording of any size. That takes a while.
pub(super) struct Session {
    functions: Box<Layout<2552>>,
    encoder: Handle,
    card: Card,
}

// SAFETY: the library lets any thread use an encoder, one at a time.
unsafe impl Send for Session {}

pub(super) struct Nvidia {
    session: Session,
    buffers: [(Handle, Handle); AT_ONCE],
    size: (usize, usize),
    taken: usize,
    given: usize,
    ended: bool,
}

// SAFETY: its buffers are as good on any thread as their encoder.
unsafe impl Send for Nvidia {}

impl Session {
    pub(super) fn new() -> Result<Self> {
        let card = Card::new()?;
        let mut functions = Layout::new(0x7102_000B);
        let list = function(ENCODER, c"NvEncodeAPICreateInstance").context("No NVIDIA encoder")?;
        // SAFETY: this and what follows are the types and layouts of the header.
        let listed = unsafe {
            let list: unsafe extern "system" fn(Handle) -> i32 = std::mem::transmute(list);
            list(functions.all())
        };
        ensure!(listed == 0, "The NVIDIA driver is too old ({listed})");
        let mut made = Self {
            functions,
            encoder: null_mut(),
            card,
        };
        made.open()?;
        Ok(made)
    }

    fn open(&mut self) -> Result<()> {
        const CUDA_DEVICE: u32 = 1;
        let mut session = Layout::<1552>::new(0x7101_000B);
        session.put(4, CUDA_DEVICE);
        session.put(8, self.card.0);
        session.put(24, API);
        let open: unsafe extern "system" fn(Handle, *mut Handle) -> i32 = self.functions.get(OPEN);
        let status = unsafe { open(session.all(), &mut self.encoder) };
        ensure!(status == 0, "The NVIDIA encoder did not open ({status})");
        Ok(())
    }

    fn call(&self, function: usize, with: Handle) -> Result<()> {
        const WAITS_FOR_THE_NEXT: i32 = 17;
        let call: With = self.functions.get(function);
        // SAFETY: `with` is what the function takes, and lives until it is done.
        let status = unsafe { call(self.encoder, with) };
        ensure!(
            status == 0 || (function == ENCODE && status == WAITS_FOR_THE_NEXT),
            "The NVIDIA encoder failed ({function}: {status})"
        );
        Ok(())
    }

    fn set(
        &self,
        size: (usize, usize),
        frames_in_1000_seconds: u32,
        quality: u8,
        key_frame_every: u32,
    ) -> Result<()> {
        const CONFIG: usize = 8;
        const CONSTANT_QUALITY: u32 = 1;
        const H264: usize = CONFIG + 168;
        const PARAMETERS_IN_KEY_FRAMES: u32 = 1 << 12;
        const LOOK_AHEAD: u32 = 1 << 5;
        const BT709: u32 = 1;
        let mut preset = Layout::<5128>::new(0xF104_000B);
        preset.put(CONFIG, 0xF107_000Bu32);
        type PresetOf = unsafe extern "system" fn(Handle, Guid, Guid, u32, Handle) -> i32;
        let preset_of: PresetOf = self.functions.get(PRESET_OF);
        let status = unsafe {
            let codec = self::H264;
            preset_of(self.encoder, codec, PRESET, FOR_QUALITY, preset.all())
        };
        ensure!(
            status == 0,
            "The NVIDIA encoder has no such preset ({status})"
        );
        preset.put(CONFIG + 4, HIGH_PROFILE);
        preset.put(CONFIG + 20, [key_frame_every, TO_THE_NEXT as u32]);
        preset.put(CONFIG + 44, CONSTANT_QUALITY);
        preset.put(CONFIG + 60, [0u32; 2]);
        let control = preset.get::<u32>(CONFIG + 76);
        preset.put(CONFIG + 76, control | LOOK_AHEAD);
        preset.put(CONFIG + 128, quality);
        preset.put(CONFIG + 130, LOOKED_AT as u16);
        let flags = preset.get::<u32>(H264);
        preset.put(H264, flags | PARAMETERS_IN_KEY_FRAMES);
        preset.put(H264 + 8, key_frame_every);
        // The kind of signal: any format, 16 to 235, and its three colors.
        preset.put(H264 + 80, [1, 5, 0, 1, BT709, BT709, BT709]);

        let (width, height) = (size.0 as u32, size.1 as u32);
        let mut wanted = Layout::<1808>::new(0xF105_000B);
        wanted.put(4, [self::H264, PRESET]);
        wanted.put(
            36,
            [width, height, width, height, frames_in_1000_seconds, 1000],
        );
        wanted.put(64, 1u32);
        wanted.put(88, preset.0[CONFIG..].as_mut_ptr());
        wanted.put(136, FOR_QUALITY);
        self.call(INITIALIZE, wanted.all())
    }

    fn input(&self, size: (usize, usize)) -> Result<Handle> {
        let mut input = Layout::<776>::new(0x7101_000B);
        input.put(4, [size.0 as u32, size.1 as u32, 0, NV12]);
        self.call(CREATE_INPUT, input.all())?;
        Ok(input.get(24))
    }

    fn output(&self) -> Result<Handle> {
        let mut output = Layout::<776>::new(0x7101_000B);
        self.call(CREATE_OUTPUT, output.all())?;
        Ok(output.get(16))
    }
}

impl Nvidia {
    /// `quality` is the quantizer of an average picture.
    pub(super) fn new(
        session: Session,
        size: (usize, usize),
        fps: f64,
        quality: u8,
        key_frame_every: u32,
    ) -> Result<Self> {
        let fps = (fps * 1000.0).round() as u32;
        session.set(size, fps, quality, key_frame_every)?;
        let mut made = Self {
            session,
            buffers: [(null_mut(), null_mut()); AT_ONCE],
            size,
            taken: 0,
            given: 0,
            ended: false,
        };
        for (input, output) in &mut made.buffers {
            *input = made.session.input(size)?;
            *output = made.session.output()?;
        }
        Ok(made)
    }

    fn hand_over(&mut self, planes: &[u8]) -> Result<()> {
        let (input, output) = self.buffers[self.taken % AT_ONCE];
        let (width, height) = self.size;
        let mut lock = Layout::<1544>::new(0x7101_000B);
        lock.put(8, input);
        self.session.call(LOCK_INPUT, lock.all())?;
        let (to, pitch) = (lock.get::<*mut u8>(16), lock.get::<u32>(24) as usize);
        for (row, from) in planes.chunks_exact(width).take(height / 2 * 3).enumerate() {
            // SAFETY: the buffer has these rows, `pitch` apart.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(row * pitch), width) };
        }
        self.session.call(UNLOCK_INPUT, input)?;

        const WHOLE_FRAME: u32 = 1;
        let mut picture = Layout::<3344>::new(0xF104_000B);
        picture.put(4, [width as u32, height as u32, pitch as u32]);
        picture.put(20, self.taken as u32);
        picture.put(24, self.taken as u64);
        picture.put(40, [input, output]);
        picture.put(64, [NV12, WHOLE_FRAME]);
        self.session.call(ENCODE, picture.all())?;
        self.taken += 1;
        Ok(())
    }

    /// The next one that is done.
    fn next(&mut self) -> Result<Coded> {
        let (_, output) = self.buffers[self.given % AT_ONCE];
        let mut lock = Layout::<1544>::new(0x7101_000B);
        lock.put(8, output);
        self.session.call(LOCK_OUTPUT, lock.all())?;
        let (bytes, length) = (lock.get::<*const u8>(56), lock.get::<u32>(36) as usize);
        // SAFETY: the encoder says how much of it is filled.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, length) }.to_vec();
        self.session.call(UNLOCK_OUTPUT, output)?;
        self.given += 1;
        let picture = lock.get::<u64>(40) as usize;
        Ok(Coded { bytes, picture })
    }
}

impl Coder for Nvidia {
    fn name(&self) -> &'static str {
        "nvidia"
    }

    fn ahead(&self) -> usize {
        AHEAD
    }

    fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>> {
        let done = (self.taken - self.given == AT_ONCE).then(|| self.next());
        self.hand_over(planes)?;
        done.transpose()
    }

    fn rest(&mut self) -> Result<Option<Coded>> {
        if !std::mem::replace(&mut self.ended, true) {
            const END: u32 = 8;
            let mut end = Layout::<3344>::new(0xF104_000B);
            end.put(16, END);
            self.session.call(ENCODE, end.all())?;
        }
        (self.given < self.taken).then(|| self.next()).transpose()
    }
}

impl Drop for Nvidia {
    fn drop(&mut self) {
        // Windows keeps those that nobody gives back, 47 MB for 1920x1080.
        for (input, output) in self.buffers {
            for (function, buffer) in [(DESTROY_INPUT, input), (DESTROY_OUTPUT, output)] {
                if !buffer.is_null() {
                    let _ = self.session.call(function, buffer);
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            type Destroy = unsafe extern "system" fn(Handle) -> i32;
            let destroy: Destroy = self.functions.get(DESTROY);
            // SAFETY: nothing uses it any more.
            unsafe { destroy(self.encoder) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const SIZE: (usize, usize) = (64, 36);

    /// What a driver that only takes notes was asked for.
    #[derive(Default)]
    struct Notes {
        open: Vec<(&'static str, usize)>,
        made: usize,
        /// It refuses the buffer after so many.
        room: usize,
        wrong: Vec<String>,
        closed: bool,
    }

    thread_local! {
        static NOTES: RefCell<Notes> = RefCell::default();
    }

    fn make(kind: &'static str, layout: Handle, at: usize) -> i32 {
        NOTES.with_borrow_mut(|notes| {
            if notes.made == notes.room {
                return 10;
            }
            notes.made += 1;
            notes.open.push((kind, notes.made));
            // SAFETY: the caller's layout has a pointer there.
            unsafe {
                layout
                    .byte_add(at)
                    .cast::<usize>()
                    .write_unaligned(notes.made)
            };
            0
        })
    }

    fn give_back(kind: &'static str, buffer: Handle) -> i32 {
        NOTES.with_borrow_mut(|notes| {
            let known = (notes.open.iter()).position(|open| *open == (kind, buffer as usize));
            match known {
                Some(known) if !notes.closed => drop(notes.open.remove(known)),
                _ => notes.wrong.push(format!("{kind} {buffer:?}")),
            }
            0
        })
    }

    unsafe extern "system" fn make_input(_: Handle, layout: Handle) -> i32 {
        make("input", layout, 24)
    }

    unsafe extern "system" fn make_output(_: Handle, layout: Handle) -> i32 {
        make("output", layout, 16)
    }

    unsafe extern "system" fn give_input_back(_: Handle, buffer: Handle) -> i32 {
        give_back("input", buffer)
    }

    unsafe extern "system" fn give_output_back(_: Handle, buffer: Handle) -> i32 {
        give_back("output", buffer)
    }

    unsafe extern "system" fn done(_: Handle, _: Handle) -> i32 {
        0
    }

    unsafe extern "system" fn preset(_: Handle, _: Guid, _: Guid, _: u32, _: Handle) -> i32 {
        0
    }

    unsafe extern "system" fn close(_: Handle) -> i32 {
        NOTES.with_borrow_mut(|notes| notes.closed = true);
        0
    }

    /// Opens the encoder of that driver, which has `room` for so many buffers,
    /// closes it again and tells what the driver noted.
    fn opened_and_closed(room: usize) -> (bool, Notes) {
        NOTES.set(Notes {
            room,
            ..Notes::default()
        });
        let mut functions = Layout::<2552>::new(0);
        functions.put(INITIALIZE, done as With);
        functions.put(CREATE_INPUT, make_input as With);
        functions.put(CREATE_OUTPUT, make_output as With);
        functions.put(DESTROY_INPUT, give_input_back as With);
        functions.put(DESTROY_OUTPUT, give_output_back as With);
        functions.put(
            PRESET_OF,
            preset as unsafe extern "system" fn(Handle, Guid, Guid, u32, Handle) -> i32,
        );
        functions.put(DESTROY, close as unsafe extern "system" fn(Handle) -> i32);
        let session = Session {
            functions,
            encoder: std::ptr::dangling_mut(),
            card: Card(null_mut()),
        };
        let opened = Nvidia::new(session, SIZE, 60.0, 20, 60).is_ok();
        (opened, NOTES.take())
    }

    #[test]
    fn every_buffer_of_the_encoder_is_given_back_before_it_closes() {
        for room in [2 * AT_ONCE, 0, 1, AT_ONCE, 2 * AT_ONCE - 1] {
            let (opened, notes) = opened_and_closed(room);
            assert_eq!(opened, room == 2 * AT_ONCE);
            assert_eq!(notes.made, room);
            assert_eq!(notes.open, [], "still held of {room}");
            assert_eq!(notes.wrong, [""; 0]);
            assert!(notes.closed);
        }
    }

    /// Needs an NVIDIA card: without one there is nothing to measure. What the
    /// other tests hold would count too.
    #[test]
    fn recordings_on_a_card_leave_no_memory_behind() -> Result<()> {
        use crate::daemon::memory;

        fn record() -> Result<()> {
            let size = (1920, 1080);
            let planes = vec![128; size.0 * size.1 / 2 * 3];
            let mut coder = Nvidia::new(Session::new()?, size, 60.0, 20, 60)?;
            for _ in 0..AT_ONCE + 5 {
                coder.code(&planes)?;
            }
            while coder.rest()?.is_some() {}
            drop(coder);
            memory::release_libraries();
            Ok(())
        }

        let test = concat!(
            "studio::automation::recording_nvidia::tests::",
            "recordings_on_a_card_leave_no_memory_behind"
        );
        if Session::new().is_err() || !crate::tests::support::runs_in_its_own_process(test) {
            return Ok(());
        }
        // Each on a thread of its own, as they come.
        let recordings = |count| {
            let mut threads = (0..count).map(|_| std::thread::spawn(record));
            threads.try_for_each(|recording| recording.join().unwrap())
        };
        recordings(3)?;
        let before = memory::held();
        recordings(12)?;
        let kept = memory::held().saturating_sub(before) >> 20;
        // One set of its buffers is 47 MB.
        assert!(kept < 60, "12 recordings left {kept} MB");
        Ok(())
    }
}
