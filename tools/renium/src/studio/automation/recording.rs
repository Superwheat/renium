use std::borrow::Cow;
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use mp4::{
    AacConfig, AudioObjectType, AvcConfig, ChannelConfig, FourCC, MediaConfig, Mp4Config,
    Mp4Sample, Mp4Writer, SampleFreqIndex, TrackConfig, TrackType,
};
use openh264::OpenH264API;
use openh264::encoder::{
    Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile, QpRange,
    RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::{BgraSliceU8, RgbaSliceU8, YUVBuffer, YUVSource};
use oxideav_aac::encoder::{EncoderConfig as AacEncoderConfig, StreamEncoder};
use serde::Deserialize;
use serde_json::{Value, json};

use super::frames::MAC_WAY;
use super::recording_audio::{AudioSource, FilmSound, OUTPUT_CHANNELS, OUTPUT_SAMPLE_RATE};
use super::{
    BridgeServer, BridgeTarget, View, Watched, compact_json, drawn_viewport_size, looks,
    studio_capture_status, wait_for_player_bridge,
};
use crate::app::output::automation_token;
use crate::cli::CameraArgs;
use crate::studio::headless::Film;
#[cfg(not(target_os = "macos"))]
use crate::studio::native::serializer::hear;
use crate::studio::performance::now_ms;
use crate::studio::{input as input_inject, sound};
use crate::system::files::{replace_file_with_backup, sibling_temp_path};
use crate::system::{LockRecover, captures};

static ACTIVE: Mutex<Vec<ActiveRecording>> = Mutex::new(Vec::new());

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartRequest {
    player: Option<String>,
    #[serde(default)]
    studio: bool,
    #[serde(default)]
    client: bool,
    output: Option<PathBuf>,
    #[serde(default = "default_fps")]
    fps: f64,
    #[serde(default = "default_max_seconds")]
    max_seconds: f64,
    #[serde(default = "default_quality")]
    quality: f32,
    #[serde(default = "default_audio")]
    audio: bool,
    #[serde(default)]
    view: CameraArgs,
    /// Play the effects of what `view` shows once the recording runs.
    #[serde(default)]
    play: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EndRequest {
    recording_id: Option<String>,
    /// When what it was made for happened: the times it tells count from there.
    action_ms: Option<u64>,
}

struct ActiveRecording {
    id: String,
    output: PathBuf,
    target: &'static str,
    window: String,
    fps: f64,
    started_unix_ms: u64,
    max_seconds: f64,
    stop: Arc<AtomicBool>,
    /// None where the system lets Renium copy no window: then only the motion
    /// is watched.
    worker: Option<JoinHandle<Result<FinishedRecording>>>,
    view: Option<View>,
    /// What its view told when Play ended before the recording did.
    said: Option<Result<Value>>,
}

impl ActiveRecording {
    /// Ends the watching and tells what was seen since `action_ms`.
    fn judge(&mut self, bridge: &BridgeServer, action_ms: u64) -> Option<Result<Value>> {
        let view = self.view.take()?;
        if !bridge.is_connected(&view.runtime) {
            return Some(Err(anyhow!("the window it watched has closed")));
        }
        Some(view.give_back(
            bridge,
            Some((self.started_unix_ms + action_ms, self.max_seconds)),
        ))
    }
}

/// Ends the watching in the runtimes that are about to go with their Play.
pub(super) fn judge_ending(bridge: &BridgeServer, ending: &[Value]) {
    for active in ACTIVE.lock_recover().iter_mut() {
        let ends = |view: &View| {
            ending
                .iter()
                .any(|client| client["runtimeId"] == view.runtime)
        };
        if active.view.as_ref().is_some_and(ends) {
            active.said = active.judge(bridge, 0);
        }
    }
}

/// Frames per second the file actually holds, and whether the recording fell
/// well short of the request: rendering, capture or encoding was slower, as
/// in a minimized or fully covered window, which Windows and Roblox throttle.
fn capture_rate(requested_fps: f64, frames: usize, duration_ms: u64) -> (f64, bool) {
    if duration_ms == 0 || frames < 2 {
        return (0.0, false);
    }
    let achieved = frames as f64 * 1000.0 / duration_ms as f64;
    let achieved = (achieved * 10.0).round() / 10.0;
    (
        achieved,
        duration_ms >= 1000 && achieved < requested_fps * 0.75,
    )
}

struct FinishedRecording {
    frame_cap_warning: Option<String>,
    capture_fallback: Option<String>,
    ended_early: Option<String>,
    width: u32,
    height: u32,
    frames: usize,
    duration_ms: u64,
    resized_frames: usize,
    encode_ms: f64,
    capture_ms: Option<f64>,
    encoder: &'static str,
    serial: bool,
    /// Taken from the engine itself, which no other window slows.
    filmed: bool,
    /// How often a second the picture changed while it moved.
    changes: Option<f64>,
    audio: bool,
    heard: Option<sound::Recorded>,
    audio_error: Option<String>,
}

fn recording_with_cap_status(
    outcome: Result<FinishedRecording>,
    warning: Option<String>,
) -> Result<FinishedRecording> {
    let Some(warning) = warning else {
        return outcome;
    };
    let mut finished = outcome.with_context(|| warning.clone())?;
    finished.frame_cap_warning = Some(warning);
    Ok(finished)
}

/// A picture as a capture hands it over: width, height and four bytes a pixel.
type Frame = (u32, u32, Vec<u8>);

type Timed = (Frame, Instant);

#[derive(Clone, Copy, PartialEq)]
enum Take {
    Next,
    Held,
}

#[cfg(any(not(target_os = "macos"), test))]
const QUEUE_BYTES: usize = 256 << 20;
const SLICE_BYTES: u32 = 250_000;
const FRESH_FRAME_TRIES: usize = 4;
const BACKGROUND_FPS: f64 = 15.0;
/// A picture that stands longer than this between two changes does not move.
const STILL: Duration = Duration::from_millis(400);

#[cfg(any(not(target_os = "macos"), test))]
fn queue_depth(frame: &Frame) -> usize {
    let bytes = (frame.0 as usize * frame.1 as usize * 4).max(1);
    (QUEUE_BYTES / bytes).clamp(1, 120)
}

#[derive(Default)]
struct CaptureCost {
    micros: AtomicU64,
    frames: AtomicU64,
}

impl CaptureCost {
    fn add(&self, started: Instant) {
        let micros = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        self.micros.fetch_add(micros, Ordering::Relaxed);
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(any(not(target_os = "macos"), test))]
    fn restart(&self) {
        self.micros.store(0, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);
    }

    fn mean_ms(&self) -> Option<f64> {
        let frames = self.frames.load(Ordering::Relaxed);
        (frames > 0).then(|| self.micros.load(Ordering::Relaxed) as f64 / frames as f64 / 1000.0)
    }
}

/// Counts the pictures of a recording that differ from the one before them.
#[derive(Default)]
struct Changes {
    last: Vec<u8>,
    at: Duration,
    seen: u32,
    moved: Duration,
}

impl Changes {
    fn see(&mut self, picture: Vec<u8>, at: Duration) {
        if picture == self.last {
            return;
        }
        let stood = at.saturating_sub(self.at);
        if !self.last.is_empty() && stood <= STILL {
            self.seen += 1;
            self.moved += stood;
        }
        (self.last, self.at) = (picture, at);
    }

    fn per_second(&self) -> Option<f64> {
        (self.moved >= STILL).then(|| f64::from(self.seen) / self.moved.as_secs_f64())
    }
}

fn slower_than_the_rate(mean_ms: f64, fps: f64) -> bool {
    mean_ms > 900.0 / fps
}

struct RecordingOptions {
    /// Whether the frames are BGRA, as the capture thread hands them over,
    /// and encoded for motion; otherwise they are RGBA.
    bgra: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    system_encoder: bool,
    cost: Arc<CaptureCost>,
    /// Whether the capture thread keeps the frame rate. Once it does not, the
    /// encoding loop skips the frame times it has missed.
    paced_by_capture: Cell<bool>,
    output: PathBuf,
    fps: f64,
    max_seconds: f64,
    quality: f32,
    audio: bool,
    audio_pid: Option<u32>,
    audio_tap: Cell<Option<AudioSourceRx>>,
}

struct EncodedFrame {
    bytes: Vec<u8>,
    is_sync: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

fn default_fps() -> f64 {
    60.0
}

fn default_max_seconds() -> f64 {
    60.0
}

fn default_quality() -> f32 {
    80.0
}

fn default_audio() -> bool {
    true
}

#[cfg(any(windows, target_os = "linux"))]
fn edit_window(
    bridge: &BridgeServer,
    probe_target: BridgeTarget,
) -> Result<input_inject::StudioWindow> {
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Edit, None)?;
    input_inject::windowless(pid, probe_target == BridgeTarget::Client)
        .unwrap_or_else(|| input_inject::studio_recording_window(pid))
}

#[cfg(target_os = "macos")]
fn edit_window(
    bridge: &BridgeServer,
    _probe_target: BridgeTarget,
) -> Result<input_inject::StudioWindow> {
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Edit, None)?;
    input_inject::window_for_pid(pid, None)
}

#[cfg(any(windows, target_os = "macos"))]
fn client_window(
    bridge: &BridgeServer,
    player: Option<&str>,
) -> Result<input_inject::StudioWindow> {
    use super::{client_viewport_size, recover_client_viewport};
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Client, player)?;
    if let Some(view) = input_inject::windowless(pid, true) {
        return view;
    }
    let viewport = client_viewport_size(bridge, player);
    let viewport = recover_client_viewport(bridge, player, pid, viewport)?;
    #[cfg(windows)]
    {
        input_inject::client_recording_window(pid, viewport)
    }
    #[cfg(not(windows))]
    {
        input_inject::window_for_pid(pid, viewport)
    }
}

#[cfg(target_os = "linux")]
use super::resolve_client_capture_window as client_window;

fn even_rgba(pixels: &[u8], width: u32, height: u32) -> Result<(Cow<'_, [u8]>, usize, usize)> {
    let width = usize::try_from(width).context("Recording width is out of range")?;
    let height = usize::try_from(height).context("Recording height is out of range")?;
    let expected = width
        .checked_mul(height)
        .and_then(|value| value.checked_mul(4))
        .context("Recording frame is too large")?;
    if pixels.len() != expected {
        bail!(
            "Recording frame has {} bytes; expected {expected}",
            pixels.len()
        );
    }
    let even_width = width & !1;
    let even_height = height & !1;
    if even_width == 0 || even_height == 0 {
        bail!("Recording window is too small");
    }
    if (even_width, even_height) == (width, height) {
        return Ok((Cow::Borrowed(pixels), width, height));
    }
    let row_bytes = width * 4;
    let encoded_row_bytes = even_width * 4;
    let mut cropped = Vec::with_capacity(encoded_row_bytes * even_height);
    for row in pixels.chunks_exact(row_bytes).take(even_height) {
        cropped.extend_from_slice(&row[..encoded_row_bytes]);
    }
    Ok((Cow::Owned(cropped), even_width, even_height))
}

fn annex_b_payload(nal: &[u8]) -> Result<&[u8]> {
    match nal {
        [0, 0, 0, 1, payload @ ..] | [0, 0, 1, payload @ ..] if !payload.is_empty() => Ok(payload),
        _ => bail!("H.264 encoder returned a malformed NAL unit"),
    }
}

fn encode_frame(
    encoder: &mut Encoder,
    yuv: &mut YUVBuffer,
    pixels: &[u8],
    bgra: bool,
) -> Result<EncodedFrame> {
    let dimensions = yuv.dimensions();
    if bgra {
        yuv.read_bgra8(BgraSliceU8::new(pixels, dimensions));
    } else {
        yuv.read_rgba8(RgbaSliceU8::new(pixels, dimensions));
    }
    let bitstream = encoder
        .encode(yuv)
        .context("Failed to encode a recording frame")?;
    let mut bytes = Vec::new();
    let mut sps = None;
    let mut pps = None;
    for layer_index in 0..bitstream.num_layers() {
        let layer = bitstream
            .layer(layer_index)
            .context("H.264 encoder omitted a layer")?;
        for nal_index in 0..layer.nal_count() {
            let payload = annex_b_payload(
                layer
                    .nal_unit(nal_index)
                    .context("H.264 encoder omitted a NAL unit")?,
            )?;
            match payload[0] & 0x1f {
                7 => sps = Some(payload.to_vec()),
                8 => pps = Some(payload.to_vec()),
                _ => {
                    let length = u32::try_from(payload.len())
                        .context("Encoded recording frame is too large")?;
                    bytes.extend_from_slice(&length.to_be_bytes());
                    bytes.extend_from_slice(payload);
                }
            }
        }
    }
    if bytes.is_empty() {
        bail!("H.264 encoder returned an empty frame");
    }
    Ok(EncodedFrame {
        bytes,
        is_sync: matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I),
        sps,
        pps,
    })
}

fn fourcc(value: &str) -> Result<FourCC> {
    value
        .parse()
        .with_context(|| format!("Invalid MP4 brand {value}"))
}

fn write_sample(
    writer: &mut Mp4Writer<BufWriter<File>>,
    track: u32,
    frame: EncodedFrame,
    start_time: u64,
    end_time: u64,
) -> Result<()> {
    let duration = u32::try_from(end_time.saturating_sub(start_time).max(1))
        .context("Recording sample duration is out of range")?;
    writer
        .write_sample(
            track,
            &Mp4Sample {
                start_time,
                duration,
                rendering_offset: 0,
                is_sync: frame.is_sync,
                bytes: frame.bytes.into(),
            },
        )
        .context("Failed to write an MP4 sample")
}

trait Video {
    fn name(&self) -> &'static str;
    fn has_audio(&self) -> bool;
    fn add_audio(&mut self, pcm: &[i16]) -> Result<()>;
    fn add(&mut self, pixels: &[u8], bgra: bool, at: u64) -> Result<()>;
    fn end(self: Box<Self>, duration_ms: u64) -> Result<()>;
}

/// The sound track beside a `Software` video.
struct SoundTrack {
    encoder: StreamEncoder,
    /// Samples still to leave out: what is decoded lags by as many.
    early: usize,
    waiting: Vec<i16>,
    written: u64,
}

impl SoundTrack {
    const ID: u32 = 2;
    const BITS_PER_SECOND: u32 = 192_000;

    fn new() -> Result<Self> {
        let config = AacEncoderConfig::new(
            OUTPUT_SAMPLE_RATE,
            OUTPUT_CHANNELS as u8,
            Self::BITS_PER_SECOND,
        );
        let encoder = StreamEncoder::new(config).context("Failed to initialize the AAC encoder")?;
        Ok(Self {
            early: encoder.priming_samples() * OUTPUT_CHANNELS as usize,
            encoder,
            waiting: Vec::new(),
            written: 0,
        })
    }

    fn config() -> TrackConfig {
        TrackConfig {
            track_type: TrackType::Audio,
            timescale: OUTPUT_SAMPLE_RATE,
            language: "und".into(),
            media_conf: MediaConfig::AacConfig(AacConfig {
                bitrate: Self::BITS_PER_SECOND,
                profile: AudioObjectType::AacLowComplexity,
                freq_index: SampleFreqIndex::Freq48000,
                chan_conf: ChannelConfig::Stereo,
            }),
        }
    }

    fn add(&mut self, pcm: &[i16], writer: &mut Mp4Writer<BufWriter<File>>) -> Result<()> {
        let left_out = self.early.min(pcm.len());
        self.early -= left_out;
        self.waiting.extend_from_slice(&pcm[left_out..]);
        let unit = self.encoder.frame_len() * OUTPUT_CHANNELS as usize;
        let whole = self.waiting.len() / unit * unit;
        for pcm in self.waiting[..whole].chunks(unit) {
            let bytes = self.encoder.encode_access_unit(pcm)?;
            Self::write(&mut self.written, bytes, writer)?;
        }
        self.waiting.drain(..whole);
        Ok(())
    }

    fn end(mut self, writer: &mut Mp4Writer<BufWriter<File>>) -> Result<()> {
        for bytes in [
            self.encoder.encode_access_unit(&self.waiting)?,
            self.encoder.finish_access_unit()?,
        ] {
            Self::write(&mut self.written, bytes, writer)?;
        }
        Ok(())
    }

    /// `Mp4Writer` leaves the last descriptor of a sound track empty, and
    /// strict players refuse the track unless it says that this is an MP4.
    fn complete(file: &mut File) -> Result<()> {
        const DESCRIPTORS: &[u8] = b"esds\0\0\0\0\x03";
        const LAST: [u8; 3] = [6, 1, 2];
        let mut at = 0;
        loop {
            let mut head = [0; 16];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut head)?;
            if head[4..8] == *b"moov" {
                break;
            }
            let (short, long) = head.split_at(8);
            at += match u32::from_be_bytes(short[..4].try_into()?) {
                1 => u64::from_be_bytes(long.try_into()?),
                size => size.into(),
            };
        }
        let mut about = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        file.read_to_end(&mut about)?;
        let found = about
            .windows(DESCRIPTORS.len())
            .position(|bytes| bytes == DESCRIPTORS)
            .context("it has no descriptors")?
            - 4;
        let size = u32::from_be_bytes(about[found..found + 4].try_into()?);
        let last = at + found as u64 + u64::from(size) - LAST.len() as u64;
        file.seek(SeekFrom::Start(last))?;
        file.write_all(&LAST)?;
        Ok(())
    }

    fn write(
        written: &mut u64,
        bytes: Vec<u8>,
        writer: &mut Mp4Writer<BufWriter<File>>,
    ) -> Result<()> {
        let frame = EncodedFrame {
            bytes,
            is_sync: true,
            sps: None,
            pps: None,
        };
        let end = *written + 1024;
        write_sample(writer, Self::ID, frame, *written, end)?;
        *written = end;
        Ok(())
    }
}

struct Software {
    encoder: Encoder,
    yuv: YUVBuffer,
    size: (usize, usize),
    path: PathBuf,
    writer: Option<Mp4Writer<BufWriter<File>>>,
    pending: Option<EncodedFrame>,
    pending_at: u64,
    sound: Option<SoundTrack>,
}

impl Software {
    const TRACK: u32 = 1;

    fn start(
        width: usize,
        height: usize,
        options: &RecordingOptions,
        temp_path: &Path,
        want_audio: bool,
    ) -> Result<Self> {
        let quality = (51.0 - options.quality * 0.41).round().clamp(10.0, 51.0) as u8;
        let config = EncoderConfig::new()
            .max_frame_rate(FrameRate::from_hz(options.fps as f32))
            .usage_type(if options.bgra {
                UsageType::CameraVideoRealTime
            } else {
                UsageType::ScreenContentRealTime
            })
            .rate_control_mode(RateControlMode::Quality)
            .skip_frames(false)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .qp(QpRange::new(quality, quality))
            .intra_frame_period(IntraFramePeriod::from_num_frames(key_frame_every(options)))
            .vui(VuiConfig::bt601());
        let config = if options.bgra {
            config.max_slice_len(SLICE_BYTES)
        } else {
            config
        };
        Ok(Self {
            encoder: Encoder::with_api_config(OpenH264API::from_source(), config)
                .context("Failed to initialize the H.264 encoder")?,
            yuv: YUVBuffer::new(width, height),
            size: (width, height),
            path: temp_path.to_path_buf(),
            writer: None,
            pending: None,
            pending_at: 0,
            sound: want_audio.then(SoundTrack::new).transpose()?,
        })
    }

    fn file(&self, sps: Vec<u8>, pps: Vec<u8>) -> Result<Mp4Writer<BufWriter<File>>> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&self.path)
            .with_context(|| format!("Failed to create {}", self.path.display()))?;
        let mut writer = Mp4Writer::write_start(
            BufWriter::new(file),
            &Mp4Config {
                major_brand: fourcc("isom")?,
                minor_version: 512,
                compatible_brands: vec![
                    fourcc("isom")?,
                    fourcc("iso2")?,
                    fourcc("avc1")?,
                    fourcc("mp41")?,
                ],
                timescale: 1000,
            },
        )
        .context("Failed to initialize the MP4 file")?;
        let (width, height) = self.size;
        writer
            .add_track(&TrackConfig::from(AvcConfig {
                width: u16::try_from(width).context("Recording width exceeds the MP4 limit")?,
                height: u16::try_from(height).context("Recording height exceeds the MP4 limit")?,
                seq_param_set: sps,
                pic_param_set: pps,
            }))
            .context("Failed to initialize the MP4 video track")?;
        if self.sound.is_some() {
            writer
                .add_track(&SoundTrack::config())
                .context("Failed to initialize the MP4 sound track")?;
        }
        Ok(writer)
    }
}

impl Video for Software {
    fn name(&self) -> &'static str {
        "openh264"
    }

    fn has_audio(&self) -> bool {
        self.sound.is_some()
    }

    fn add_audio(&mut self, pcm: &[i16]) -> Result<()> {
        match (&mut self.sound, &mut self.writer) {
            (Some(sound), Some(writer)) => sound.add(pcm, writer),
            _ => Ok(()),
        }
    }

    fn add(&mut self, pixels: &[u8], bgra: bool, at: u64) -> Result<()> {
        let mut next = encode_frame(&mut self.encoder, &mut self.yuv, pixels, bgra)?;
        if self.writer.is_none() {
            let sps = next
                .sps
                .take()
                .context("H.264 encoder omitted the sequence parameters")?;
            let pps = next
                .pps
                .take()
                .context("H.264 encoder omitted the picture parameters")?;
            self.writer = Some(self.file(sps, pps)?);
        }
        if let (Some(frame), Some(writer)) = (self.pending.replace(next), self.writer.as_mut()) {
            write_sample(writer, Self::TRACK, frame, self.pending_at, at)?;
        }
        self.pending_at = at;
        Ok(())
    }

    fn end(self: Box<Self>, duration_ms: u64) -> Result<()> {
        let video = *self;
        let mut writer = video.writer.context("The recording holds no frame")?;
        if let Some(frame) = video.pending {
            write_sample(
                &mut writer,
                Self::TRACK,
                frame,
                video.pending_at,
                duration_ms,
            )?;
        }
        let has_sound = video.sound.is_some();
        if let Some(sound) = video.sound {
            sound.end(&mut writer)?;
        }
        writer
            .write_end()
            .context("Failed to finish the MP4 file")?;
        let mut file = writer
            .into_writer()
            .into_inner()
            .context("Failed to write the MP4 file")?;
        if has_sound {
            SoundTrack::complete(&mut file).context("Failed to finish the MP4 sound track")?;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Video for super::recording_media::MediaFile {
    fn name(&self) -> &'static str {
        "system"
    }

    fn has_audio(&self) -> bool {
        Self::has_audio(self)
    }

    fn add_audio(&mut self, pcm: &[i16]) -> Result<()> {
        Self::add_audio(self, pcm)
    }

    fn add(&mut self, pixels: &[u8], bgra: bool, at: u64) -> Result<()> {
        Self::add(self, pixels, bgra, at)
    }

    fn end(self: Box<Self>, duration_ms: u64) -> Result<()> {
        Self::end(*self, duration_ms)
    }
}

fn key_frame_every(options: &RecordingOptions) -> u32 {
    (options.fps.round() as u32).saturating_mul(2).max(1)
}

fn open_video(
    width: usize,
    height: usize,
    options: &RecordingOptions,
    temp_path: &Path,
    want_audio: bool,
) -> Result<(Box<dyn Video>, Option<String>)> {
    #[cfg(windows)]
    {
        if options.system_encoder {
            use super::recording_media::{MediaFile, Settings};
            let settings = Settings {
                width,
                height,
                fps: options.fps,
                quality: options.quality,
                key_frame_every: key_frame_every(options),
                audio: want_audio,
            };
            match MediaFile::start(temp_path, &settings) {
                Ok(video) => return Ok((Box::new(video), None)),
                Err(audio_error) if want_audio => {
                    let video_only = Settings {
                        audio: false,
                        ..settings
                    };
                    if let Ok(video) = MediaFile::start(temp_path, &video_only) {
                        return Ok((
                            Box::new(video),
                            Some(format!("System audio encoder failed: {audio_error:#}")),
                        ));
                    }
                }
                Err(_) => {}
            }
        }
    }
    Ok((
        Box::new(Software::start(
            width, height, options, temp_path, want_audio,
        )?),
        None,
    ))
}

type AudioSourceRx = mpsc::Receiver<Result<Box<dyn AudioSource>>>;

#[cfg(not(target_os = "macos"))]
fn spawn_audio_tap(pid: u32) -> AudioSourceRx {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let res = crate::studio::native::serializer::AudioTap::start(pid)
            .map(|tap| Box::new(tap) as Box<dyn AudioSource>);
        let _ = tx.send(res);
    });
    rx
}

#[cfg(target_os = "macos")]
fn spawn_audio_tap(_: u32) -> AudioSourceRx {
    mpsc::sync_channel(1).1
}

#[cfg(target_os = "macos")]
fn hear(_: u32) -> Result<()> {
    Ok(())
}

/// A clip begins with its sound, so a tap that is still being attached is
/// waited for.
fn attached(tap: AudioSourceRx) -> AudioSourceRx {
    let Ok(answer) = tap.recv_timeout(Duration::from_secs(2)) else {
        return tap;
    };
    let (ready, tap) = mpsc::sync_channel(1);
    let _ = ready.send(answer);
    tap
}

fn start_audio_tap(options: &RecordingOptions) -> (Option<AudioSourceRx>, Option<String>) {
    if !options.audio {
        return (None, None);
    }
    if let Some(rx) = options.audio_tap.take() {
        return (Some(rx), None);
    }
    match options.audio_pid {
        Some(pid) => (Some(spawn_audio_tap(pid)), None),
        None => (
            None,
            Some(match cfg!(target_os = "macos") {
                true => "Renium records sound on Windows and Linux only".into(),
                false => "No target process is available for audio capture".into(),
            }),
        ),
    }
}

struct AudioTrack {
    recorder: Option<super::recording_audio::AudioRecorder>,
    retired: Vec<super::recording_audio::AudioRecorder>,
    error: Option<String>,
    write_failed: bool,
    had_tap: bool,
}

impl AudioTrack {
    fn start(
        audio_rx: Option<AudioSourceRx>,
        video_has_audio: bool,
        audio_error: Option<String>,
        encoder_audio_error: Option<String>,
        started: Instant,
    ) -> Self {
        let mut error = audio_error;
        let recorder = if !video_has_audio {
            drop(audio_rx);
            if error.is_none() {
                error = encoder_audio_error;
            }
            None
        } else {
            audio_rx.map(|rx| super::recording_audio::AudioRecorder::new(rx, started))
        };
        Self {
            recorder,
            retired: Vec::new(),
            error,
            write_failed: false,
            had_tap: false,
        }
    }

    fn poll(&mut self, elapsed_ms: u64, video: &mut dyn Video) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        if let Err(error) = recorder.poll(elapsed_ms, |chunk| video.add_audio(chunk)) {
            self.error = Some(format!("Audio encoding failed; kept video only: {error:#}"));
            self.write_failed = true;
            if let Some(failed) = self.recorder.take() {
                failed.deactivate();
                self.retired.push(failed);
            }
        }
    }

    fn finish(
        mut self,
        duration_ms: u64,
        video: &mut dyn Video,
    ) -> (bool, Option<String>, Option<sound::Recorded>) {
        let mut heard = None;
        let mut usable = false;
        if let Some(recorder) = self.recorder.take() {
            match recorder.finish(duration_ms, |chunk| video.add_audio(chunk)) {
                Ok(report) => {
                    self.had_tap = report.had_tap;
                    heard = Some(report.heard).filter(|_| report.had_tap);
                    if !report.had_tap {
                        self.error = report.tap_error.or_else(|| {
                            Some(
                                "Process audio capture did not become ready before the recording ended"
                                    .into(),
                            )
                        });
                    } else if report.state.read_faults > 0 {
                        usable = report.got_audio;
                        self.error.get_or_insert_with(|| {
                            "Audio capture stopped after a read fault in the audio engine".into()
                        });
                    } else if report.tap_lost && !report.got_audio {
                        self.error.get_or_insert_with(|| {
                            "Audio capture stopped before receiving any audio".into()
                        });
                    } else if report.state.skipped_unknown > 0 {
                        usable = report.got_audio;
                        self.error.get_or_insert_with(|| {
                            format!(
                                "Skipped {} audio buffer(s) from a stream with an unverified format",
                                report.state.skipped_unknown
                            )
                        });
                    } else if report.tap_lost {
                        usable = true;
                        self.error.get_or_insert_with(|| {
                            "Audio capture stopped before the recording ended".into()
                        });
                    } else {
                        usable = true;
                        if let Some(ms) = report.late_start_ms {
                            self.error.get_or_insert_with(|| {
                                format!("Audio capture started {ms} ms into the recording")
                            });
                        } else if report.state.dropped > 0 {
                            self.error.get_or_insert_with(|| {
                                format!("Audio capture dropped {} packet(s)", report.state.dropped)
                            });
                        }
                    }
                }
                Err(error) => {
                    self.error = Some(format!("Audio encoding failed; kept video only: {error:#}"));
                    self.write_failed = true;
                }
            }
        }
        drop(self.retired);
        let audio = video.has_audio() && self.had_tap && usable && !self.write_failed;
        (audio, self.error, heard)
    }
}

fn acquire_first_frame(
    capture: &mut impl FnMut(Take) -> Result<Option<Timed>>,
    mut first: Timed,
    width: usize,
    height: usize,
    opened: Instant,
    stop: &AtomicBool,
) -> Result<Timed> {
    let fits = |frame: &Timed| (frame.0.0 & !1, frame.0.1 & !1) == (width as u32, height as u32);
    while let Some(newer) = capture(Take::Held).ok().flatten() {
        let fresh = newer.1 >= opened;
        if fits(&newer) {
            first = newer;
        }
        if fresh {
            break;
        }
    }
    for _ in 0..FRESH_FRAME_TRIES {
        if first.1 >= opened || stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(newer) = capture(Take::Next)?
            && fits(&newer)
        {
            first = newer;
        }
    }
    Ok(first)
}

// A document replacement can change the viewport without changing the client
// window. Keep capturing live frames letterboxed on the original canvas.
fn fit_frame_to_canvas<'a>(
    pixels: Cow<'a, [u8]>,
    frame_size: (usize, usize),
    canvas_size: (usize, usize),
    resized_frames: &mut usize,
) -> Cow<'a, [u8]> {
    let (frame_width, frame_height) = frame_size;
    let (canvas_width, canvas_height) = canvas_size;
    if frame_size == canvas_size {
        return pixels;
    }
    *resized_frames += 1;
    let scale =
        (canvas_width as f64 / frame_width as f64).min(canvas_height as f64 / frame_height as f64);
    let fitted_width = ((frame_width as f64 * scale) as usize).max(1);
    let fitted_height = ((frame_height as f64 * scale) as usize).max(1);
    let x = (canvas_width - fitted_width) / 2;
    let y = (canvas_height - fitted_height) / 2;
    let mut canvas = [0, 0, 0, 255].repeat(canvas_width * canvas_height);
    for row in 0..fitted_height {
        let source_row = row * frame_height / fitted_height;
        for column in 0..fitted_width {
            let source = (source_row * frame_width + column * frame_width / fitted_width) * 4;
            let target = ((y + row) * canvas_width + x + column) * 4;
            canvas[target..target + 4].copy_from_slice(&pixels[source..source + 4]);
        }
    }
    Cow::Owned(canvas)
}

fn millis_u64(length: Duration) -> u64 {
    length.as_millis().min(u128::from(u64::MAX)) as u64
}

fn record_file(
    capture: impl FnMut(Take) -> Result<Option<Timed>>,
    first: Timed,
    options: &RecordingOptions,
    stop: &AtomicBool,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    let (_, width, height) = even_rgba(&first.0.2, first.0.0, first.0.1)?;
    let (audio_rx, audio_error) = start_audio_tap(options);
    let want_audio = audio_rx.is_some();
    let (video, encoder_audio_error) = open_video(width, height, options, temp_path, want_audio)?;
    drive_recording(
        video,
        (audio_rx, audio_error, encoder_audio_error),
        capture,
        first,
        options,
        (stop, ready, temp_path),
    )
}

type AudioSetup = (Option<AudioSourceRx>, Option<String>, Option<String>);

fn drive_recording(
    mut video: Box<dyn Video>,
    audio_setup: AudioSetup,
    mut capture: impl FnMut(Take) -> Result<Option<Timed>>,
    first: Timed,
    options: &RecordingOptions,
    control: (&AtomicBool, mpsc::SyncSender<Result<Instant>>, &Path),
) -> Result<FinishedRecording> {
    let (stop, ready, temp_path) = control;
    let (_, width, height) = even_rgba(&first.0.2, first.0.0, first.0.1)?;
    let (audio_rx, audio_error, encoder_audio_error) = audio_setup;
    let opened = Instant::now();
    let ((source_width, source_height, source_pixels), captured) =
        acquire_first_frame(&mut capture, first, width, height, opened, stop)?;
    let started = captured.max(opened);
    let mut audio_track = AudioTrack::start(
        audio_rx,
        video.has_audio(),
        audio_error,
        encoder_audio_error,
        started,
    );
    let (first_pixels, ..) = even_rgba(&source_pixels, source_width, source_height)?;
    video.add(&first_pixels, options.bgra, 0)?;
    let mut encoding = Duration::ZERO;
    drop(first_pixels);
    let mut changes = Changes::default();
    changes.see(source_pixels, Duration::ZERO);
    let _ = ready.send(Ok(started));
    let interval = Duration::from_secs_f64(1.0 / options.fps);
    let limit = Duration::from_secs_f64(options.max_seconds);
    let mut next_frame = started + interval;
    let mut pending_at = 0u64;
    let mut frames = 1usize;
    let mut resized_frames = 0usize;
    let mut ended = None;
    let mut ended_early = None;
    loop {
        if ended.is_none() && (stop.load(Ordering::Relaxed) || started.elapsed() >= limit) {
            ended = Some(started.elapsed().min(limit));
        }
        let taken = if ended.is_some() {
            capture(Take::Held).ok().flatten()
        } else {
            let now = Instant::now();
            if now < next_frame {
                audio_track.poll(millis_u64(started.elapsed()), video.as_mut());
                thread::sleep((next_frame - now).min(Duration::from_millis(10)));
                continue;
            }
            match capture(Take::Next) {
                Ok(taken) => taken,
                Err(_) if stop.load(Ordering::Relaxed) => continue,
                Err(error) => {
                    ended = Some(started.elapsed());
                    ended_early = Some(format!("{error:#}"));
                    continue;
                }
            }
        };
        let Some(((frame_width, frame_height, picture), at)) = taken else {
            if ended.is_some() {
                break;
            }
            continue;
        };
        let at = at.saturating_duration_since(started);
        if ended.is_some_and(|ended| at > ended) {
            break;
        }
        let (pixels, frame_width, frame_height) = even_rgba(&picture, frame_width, frame_height)?;
        let pixels = fit_frame_to_canvas(
            pixels,
            (frame_width, frame_height),
            (width, height),
            &mut resized_frames,
        );
        let timestamp = millis_u64(at).max(pending_at + 1);
        let encode_started = Instant::now();
        video.add(&pixels, options.bgra, timestamp)?;
        encoding += encode_started.elapsed();
        drop(pixels);
        changes.see(picture, at);
        audio_track.poll(timestamp, video.as_mut());
        pending_at = timestamp;
        frames += 1;
        next_frame += interval;
        if !options.paced_by_capture.get() {
            while next_frame <= Instant::now() {
                next_frame += interval;
            }
        }
    }
    let duration_ms = millis_u64(ended.unwrap_or_else(|| started.elapsed())).max(pending_at + 1);
    let (audio, audio_error, heard) = audio_track.finish(duration_ms, video.as_mut());
    let encoder = video.name();
    video.end(duration_ms)?;
    fs::OpenOptions::new()
        .write(true)
        .open(temp_path)
        .and_then(|file| file.sync_all())
        .with_context(|| format!("Failed to write {}", temp_path.display()))?;
    replace_file_with_backup(temp_path, &options.output, "recording")?;
    Ok(FinishedRecording {
        frame_cap_warning: None,
        capture_fallback: None,
        ended_early,
        width: width as u32,
        height: height as u32,
        frames,
        duration_ms,
        resized_frames,
        encode_ms: encoding.as_secs_f64() * 1000.0 / frames.saturating_sub(1).max(1) as f64,
        capture_ms: options.cost.mean_ms(),
        encoder,
        serial: !options.paced_by_capture.get(),
        filmed: false,
        changes: changes.per_second(),
        heard,
        audio,
        audio_error,
    })
}

fn record(
    shown: (input_inject::StudioWindow, Option<Film>),
    first: Timed,
    options: RecordingOptions,
    stop: Arc<AtomicBool>,
    ready: mpsc::SyncSender<Result<Instant>>,
) -> Result<FinishedRecording> {
    let temp_path = sibling_temp_path(&options.output);
    let result = record_shown(shown, first, options, &stop, ready, &temp_path);
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

fn record_shown(
    (window, film): (input_inject::StudioWindow, Option<Film>),
    first: Timed,
    options: RecordingOptions,
    stop: &AtomicBool,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    if let Some(film) = film.map(|film| Arc::new(Mutex::new(film))) {
        if options.audio {
            let (ready, sound) = mpsc::sync_channel(1);
            let _ = ready.send(Ok(Box::new(FilmSound {
                film: Arc::clone(&film),
                packets: Vec::new(),
            }) as Box<dyn AudioSource>));
            options.audio_tap.set(Some(sound));
        }
        let mut finished = record_file(
            |take| film.lock_recover().next(take == Take::Next),
            first,
            &options,
            stop,
            ready,
            temp_path,
        )?;
        finished.filmed = true;
        return Ok(finished);
    }
    let shown = || input_inject::capture_window_rgba(&window, &|| None);
    #[cfg(not(target_os = "macos"))]
    if options.bgra {
        let interval = Duration::from_secs_f64(1.0 / options.fps);
        let cost = Arc::clone(&options.cost);
        return record_pipelined(
            |frames, done| stream_frames(&window, frames, stop, done, interval, &cost),
            shown,
            first.0,
            options,
            stop,
            ready,
            temp_path,
        );
    }
    record_file(
        |take| match take {
            Take::Next => {
                let started = Instant::now();
                let frame = shown()?;
                options.cost.add(started);
                Ok(Some((frame, Instant::now())))
            }
            Take::Held => Ok(None),
        },
        first,
        &options,
        stop,
        ready,
        temp_path,
    )
}

/// Encodes on this thread the frames `produce` captures on another, so a
/// slow capture and a slow encoder overlap. When the producer refuses or
/// ends, the recording goes on with `shown`, the slower capture of the
/// window, and the answer names why.
#[cfg(any(not(target_os = "macos"), test))]
fn record_pipelined(
    produce: impl FnOnce(mpsc::SyncSender<Result<Timed>>, &AtomicBool) + Send,
    mut shown: impl FnMut() -> Result<Frame>,
    first: Frame,
    mut options: RecordingOptions,
    stop: &AtomicBool,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(queue_depth(&first));
        let producer_done = &done;
        let producer = scope.spawn(move || produce(sender, producer_done));
        let receive = || receiver.recv().context("Capture worker stopped")?;
        let mut fallback = None;
        let mut held_refusal = None;
        let first = match receive() {
            Ok(timed) => timed,
            Err(error) => {
                fallback = Some(format!("{error:#}"));
                options.bgra = false;
                options.paced_by_capture.set(false);
                (first, Instant::now())
            }
        };
        let result = record_file(
            |take| {
                if take == Take::Held {
                    return Ok(match receiver.try_recv() {
                        Ok(Ok(timed)) => Some(timed),
                        Ok(Err(error)) => {
                            held_refusal = Some(error);
                            None
                        }
                        Err(_) => None,
                    });
                }
                if options.paced_by_capture.get() {
                    let received = match held_refusal.take() {
                        Some(error) => Err(error),
                        None => receive(),
                    };
                    match received {
                        Ok(timed) => return Ok(Some(timed)),
                        Err(error) if stop.load(Ordering::Relaxed) => return Err(error),
                        Err(error) => fallback = Some(format!("{error:#}")),
                    }
                    options.paced_by_capture.set(false);
                    options.cost.restart();
                }
                let capture_started = Instant::now();
                let mut frame = shown()?;
                options.cost.add(capture_started);
                if options.bgra {
                    for pixel in frame.2.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2);
                    }
                }
                Ok(Some((frame, Instant::now())))
            },
            first,
            &options,
            stop,
            ready,
            temp_path,
        );
        done.store(true, Ordering::Relaxed);
        drop(receiver);
        if producer.join().is_err() {
            fallback = Some("Capture worker panicked".into());
        }
        result.map(|mut finished| {
            finished.capture_fallback = fallback;
            finished
        })
    })
}

/// Notices a capture that returns a blank or frozen picture where the window
/// shows another: its frames are compared with the window's own rendering at
/// the start and while they stand still, ever less often.
#[cfg(windows)]
struct Freshness {
    rows: u64,
    still_since: Option<Instant>,
    checked: Option<Instant>,
    gap: Duration,
}

#[cfg(windows)]
impl Freshness {
    const STILL: Duration = Duration::from_millis(500);
    const APART: Duration = Duration::from_secs(2);
    const LONGEST: Duration = Duration::from_secs(16);

    fn new() -> Self {
        Self {
            rows: 0,
            still_since: None,
            checked: None,
            gap: Self::APART,
        }
    }

    /// Whether this frame is to be compared with the window's rendering.
    fn due(&mut self, frame: &Frame, now: Instant) -> bool {
        let rows = sampled_rows(frame);
        if self.checked.is_none() {
            self.rows = rows;
            return true;
        }
        if rows != self.rows {
            self.rows = rows;
            self.still_since = Some(now);
            self.gap = Self::APART;
            return false;
        }
        let since = *self.still_since.get_or_insert(now);
        now.duration_since(since) >= Self::STILL
            && self
                .checked
                .is_some_and(|checked| now.duration_since(checked) >= self.gap)
    }

    /// Whether a BGRA frame shows what the window shows: `shown` is the
    /// window's own RGBA rendering taken after it, `again` the next frame. A
    /// moving picture differs from `shown`, but then differs from `again` as
    /// much; a frozen or blank one differs from `shown` alone. A picture of
    /// one color is held to the window's exactly, since a capture that
    /// painted nothing is one too. Each agreement on a picture that stands
    /// still doubles the wait for the next comparison.
    fn agrees(&mut self, frame: &Frame, shown: &Frame, again: &Frame, now: Instant) -> bool {
        self.checked = Some(now);
        self.still_since = None;
        let blank = difference(frame, &(frame.0, frame.1, first_pixel(frame)), false, 0) == 0.0;
        let tolerance = if blank { 4 } else { 32 };
        let apart = difference(frame, shown, true, tolerance);
        let agreed = apart < 0.02 || difference(frame, again, false, tolerance) * 2.0 > apart;
        self.gap = if agreed && !blank {
            (self.gap * 2).min(Self::LONGEST)
        } else {
            Self::APART
        };
        agreed
    }
}

/// A picture of the frame's size that repeats its first pixel.
#[cfg(windows)]
fn first_pixel(frame: &Frame) -> Vec<u8> {
    let pixel = frame.2.get(..4).unwrap_or(&[0; 4]);
    pixel.repeat(frame.0 as usize * frame.1 as usize)
}

/// A hash of every fourth row of a frame.
#[cfg(windows)]
fn sampled_rows(frame: &Frame) -> u64 {
    let (width, height) = (frame.0 as usize, frame.1 as usize);
    let mut hash = (width as u64) << 32 | height as u64;
    for y in (0..height).step_by(4) {
        let Some(row) = frame.2.get(y * width * 4..(y + 1) * width * 4) else {
            break;
        };
        for word in row.as_chunks::<8>().0 {
            let word = u64::from_le_bytes(*word);
            hash = (hash ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    hash
}

/// The share of a grid of sample points at which two frames of one size
/// differ by more than `tolerance` in a channel; `swapped` when `other` has
/// red and blue the other way around. Frames of different sizes differ
/// everywhere.
#[cfg(windows)]
fn difference(frame: &Frame, other: &Frame, swapped: bool, tolerance: u8) -> f64 {
    let (width, height) = (frame.0.min(other.0) as usize, frame.1.min(other.1) as usize);
    if width == 0 || height == 0 || frame.0.abs_diff(other.0) > 1 || frame.1.abs_diff(other.1) > 1 {
        return 1.0;
    }
    let (columns, rows) = (width.min(64), height.min(36));
    let pixel = |of: &Frame, x: usize, y: usize| -> Option<[u8; 3]> {
        let at = (y * of.0 as usize + x) * 4;
        of.2.get(at..at + 3)?.try_into().ok()
    };
    let mut apart = 0usize;
    for row in 0..rows {
        let y = (row * 2 + 1) * height / (rows * 2);
        for column in 0..columns {
            let x = (column * 2 + 1) * width / (columns * 2);
            let alike = pixel(frame, x, y)
                .zip(pixel(other, x, y))
                .is_some_and(|(a, mut b)| {
                    if swapped {
                        b.swap(0, 2);
                    }
                    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= tolerance)
                });
            if !alike {
                apart += 1;
            }
        }
    }
    apart as f64 / (columns * rows) as f64
}

/// Captures the window's frames at `interval` and hands each to the
/// recording. A capture refused five times in a row, or one whose picture is
/// not the window's, is handed over as the error that ends this route.
#[cfg(not(target_os = "macos"))]
fn stream_frames(
    window: &input_inject::StudioWindow,
    sender: mpsc::SyncSender<Result<Timed>>,
    stop: &AtomicBool,
    done: &AtomicBool,
    interval: Duration,
    cost: &CaptureCost,
) {
    let ended = || stop.load(Ordering::Relaxed) || done.load(Ordering::Relaxed);
    let mut capture = match input_inject::recording_capture::Capture::new(window) {
        Ok(capture) => capture,
        Err(error) => {
            let _ = sender.send(Err(error));
            return;
        }
    };
    #[cfg(windows)]
    let mut freshness = Freshness::new();
    let mut refused = 0;
    let mut next = Instant::now();
    while !ended() {
        while Instant::now() < next && !ended() {
            thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            );
        }
        if ended() {
            break;
        }
        next = (next + interval).max(Instant::now());
        let capture_started = Instant::now();
        let captured = capture.next(stop);
        if captured.is_ok() {
            cost.add(capture_started);
        }
        let frame = match captured {
            Err(_) if refused < 4 => {
                refused += 1;
                continue;
            }
            Err(error) => Err(error),
            Ok(frame) => {
                refused = 0;
                #[cfg(windows)]
                let frame = shown_by_window(window, &mut capture, &mut freshness, frame, stop);
                #[cfg(not(windows))]
                let frame = Ok(frame);
                frame.map(|frame| (frame, Instant::now()))
            }
        };
        let failed = frame.is_err();
        if sender.send(frame).is_err() || failed {
            break;
        }
    }
}

/// The frame, or the one after it where it was due for a comparison with the
/// window's own rendering; an error when the capture's picture is not the
/// window's.
#[cfg(windows)]
fn shown_by_window(
    window: &input_inject::StudioWindow,
    capture: &mut input_inject::recording_capture::Capture,
    freshness: &mut Freshness,
    mut frame: Frame,
    stop: &AtomicBool,
) -> Result<Frame> {
    if !freshness.due(&frame, Instant::now()) {
        return Ok(frame);
    }
    for _ in 0..2 {
        let shown = input_inject::capture_window_rgba(window, &|| None)?;
        let again = capture.next(stop)?;
        if freshness.agrees(&frame, &shown, &again, Instant::now()) {
            return Ok(again);
        }
        frame = again;
    }
    bail!("The fast capture returned a picture the window does not show")
}

fn validate_recording_output_path(output: &Path) -> Result<()> {
    let ext = output.extension().and_then(|value| value.to_str());
    if ext.is_some_and(|value| value.eq_ignore_ascii_case("mp4")) {
        return Ok(());
    }
    if ext.is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp"
        )
    }) {
        bail!(
            "Invalid record-start output; expected a .mp4 path (rs records video; use `rbx sc` for screenshots)"
        );
    }
    bail!("Invalid record-start output; expected a .mp4 path")
}

pub(crate) fn start(
    parameters: &Value,
    bridge: &BridgeServer,
    root: &Path,
    wait_seconds: f64,
) -> Result<Value> {
    let request: StartRequest =
        serde_json::from_value(parameters.clone()).context("Invalid record-start payload")?;
    if request.studio && (request.client || request.player.is_some()) {
        bail!("record-start studio cannot be combined with client or player");
    }
    if !request.fps.is_finite() || !(1.0..=60.0).contains(&request.fps) {
        bail!("Invalid record-start fps; expected a number from 1 through 60");
    }
    if !request.max_seconds.is_finite() || !(1.0..=300.0).contains(&request.max_seconds) {
        bail!("Invalid record-start maxSeconds; expected a number from 1 through 300");
    }
    if !request.quality.is_finite() || !(0.0..=100.0).contains(&request.quality) {
        bail!("Invalid record-start quality; expected a number from 0 through 100");
    }
    let windowless = super::is_windowless(bridge);
    let refused = (!windowless)
        .then(input_inject::preflight_capture_access)
        .and_then(Result::err);
    let mut active = ACTIVE.lock_recover();
    let player = request.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, wait_seconds)?;
    }
    let status = if player.is_none() && !request.client {
        studio_capture_status(bridge)
    } else {
        None
    };
    let simulated = status
        .as_ref()
        .and_then(|value| value.get("simulating"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let client_ready =
        bridge.channel_count_for_target(BridgeTarget::Client) >= bridge.expected_channel_count();
    let use_studio =
        request.studio || (player.is_none() && !request.client && (simulated || !client_ready));
    let pid_of = |target| bridge.studio_pid_for_selector(target, None).ok();
    let in_studio = client_ready && pid_of(BridgeTarget::Client) == pid_of(BridgeTarget::Edit);
    let probe_target = if in_studio {
        BridgeTarget::Client
    } else {
        BridgeTarget::Edit
    };
    let (view_target, target) = match use_studio {
        true => (probe_target, "studio"),
        false => (BridgeTarget::Client, "play-client"),
    };
    // Longer than the recording, which ends by itself without a word.
    let watched = Some(Watched {
        seconds: request.max_seconds + 5.,
        sounds: view_target == BridgeTarget::Client,
    });
    let id = automation_token("recording");
    if let Some(refused) = refused {
        if use_studio && !simulated && request.view.look_at.is_none() {
            bail!(
                "{refused}, so nothing was recorded. Take pictures instead: `rbx sc A.png`, or `rbx inp click PATH shot A.png` after an action"
            );
        }
        active.push(ActiveRecording {
            id: id.clone(),
            output: PathBuf::new(),
            target,
            window: id.clone(),
            fps: request.fps,
            started_unix_ms: now_ms(),
            max_seconds: request.max_seconds,
            stop: Arc::default(),
            worker: None,
            view: View::take(bridge, view_target, player, &request.view, watched)?,
            said: None,
        });
        return Ok(json!({
            "recordingId": id,
            "target": target,
            "maxSeconds": request.max_seconds,
            "note": format!("{refused}, so there is no video; `rbx re` tells what is wrong with the motion and the sounds"),
        }));
    }
    let window = match use_studio {
        true => edit_window(bridge, probe_target)?,
        false => client_window(bridge, player)?,
    };
    if let Some(current) = active
        .iter()
        .find(|recording| recording.window == window.label)
    {
        bail!("Recording conflict: {} is still active", current.id);
    }
    let output = match request.output {
        Some(output) => root.join(output),
        None => captures::new_file(&format!("{id}.mp4"))?,
    };
    validate_recording_output_path(&output)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let audio_pid = window.recording_pid();
    let audio_tap = audio_pid.filter(|_| request.audio).map(spawn_audio_tap);
    let lift = audio_pid
        .filter(|_| request.fps > BACKGROUND_FPS)
        .map(crate::studio::fps::lift)
        .transpose();
    let (lift, warning) = match lift {
        Ok(lift) => (lift, None),
        Err(error) => (
            None,
            Some(format!(
                "Recording without lifting the frame cap. Check `rbx fps status`. {error:#}"
            )),
        ),
    };
    let start_warning = warning.clone();
    let (heard, unheard) = match audio_pid.filter(|_| request.audio).map(hear).transpose() {
        Ok(heard) => (heard, None),
        Err(error) => (
            None,
            Some(format!(
                "Studio could not be told to play on behind other windows, so the clip is silent there: {error:#}"
            )),
        ),
    };
    let start_unheard = unheard.clone();
    let mut view = View::take(bridge, view_target, player, &request.view, watched)?;
    let judged = request.play && request.view.play.is_empty();
    let faults = (view.as_ref().filter(|_| judged)).and_then(|view| view.faults(bridge));
    let give_back = |view: &mut Option<View>| {
        if let Some(view) = view.take() {
            let _ = view.give_back(bridge, None);
        }
    };
    let mut film = window.film(request.fps, request.max_seconds, request.audio);
    let first = match &mut film {
        Some(film) => (film.next(true)).and_then(|drawn| drawn.context("Studio drew nothing")),
        None => input_inject::capture_window_rgba(&window, &|| {
            drawn_viewport_size(bridge, BridgeTarget::Client, player)
        })
        .map(|frame| (frame, Instant::now())),
    }
    .inspect_err(|_| give_back(&mut view))?;
    let window_label = window.label.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let recording_options = RecordingOptions {
        bgra: cfg!(not(target_os = "macos")) && !windowless,
        system_encoder: cfg!(windows),
        cost: Arc::default(),
        paced_by_capture: Cell::new(cfg!(not(target_os = "macos")) || windowless),
        output: output.clone(),
        fps: request.fps,
        max_seconds: request.max_seconds,
        quality: request.quality,
        audio: request.audio,
        audio_pid,
        audio_tap: Cell::new(audio_tap.map(attached)),
    };
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let _heard = heard;
        let outcome = record(
            (window, film),
            first,
            recording_options,
            thread_stop,
            ready_tx,
        );
        drop(lift);
        recording_with_cap_status(outcome, warning).map(|finished| FinishedRecording {
            audio_error: finished.audio_error.or(unheard),
            ..finished
        })
    });
    let started = match ready_rx.recv() {
        Ok(Ok(started)) => started,
        Ok(Err(error)) => {
            give_back(&mut view);
            let _ = worker.join();
            return Err(error);
        }
        Err(_) => {
            give_back(&mut view);
            let result = worker
                .join()
                .map_err(|_| anyhow!("Recording worker panicked"))?;
            result?;
            bail!("Recording worker stopped before it was ready");
        }
    };
    let started_unix_ms = now_ms() - millis_u64(started.elapsed());
    let mut said = view.as_ref().map(|view| view.said.clone());
    let played = view
        .as_ref()
        .filter(|_| request.play)
        .map(|view| view.play(bridge));
    active.push(ActiveRecording {
        id: id.clone(),
        output: output.clone(),
        target,
        window: window_label,
        fps: request.fps,
        started_unix_ms,
        max_seconds: request.max_seconds,
        stop,
        worker: Some(worker),
        view,
        said: None,
    });
    let mut result = json!({
        "recordingId": id,
        "startedUnixMs": started_unix_ms,
        "path": output.display().to_string(),
        "target": target,
        "fps": request.fps,
        "maxSeconds": request.max_seconds,
        "mimeType": "video/mp4",
        "client": view_target == BridgeTarget::Client,
    });
    match played {
        Some(Ok(mut played)) => {
            for key in ["actionUnixMs", "effect"] {
                result[key] = played[key].take();
            }
            if let Some(said) = &mut said {
                said["effect"].take();
            }
        }
        Some(Err(error)) => result["effect"] = json!(format!("not played: {error:#}")),
        None => {}
    }
    if let Some(faults) = faults {
        result["looksWrong"] = json!(faults);
    }
    if let Some(said) = said.map(compact_json).filter(|said| *said != json!({})) {
        result["view"] = said;
    }
    if let Some(warning) = start_warning {
        result["frameCapWarning"] = json!(warning);
    }
    if let Some(unheard) = start_unheard {
        result["audioError"] = json!(unheard);
    }
    Ok(result)
}

pub(crate) fn end(parameters: &Value, bridge: &BridgeServer) -> Result<Value> {
    let request: EndRequest =
        serde_json::from_value(parameters.clone()).context("Invalid record-end payload")?;
    let mut active = {
        let mut slot = ACTIVE.lock_recover();
        let ids = || {
            slot.iter()
                .map(|recording| recording.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let index = match request.recording_id.as_deref() {
            Some(requested) => match slot.iter().position(|recording| recording.id == requested) {
                Some(index) => index,
                None if slot.is_empty() => bail!("Recording conflict: no recording is active"),
                None => bail!("Recording conflict: {} is active, not {}", ids(), requested),
            },
            None => match slot.len() {
                0 => bail!("Recording conflict: no recording is active"),
                1 => 0,
                _ => bail!(
                    "Recording conflict: several recordings are active ({}); pass the recording id",
                    ids()
                ),
            },
        };
        slot.remove(index)
    };
    active.stop.store(true, Ordering::Relaxed);
    let said = (active.said.take())
        .or_else(|| active.judge(bridge, request.action_ms.unwrap_or_default()));
    let mut result = match active.worker.take() {
        Some(worker) => {
            let finished = worker
                .join()
                .map_err(|_| anyhow!("Recording worker panicked"))??;
            video(&active, finished)
        }
        None => json!({ "recordingId": active.id, "target": active.target, "video": false }),
    };
    if let Some(Err(error)) = &said {
        let key = match result["video"] == false {
            true => "error",
            false => "notJudged",
        };
        result[key] = json!(format!("neither motion nor sounds were judged: {error:#}"));
    }
    if let Some(Ok(mut said)) = said {
        if !said["sounds"].is_null() {
            let wrong = serde_json::from_value(said["soundsWrong"].take())?;
            sound::tell(&mut result, "sounds", (said["sounds"].take(), wrong));
        }
        let (wrong, motion) = looks::judged(&mut said);
        if !motion.is_null() {
            result["motion"] = motion;
        }
        if let Some(wrong) = looks::told(bridge, wrong, true) {
            result["looksWrong"] = json!(wrong);
        }
    }
    Ok(result)
}

/// What `active` recorded, and what was slow about it.
fn video(active: &ActiveRecording, finished: FinishedRecording) -> Value {
    let (achieved_fps, throttled) = capture_rate(active.fps, finished.frames, finished.duration_ms);
    let mut result = json!({
        "recordingId": active.id,
        "path": active.output.display().to_string(),
        "target": active.target,
        "window": active.window,
        "width": finished.width,
        "height": finished.height,
        "frames": finished.frames,
        "durationMs": finished.duration_ms,
        "resizedFrames": finished.resized_frames,
        "requestedFps": active.fps,
        "achievedFps": achieved_fps,
        "mimeType": "video/mp4",
        "audio": finished.audio,
    });
    if let Some(warning) = finished.frame_cap_warning {
        result["frameCapWarning"] = json!(warning);
    }
    result["encoder"] = json!(finished.encoder);
    if let Some(heard) = finished.heard {
        sound::tell(&mut result, "heard", heard);
    }
    if let Some(reason) = finished.audio_error {
        result["audioError"] = json!(reason);
    }
    let tenths = |of: f64| (of * 10.0).round() / 10.0;
    let lost_focus = if cfg!(target_os = "macos") {
        format!(" Studio draws one frame in four of a window that lost focus: {MAC_WAY}.")
    } else {
        String::new()
    };
    if throttled {
        result["throttled"] = json!(true);
        let (width, height, fps) = (finished.width, finished.height, active.fps);
        let allowed = tenths(1000.0 / fps);
        let held =
            format!("The recording holds {achieved_fps} frames per second against {fps} requested");
        let (encode_ms, capture_ms) = (finished.encode_ms, finished.capture_ms.unwrap_or(0.0));
        let slow = |what: &str, took: f64| {
            format!(
                "{held}: {what} a {width}x{height} frame took {} ms and {fps} FPS allows {allowed} ms; record a smaller window",
                tenths(took)
            )
        };
        let encode_slow = slower_than_the_rate(encode_ms, fps);
        let capture_slow = slower_than_the_rate(capture_ms, fps);
        let both_slow = finished.serial && slower_than_the_rate(encode_ms + capture_ms, fps);
        if encode_slow || both_slow {
            result["encodeMs"] = json!(tenths(encode_ms));
        }
        if capture_slow || both_slow {
            result["captureMs"] = json!(tenths(capture_ms));
        }
        result["note"] = json!(if encode_slow {
            slow("encoding", encode_ms)
        } else if capture_slow {
            slow("capturing", capture_ms)
        } else if both_slow {
            slow("capturing and encoding", encode_ms + capture_ms)
        } else if finished.filmed {
            format!(
                "{held}: Studio drew no more, as it does where no graphics card draws or the view holds a lot; ask for fewer with --fps"
            )
        } else {
            format!(
                "{held}: the window rendered fewer.{lost_focus} A minimized window draws nothing and a fully covered one may draw less: keep it open, behind your other windows if you like, and record again"
            )
        });
    } else if let Some(changes) = (finished.changes).filter(|of| *of < active.fps * 0.75) {
        let changes = tenths(changes);
        result["picturesPerSecond"] = json!(changes);
        result["note"] = json!(format!(
            "The picture changed {changes} times a second while it moved, so the recording repeats pictures: Studio drew no more, or what moved changes no more often.{lost_focus}"
        ));
    }
    if let Some(reason) = finished.ended_early {
        result["endedEarly"] = json!(format!(
            "The recording ended after {} s: {reason}",
            finished.duration_ms as f64 / 1000.0
        ));
    } else if let Some(reason) = finished.capture_fallback {
        result["captureFallback"] = json!(reason);
    }
    result
}

#[cfg(test)]
mod tests {
    fn picture(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 4]) -> Frame {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&color(x, y));
            }
        }
        (width, height, pixels)
    }

    struct Pipelined {
        root: PathBuf,
        stop: AtomicBool,
    }

    impl Pipelined {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(automation_token(name));
            fs::create_dir_all(&root).unwrap();
            Self {
                root,
                stop: AtomicBool::new(false),
            }
        }

        fn record(
            &self,
            produce: impl FnOnce(mpsc::SyncSender<Result<Timed>>, &AtomicBool) + Send,
            shown: impl FnMut() -> Result<Frame>,
        ) -> Result<FinishedRecording> {
            let options = RecordingOptions {
                bgra: true,
                system_encoder: false,
                cost: Arc::default(),
                paced_by_capture: Cell::new(true),
                output: self.root.join("clip.mp4"),
                fps: 60.0,
                max_seconds: 5.0,
                quality: 80.0,
                audio: false,
                audio_pid: None,
                audio_tap: Cell::new(None),
            };
            let (ready, _ready) = mpsc::sync_channel(1);
            let temp = sibling_temp_path(&options.output);
            let first = picture(64, 32, |_, _| [9, 9, 9, 255]);
            record_pipelined(produce, shown, first, options, &self.stop, ready, &temp)
        }
    }

    impl Drop for Pipelined {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_pipelined_recording_ends_with_its_capture_thread_when_it_is_stopped() {
        let run = Pipelined::new("recording-pipelined-stop");
        let sent = std::sync::atomic::AtomicUsize::new(0);
        let finished = run
            .record(
                |frames, done| {
                    while !done.load(Ordering::Relaxed) {
                        if sent.fetch_add(1, Ordering::Relaxed) == 4 {
                            run.stop.store(true, Ordering::Relaxed);
                        }
                        let frame = picture(64, 32, |x, _| [x as u8, 0, 0, 255]);
                        if frames.send(Ok((frame, Instant::now()))).is_err() {
                            break;
                        }
                    }
                },
                || bail!("the window is not captured while the fast capture runs"),
            )
            .unwrap();
        assert_eq!(finished.capture_fallback, None);
        assert!(finished.frames >= 2);
        assert_eq!((finished.width, finished.height), (64, 32));
        assert!(run.root.join("clip.mp4").is_file());
    }

    #[test]
    fn a_recording_whose_window_goes_away_keeps_what_it_has() {
        let run = Pipelined::new("recording-window-gone");
        let finished = run
            .record(
                |frames, _| {
                    for shade in 0..4 {
                        let frame = picture(64, 32, |x, _| [x as u8, shade, 0, 255]);
                        let _ = frames.send(Ok((frame, Instant::now())));
                        thread::sleep(Duration::from_millis(20));
                    }
                    let _ = frames.send(Err(anyhow!("the window is gone")));
                },
                || bail!("the window is still gone"),
            )
            .unwrap();
        assert!(finished.frames >= 2);
        assert_eq!(
            finished.ended_early.as_deref(),
            Some("the window is still gone")
        );
        assert!(run.root.join("clip.mp4").is_file());
    }

    use super::*;

    #[test]
    fn pictures_that_repeat_are_counted_while_the_picture_moves() {
        let seen = |every: u64| {
            let mut changes = Changes::default();
            for frame in 0..120 {
                let at = Duration::from_micros(frame * 16_667);
                changes.see(vec![(frame / every) as u8; 16], at);
            }
            changes.per_second().map(f64::round)
        };
        assert_eq!(seen(1), Some(60.0));
        assert_eq!(seen(4), Some(15.0));
        assert_eq!(seen(60), None, "a caret that blinks is no motion");
    }

    #[test]
    fn recording_end_saves_video_reviews_and_preserves_it_when_review_fails() {
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let root = std::env::temp_dir().join(automation_token("recording-end"));
        fs::create_dir_all(&root).unwrap();
        for (name, review, bad_review) in [
            ("normal", true, false),
            ("system", true, false),
            ("video-only", false, false),
            ("blocked", true, true),
        ] {
            let output = root.join(format!("{name}.mp4"));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let options = RecordingOptions {
                bgra: name == "normal",
                system_encoder: name == "system",
                cost: Arc::default(),
                paced_by_capture: Cell::new(name == "normal"),
                output: output.clone(),
                fps: 30.0,
                max_seconds: 5.0,
                quality: 80.0,
                audio: false,
                audio_pid: None,
                audio_tap: Cell::new(None),
            };
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            let worker = thread::spawn(move || {
                let mut frames = 0;
                let color = if options.bgra {
                    [200, 80, 20, 255]
                } else {
                    [20, 80, 200, 255]
                };
                let mut frame = |take| {
                    if take == Take::Held {
                        return Ok(None);
                    }
                    frames += 1;
                    if frames == 5 {
                        thread_stop.store(true, Ordering::Relaxed);
                    }
                    let (width, height) = if frames == 4 { (97, 65) } else { (65, 33) };
                    let pixels = color.repeat((width * height) as usize);
                    Ok(Some(((width, height, pixels), Instant::now())))
                };
                let first = frame(Take::Next)?.unwrap();
                let temp = sibling_temp_path(&options.output);
                let result = record_file(frame, first, &options, &thread_stop, ready_tx, &temp);
                let _ = done_tx.send(());
                recording_with_cap_status(result, Some("Run `rbx fps default`".into()))
            });
            ready_rx.recv().unwrap().unwrap();
            ACTIVE.lock().unwrap().push(ActiveRecording {
                id: name.into(),
                output: output.clone(),
                target: "test",
                window: "synthetic capture".into(),
                fps: 30.0,
                started_unix_ms: 0,
                max_seconds: 5.0,
                stop,
                worker: Some(worker),
                view: None,
                said: None,
            });
            assert!(end(&json!({"recordingId":"wrong"}), &bridge).is_err());
            done_rx.recv().unwrap();
            let mut result = end(&json!({"recordingId":name}), &bridge).unwrap();
            if review {
                let selection = crate::cli::ReviewSelection {
                    output: bad_review.then(|| root.join("sheet.txt")),
                    ..Default::default()
                };
                super::super::recording_review::attach_review(&mut result, &selection);
            }
            assert_eq!(result["width"], 64);
            assert_eq!(result["height"], 32);
            assert_eq!(result["resizedFrames"], 1);
            assert_eq!(result["frameCapWarning"], "Run `rbx fps default`");
            assert_eq!(result["path"], output.to_string_lossy().as_ref());
            assert!(output.is_file());
            if review && !bad_review {
                assert_eq!(result["review"]["totalFrames"], result["frames"]);
                assert!(Path::new(result["review"]["path"].as_str().unwrap()).is_file());
            } else if bad_review {
                assert!(result["reviewError"].is_string());
            } else {
                assert!(result.get("review").is_none());
            }
            assert!(end(&json!({}), &bridge).is_err());
        }
        assert!(
            fs::read_dir(&root)
                .unwrap()
                .all(|entry| entry.unwrap().path().extension() == Some("mp4".as_ref()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    struct SyntheticToneSource {
        active: bool,
        phase: f64,
        last_qpc: i64,
        qpc_freq: u64,
    }

    impl SyntheticToneSource {
        fn new() -> Self {
            Self {
                active: true,
                phase: 0.0,
                last_qpc: sound::qpc_now(),
                qpc_freq: sound::qpc_frequency(),
            }
        }
    }

    impl AudioSource for SyntheticToneSource {
        fn state(&self) -> sound::TapState {
            sound::TapState {
                active: self.active,
                ..Default::default()
            }
        }
        fn drain(&mut self, out: &mut Vec<sound::AudioPacket>) {
            if !self.active {
                return;
            }
            let now = sound::qpc_now();
            let step_ticks = (self.qpc_freq / 100).max(1) as i64;
            let phase_step = 2.0 * std::f64::consts::PI * 440.0 / 48_000.0;
            while now.saturating_sub(self.last_qpc) >= step_ticks {
                let mut payload = Vec::with_capacity(480 * 8);
                for _ in 0..480 {
                    let s = (0.5 * self.phase.sin()) as f32;
                    self.phase = (self.phase + phase_step) % (2.0 * std::f64::consts::PI);
                    payload.extend_from_slice(&s.to_le_bytes());
                    payload.extend_from_slice(&s.to_le_bytes());
                }
                out.push(sound::AudioPacket {
                    qpc_ticks: self.last_qpc,
                    stream_id: 1,
                    sample_rate: 48_000,
                    frames: 480,
                    channels: 2,
                    format: sound::AudioSampleFormat::F32,
                    silent: false,
                    payload,
                });
                self.last_qpc += step_ticks;
            }
        }
        fn deactivate(&self) {}
        fn stop(&mut self) -> Result<()> {
            self.active = false;
            Ok(())
        }
    }

    #[test]
    fn audio_write_failure_preserves_video_mp4_and_reports_reason() -> Result<()> {
        struct FailingAudioVideo {
            inner: Software,
        }
        impl Video for FailingAudioVideo {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn has_audio(&self) -> bool {
                true
            }
            fn add_audio(&mut self, _pcm: &[i16]) -> Result<()> {
                bail!("simulated AAC encoder failure")
            }
            fn add(&mut self, pixels: &[u8], bgra: bool, at: u64) -> Result<()> {
                self.inner.add(pixels, bgra, at)
            }
            fn end(self: Box<Self>, duration_ms: u64) -> Result<()> {
                Box::new(self.inner).end(duration_ms)
            }
        }

        let root = std::env::temp_dir().join(automation_token("recording-audio-fail"));
        fs::create_dir_all(&root)?;
        let output = root.join("video-preserved.mp4");
        let temp = sibling_temp_path(&output);
        let options = RecordingOptions {
            bgra: false,
            system_encoder: false,
            cost: Arc::default(),
            paced_by_capture: Cell::new(false),
            output: output.clone(),
            fps: 30.0,
            max_seconds: 0.4,
            quality: 80.0,
            audio: true,
            audio_pid: None,
            audio_tap: Cell::new(None),
        };
        let (tap_tx, tap_rx) = mpsc::sync_channel(1);
        let _ = tap_tx.send(Ok(
            Box::new(SyntheticToneSource::new()) as Box<dyn AudioSource>
        ));
        let video = Box::new(FailingAudioVideo {
            inner: Software::start(64, 32, &options, &temp, false)?,
        });
        let (ready_tx, _ready_rx) = mpsc::sync_channel(1);
        let frame = |k: u32| picture(64, 32, |x, _| [((k * 17) % 255) as u8, x as u8, 200, 255]);
        let mut n = 0u32;
        let res = drive_recording(
            video,
            (Some(tap_rx), None, None),
            |t| {
                if t == Take::Held {
                    Ok(None)
                } else {
                    n += 1;
                    Ok(Some((frame(n), Instant::now())))
                }
            },
            (frame(0), Instant::now()),
            &options,
            (&AtomicBool::new(false), ready_tx, &temp),
        )?;
        assert!(output.is_file());
        assert!(res.frames >= 4);
        assert!(!res.audio);
        let err = res
            .audio_error
            .as_deref()
            .context("expected audio_error on write failure")?;
        assert!(
            err.starts_with("Audio encoding failed; kept video only"),
            "unexpected audio_error: {err}"
        );
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn late_tap_produces_full_length_audio_and_reports_start_ms() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-late-tap"));
        fs::create_dir_all(&root)?;
        let output = root.join("late-tap.mp4");
        let temp = sibling_temp_path(&output);
        let options = RecordingOptions {
            bgra: false,
            system_encoder: false,
            cost: Arc::default(),
            paced_by_capture: Cell::new(false),
            output: output.clone(),
            fps: 30.0,
            max_seconds: 1.0,
            quality: 80.0,
            audio: true,
            audio_pid: None,
            audio_tap: Cell::new(None),
        };
        let (delay_tx, delay_rx) = mpsc::sync_channel::<()>(1);
        let (tap_tx, tap_rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let _ = delay_rx.recv();
            thread::sleep(Duration::from_millis(300));
            let _ = tap_tx.send(Ok(
                Box::new(SyntheticToneSource::new()) as Box<dyn AudioSource>
            ));
        });
        let video = Box::new(Software::start(64, 32, &options, &temp, true)?);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let frame = |k: u32| picture(64, 32, |x, _| [((k * 11) % 255) as u8, x as u8, 120, 255]);
        let mut n = 0u32;
        let worker = thread::spawn(move || {
            drive_recording(
                video,
                (Some(tap_rx), None, None),
                |t| {
                    if t == Take::Held {
                        Ok(None)
                    } else {
                        n += 1;
                        Ok(Some((frame(n), Instant::now())))
                    }
                },
                (frame(0), Instant::now()),
                &options,
                (&AtomicBool::new(false), ready_tx, &temp),
            )
        });
        ready_rx.recv()??;
        let _ = delay_tx.send(());
        let res = worker.join().unwrap()?;
        assert!(output.is_file());
        assert!(res.audio, "expected audio=true: {:?}", res.audio_error);
        let err = res
            .audio_error
            .as_deref()
            .context("expected late-start audio_error")?;
        assert!(
            err.starts_with("Audio capture started ") && err.ends_with(" ms into the recording"),
            "unexpected audio_error: {err}"
        );
        let (heard, _) = res.heard.context("expected what was heard")?;
        let file = sound::of_video(File::open(&output)?)?;
        let (in_file, _) = file.context("expected a sound track")?;
        let first = |heard: &Value| heard["hits"][0].as_f64().context("expected the tone");
        let (begins, begins_in_file) = (first(&heard)?, first(&in_file)?);
        assert!((0.3..0.7).contains(&begins), "the tone begins at {begins}");
        assert!(
            (begins - begins_in_file).abs() < 0.011,
            "heard {heard}, in the file {in_file}"
        );
        let loudness = |heard: &Value| heard["lufs"].as_f64().unwrap_or_default();
        assert!((loudness(&heard) - loudness(&in_file)).abs() < 0.5);
        let steps = in_file["levels"].as_array().map_or(0, Vec::len) as f64;
        let seconds = steps * in_file["everySeconds"].as_f64().unwrap_or_default();
        assert!(
            (seconds * 1000.0 - res.duration_ms as f64).abs() < 150.0,
            "{seconds} s of sound beside {} ms",
            res.duration_ms
        );
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
