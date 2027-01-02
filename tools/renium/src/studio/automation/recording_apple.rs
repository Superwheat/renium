//! H.264 from the media engine of a Mac, through VideoToolbox.
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};

use super::recording::{Coded, Coder};

type Ref = *const c_void;
type Output = extern "C" fn(*mut c_void, *mut c_void, i32, u32, Ref);

#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}

const NO_TIME: Time = Time {
    value: 0,
    scale: 0,
    flags: 0,
    epoch: 0,
};
/// Pictures the encoder may hold at once.
const AT_ONCE: usize = 12;
const H264: u32 = u32::from_be_bytes(*b"avc1");
/// NV12 from 16 to 235.
const NV12: i32 = i32::from_be_bytes(*b"420v");
const STEP: i64 = 1000;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: Ref;
    static kCFBooleanFalse: Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(of: Ref);
    fn CFNumberCreate(allocator: Ref, kind: i64, value: *const c_void) -> Ref;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: i64,
        key: *const c_void,
        value: *const c_void,
    ) -> Ref;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Ref;
    static kCVPixelBufferIOSurfacePropertiesKey: Ref;
    static kCVImageBufferColorPrimaries_ITU_R_709_2: Ref;
    static kCVImageBufferTransferFunction_ITU_R_709_2: Ref;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: Ref;
    fn CVPixelBufferPoolCreatePixelBuffer(allocator: Ref, pool: Ref, buffer: *mut Ref) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: Ref, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: Ref, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: Ref, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: Ref, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(sample: Ref) -> Ref;
    fn CMSampleBufferGetFormatDescription(sample: Ref) -> Ref;
    fn CMSampleBufferGetPresentationTimeStamp(sample: Ref) -> Time;
    fn CMBlockBufferGetDataLength(block: Ref) -> usize;
    fn CMBlockBufferCopyDataBytes(block: Ref, from: usize, length: usize, to: *mut u8) -> i32;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        format: Ref,
        index: usize,
        set: *mut *const u8,
        length: *mut usize,
        count: *mut usize,
        length_bytes: *mut i32,
    ) -> i32;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_ProfileLevel: Ref;
    static kVTProfileLevel_H264_High_AutoLevel: Ref;
    static kVTCompressionPropertyKey_RealTime: Ref;
    static kVTCompressionPropertyKey_AllowFrameReordering: Ref;
    static kVTCompressionPropertyKey_Quality: Ref;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: Ref;
    static kVTCompressionPropertyKey_ExpectedFrameRate: Ref;
    static kVTCompressionPropertyKey_ColorPrimaries: Ref;
    static kVTCompressionPropertyKey_TransferFunction: Ref;
    static kVTCompressionPropertyKey_YCbCrMatrix: Ref;
    fn VTCompressionSessionCreate(
        allocator: Ref,
        width: i32,
        height: i32,
        codec: u32,
        encoder: Ref,
        pictures: Ref,
        coded: Ref,
        output: Output,
        context: *mut c_void,
        session: *mut Ref,
    ) -> i32;
    fn VTSessionSetProperty(session: Ref, key: Ref, value: Ref) -> i32;
    fn VTCompressionSessionGetPixelBufferPool(session: Ref) -> Ref;
    fn VTCompressionSessionEncodeFrame(
        session: Ref,
        picture: Ref,
        at: Time,
        length: Time,
        properties: Ref,
        own: *mut c_void,
        flags: *mut u32,
    ) -> i32;
    fn VTCompressionSessionCompleteFrames(session: Ref, until: Time) -> i32;
    fn VTCompressionSessionInvalidate(session: Ref);
}

/// An object of the system that goes with this.
struct Owned(Ref);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: it is this one's reference.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn number(value: i32) -> Owned {
    const INT: i64 = 9;
    // SAFETY: it copies the number.
    Owned(unsafe { CFNumberCreate(null(), INT, (&raw const value).cast()) })
}

fn fraction(value: f32) -> Owned {
    const FLOAT: i64 = 12;
    // SAFETY: it copies the number.
    Owned(unsafe { CFNumberCreate(null(), FLOAT, (&raw const value).cast()) })
}

fn dictionary(entries: &[(Ref, Ref)]) -> Owned {
    let (keys, values): (Vec<_>, Vec<_>) = entries.iter().copied().unzip();
    // SAFETY: it takes references of its own to what it holds.
    Owned(unsafe {
        CFDictionaryCreate(
            null(),
            keys.as_ptr(),
            values.as_ptr(),
            entries.len() as i64,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    })
}

fn done(status: i32, what: &str) -> Result<()> {
    ensure!(status == 0, "The Mac's video encoder {what} ({status})");
    Ok(())
}

/// The picture as H.264 with start codes, a key frame with its parameters.
fn coded(sample: Ref) -> Result<Coded> {
    const START: [u8; 4] = [0, 0, 0, 1];
    // SAFETY: the sample lives until the callback is over, and with it all that
    // is read here.
    let (at, mut units, parameters) = unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        let mut units = vec![0; CMBlockBufferGetDataLength(block)];
        let read = CMBlockBufferCopyDataBytes(block, 0, units.len(), units.as_mut_ptr());
        done(read, "gave nothing to read")?;
        let format = CMSampleBufferGetFormatDescription(sample);
        let mut parameters = Vec::new();
        for index in 0..2 {
            let (mut set, mut length) = (null(), 0);
            let found = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format,
                index,
                &mut set,
                &mut length,
                null_mut(),
                null_mut(),
            );
            done(found, "omitted its parameters")?;
            parameters.extend(START);
            parameters.extend(std::slice::from_raw_parts(set, length));
        }
        let at = CMSampleBufferGetPresentationTimeStamp(sample);
        (at, units, parameters)
    };
    let (mut from, mut is_key) = (0, false);
    while let Some(length) = units.get_mut(from..from + 4) {
        let bytes = u32::from_be_bytes([length[0], length[1], length[2], length[3]]);
        length.copy_from_slice(&START);
        is_key |= units.get(from + 4).is_some_and(|kind| kind & 0x1f == 5);
        from += 4 + bytes as usize;
    }
    if is_key {
        units.splice(0..0, parameters);
    }
    Ok(Coded {
        bytes: units,
        picture: (at.value / STEP) as usize,
    })
}

extern "C" fn output(context: *mut c_void, _: *mut c_void, status: i32, _: u32, sample: Ref) {
    // SAFETY: the session is over before its `Apple` goes, which owns this.
    let to = unsafe { &*context.cast::<mpsc::Sender<Result<Coded>>>() };
    let _ = to.send(match (status, sample.is_null()) {
        (0, false) => coded(sample),
        _ => Err(anyhow!("The Mac's video encoder lost a picture ({status})")),
    });
}

pub(super) struct Apple {
    session: Owned,
    ready: mpsc::Receiver<Result<Coded>>,
    _to: Box<mpsc::Sender<Result<Coded>>>,
    size: (usize, usize),
    scale: i32,
    taken: usize,
    given: usize,
    ended: bool,
}

// SAFETY: VideoToolbox lets any thread use a session, one at a time.
unsafe impl Send for Apple {}

impl Apple {
    /// `quality` goes from 0 to 1, which loses nothing.
    pub(super) fn start(
        size: (usize, usize),
        fps: f64,
        quality: f32,
        key_frame_every: u32,
    ) -> Result<Self> {
        let (to, ready) = mpsc::channel();
        let to = Box::new(to);
        let nothing = dictionary(&[]);
        let format = number(NV12);
        // SAFETY: these are names of the system, which stay.
        let pictures = unsafe {
            dictionary(&[
                (kCVPixelBufferPixelFormatTypeKey, format.0),
                (kCVPixelBufferIOSurfacePropertiesKey, nothing.0),
            ])
        };
        let mut session = null();
        // SAFETY: the session ends before `to` goes.
        let made = unsafe {
            VTCompressionSessionCreate(
                null(),
                size.0 as i32,
                size.1 as i32,
                H264,
                null(),
                pictures.0,
                null(),
                output,
                (&raw const *to).cast_mut().cast(),
                &mut session,
            )
        };
        done(made, "did not start")?;
        let apple = Self {
            session: Owned(session),
            ready,
            _to: to,
            size,
            scale: (fps * STEP as f64).round() as i32,
            taken: 0,
            given: 0,
            ended: false,
        };
        // SAFETY: as above.
        unsafe {
            for (key, value) in [
                (
                    kVTCompressionPropertyKey_ProfileLevel,
                    kVTProfileLevel_H264_High_AutoLevel,
                ),
                (kVTCompressionPropertyKey_RealTime, kCFBooleanFalse),
                (
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    kCFBooleanTrue,
                ),
                (
                    kVTCompressionPropertyKey_ColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                ),
                (
                    kVTCompressionPropertyKey_TransferFunction,
                    kCVImageBufferTransferFunction_ITU_R_709_2,
                ),
                (
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                ),
            ] {
                apple.set(key, value)?;
            }
            let every = number(key_frame_every as i32);
            apple.set(kVTCompressionPropertyKey_MaxKeyFrameInterval, every.0)?;
            let rate = fraction(fps as f32);
            apple.set(kVTCompressionPropertyKey_ExpectedFrameRate, rate.0)?;
            apple.set(kVTCompressionPropertyKey_Quality, fraction(quality).0)?;
        }
        Ok(apple)
    }

    fn set(&self, key: Ref, value: Ref) -> Result<()> {
        // SAFETY: both live until it returns.
        let set = unsafe { VTSessionSetProperty(self.session.0, key, value) };
        done(set, "does not take a setting")
    }

    fn picture(&self, planes: &[u8]) -> Result<Owned> {
        let (width, height) = self.size;
        let mut buffer = null();
        // SAFETY: a new buffer in the format above, which this one owns, with
        // rows as far apart as it says.
        unsafe {
            let pool = VTCompressionSessionGetPixelBufferPool(self.session.0);
            let made = CVPixelBufferPoolCreatePixelBuffer(null(), pool, &mut buffer);
            done(made, "has no room for a picture")?;
            let buffer = Owned(buffer);
            done(CVPixelBufferLockBaseAddress(buffer.0, 0), "keeps its room")?;
            let (light, color) = planes.split_at(width * height);
            for (plane, rows) in [light, color].into_iter().enumerate() {
                let to = CVPixelBufferGetBaseAddressOfPlane(buffer.0, plane);
                let apart = CVPixelBufferGetBytesPerRowOfPlane(buffer.0, plane);
                for (row, from) in rows.chunks_exact(width).enumerate() {
                    std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(row * apart), width);
                }
            }
            CVPixelBufferUnlockBaseAddress(buffer.0, 0);
            Ok(buffer)
        }
    }

    fn next(&mut self) -> Result<Coded> {
        const LIMIT: Duration = Duration::from_secs(10);
        let coded = self.ready.recv_timeout(LIMIT);
        self.given += 1;
        coded.context("The Mac's video encoder stopped")?
    }
}

impl Coder for Apple {
    fn name(&self) -> &'static str {
        "apple"
    }

    fn ahead(&self) -> usize {
        2
    }

    fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>> {
        const VALID: u32 = 1;
        let picture = self.picture(planes)?;
        let at = Time {
            value: self.taken as i64 * STEP,
            scale: self.scale,
            flags: VALID,
            epoch: 0,
        };
        // SAFETY: the session takes a reference of its own to the picture.
        let taken = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session.0,
                picture.0,
                at,
                NO_TIME,
                null(),
                null_mut(),
                null_mut(),
            )
        };
        done(taken, "refused a picture")?;
        self.taken += 1;
        if self.taken - self.given > AT_ONCE {
            return self.next().map(Some);
        }
        let ready = self.ready.try_recv().ok();
        self.given += usize::from(ready.is_some());
        ready.transpose()
    }

    fn rest(&mut self) -> Result<Option<Coded>> {
        if !std::mem::replace(&mut self.ended, true) {
            // SAFETY: the session is alive.
            let ended = unsafe { VTCompressionSessionCompleteFrames(self.session.0, NO_TIME) };
            done(ended, "did not finish")?;
        }
        (self.given < self.taken).then(|| self.next()).transpose()
    }
}

impl Drop for Apple {
    fn drop(&mut self) {
        // SAFETY: no output comes after this.
        unsafe { VTCompressionSessionInvalidate(self.session.0) };
    }
}

#[test]
fn a_mac_codes_with_the_colors_of_a_screen_and_places_to_start_from() -> Result<()> {
    let (width, height) = (320, 240);
    let every = 20;
    let mut coder = Apple::start((width, height), 60.0, 0.6, every)?;
    let mut coded = Vec::new();
    for picture in 0..100 {
        let mut planes = vec![128; width * height / 2 * 3];
        planes[width * 2 * picture..][..width * 40].fill(200);
        coded.extend(coder.code(&planes)?);
    }
    while let Some(picture) = coder.rest()? {
        coded.push(picture);
    }
    for (place, coded) in coded.iter().enumerate() {
        assert!(place <= coded.picture + coder.ahead(), "{place}");
    }
    let parameters = |coded: &&Coded| coded.bytes[4] & 0x1f == 7;
    let starts = coded.iter().filter(parameters).collect::<Vec<_>>();
    let pictures = starts.iter().map(|start| start.picture).collect::<Vec<_>>();
    let far = |next: &[usize]| next[1] - next[0] > every as usize;
    let starts_often = pictures[0] == 0 && !pictures.windows(2).any(far);
    assert!(starts_often && pictures.len() < 8, "{pictures:?}");
    let high_profile = 100;
    assert_eq!(starts[0].bytes[5], high_profile);
    let bits = starts[0].bytes[4..50].iter();
    let bits = bits.map(|byte| format!("{byte:08b}")).collect::<String>();
    // No full range, and BT.709 for all three of its colors.
    assert!(bits.contains("110101000000010000000100000001"), "{bits}");
    Ok(())
}

#[test]
fn recordings_on_a_mac_leave_no_memory_behind() {
    use crate::daemon::memory;

    fn record() -> Result<()> {
        let size = (1920, 1080);
        let planes = vec![128; size.0 * size.1 / 2 * 3];
        let mut coder = Apple::start(size, 60.0, 0.6, 120)?;
        let mut coded = 0;
        for _ in 0..AT_ONCE + 5 {
            coded += usize::from(coder.code(&planes)?.is_some());
        }
        while coder.rest()?.is_some() {
            coded += 1;
        }
        ensure!(coded == AT_ONCE + 5, "{coded} pictures came back");
        Ok(())
    }

    let test = concat!(
        "studio::automation::recording_apple::",
        "recordings_on_a_mac_leave_no_memory_behind"
    );
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    // Each on a thread of its own, as they come.
    let recordings = |count| {
        for _ in 0..count {
            std::thread::spawn(record).join().unwrap().unwrap();
        }
    };
    recordings(3);
    let before = memory::held();
    recordings(12);
    let kept = memory::held().saturating_sub(before) >> 20;
    // One set of its pictures is 37 MB.
    assert!(kept < 40, "12 recordings left {kept} MB");
}
