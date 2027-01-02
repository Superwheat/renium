use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::system::LockRecover;
use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonQuality, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, IMFAttributes, IMFMediaBuffer,
    IMFMediaType, IMFSample, IMFSinkWriter, MF_LOW_LATENCY,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE, MF_VERSION, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235,
    MFTranscodeContainerType_MPEG4, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_Quality, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{HRESULT, HSTRING, Interface, PCWSTR};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

const TICKS_PER_SECOND: u64 = 10_000_000;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u32 = 2;
const AUDIO_BITS_PER_SAMPLE: u32 = 16;
const AUDIO_BITRATE_BYTES_PER_SEC: u32 = 24_000;
type ProvenProfile = (usize, usize, u32, bool, bool);
static PROVEN: Mutex<Vec<ProvenProfile>> = Mutex::new(Vec::new());
const BITS_PER_PIXEL: f64 = 0.4;

struct Api {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    attributes: unsafe extern "system" fn(*mut Option<IMFAttributes>, u32) -> HRESULT,
    media_type: unsafe extern "system" fn(*mut Option<IMFMediaType>) -> HRESULT,
    memory_buffer: unsafe extern "system" fn(u32, *mut Option<IMFMediaBuffer>) -> HRESULT,
    sample: unsafe extern "system" fn(*mut Option<IMFSample>) -> HRESULT,
    sink_writer: unsafe extern "system" fn(
        PCWSTR,
        *mut c_void,
        *mut c_void,
        *mut Option<IMFSinkWriter>,
    ) -> HRESULT,
}

fn library(name: &str) -> Option<HMODULE> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    (!module.is_null()).then_some(module)
}

fn entry<T: Copy>(module: HMODULE, name: &CStr) -> Option<T> {
    let found = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    assert_eq!(size_of::<T>(), size_of_val(&found));
    Some(unsafe { std::mem::transmute_copy(&found) })
}

pub(super) fn function(library: &str, name: &CStr) -> Option<*mut c_void> {
    entry(self::library(library)?, name)
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let platform = library("mfplat.dll")?;
        let readwrite = library("mfreadwrite.dll")?;
        Some(Api {
            startup: entry(platform, c"MFStartup")?,
            shutdown: entry(platform, c"MFShutdown")?,
            attributes: entry(platform, c"MFCreateAttributes")?,
            media_type: entry(platform, c"MFCreateMediaType")?,
            memory_buffer: entry(platform, c"MFCreateMemoryBuffer")?,
            sample: entry(platform, c"MFCreateSample")?,
            sink_writer: entry(readwrite, c"MFCreateSinkWriterFromURL")?,
        })
    })
    .as_ref()
}

fn made<T>(make: impl FnOnce(*mut Option<T>) -> HRESULT) -> Result<T> {
    let mut value = None;
    make(&mut value).ok()?;
    value.context("Media Foundation returned no object")
}

impl Api {
    fn new_attributes(&self, size: u32) -> Result<IMFAttributes> {
        made(|value| unsafe { (self.attributes)(value, size) })
    }

    fn new_media_type(&self) -> Result<IMFMediaType> {
        made(|value| unsafe { (self.media_type)(value) })
    }
}

fn ticks(at: Duration) -> Result<i64> {
    Ok(i64::try_from(at.as_nanos() / 100)?)
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

pub(super) struct Settings {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) fps: f64,
    pub(super) quality: f32,
    pub(super) key_frame_every: u32,
    pub(super) audio: bool,
    /// The sound comes once all pictures are in.
    pub(super) sound_last: bool,
}

pub(super) struct MediaFile {
    api: &'static Api,
    writer: Option<IMFSinkWriter>,
    stream: u32,
    audio_stream: Option<u32>,
    audio_frames_written: u64,
    audio_failed: bool,
    width: usize,
    height: usize,
    pending: Option<(IMFSample, Duration)>,
    started: bool,
    apartment: bool,
}

impl MediaFile {
    pub(super) fn start(path: &Path, settings: &Settings) -> Result<Self> {
        let api = api().context("Media Foundation is not installed")?;
        let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let mut file = Self {
            api,
            writer: None,
            stream: 0,
            audio_stream: None,
            audio_frames_written: 0,
            audio_failed: false,
            width: settings.width,
            height: settings.height,
            pending: None,
            started: false,
            apartment,
        };
        unsafe { (api.startup)(MF_VERSION, 0) }.ok()?;
        file.started = true;
        for hardware in [true, false] {
            let rate = (settings.fps * 1000.0).round() as u32;
            let size = (
                settings.width,
                settings.height,
                rate,
                hardware,
                settings.audio,
            );
            let known = PROVEN.lock_recover().contains(&size);
            let opened = if known {
                file.open(path, settings, hardware)
            } else {
                file.prove(path, settings, hardware)
            };
            match opened {
                Ok(()) if known => return Ok(file),
                Ok(()) => {
                    PROVEN.lock_recover().push(size);
                    return Ok(file);
                }
                Err(_) => {
                    file.writer = None;
                    file.audio_stream = None;
                    file.audio_frames_written = 0;
                }
            }
        }
        bail!("No system encoder takes this video")
    }

    fn prove(&mut self, path: &Path, settings: &Settings, hardware: bool) -> Result<()> {
        self.pending = None;
        self.writer = None;
        self.audio_stream = None;
        self.audio_frames_written = 0;
        self.open(path, settings, hardware)?;
        self.add(&vec![128; self.width * self.height / 2 * 3], Duration::ZERO)?;
        self.write(Duration::from_millis(1))?;
        if settings.audio {
            self.add_audio(&[0i16; 2048])?;
        }
        unsafe { self.writer()?.Finalize()? };
        self.writer = None;
        self.audio_stream = None;
        self.audio_frames_written = 0;
        self.open(path, settings, hardware)
    }

    fn open(&mut self, path: &Path, settings: &Settings, hardware: bool) -> Result<()> {
        let api = self.api;
        let (width, height) = (
            u32::try_from(settings.width)?,
            u32::try_from(settings.height)?,
        );
        let rate = pair((settings.fps * 1000.0).round() as u32, 1000);
        let bits = (settings.width * settings.height) as f64 * settings.fps * BITS_PER_PIXEL;
        let colors = |kind: &IMFMediaType| -> Result<()> {
            unsafe {
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
                kind.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
                kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            }
            Ok(())
        };
        unsafe {
            let options = api.new_attributes(4)?;
            options.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            )?;
            options.SetUINT32(&MF_LOW_LATENCY, 1)?;
            // Else each picture waits about a second for the sound beside it.
            options.SetUINT32(
                &MF_SINK_WRITER_DISABLE_THROTTLING,
                u32::from(settings.sound_last),
            )?;
            options.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            let path = crate::system::files::strip_extended_prefix(path.to_path_buf());
            let url = HSTRING::from(path.as_os_str());
            let writer = made(|value| {
                (api.sink_writer)(
                    PCWSTR(url.as_ptr()),
                    std::ptr::null_mut(),
                    options.as_raw(),
                    value,
                )
            })?;
            let output = api.new_media_type()?;
            colors(&output)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits.min(240_000_000.0) as u32)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            self.stream = writer.AddStream(&output)?;
            let input = api.new_media_type()?;
            colors(&input)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            let encoder = api.new_attributes(4)?;
            encoder.SetUINT32(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_Quality.0 as u32,
            )?;
            encoder.SetUINT32(
                &CODECAPI_AVEncCommonQuality,
                settings.quality.clamp(1.0, 100.0) as u32,
            )?;
            encoder.SetUINT32(&CODECAPI_AVEncMPVGOPSize, settings.key_frame_every)?;
            encoder.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
            writer.SetInputMediaType(self.stream, &input, &encoder)?;

            self.audio_stream = if settings.audio {
                let audio_out = api.new_media_type()?;
                audio_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                audio_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                audio_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS_PER_SAMPLE)?;
                audio_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
                audio_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                audio_out.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    AUDIO_BITRATE_BYTES_PER_SEC,
                )?;
                audio_out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                audio_out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
                let audio_stream = writer.AddStream(&audio_out)?;

                let block_align = AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8);
                let audio_in = api.new_media_type()?;
                audio_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                audio_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                audio_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS_PER_SAMPLE)?;
                audio_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
                audio_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                audio_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
                audio_in.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    AUDIO_SAMPLE_RATE * block_align,
                )?;
                writer.SetInputMediaType(audio_stream, &audio_in, None)?;
                Some(audio_stream)
            } else {
                None
            };
            self.audio_frames_written = 0;

            writer.BeginWriting()?;
            self.writer = Some(writer);
        }
        Ok(())
    }

    pub(super) fn has_audio(&self) -> bool {
        self.audio_stream.is_some() && !self.audio_failed
    }

    pub(super) fn add_audio(&mut self, pcm_i16: &[i16]) -> Result<()> {
        if self.audio_failed {
            return Ok(());
        }
        let Some(audio_stream) = self.audio_stream else {
            return Ok(());
        };
        if pcm_i16.is_empty() {
            return Ok(());
        }
        let frames = (pcm_i16.len() / AUDIO_CHANNELS as usize) as u64;
        if frames == 0 {
            return Ok(());
        }
        let byte_len = std::mem::size_of_val(pcm_i16);
        let size = u32::try_from(byte_len).context("Recording audio chunk is too large")?;
        let start_ticks =
            self.audio_frames_written * TICKS_PER_SECOND / u64::from(AUDIO_SAMPLE_RATE);
        let next_frames = self.audio_frames_written + frames;
        let end_ticks = next_frames * TICKS_PER_SECOND / u64::from(AUDIO_SAMPLE_RATE);
        let duration_ticks = end_ticks.saturating_sub(start_ticks).max(1);
        let write = (|| -> Result<()> {
            unsafe {
                let buffer = made(|value| (self.api.memory_buffer)(size, value))?;
                let mut bytes = std::ptr::null_mut();
                buffer.Lock(&mut bytes, None, None)?;
                std::ptr::copy_nonoverlapping(pcm_i16.as_ptr().cast::<u8>(), bytes, byte_len);
                buffer.Unlock()?;
                buffer.SetCurrentLength(size)?;
                let sample = made(|value| (self.api.sample)(value))?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(i64::try_from(start_ticks)?)?;
                sample.SetSampleDuration(i64::try_from(duration_ticks)?)?;
                self.writer()?.WriteSample(audio_stream, &sample)?;
            }
            Ok(())
        })();
        if let Err(error) = write {
            self.audio_failed = true;
            return Err(error);
        }
        self.audio_frames_written = next_frames;
        Ok(())
    }

    fn writer(&self) -> Result<&IMFSinkWriter> {
        self.writer.as_ref().context("The video file is not open")
    }

    /// Writes the picture that was added last, shown until then.
    pub(super) fn write(&mut self, until: Duration) -> Result<()> {
        let Some((sample, from)) = self.pending.take() else {
            return Ok(());
        };
        unsafe {
            sample.SetSampleDuration((ticks(until)? - ticks(from)?).max(1))?;
            self.writer()?.WriteSample(self.stream, &sample)?;
        }
        Ok(())
    }

    pub(super) fn add(&mut self, planes: &[u8], at: Duration) -> Result<()> {
        let length = self.width * self.height / 2 * 3;
        ensure!(
            planes.len() == length,
            "Recording frame does not fit the video"
        );
        let size = u32::try_from(length).context("Recording frame is too large")?;
        let sample = unsafe {
            let buffer = made(|value| (self.api.memory_buffer)(size, value))?;
            let mut bytes = std::ptr::null_mut();
            buffer.Lock(&mut bytes, None, None)?;
            std::ptr::copy_nonoverlapping(planes.as_ptr(), bytes, length);
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            let sample = made(|value| (self.api.sample)(value))?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(ticks(at)?)?;
            sample
        };
        self.write(at)?;
        self.pending = Some((sample, at));
        Ok(())
    }

    pub(super) fn end(self) -> Result<()> {
        unsafe { self.writer()?.Finalize()? };
        Ok(())
    }
}

impl Drop for MediaFile {
    fn drop(&mut self) {
        self.pending = None;
        self.writer = None;
        unsafe {
            if self.started {
                let _ = (self.api.shutdown)();
            }
            if self.apartment {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{
        IMFSourceReader, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_SOURCE_READERF_ENDOFSTREAM,
    };

    #[test]
    fn the_pictures_of_a_film_do_not_wait_for_its_sound() -> Result<()> {
        let folder = crate::tests::support::temp_dir("film-sound-last");
        std::fs::create_dir_all(&folder)?;
        let settings = Settings {
            width: 320,
            height: 240,
            fps: 30.0,
            quality: 70.0,
            key_frame_every: 30,
            audio: true,
            sound_last: true,
        };
        let path = folder.join("film.mp4");
        let mut film = match MediaFile::start(&path, &settings) {
            Ok(film) => film,
            // Wine and a Windows without its media parts have no such encoder.
            Err(error) => {
                let system = std::env::var_os("SystemRoot").unwrap();
                let parts = Path::new(&system).join("System32").join("mfreadwrite.dll");
                assert!(
                    crate::tests::support::is_wine() || !parts.exists(),
                    "{error:#}"
                );
                return Ok(());
            }
        };
        assert!(film.has_audio());
        let started = std::time::Instant::now();
        let lit = settings.width * settings.height;
        // the system holds the pictures back for the sound only after about a hundred
        for at in 0..300 {
            let (light, color) = shown(at);
            let mut picture = vec![light; lit];
            picture.extend([128, color].repeat(lit / 4));
            film.add(&picture, Duration::from_secs(u64::from(at)) / 30)?;
        }
        // silence, then a tone on the left and one on the right, over and over
        let wave = |frame: u32| {
            if (frame / 48).is_multiple_of(2) {
                12_000
            } else {
                -12_000
            }
        };
        let heard: Vec<i16> = (0..AUDIO_SAMPLE_RATE * 10)
            .flat_map(|frame| match frame / AUDIO_SAMPLE_RATE % 3 {
                0 => [0, 0],
                1 => [wave(frame), 0],
                _ => [0, wave(frame)],
            })
            .collect();
        for part in heard.chunks(AUDIO_SAMPLE_RATE as usize) {
            film.add_audio(part)?;
        }
        film.write(Duration::from_secs(10))?;
        film.end()?;
        let took = started.elapsed();
        assert!(took < Duration::from_secs(10), "{took:?}");

        let file = std::fs::File::open(&path)?;
        let length = file.metadata()?.len();
        let film = mp4::Mp4Reader::read_header(std::io::BufReader::new(file), length)?;
        let track = |kind| {
            let mut tracks = film.tracks().values();
            let track = tracks.find(|track| track.track_type().is_ok_and(|known| known == kind));
            let track = track.unwrap();
            assert!(
                track.duration().abs_diff(Duration::from_secs(10)) < Duration::from_millis(150)
            );
            track
        };
        let pictures = track(mp4::TrackType::Video);
        assert_eq!((pictures.width(), pictures.height()), (320, 240));
        assert_eq!(pictures.sample_count(), 300);
        let sound = track(mp4::TrackType::Audio);
        assert!(
            (467..=475).contains(&sound.sample_count()),
            "{}",
            sound.sample_count()
        );

        let (pictures, sound) = played(&path, lit)?;
        assert_eq!(pictures.len(), 300);
        for (at, (time, light, color)) in (0..300).zip(pictures) {
            let (wanted_light, wanted_color) = shown(at);
            assert!(
                light.abs_diff(wanted_light) < 5
                    && color.abs_diff(wanted_color) < 9
                    && time.abs_diff(Duration::from_secs(u64::from(at)) / 30)
                        < Duration::from_millis(10),
                "picture {at} at {time:?}: {light} and {color}, not {wanted_light} and {wanted_color}"
            );
        }
        for second in 0..10 {
            let loud = [second % 3 == 1, second % 3 == 2];
            let rate = AUDIO_SAMPLE_RATE as usize;
            let middle = (second * rate + rate / 4) * 2..(second * rate + rate * 3 / 4) * 2;
            for (side, loud) in loud.into_iter().enumerate() {
                let level = sound[middle.clone()]
                    .iter()
                    .skip(side)
                    .step_by(2)
                    .map(|sample| f64::from(sample.unsigned_abs()))
                    .sum::<f64>()
                    / (rate / 2) as f64;
                let right = if loud { 9_000.0..15_000.0 } else { 0.0..300.0 };
                assert!(right.contains(&level), "{second} s, side {side}: {level}");
            }
        }
        Ok(())
    }

    fn shown(at: u32) -> (u8, u8) {
        let light = (40 + at % 30 * 6) as u8;
        (light, if at % 60 < 30 { 90 } else { 170 })
    }

    /// The time, the light and the red of a picture.
    type Picture = (Duration, u8, u8);

    /// The pictures of a film and all of its sound.
    fn played(path: &Path, lit: usize) -> Result<(Vec<Picture>, Vec<i16>)> {
        type Open =
            unsafe extern "system" fn(PCWSTR, *mut c_void, *mut Option<IMFSourceReader>) -> HRESULT;
        let api = api().unwrap();
        let open: Open = entry(
            library("mfreadwrite.dll").unwrap(),
            c"MFCreateSourceReaderFromURL",
        )
        .unwrap();
        let (mut pictures, mut sound) = (Vec::new(), Vec::new());
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            (api.startup)(MF_VERSION, 0).ok()?;
            let url = HSTRING::from(path.as_os_str());
            let film = made(|value| open(PCWSTR(url.as_ptr()), std::ptr::null_mut(), value))?;
            for (stream, major, minor) in [
                (
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM,
                    MFMediaType_Video,
                    MFVideoFormat_NV12,
                ),
                (
                    MF_SOURCE_READER_FIRST_AUDIO_STREAM,
                    MFMediaType_Audio,
                    MFAudioFormat_PCM,
                ),
            ] {
                let kind = api.new_media_type()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
                kind.SetGUID(&MF_MT_SUBTYPE, &minor)?;
                film.SetCurrentMediaType(stream.0 as u32, None, &kind)?;
                loop {
                    let (mut flags, mut time, mut sample) = (0, 0, None);
                    film.ReadSample(
                        stream.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut time),
                        Some(&mut sample),
                    )?;
                    if let Some(sample) = sample {
                        let buffer = sample.ConvertToContiguousBuffer()?;
                        let (mut bytes, mut length) = (std::ptr::null_mut(), 0);
                        buffer.Lock(&mut bytes, None, Some(&mut length))?;
                        let held = std::slice::from_raw_parts(bytes, length as usize);
                        if major == MFMediaType_Video {
                            let mean = |of: &mut dyn Iterator<Item = &u8>| {
                                let (sum, count) = of.fold((0u64, 0u64), |(sum, count), byte| {
                                    (sum + u64::from(*byte), count + 1)
                                });
                                (sum / count) as u8
                            };
                            pictures.push((
                                Duration::from_nanos(time as u64 * 100),
                                mean(&mut held[..lit].iter()),
                                mean(&mut held[lit..lit / 2 * 3].iter().skip(1).step_by(2)),
                            ));
                        } else {
                            sound.extend(
                                held.chunks_exact(2)
                                    .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
                            );
                        }
                        buffer.Unlock()?;
                    }
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        break;
                    }
                }
            }
            drop(film);
            let _ = (api.shutdown)();
        }
        Ok((pictures, sound))
    }
}
