use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mp4::{
    AacConfig, AudioObjectType, AvcConfig, ChannelConfig, FourCC, MediaConfig, Mp4Config,
    Mp4Sample, Mp4Writer, SampleFreqIndex, TrackConfig, TrackType,
};
use openh264::OpenH264API;
use openh264::encoder::{
    Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile, QpRange,
    RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;
use oxideav_aac::encoder::{EncoderConfig as AacEncoderConfig, StreamEncoder};
use serde::Deserialize;
use serde_json::{Value, json};

use super::recording_audio::{AudioSource, FilmSound, OUTPUT_CHANNELS, OUTPUT_SAMPLE_RATE};
use super::recording_event::Event;
use super::recording_jerks::Jerks;
use super::recording_jumps::Jumps;
use super::recording_notes::{Notes, level_said};
#[cfg(not(target_os = "macos"))]
use super::recording_nvidia::{Nvidia, Session};
use super::recording_picture::Picture;
use super::{
    BridgeServer, BridgeTarget, View, Watched, capture_window, compact_json, drawn_viewport_size,
    looks, studio_capture_status, wait_for_player_bridge,
};
use crate::app::output::automation_token;
use crate::cli::CameraArgs;
use crate::studio::film::Tap;
use crate::studio::headless::Film;
#[cfg(not(target_os = "macos"))]
use crate::studio::native::serializer::hear;
use crate::studio::native::serializer::probes::{self, NativeOperation};
use crate::studio::performance::now_ms;
use crate::studio::{input as input_inject, sound};
use crate::system::files::{publish_temp, temp_path_for};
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
    max_seconds: Option<f64>,
    /// The recording begins when this holds, within `timeout` seconds.
    when: Option<String>,
    timeout: Option<f64>,
    #[serde(default = "default_quality")]
    quality: f32,
    size: Option<String>,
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
    /// The project it was started from.
    root: PathBuf,
    output: PathBuf,
    target: &'static str,
    window: String,
    /// The Studio whose view it holds; none where only the motion is watched.
    pid: Option<u32>,
    fps: f64,
    started_unix_ms: u64,
    max_seconds: f64,
    /// It ends by itself some time after this happened.
    event: Option<Arc<Event>>,
    stop: Arc<Stop>,
    /// None where the system lets Renium copy no window: then only the motion
    /// is watched.
    worker: Option<JoinHandle<Result<FinishedRecording>>>,
    view: Option<View>,
    /// The client whose Play it shows, which it ends with.
    plays: Option<String>,
    /// The client whose screen it shows, by runtime and selector.
    client: Option<(String, Option<String>)>,
    /// What its view told when Play ended before the recording did.
    said: Option<Result<Value>>,
}

impl ActiveRecording {
    fn runs(&self) -> bool {
        (self.worker.as_ref()).is_some_and(|worker| !worker.is_finished())
    }

    /// Ends the watching and tells what was seen since `action_ms`.
    fn judge(&mut self, bridge: &BridgeServer, action_ms: u64) -> Option<Result<Value>> {
        let view = self.view.take()?;
        if !bridge.is_connected(&view.runtime) {
            return Some(Err(anyhow!("what it watched has closed")));
        }
        let event = self.event.as_ref().and_then(|event| event.began());
        let started = event.unwrap_or(self.started_unix_ms);
        Some(view.give_back(bridge, Some((started + action_ms, self.max_seconds))))
    }
}

/// Ends the films of the runtimes that are about to go with their Play, and
/// what is watched there. `re` still tells of them.
pub(super) fn judge_ending(bridge: &BridgeServer, ending: &[Value]) {
    let project = crate::app::context::project_override().unwrap_or_default();
    let turn = turn(project.parent().unwrap_or(&project));
    let _turn = turn.lock_recover();
    let ends = |runtime: &String| ending.iter().any(|client| client["runtimeId"] == *runtime);
    for active in ACTIVE.lock_recover().iter() {
        if active.plays.as_ref().is_some_and(ends) {
            let _ = active.stop.set(Instant::now());
        }
    }
    let ended = ACTIVE
        .lock_recover()
        .extract_if(.., |active| {
            active.view.as_ref().is_some_and(|view| ends(&view.runtime))
        })
        .collect::<Vec<_>>();
    for mut active in ended {
        active.said = active.judge(bridge, 0);
        ACTIVE.lock_recover().push(active);
    }
}

/// Whether one is still being written.
pub(crate) fn runs() -> bool {
    ACTIVE.lock_recover().iter().any(ActiveRecording::runs)
}

/// The recording of this Studio that is over, or whose Play is, but was never
/// ended, which a new one replaces. One that still films is in its way.
fn left_over(pid: u32, bridge: &BridgeServer) -> Result<Option<ActiveRecording>> {
    let mut slot = ACTIVE.lock_recover();
    let Some(at) = slot.iter().position(|active| active.pid == Some(pid)) else {
        return Ok(None);
    };
    let active = &slot[at];
    let gone = |runtime: &String| !bridge.is_connected(runtime);
    if active.runs() && !active.plays.as_ref().is_some_and(gone) {
        let ago = now_ms().saturating_sub(active.started_unix_ms) / 1000;
        bail!(
            "Recording conflict: {id} is still active: started {ago} s ago in {root}, for {most} s of film. `rbx re {id}` ends it",
            id = active.id,
            root = active.root.display(),
            most = active.max_seconds,
        );
    }
    Ok(Some(slot.remove(at)))
}

/// What starts, judges or ends a recording of the project at `root` takes its
/// turn, for the list of all recordings is held for no longer than an entry.
fn turn(root: &Path) -> Arc<Mutex<()>> {
    static TURNS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    Arc::clone(TURNS.lock_recover().entry(root.into()).or_default())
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
    captured: Captured,
    ended_early: Option<String>,
    width: u32,
    height: u32,
    frames: usize,
    duration_ms: u64,
    resized_frames: usize,
    encode_ms: f64,
    capture_ms: Option<f64>,
    encoder: &'static str,
    /// Taken from the engine itself, which no other window slows.
    filmed: bool,
    /// How often a second the picture changed while it moved.
    changes: Option<f64>,
    uneven: Option<[f64; 2]>,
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

pub(super) type Timed = (Picture, Instant);

/// When a recording was told to end.
pub(super) type Stop = OnceLock<Instant>;

/// Where the pictures of a recording come from.
enum Source {
    /// The engine of a Studio without a window, which draws them for it.
    Film(Box<Film>),
    /// Studio's graphics card, at the size the engine draws them in.
    Tap(Box<Tap>),
    /// The window as the desktop has it, and why it is not the graphics card.
    Window(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Take {
    /// The next one before the recording begins.
    Early,
    Next,
    Held,
}

/// What the capture thread tells once it is done.
#[derive(Default)]
struct Captured {
    /// Why it took the window's own rendering, which takes longer.
    fallback: Option<String>,
    /// How long there was no picture of the view, and the last reason that is
    /// not Studio's own: a tab or a panel over it.
    hidden: Duration,
    refusal: Option<String>,
    /// Pictures that were drawn while the encoder was behind.
    lost: u32,
}

/// How many seconds a film lasts at most.
pub(crate) const LONGEST: f64 = 3600.0;
/// What H.264 encoders on graphics cards take on a side.
const LARGEST: u32 = 4096;
const QUEUE_BYTES: usize = 256 << 20;
const SLICE_BYTES: u32 = 250_000;
const FRESH_FRAME_TRIES: usize = 4;
const BACKGROUND_FPS: f64 = 15.0;
/// A picture that stands longer than this between two changes does not move.
const STILL: Duration = Duration::from_millis(400);

pub(super) fn queue_depth(picture: &Picture) -> usize {
    (QUEUE_BYTES / picture.bytes().len()).clamp(1, 120)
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

    fn mean_ms(&self) -> Option<f64> {
        let frames = self.frames.load(Ordering::Relaxed);
        (frames > 0).then(|| self.micros.load(Ordering::Relaxed) as f64 / frames as f64 / 1000.0)
    }
}

/// Counts the pictures of a recording that differ from the one before them.
#[derive(Default)]
struct Changes {
    last: Option<Picture>,
    at: Duration,
    seen: u32,
    moved: Duration,
}

impl Changes {
    fn see(&mut self, picture: Picture, at: Duration) {
        if self.last.as_ref() == Some(&picture) {
            return;
        }
        let stood = at.saturating_sub(self.at);
        if self.last.is_some() && stood <= STILL {
            self.seen += 1;
            self.moved += stood;
        }
        (self.last, self.at) = (Some(picture), at);
    }

    fn per_second(&self) -> Option<f64> {
        (self.moved >= STILL).then(|| f64::from(self.seen) / self.moved.as_secs_f64())
    }
}

/// How far apart in the game the pictures are that the film shows at even times.
#[derive(Default)]
struct Spacing {
    apart: Vec<Duration>,
    off: usize,
}

impl Spacing {
    fn see(&mut self, apart: Duration, shown: Duration, interval: Duration) {
        if apart <= STILL {
            self.apart.push(apart);
            self.off += usize::from(apart.abs_diff(shown) > interval / 4);
        }
    }

    /// From how many to how many milliseconds, where what moves evenly in the
    /// game does not do so in the film.
    fn uneven(mut self) -> Option<[f64; 2]> {
        let count = self.apart.len();
        if count < 30 || self.off * 10 < count {
            return None;
        }
        self.apart.sort_unstable();
        let most = count - 1;
        Some([count / 20, most - count / 20].map(|at| self.apart[at].as_secs_f64() * 1000.0))
    }
}

/// Whether a step that takes `mean_ms` for a picture is why there are only
/// `achieved` a second: it is busy most of the time.
fn holds_up(mean_ms: f64, achieved: f64) -> bool {
    mean_ms * achieved >= 750.0
}

struct RecordingOptions {
    /// Whether a graphics card or the system may encode.
    system_encoder: bool,
    #[cfg(not(target_os = "macos"))]
    session: Cell<Option<mpsc::Receiver<Result<Session>>>>,
    /// Whether the engine draws for this recording alone, from its first picture
    /// on and with the sound of that moment.
    filmed: bool,
    cost: Arc<CaptureCost>,
    output: PathBuf,
    fps: f64,
    max_seconds: f64,
    quality: f32,
    audio: bool,
    audio_pid: Option<u32>,
    audio_tap: Cell<Option<AudioSourceRx>>,
    /// How many seconds the game's clock is ahead of this computer's.
    ahead: Option<f64>,
    level: Option<u8>,
    event: Option<Arc<Event>>,
}

/// A picture in H.264, and the how manieth it is of those that were coded.
pub(super) struct Coded {
    pub(super) bytes: Vec<u8>,
    pub(super) picture: usize,
}

/// Turns pictures into H.264.
pub(super) trait Coder: Send {
    fn name(&self) -> &'static str;
    /// How many pictures one can go before that are shown sooner.
    fn ahead(&self) -> usize;
    /// Takes the planes of a picture, and returns the next one that is done.
    fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>>;
    /// The next one after the last was taken.
    fn rest(&mut self) -> Result<Option<Coded>>;
}

/// What one picture is in a file, and what the file has to know first.
struct EncodedFrame {
    bytes: Vec<u8>,
    is_sync: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl EncodedFrame {
    fn new(coded: &[u8]) -> Result<Self> {
        const START: &[u8] = &[0, 0, 1];
        let mut frame = Self {
            bytes: Vec::with_capacity(coded.len() + 16),
            is_sync: false,
            sps: None,
            pps: None,
        };
        let starts = memchr::memmem::find_iter(coded, START);
        let mut starts = starts.map(|at| at + START.len()).peekable();
        while let Some(from) = starts.next() {
            let to = starts.peek().map_or(coded.len(), |next| next - START.len());
            // The zeros before the next start belong to that.
            let end = coded[from..to].iter().rposition(|byte| *byte != 0);
            let unit = &coded[from..from + end.map_or(0, |last| last + 1)];
            match unit
                .first()
                .context("The H.264 encoder returned an empty unit")?
                & 0x1f
            {
                7 => frame.sps = Some(unit.to_vec()),
                8 => frame.pps = Some(unit.to_vec()),
                kind => {
                    frame.is_sync |= kind == 5;
                    let length = u32::try_from(unit.len())?;
                    frame.bytes.extend_from_slice(&length.to_be_bytes());
                    frame.bytes.extend_from_slice(unit);
                }
            }
        }
        ensure!(
            !frame.bytes.is_empty(),
            "The H.264 encoder returned an empty frame"
        );
        Ok(frame)
    }
}

fn default_fps() -> f64 {
    60.0
}

fn default_quality() -> f32 {
    80.0
}

fn default_audio() -> bool {
    true
}

/// NV12 with its two kinds of chroma apart.
struct Planes<'a> {
    size: (usize, usize),
    luma: &'a [u8],
    chroma: &'a [Vec<u8>; 2],
}

impl YUVSource for Planes<'_> {
    fn dimensions(&self) -> (usize, usize) {
        self.size
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.size.0, self.size.0 / 2, self.size.0 / 2)
    }

    fn y(&self) -> &[u8] {
        self.luma
    }

    fn u(&self) -> &[u8] {
        &self.chroma[0]
    }

    fn v(&self) -> &[u8] {
        &self.chroma[1]
    }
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
    (start_time, end_time, shown): (u64, u64, u64),
) -> Result<()> {
    let duration = u32::try_from(end_time.saturating_sub(start_time).max(1))
        .context("Recording sample duration is out of range")?;
    writer
        .write_sample(
            track,
            &Mp4Sample {
                start_time,
                duration,
                rendering_offset: i32::try_from(shown as i64 - start_time as i64)?,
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
    /// Its planes in NV12, and when it is shown.
    fn add(&mut self, planes: &[u8], at: Duration) -> Result<()>;
    /// No other picture comes, and the last one is shown until then.
    fn last(&mut self, until: Duration) -> Result<()>;
    fn end(self: Box<Self>) -> Result<()>;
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

    /// The file begins with the first picture that is done.
    fn add(&mut self, pcm: &[i16], writer: Option<&mut Mp4Writer<BufWriter<File>>>) -> Result<()> {
        let left_out = self.early.min(pcm.len());
        self.early -= left_out;
        self.waiting.extend_from_slice(&pcm[left_out..]);
        let Some(writer) = writer else {
            return Ok(());
        };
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
        self.add(&[], Some(writer))?;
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
        write_sample(writer, Self::ID, frame, (*written, end, *written))?;
        *written = end;
        Ok(())
    }
}

/// Renium's own encoder, which needs nothing but the processor.
struct Software {
    encoder: Encoder,
    chroma: [Vec<u8>; 2],
    size: (usize, usize),
    coded: usize,
}

impl Software {
    fn new(size: (usize, usize), options: &RecordingOptions) -> Result<Self> {
        let quality = quantizer(options);
        let config = EncoderConfig::new()
            .max_frame_rate(FrameRate::from_hz(options.fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Quality)
            .skip_frames(false)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .qp(QpRange::new(quality, quality))
            .intra_frame_period(IntraFramePeriod::from_num_frames(key_frame_every(options)))
            .vui(VuiConfig::bt709())
            .max_slice_len(SLICE_BYTES);
        Ok(Self {
            encoder: Encoder::with_api_config(OpenH264API::from_source(), config)
                .context("Failed to initialize the H.264 encoder")?,
            chroma: [(); 2].map(|()| vec![0; size.0 * size.1 / 4]),
            size,
            coded: 0,
        })
    }
}

impl Coder for Software {
    fn name(&self) -> &'static str {
        "openh264"
    }

    fn ahead(&self) -> usize {
        0
    }

    fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>> {
        let (luma, pairs) = planes.split_at(self.size.0 * self.size.1);
        let [blue, red] = &mut self.chroma;
        for ((blue, red), pair) in blue.iter_mut().zip(red).zip(pairs.as_chunks::<2>().0) {
            [*blue, *red] = *pair;
        }
        let planes = Planes {
            size: self.size,
            luma,
            chroma: &self.chroma,
        };
        let coded = self.encoder.encode(&planes);
        let coded = coded.context("Failed to encode a recording frame")?;
        self.coded += 1;
        Ok(Some(Coded {
            bytes: coded.to_vec(),
            picture: self.coded - 1,
        }))
    }

    fn rest(&mut self) -> Result<Option<Coded>> {
        Ok(None)
    }
}

/// An MP4 that Renium writes itself, of what a `Coder` makes.
struct Written {
    coder: Box<dyn Coder>,
    size: (usize, usize),
    path: PathBuf,
    writer: Option<Mp4Writer<BufWriter<File>>>,
    /// When each picture is shown.
    times: Vec<Duration>,
    pending: Option<(EncodedFrame, usize)>,
    coded: usize,
    sound: Option<SoundTrack>,
}

impl Written {
    const TRACK: u32 = 1;
    /// Every usual rate of pictures has a whole number of these between two.
    const TICKS_PER_SECOND: u32 = 90_000;

    fn new(
        coder: Box<dyn Coder>,
        size: (usize, usize),
        path: &Path,
        want_audio: bool,
    ) -> Result<Self> {
        Ok(Self {
            coder,
            size,
            path: path.to_path_buf(),
            writer: None,
            times: Vec::new(),
            pending: None,
            coded: 0,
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
            .add_track(&TrackConfig {
                timescale: Self::TICKS_PER_SECOND,
                ..TrackConfig::from(AvcConfig {
                    width: u16::try_from(width).context("Recording width exceeds the MP4 limit")?,
                    height: u16::try_from(height)
                        .context("Recording height exceeds the MP4 limit")?,
                    seq_param_set: sps,
                    pic_param_set: pps,
                })
            })
            .context("Failed to initialize the MP4 video track")?;
        if self.sound.is_some() {
            writer
                .add_track(&SoundTrack::config())
                .context("Failed to initialize the MP4 sound track")?;
        }
        Ok(writer)
    }
}

impl Written {
    /// When the picture at this place in the file is decoded: soon enough for
    /// one that goes before others which are shown sooner.
    fn decoded(&self, place: usize) -> Duration {
        let ahead = self.coder.ahead();
        match place.checked_sub(ahead) {
            Some(shown) if shown > 0 || ahead == 0 => self.times[shown],
            _ if place == 0 => Duration::ZERO,
            _ => self.times[1] * place as u32 / (ahead as u32 + 1),
        }
    }

    /// Writes the last picture that was coded; the next is decoded at `until`.
    fn write(&mut self, until: Duration) -> Result<()> {
        let Some((frame, picture)) = self.pending.take() else {
            return Ok(());
        };
        let ticks =
            |at: Duration| (at.as_secs_f64() * f64::from(Self::TICKS_PER_SECOND)).round() as u64;
        let from = self.decoded(self.coded - 1);
        let times = (ticks(from), ticks(until), ticks(self.times[picture]));
        let writer = self.writer.as_mut().context("The recording is not open")?;
        write_sample(writer, Self::TRACK, frame, times)
    }

    fn take(&mut self, coded: &Coded) -> Result<()> {
        if self.coded > 0 {
            self.write(self.decoded(self.coded))?;
        }
        let mut frame = EncodedFrame::new(&coded.bytes)?;
        if self.writer.is_none() {
            let parameters = frame.sps.take().zip(frame.pps.take());
            let (sps, pps) = parameters.context("H.264 encoder omitted its parameters")?;
            self.writer = Some(self.file(sps, pps)?);
        }
        self.pending = Some((frame, coded.picture));
        self.coded += 1;
        Ok(())
    }
}

impl Video for Written {
    fn name(&self) -> &'static str {
        self.coder.name()
    }

    fn has_audio(&self) -> bool {
        self.sound.is_some()
    }

    fn add_audio(&mut self, pcm: &[i16]) -> Result<()> {
        match &mut self.sound {
            Some(sound) => sound.add(pcm, self.writer.as_mut()),
            None => Ok(()),
        }
    }

    fn add(&mut self, planes: &[u8], at: Duration) -> Result<()> {
        self.times.push(at);
        match self.coder.code(planes)? {
            Some(coded) => self.take(&coded),
            None => Ok(()),
        }
    }

    fn last(&mut self, until: Duration) -> Result<()> {
        while let Some(coded) = self.coder.rest()? {
            self.take(&coded)?;
        }
        self.write(until)
    }

    fn end(self: Box<Self>) -> Result<()> {
        let Self {
            coder,
            writer,
            sound,
            ..
        } = *self;
        // A graphics card takes a third of a second to close its encoder.
        thread::spawn(move || {
            drop(coder);
            crate::daemon::memory::release_libraries();
        });
        let mut writer = writer.context("The recording holds no frame")?;
        let has_sound = sound.is_some();
        if let Some(sound) = sound {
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

    fn add(&mut self, planes: &[u8], at: Duration) -> Result<()> {
        Self::add(self, planes, at)
    }

    fn last(&mut self, until: Duration) -> Result<()> {
        self.write(until)
    }

    fn end(self: Box<Self>) -> Result<()> {
        Self::end(*self)
    }
}

fn key_frame_every(options: &RecordingOptions) -> u32 {
    (options.fps.round() as u32).saturating_mul(2).max(1)
}

/// How coarse the encoder may be: at the usual quality nobody sees it.
fn quantizer(options: &RecordingOptions) -> u8 {
    (51.0 - options.quality * 0.3).round().clamp(10.0, 51.0) as u8
}

/// An encoder that keeps up with large pictures and makes small files.
#[cfg(target_os = "macos")]
fn fast_coder(size: (usize, usize), options: &RecordingOptions) -> Result<Box<dyn Coder>> {
    let every = key_frame_every(options);
    // At this it looks the same as from a graphics card.
    let quality = options.quality / 100.0 * 0.75;
    let apple = super::recording_apple::Apple::start(size, options.fps, quality, every);
    Ok(Box::new(apple?))
}

#[cfg(not(target_os = "macos"))]
const OPENS_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 5000 });

#[cfg(not(target_os = "macos"))]
fn open_session() -> mpsc::Receiver<Result<Session>> {
    let (opens, session) = mpsc::channel();
    thread::spawn(move || opens.send(Session::new()));
    session
}

#[cfg(not(target_os = "macos"))]
fn fast_coder(size: (usize, usize), options: &RecordingOptions) -> Result<Box<dyn Coder>> {
    let session = match options.session.take() {
        // A driver that hangs never answers, and the processor can encode too.
        Some(session) => (session.recv_timeout(OPENS_WITHIN))
            .context("The graphics card's encoder did not open")??,
        None => Session::new()?,
    };
    // It looks ahead, so it may be coarser, and a keyframe each second costs it
    // little and makes the clip quick to cut and to look through.
    let quality = (quantizer(options) + 2).min(51);
    let every = key_frame_every(options).div_ceil(2);
    let nvidia = Nvidia::new(session, size, options.fps, quality, every)?;
    Ok(Box::new(nvidia))
}

fn open_video(
    size: (usize, usize),
    options: &RecordingOptions,
    temp_path: &Path,
    want_audio: bool,
) -> Result<(Box<dyn Video>, Option<String>)> {
    let written = |coder| {
        Ok((
            Box::new(Written::new(coder, size, temp_path, want_audio)?) as _,
            None,
        ))
    };
    let fast = options.system_encoder.then(|| fast_coder(size, options));
    if let Some(Ok(coder)) = fast {
        return written(coder);
    }
    #[cfg(windows)]
    if options.system_encoder {
        use super::recording_media::{MediaFile, Settings};
        let settings = Settings {
            width: size.0,
            height: size.1,
            fps: options.fps,
            quality: options.quality * 0.875,
            key_frame_every: key_frame_every(options),
            audio: want_audio,
            sound_last: options.filmed,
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
    written(Box::new(Software::new(size, options)?))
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
                true => {
                    "On a Mac only a Studio without a window (`--headless`) records sound".into()
                }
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

    /// Begins later than it was started, with what `idle` kept.
    fn begin(&mut self, started: Instant) {
        if let Some(recorder) = self.recorder.as_mut() {
            recorder.begin(started);
        }
    }

    fn idle(&mut self) {
        if let Some(recorder) = self.recorder.as_mut() {
            recorder.idle();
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
    opened: Instant,
    stop: &Stop,
) -> Result<Timed> {
    let size = first.0.size();
    let fits = |frame: &Timed| frame.0.size() == size;
    while let Some(newer) = capture(Take::Held)? {
        let fresh = newer.1 >= opened;
        if fits(&newer) {
            first = newer;
        }
        if fresh {
            break;
        }
    }
    for _ in 0..FRESH_FRAME_TRIES {
        if first.1 >= opened || stop.get().is_some() {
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

fn millis_u64(length: Duration) -> u64 {
    length.as_millis().min(u128::from(u64::MAX)) as u64
}

fn record_file(
    capture: impl FnMut(Take) -> Result<Option<Timed>>,
    first: Timed,
    options: &RecordingOptions,
    stop: &Stop,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    let size = first.0.size();
    let (audio_rx, audio_error) = start_audio_tap(options);
    let want_audio = audio_rx.is_some();
    let (video, encoder_audio_error) = open_video(size, options, temp_path, want_audio)?;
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
    control: (&Stop, mpsc::SyncSender<Result<Instant>>, &Path),
) -> Result<FinishedRecording> {
    let (stop, ready, temp_path) = control;
    let size = first.0.size();
    let (audio_rx, audio_error, encoder_audio_error) = audio_setup;
    let (picture, started) = if options.filmed || options.event.is_some() {
        first
    } else {
        let opened = Instant::now();
        let (picture, captured) = acquire_first_frame(&mut capture, first, opened, stop)?;
        (picture, captured.max(opened))
    };
    let mut audio_track = AudioTrack::start(
        audio_rx,
        video.has_audio(),
        audio_error,
        encoder_audio_error,
        started,
    );
    let mut kept = VecDeque::new();
    let (picture, started) = match &options.event {
        None => (picture, started),
        Some(event) => {
            let _ = ready.send(Ok(started));
            kept = event.come((picture, started), stop, || {
                audio_track.idle();
                capture(Take::Early)
            })?;
            let first = kept.pop_front().context("Studio drew nothing")?;
            audio_track.begin(first.1);
            first
        }
    };
    let mut capture = move |take| match kept.pop_front() {
        Some(picture) => Ok(Some(picture)),
        None => capture(take),
    };
    let mut room = Vec::new();
    let mut jumps = Jumps::default();
    let mut jerks = Jerks::start();
    let planes = picture.planes(size, &mut room);
    video.add(planes, Duration::ZERO)?;
    jumps.see(planes, size, 0);
    jerks.see(planes, size, 0);
    let began = now_ms() as f64 / 1000.0 - started.elapsed().as_secs_f64();
    if let Some(event) = &options.event {
        event.begins(began);
    }
    let mut encoding = Duration::ZERO;
    let mut changes = Changes::default();
    changes.see(picture, Duration::ZERO);
    let _ = ready.send(Ok(started));
    let interval = Duration::from_secs_f64(1.0 / options.fps);
    let limit = Duration::from_secs_f64(options.max_seconds);
    let mut next_frame = started + interval;
    // A picture comes a little early or late; shown at even times, it moves
    // evenly. Of those that come at once after a pause, the film has as many
    // as it has time for.
    let shown = |step: u64| Duration::from_secs_f64(step as f64 / options.fps);
    let (mut last_step, mut last_at) = (0, Duration::ZERO);
    let mut spacing = Spacing::default();
    let mut frames = 1usize;
    let mut resized_frames = 0usize;
    let mut ended = None;
    let mut ended_early = None;
    let over = || match stop.get() {
        Some(stopped) => Some(stopped.saturating_duration_since(started).min(limit)),
        None => (started.elapsed() >= limit).then_some(limit),
    };
    loop {
        ended = ended.or_else(over);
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
                Err(_) if stop.get().is_some() => continue,
                Err(error) => {
                    ended = Some(started.elapsed());
                    ended_early = Some(format!("{error:#}"));
                    continue;
                }
            }
        };
        let Some((picture, at)) = taken else {
            if ended.is_some() {
                break;
            }
            continue;
        };
        let at = at.saturating_duration_since(started);
        // It may have been drawn after the end, which came meanwhile.
        ended = ended.or_else(over);
        if ended.is_some_and(|ended| at > ended) {
            break;
        }
        let step = (at.as_secs_f64() * options.fps).round() as u64;
        if step < last_step {
            // The film is ahead after a pause: it takes none until then.
            next_frame = started + shown(last_step);
            continue;
        }
        let step = step.max(last_step + 1);
        resized_frames += usize::from(picture.size() != size);
        let encode_started = Instant::now();
        let planes = picture.planes(size, &mut room);
        video.add(planes, shown(step))?;
        encoding += encode_started.elapsed();
        jumps.see(planes, size, step);
        jerks.see(planes, size, step);
        changes.see(picture, at);
        audio_track.poll(millis_u64(at), video.as_mut());
        spacing.see(
            at.saturating_sub(last_at),
            interval * (step - last_step) as u32,
            interval,
        );
        (last_step, last_at) = (step, at);
        frames += 1;
        next_frame += interval;
    }
    // Studio is free while the file is finished, which may take long.
    drop(capture);
    let duration = (ended.unwrap_or_else(|| started.elapsed())).max(shown(last_step + 1));
    let duration_ms = millis_u64(duration);
    // Windows holds up each bit of sound that is far ahead of the pictures.
    video.last(duration)?;
    let (audio, audio_error, heard) = audio_track.finish(duration_ms, video.as_mut());
    let encoder = video.name();
    video.end()?;
    let notes = Notes {
        server_time: options.ahead.map_or(0.0, |ahead| began + ahead),
        level: options.level,
        jumps: [jumps.end(), jerks.end()].concat(),
    };
    (notes.add_to(temp_path))
        .with_context(|| format!("Failed to write {}", temp_path.display()))?;
    publish_temp(temp_path, &options.output)?;
    Ok(FinishedRecording {
        frame_cap_warning: None,
        captured: Captured::default(),
        ended_early,
        width: size.0 as u32,
        height: size.1 as u32,
        frames,
        duration_ms,
        resized_frames,
        encode_ms: encoding.as_secs_f64() * 1000.0 / frames.saturating_sub(1).max(1) as f64,
        capture_ms: options.cost.mean_ms(),
        encoder,
        filmed: options.filmed,
        changes: changes.per_second(),
        uneven: spacing.uneven(),
        heard,
        audio,
        audio_error,
    })
}

fn record(
    shown: (input_inject::StudioWindow, Source),
    first: Timed,
    options: RecordingOptions,
    stop: Arc<Stop>,
    ready: mpsc::SyncSender<Result<Instant>>,
) -> Result<FinishedRecording> {
    let temp_path = temp_path_for(&options.output);
    let result = record_shown(shown, first, options, &stop, ready, &temp_path);
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

fn record_shown(
    (window, source): (input_inject::StudioWindow, Source),
    first: Timed,
    options: RecordingOptions,
    stop: &Stop,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    match source {
        Source::Film(film) => {
            let film = Arc::new(Mutex::new(*film));
            if options.audio {
                let (ready, sound) = mpsc::sync_channel(1);
                let _ = ready.send(Ok(Box::new(FilmSound {
                    film: Arc::clone(&film),
                    packets: Vec::new(),
                }) as Box<dyn AudioSource>));
                options.audio_tap.set(Some(sound));
            }
            let next = |take| {
                let drawn = film.lock_recover().next(take != Take::Held)?;
                let picture = |(pixels, at)| Ok((Picture::new(pixels, false)?, at));
                drawn.map(picture).transpose()
            };
            record_file(next, first, &options, stop, ready, temp_path)
        }
        Source::Tap(mut tap) => {
            let mut begun = false;
            let mut told = (0, Duration::ZERO);
            let tell = &mut told;
            let next = move |take| {
                if take == Take::Next && !std::mem::replace(&mut begun, true) {
                    tap.begin();
                }
                let limit = Duration::from_millis(if take == Take::Held { 0 } else { 100 });
                let drawn = tap.next(&window, limit);
                *tell = (tap.lost(), tap.still());
                Ok(drawn?.map(|(picture, at)| (Picture::Drawn(picture), at)))
            };
            let mut finished = record_file(next, first, &options, stop, ready, temp_path)?;
            (finished.captured.lost, finished.captured.hidden) = told;
            finished.captured.refusal = Some("Studio drew none".into());
            Ok(finished)
        }
        Source::Window(why) => {
            let interval = Duration::from_secs_f64(1.0 / options.fps);
            let cost = Arc::clone(&options.cost);
            let last = first.0.clone();
            let mut finished = record_pipelined(
                |frames, done| stream_frames(&window, last, frames, (stop, done), interval, &cost),
                first.0,
                &options,
                stop,
                ready,
                temp_path,
            )?;
            finished.captured.fallback.get_or_insert(why);
            Ok(finished)
        }
    }
}

fn first_picture(
    window: &input_inject::StudioWindow,
    film: Option<Film>,
    fps: f64,
    asked: Option<(u32, u32)>,
    drawn_size: &(dyn Fn() -> Option<(i32, i32)> + Sync),
) -> Result<(Source, Timed)> {
    const LIMIT: Duration = Duration::from_secs(2);
    // One of Studio's pixels may be two of the screen.
    let fits = |width: usize, height: usize| {
        asked.is_none_or(|(wide, high)| {
            width.abs_diff(wide as usize) <= 2 && height.abs_diff(high as usize) <= 2
        })
    };
    let refuse = |why: String| match asked {
        Some((width, height)) => Err(anyhow!(
            "{width}x{height} takes the pictures the engine draws, and that did not work here: {why}. Without --size the recording has the size of the window"
        )),
        None => Ok(why),
    };
    if let Some(mut film) = film {
        let (pixels, at) = film.newest()?;
        if !fits(pixels.0 as usize, pixels.1 as usize) {
            refuse(format!("Studio drew {}x{}", pixels.0, pixels.1))?;
        }
        return Ok((
            Source::Film(Box::new(film)),
            (Picture::new(pixels, false)?, at),
        ));
    }
    let tapped = Tap::start(window, fps, LIMIT).and_then(|(mut tap, mut first)| {
        let since = Instant::now();
        while !fits(first.0.width, first.0.height) {
            let (width, height) = (first.0.width, first.0.height);
            ensure!(since.elapsed() < LIMIT, "Studio drew {width}x{height}");
            first = tap.next(window, LIMIT)?.unwrap_or(first);
        }
        Ok((tap, first))
    });
    match tapped {
        Ok((tap, (first, at))) => Ok((Source::Tap(Box::new(tap)), (Picture::Drawn(first), at))),
        Err(why) => {
            let why = refuse(format!("{why:#}"))?;
            let copied = input_inject::capture_window_rgba(window, drawn_size, false);
            let mut pixels = copied.with_context(|| format!("Studio gave no pictures ({why})"))?;
            input_inject::swap_red_and_blue(&mut pixels.2);
            let first = (Picture::new(pixels, true)?, Instant::now());
            Ok((Source::Window(why), first))
        }
    }
}

/// Encodes on this thread the frames `produce` captures on another, so a
/// slow capture and a slow encoder overlap.
fn record_pipelined(
    produce: impl FnOnce(mpsc::SyncSender<Result<Timed>>, &AtomicBool) -> Captured + Send,
    first: Picture,
    options: &RecordingOptions,
    stop: &Stop,
    ready: mpsc::SyncSender<Result<Instant>>,
    temp_path: &Path,
) -> Result<FinishedRecording> {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(queue_depth(&first));
        let producer = scope.spawn(|| produce(sender, &done));
        let result = record_file(
            |take| match take {
                Take::Held => receiver.try_recv().ok().transpose(),
                _ => receiver.recv().context("Capture worker stopped")?.map(Some),
            },
            (first, Instant::now()),
            options,
            stop,
            ready,
            temp_path,
        );
        done.store(true, Ordering::Relaxed);
        drop(receiver);
        let captured = producer.join();
        let captured = captured.map_err(|_| anyhow!("Capture worker panicked"))?;
        result.map(|finished| FinishedRecording {
            captured,
            ..finished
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
    fn due(&mut self, frame: &input_inject::Pixels, now: Instant) -> bool {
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

    /// Whether a frame shows what the window shows: `shown` is the window's
    /// own rendering taken after it, `again` the next frame. A
    /// moving picture differs from `shown`, but then differs from `again` as
    /// much; a frozen or blank one differs from `shown` alone. A picture of
    /// one color is held to the window's exactly, since a capture that
    /// painted nothing is one too. Each agreement on a picture that stands
    /// still doubles the wait for the next comparison.
    fn agrees(&mut self, [frame, shown, again]: [&input_inject::Pixels; 3], now: Instant) -> bool {
        self.checked = Some(now);
        self.still_since = None;
        let blank = difference(frame, &(frame.0, frame.1, first_pixel(frame)), 0) == 0.0;
        let tolerance = if blank { 4 } else { 32 };
        let apart = difference(frame, shown, tolerance);
        let agreed = apart < 0.02 || difference(frame, again, tolerance) * 2.0 > apart;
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
fn first_pixel(frame: &input_inject::Pixels) -> Vec<u8> {
    let pixel = frame.2.get(..4).unwrap_or(&[0; 4]);
    pixel.repeat(frame.0 as usize * frame.1 as usize)
}

/// A hash of every fourth row of a frame.
#[cfg(windows)]
fn sampled_rows(frame: &input_inject::Pixels) -> u64 {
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
/// differ by more than `tolerance` in a channel. Frames of different sizes
/// differ everywhere.
#[cfg(windows)]
fn difference(frame: &input_inject::Pixels, other: &input_inject::Pixels, tolerance: u8) -> f64 {
    let (width, height) = (frame.0.min(other.0) as usize, frame.1.min(other.1) as usize);
    if width == 0 || height == 0 || frame.0.abs_diff(other.0) > 1 || frame.1.abs_diff(other.1) > 1 {
        return 1.0;
    }
    let (columns, rows) = (width.min(64), height.min(36));
    let pixel = |of: &input_inject::Pixels, x: usize, y: usize| -> Option<[u8; 3]> {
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
                .is_some_and(|(a, b)| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= tolerance));
            if !alike {
                apart += 1;
            }
        }
    }
    apart as f64 / (columns * rows) as f64
}

/// The next frame, in the window's own rendering once the quick one has shown
/// what the window does not.
#[cfg(windows)]
fn fresh_frame(
    capture: &mut input_inject::Capture,
    freshness: &mut Freshness,
    fallback: &mut Option<String>,
) -> Result<Option<input_inject::Pixels>> {
    if fallback.is_some() {
        return capture.rendered();
    }
    let Some(mut frame) = capture.next()? else {
        return Ok(None);
    };
    if !freshness.due(&frame, Instant::now()) {
        return Ok(Some(frame));
    }
    for _ in 0..2 {
        let (Some(shown), Some(again)) = (capture.rendered()?, capture.next()?) else {
            return Ok(Some(frame));
        };
        if freshness.agrees([&frame, &shown, &again], Instant::now()) {
            return Ok(Some(again));
        }
        frame = again;
    }
    *fallback = Some("The fast capture returned a picture the window does not show".into());
    capture.rendered()
}

/// Hands the recording a picture of the view at each `interval`: the last one
/// again while there is none, for as long as Studio runs.
fn stream_frames(
    window: &input_inject::StudioWindow,
    mut last: Picture,
    sender: mpsc::SyncSender<Result<Timed>>,
    (stop, done): (&Stop, &AtomicBool),
    interval: Duration,
    cost: &CaptureCost,
) -> Captured {
    let ended = || stop.get().is_some() || done.load(Ordering::Relaxed);
    let mut captured = Captured::default();
    let mut capture = match input_inject::Capture::new(window) {
        Ok(capture) => capture,
        Err(error) => {
            let _ = sender.send(Err(error));
            return captured;
        }
    };
    #[cfg(windows)]
    let (mut freshness, mut refused) = (Freshness::new(), 0);
    let mut next = Instant::now();
    let mut handed = next;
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
        next = (next + interval).max(Instant::now().checked_sub(interval).unwrap_or(next));
        let started = Instant::now();
        #[cfg(windows)]
        let moments = {
            let taken = fresh_frame(&mut capture, &mut freshness, &mut captured.fallback);
            [(Instant::now(), taken)]
        };
        #[cfg(not(windows))]
        let moments = capture.next();
        if moments
            .iter()
            .any(|(_, taken)| matches!(taken, Ok(Some(_))))
        {
            cost.add(started);
        }
        for (now, taken) in moments {
            let since = now - std::mem::replace(&mut handed, now);
            let taken =
                taken.and_then(|taken| taken.map(|pixels| Picture::new(pixels, true)).transpose());
            match taken {
                Ok(Some(picture)) => {
                    last = picture;
                    #[cfg(windows)]
                    {
                        refused = 0;
                    }
                }
                Err(error) if !capture.runs() => {
                    let _ = sender.send(Err(error));
                    return captured;
                }
                none => {
                    captured.hidden += since;
                    if let Err(error) = none {
                        let error = format!("{error:#}");
                        #[cfg(windows)]
                        {
                            refused += 1;
                            if refused == 5 {
                                captured.fallback.get_or_insert_with(|| error.clone());
                            }
                        }
                        captured.refusal = Some(error);
                    }
                }
            }
            if sender.send(Ok((last.clone(), now))).is_err() {
                return captured;
            }
        }
    }
    captured
}

#[test]
fn a_recording_goes_into_an_mp4_only() {
    let told = |name: &str| {
        validate_recording_output_path(Path::new(name)).map_err(|error| error.to_string())
    };
    assert!(told("a.mp4").is_ok() && told("clips/a.MP4").is_ok());
    assert!(
        told("a.PNG")
            .unwrap_err()
            .ends_with("use `rbx sc` for screenshots)")
    );
    for other in ["a", "a.mov"] {
        assert!(told(other).unwrap_err().ends_with("expected a .mp4 path"));
    }
}

#[test]
fn a_recording_that_cannot_be_is_refused_before_it_waits_for_anything() {
    let bridge = crate::studio::bridge::routing_tests::fixture();
    for (asked, why) in [
        (
            json!({"studio": true, "client": true}),
            "studio cannot be combined with client or player",
        ),
        (
            json!({"studio": true, "player": "1"}),
            "studio cannot be combined with client or player",
        ),
        (json!({"fps": 61}), "a number from 1 through 60"),
        (json!({"fps": 0}), "a number from 1 through 60"),
        (
            json!({"when": "true", "timeout": 241}),
            "--timeout takes up to 240 seconds",
        ),
        (json!({"maxSeconds": 0.5}), "a number from 1 through 3600"),
        (json!({"maxSeconds": 3601}), "a number from 1 through 3600"),
        (json!({"quality": 101}), "a number from 0 through 100"),
        (
            json!({"size": "5000x1000"}),
            "--size goes up to 4096 pixels",
        ),
    ] {
        let told = start(&asked, &bridge, Path::new("."), 0.0).unwrap_err();
        assert!(told.to_string().contains(why), "{asked}: {told:#}");
    }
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
    let waits = match request.when {
        Some(_) => request.timeout.unwrap_or(120.0),
        None => 0.0,
    };
    ensure!(
        (0.0..=240.0).contains(&waits),
        "--timeout takes up to 240 seconds; `rbx wait EXPR` waits longer, before `rbx rs --when`"
    );
    let own = if request.when.is_some() { 10.0 } else { 60.0 };
    let max_seconds = request.max_seconds.unwrap_or(own);
    ensure!(
        (1.0..=LONGEST).contains(&max_seconds),
        "Invalid record-start maxSeconds; expected a number from 1 through {LONGEST}"
    );
    let event = request.when.map(Event::new).transpose()?;
    if !request.quality.is_finite() || !(0.0..=100.0).contains(&request.quality) {
        bail!("Invalid record-start quality; expected a number from 0 through 100");
    }
    let size = request.size.as_deref().map(super::device::resolution);
    let size = size.transpose()?;
    if size.is_some_and(|(width, height)| width.max(height) > LARGEST) {
        bail!("--size goes up to {LARGEST} pixels a side, which is more than 4K (3840x2160) needs");
    }
    let windowless = super::is_windowless(bridge);
    let turn = turn(root);
    let _turn = turn.lock_recover();
    let player = request.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, wait_seconds)?;
    }
    let simulated =
        || studio_capture_status(bridge).is_some_and(|status| status["simulating"] == true);
    let client_ready =
        bridge.channel_count_for_target(BridgeTarget::Client) >= bridge.expected_channel_count();
    let pid_of = |target| bridge.studio_pid_for_selector(target, None).ok();
    let in_studio = client_ready && pid_of(BridgeTarget::Client) == pid_of(BridgeTarget::Edit);
    let use_studio = request.studio
        || (player.is_none() && !request.client && (!client_ready || in_studio && simulated()));
    let probe_target = if in_studio {
        BridgeTarget::Client
    } else {
        BridgeTarget::Edit
    };
    let (view_target, target) = match use_studio {
        true => (probe_target, "studio"),
        false => (BridgeTarget::Client, "play-client"),
    };
    let shows = match use_studio {
        true => BridgeTarget::Edit,
        false => BridgeTarget::Client,
    };
    let pid = bridge.studio_pid_for_selector(shows, player)?;
    let refused = (!windowless)
        .then(|| match cfg!(target_os = "macos") {
            true => probes::run(pid, "", NativeOperation::Recording).map(drop),
            false => input_inject::preflight_capture_access(),
        })
        .and_then(Result::err);
    // Longer than the recording, which ends by itself without a word.
    let watched = |size| {
        Some(Watched {
            seconds: waits + max_seconds + 5.,
            motion: true,
            sounds: view_target == BridgeTarget::Client,
            size,
        })
    };
    let id = automation_token("recording");
    if let Some(refused) = refused {
        if event.is_some() || use_studio && request.view.look_at.is_none() && !simulated() {
            bail!(
                "{refused}, so nothing was recorded. Take pictures instead: `rbx sc A.png`, or `rbx inp click PATH shot A.png` after an action"
            );
        }
        let recording = ActiveRecording {
            id: id.clone(),
            root: root.to_path_buf(),
            output: PathBuf::new(),
            target,
            window: String::new(),
            pid: None,
            fps: request.fps,
            started_unix_ms: now_ms(),
            max_seconds,
            event: None,
            stop: Arc::default(),
            worker: None,
            view: View::take(bridge, view_target, player, &request.view, watched(None))?,
            plays: None,
            client: None,
            said: None,
        };
        ACTIVE.lock_recover().push(recording);
        return Ok(json!({
            "recordingId": id,
            "target": target,
            "maxSeconds": max_seconds,
            "note": format!("{refused}, so there is no video; `rbx re` tells what is wrong with the motion and the sounds"),
        }));
    }
    let left = left_over(pid, bridge)?;
    let left = left.map(|mut left| {
        let _ = left.stop.set(Instant::now());
        let _ = left.judge(bridge, 0);
        let film = left.worker.take().map(JoinHandle::join);
        let place = match film {
            Some(Ok(Ok(_))) => format!("is in {}", left.output.display()),
            Some(Ok(Err(error))) => format!("has no film: {error:#}"),
            _ => "has no film".to_string(),
        };
        format!(
            "The recording {} from before, which nobody ended, {place}",
            left.id
        )
    });
    // Meanwhile the view gets ready.
    #[cfg(not(target_os = "macos"))]
    let session = Cell::new(Some(open_session()));
    // Studio takes longer to lift its cap than Renium to find the view.
    let held = request.fps > BACKGROUND_FPS && !windowless;
    let lift = held.then(|| thread::spawn(move || crate::studio::fps::lift(pid)));
    let window = capture_window(bridge, use_studio, view_target, player)?;
    let window = match size {
        Some(size) => window.drawn_in(size),
        None => window,
    };
    let output = match request.output {
        Some(output) => root.join(output),
        None => captures::new_file("video", "mp4")?,
    };
    validate_recording_output_path(&output)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let audio_pid = (window.pid().ok()).filter(|_| cfg!(not(target_os = "macos")));
    let audio_tap = audio_pid.filter(|_| request.audio).map(spawn_audio_tap);
    let lift = lift.map(|lift| lift.join().unwrap_or_else(|_| bail!("Lifting it panicked")));
    let (lift, warning) = match lift.transpose() {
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
    let drawn = (size.filter(|_| !windowless))
        .map(|size| window.in_view(size))
        .transpose()?;
    let mut view = View::take(bridge, view_target, player, &request.view, watched(drawn))?;
    let level = view.as_ref().and_then(|view| view.level);
    let judged = request.play && request.view.play.is_empty();
    let faults = (view.as_ref().filter(|_| judged)).and_then(|view| view.faults(bridge));
    let give_back = |view: &mut Option<View>| {
        if let Some(view) = view.take() {
            let _ = view.give_back(bridge, None);
        }
    };
    let film = window.film(request.fps, waits + max_seconds, request.audio);
    let (source, first) = first_picture(&window, film, request.fps, size, &|| {
        drawn_viewport_size(bridge, view_target, player)
    })
    .inspect_err(|_| give_back(&mut view))?;
    let window_label = window.label.clone();
    let stop = Arc::<Stop>::default();
    let thread_stop = Arc::clone(&stop);
    let recording_options = RecordingOptions {
        system_encoder: true,
        #[cfg(not(target_os = "macos"))]
        session,
        filmed: matches!(source, Source::Film(_)),
        cost: Arc::default(),
        output: output.clone(),
        fps: request.fps,
        max_seconds,
        quality: request.quality,
        audio: request.audio,
        audio_pid,
        audio_tap: Cell::new(audio_tap.map(attached)),
        ahead: view.as_ref().and_then(|view| view.ahead),
        level,
        event: event.clone(),
    };
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let _heard = heard;
        let outcome = record(
            (window, source),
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
    if let Some(event) = &event {
        let of = json!({ "player": player, "client": request.client });
        event.watch(root.to_path_buf(), of, waits);
    }
    let mut said = view.as_ref().map(|view| view.said.clone());
    let played = view
        .as_ref()
        .filter(|_| request.play)
        .map(|view| view.play(bridge));
    let runtime = (view_target == BridgeTarget::Client)
        .then(|| bridge.play_runtime_for_selector(view_target, player))
        .flatten();
    ACTIVE.lock_recover().push(ActiveRecording {
        id: id.clone(),
        root: root.to_path_buf(),
        output: output.clone(),
        target,
        window: window_label,
        pid: Some(pid),
        fps: request.fps,
        started_unix_ms,
        max_seconds,
        event: event.clone(),
        stop,
        worker: Some(worker),
        view,
        plays: runtime.clone().filter(|_| !use_studio),
        client: (runtime.filter(|_| !request.view.no_ui))
            .map(|runtime| (runtime, player.map(str::to_string))),
        said: None,
    });
    let mut result = json!({
        "recordingId": id,
        "startedUnixMs": started_unix_ms,
        "path": output.display().to_string(),
        "target": target,
        "fps": request.fps,
        "maxSeconds": max_seconds,
        "mimeType": "video/mp4",
        "client": view_target == BridgeTarget::Client,
        "level": level.map(level_said),
    });
    let begins = event.map(|_| {
        result["startedUnixMs"].take();
        format!(
            "It begins when that holds, within {waits} s. `rbx re` waits for it and the {max_seconds} s after it"
        )
    });
    let notes = begins.into_iter().chain(left).collect::<Vec<_>>();
    if !notes.is_empty() {
        result["note"] = json!(notes.join(". "));
    }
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

/// Ends the recording with this id, or without one that of the project `root`.
pub(crate) fn end(parameters: &Value, bridge: &BridgeServer, root: &Path) -> Result<Value> {
    let request: EndRequest =
        serde_json::from_value(parameters.clone()).context("Invalid record-end payload")?;
    let mut active = {
        let turn = turn(root);
        let _turn = turn.lock_recover();
        let mut slot = ACTIVE.lock_recover();
        let ids = |of: &dyn Fn(&ActiveRecording) -> bool| {
            let ids = slot.iter().filter(|recording| of(recording));
            ids.map(|recording| recording.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let own = |recording: &ActiveRecording| recording.root == root;
        let index = match request.recording_id.as_deref() {
            _ if slot.is_empty() => bail!(
                "no recording is active. `rbx rs` starts one, also where the last one was never ended"
            ),
            Some(requested) => (slot.iter().position(|recording| recording.id == requested))
                .with_context(|| {
                    format!(
                        "Recording conflict: {} is active, not {requested}",
                        ids(&|_| true)
                    )
                })?,
            None => match slot.iter().filter(|recording| own(recording)).count() {
                0 => bail!(
                    "Recording conflict: no recording of this project is active, only {} of others; pass the recording id",
                    ids(&|_| true)
                ),
                1 => slot.iter().position(own).unwrap_or_default(),
                _ => bail!(
                    "Recording conflict: several recordings are active ({}); pass the recording id",
                    ids(&own)
                ),
            },
        };
        slot.remove(index)
    };
    match (&active.event, &active.worker) {
        (Some(_), Some(worker)) => {
            while !worker.is_finished() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        _ => {
            let _ = active.stop.set(Instant::now());
        }
    }
    let screen = (active.client.as_ref())
        .filter(|(runtime, _)| bridge.is_connected(runtime))
        .map(|(_, player)| {
            let look = json!({ "ui": true });
            let seen = looks::ask(bridge, BridgeTarget::Client, player.as_deref(), look);
            looks::lines(&seen, None)
        });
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
        if let Some(wrong) = looks::told(bridge, wrong, Some(looks::MOST_LINES)) {
            result["looksWrong"] = json!(wrong);
        }
    }
    let screen = screen.and_then(|screen| looks::told(bridge, screen, None));
    for line in screen.into_iter().flatten() {
        match result["looksWrong"].as_array_mut() {
            Some(lines) => lines.push(json!(line)),
            None => result["looksWrong"] = json!([line]),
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
        let encode_slow = !finished.filmed && holds_up(encode_ms, achieved_fps);
        let capture_slow = holds_up(capture_ms, achieved_fps);
        if encode_slow {
            result["encodeMs"] = json!(tenths(encode_ms));
        }
        if capture_slow {
            result["captureMs"] = json!(tenths(capture_ms));
        }
        result["note"] = json!(if encode_slow {
            slow("encoding", encode_ms)
        } else if capture_slow {
            slow("capturing", capture_ms)
        } else if finished.filmed {
            format!(
                "{held}: Studio drew no more, as it does where no graphics card draws or the view holds a lot; ask for fewer with --fps"
            )
        } else {
            format!(
                "{held}: the window rendered fewer. A minimized window draws nothing and a fully covered one may draw less: keep it open, behind your other windows if you like, and record again"
            )
        });
    } else if let Some(changes) = (finished.changes).filter(|of| *of < active.fps * 0.75) {
        let changes = tenths(changes);
        result["picturesPerSecond"] = json!(changes);
        result["note"] = json!(format!(
            "The picture changed {changes} times a second while it moved, so the recording repeats pictures: Studio drew no more, or what moved changes no more often."
        ));
    }
    if let Some([least, most]) = finished.uneven.map(|of| of.map(tenths)) {
        result["uneven"] = json!(format!(
            "The pictures are {least} to {most} ms of the game apart, and the film shows one each {} ms: what moves evenly in the game does not look so here. Studio could not draw in step with the film, where a smaller --size or --fps 30 helps, or someone was at that window, whose game goes at its own rate",
            tenths(1000.0 / active.fps)
        ));
    }
    if let Some(reason) = finished.ended_early {
        result["endedEarly"] = json!(format!(
            "The recording ended after {} s: {reason}",
            finished.duration_ms as f64 / 1000.0
        ));
        return result;
    }
    if let Some(reason) = finished.captured.fallback {
        result["captureFallback"] = json!(reason);
    }
    if finished.captured.lost > 0 {
        result["lostPictures"] = json!(finished.captured.lost);
    }
    let hidden = finished.captured.hidden.as_secs_f64();
    if hidden >= 1. {
        let reason = finished.captured.refusal;
        let reason = reason
            .as_deref()
            .unwrap_or("another tab or a panel covered the 3D view, or it moved");
        result["viewHidden"] = json!(format!(
            "For {} s the recording holds the picture before that: {reason}",
            tenths(hidden)
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    fn picture(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 4]) -> Picture {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&color(x, y));
            }
        }
        Picture::new((width, height, pixels), true).unwrap()
    }

    fn written(options: &RecordingOptions, path: &Path, sound: bool) -> Result<Written> {
        let size = (64, 32);
        Written::new(Box::new(Software::new(size, options)?), size, path, sound)
    }

    fn options(output: &Path) -> RecordingOptions {
        RecordingOptions {
            system_encoder: false,
            #[cfg(not(target_os = "macos"))]
            session: Cell::default(),
            filmed: false,
            cost: Arc::default(),
            output: output.to_path_buf(),
            fps: 60.0,
            max_seconds: 60.0,
            quality: 80.0,
            audio: false,
            audio_pid: None,
            audio_tap: Cell::new(None),
            ahead: None,
            level: None,
            event: None,
        }
    }

    struct Pipelined {
        root: PathBuf,
        stop: Stop,
    }

    impl Pipelined {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(automation_token(name));
            fs::create_dir_all(&root).unwrap();
            Self {
                root,
                stop: Stop::new(),
            }
        }

        fn record(
            &self,
            produce: impl FnOnce(mpsc::SyncSender<Result<Timed>>, &AtomicBool) -> Captured + Send,
        ) -> Result<FinishedRecording> {
            let options = options(&self.root.join("clip.mp4"));
            let (ready, _ready) = mpsc::sync_channel(1);
            let temp = temp_path_for(&options.output);
            let first = picture(64, 32, |_, _| [9, 9, 9, 255]);
            record_pipelined(produce, first, &options, &self.stop, ready, &temp)
        }
    }

    impl Drop for Pipelined {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_recording_is_made_as_the_guide_says_when_nothing_is_asked() {
        let asked: StartRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!((asked.fps, asked.quality, asked.audio), (60.0, 80.0, true));
        assert!(!asked.studio && !asked.client && !asked.play && asked.when.is_none());

        let cost = CaptureCost::default();
        assert_eq!(cost.mean_ms(), None);
        for ago in [10, 30] {
            cost.add(Instant::now() - Duration::from_millis(ago));
        }
        let mean = cost.mean_ms().unwrap();
        assert!((20.0..200.0).contains(&mean), "{mean}");
    }

    #[cfg(windows)]
    #[test]
    fn a_capture_that_stands_still_or_is_blank_is_told_from_the_window() {
        let scene = |moved: u32| {
            let pixel = |at: u32| {
                let bright = match (at % 128 + moved) / 16 % 2 {
                    0 => 20,
                    _ => 200,
                };
                [bright, bright, bright, 255]
            };
            (128, 72, (0..128 * 72).flat_map(pixel).collect::<Vec<_>>())
        };
        let (still, moved, black) = (scene(0), scene(16), (128, 72, vec![0; 128 * 72 * 4]));
        let begun = Instant::now();
        let after = |ms| begun + Duration::from_millis(ms);

        let mut freshness = Freshness::new();
        assert!(freshness.due(&still, begun), "the first one");
        assert!(freshness.agrees([&still, &still, &still], begun));
        assert!(!freshness.due(&still, after(3000)), "it just stands still");
        assert!(!freshness.due(&still, after(3900)), "it was right once");
        assert!(freshness.due(&still, after(4100)));
        assert!(freshness.agrees([&still, &still, &still], after(4100)));
        assert!(!freshness.due(&still, after(5000)) && !freshness.due(&still, after(12_000)));
        assert!(freshness.due(&still, after(12_200)), "ever less often");
        assert!(!freshness.due(&moved, after(12_300)), "it moves");
        assert!(freshness.due(&moved, after(12_900)), "and stands again");

        let mut agrees = |pictures| freshness.agrees(pictures, begun);
        assert!(!agrees([&still, &moved, &still]), "a frozen picture");
        assert!(!agrees([&black, &still, &black]), "a blank one");
        assert!(agrees([&black, &black, &black]), "a window that is black");
        assert!(agrees([&still, &moved, &moved]), "a view that moves");
        let small = (64, 72, vec![0; 64 * 72 * 4]);
        assert!(!agrees([&still, &small, &still]), "another size");
        let narrow = (126, 72, vec![0; 126 * 72 * 4]);
        let low = (128, 70, vec![0; 128 * 70 * 4]);
        assert!(!agrees([&black, &narrow, &black]) && !agrees([&black, &low, &black]));
        let dark = (128, 72, vec![10; 128 * 72 * 4]);
        assert!(
            !agrees([&black, &dark, &black]),
            "a dark window is not black"
        );
        let mut dimmed = still.clone();
        dimmed.2.iter_mut().for_each(|channel| *channel -= 10);
        assert!(agrees([&still, &dimmed, &still]), "almost the same colors");
    }

    #[cfg(windows)]
    #[test]
    fn a_capture_is_compared_again_soon_after_its_picture_changed() {
        let plain = |shade| (64, 36, vec![shade; 64 * 36 * 4]);
        let mut striped = plain(200);
        striped.2[..64 * 18 * 4].fill(20);
        let (black, white) = (plain(0), plain(255));
        let begun = Instant::now();
        let after = |ms| begun + Duration::from_millis(ms);

        let mut freshness = Freshness::new();
        assert!(freshness.due(&striped, begun));
        for at in [0, 5000] {
            assert!(freshness.agrees([&striped; 3], after(at)));
        }
        assert!(!freshness.due(&striped, after(20_000)));
        assert!(freshness.due(&striped, after(20_500)), "still for a moment");
        assert!(freshness.agrees([&striped; 3], after(20_500)));
        assert!(!freshness.due(&white, after(22_400)), "it changed");
        assert!(!freshness.due(&white, after(22_800)), "only just");
        assert!(
            freshness.due(&white, after(22_900)),
            "no long wait any more"
        );
        assert!(freshness.agrees([&white; 3], after(22_900)));
        assert!(
            !freshness.due(&white, after(25_000)),
            "a look ends the wait"
        );

        let mut freshness = Freshness::new();
        assert!(freshness.due(&black, begun) && freshness.agrees([&black; 3], begun));
        assert!(!freshness.due(&black, after(1000)) && !freshness.due(&black, after(1900)));
        assert!(freshness.due(&black, after(2000)), "one color is no proof");
    }

    #[test]
    fn a_recording_waits_a_moment_for_its_sound_and_says_why_it_has_none() {
        let mut options = options(Path::new("clip.mp4"));
        assert!(matches!(start_audio_tap(&options), (None, None)));
        options.audio = true;
        let (tap, why) = start_audio_tap(&options);
        assert!(tap.is_none() && why.is_some());

        let (ready, tap) = mpsc::sync_channel(1);
        options.audio_tap.set(Some(tap));
        let later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            let source = Box::new(SyntheticToneSource::new()) as Box<dyn AudioSource>;
            ready.send(Ok(source)).unwrap();
        });
        let tap = attached(start_audio_tap(&options).0.unwrap());
        assert!(matches!(tap.try_recv(), Ok(Ok(_))), "it is there at once");
        later.join().unwrap();

        let (gone, tap) = mpsc::sync_channel(1);
        drop(gone);
        let mut track = AudioTrack::start(Some(tap), true, None, None, Instant::now());
        track.idle();
        track.begin(Instant::now());
        assert!(track.recorder.is_some());
        let unheard = AudioTrack::start(None, false, None, Some("no AAC".into()), Instant::now());
        assert_eq!(unheard.error.as_deref(), Some("no AAC"));
    }

    #[test]
    fn a_pipelined_recording_ends_with_its_capture_thread_when_it_is_stopped() {
        let run = Pipelined::new("recording-pipelined-stop");
        let finished = run
            .record(|frames, done| {
                let mut sent = 0;
                while !done.load(Ordering::Relaxed) {
                    let frame = picture(64, 32, |x, _| [x as u8, 0, 0, 255]);
                    // One more than the queue holds goes out only once the recording has
                    // begun, however busy the computer is.
                    let begun = queue_depth(&frame) + 1;
                    if sent >= begun {
                        thread::sleep(Duration::from_millis(20));
                    }
                    if sent == begun + 4 {
                        run.stop.set(Instant::now()).unwrap();
                    }
                    sent += 1;
                    if frames.send(Ok((frame, Instant::now()))).is_err() {
                        break;
                    }
                }
                Captured {
                    fallback: Some("slower".into()),
                    ..Default::default()
                }
            })
            .unwrap();
        assert_eq!(finished.captured.fallback.as_deref(), Some("slower"));
        assert!(finished.frames >= 2);
        assert_eq!((finished.width, finished.height), (64, 32));
        assert!(run.root.join("clip.mp4").is_file());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_graphics_card_that_never_answers_does_not_hold_a_recording_up() {
        let folder = crate::tests::support::temp_dir("recording-card-hangs");
        let output = folder.join("clip.mp4");
        let (_never, session) = mpsc::channel();
        let options = RecordingOptions {
            system_encoder: true,
            session: Cell::new(Some(session)),
            ..options(&output)
        };
        assert!(open_video((64, 32), &options, &output, false).is_ok());
    }

    #[test]
    fn a_recording_whose_window_goes_away_keeps_what_it_has() {
        let run = Pipelined::new("recording-window-gone");
        let finished = run
            .record(|frames, _| {
                for shade in 0..4 {
                    let frame = picture(64, 32, |x, _| [x as u8, shade, 0, 255]);
                    let _ = frames.send(Ok((frame, Instant::now())));
                    thread::sleep(Duration::from_millis(20));
                }
                let _ = frames.send(Err(anyhow!("the window is gone")));
                Captured::default()
            })
            .unwrap();
        assert!(finished.frames >= 2);
        assert_eq!(finished.ended_early.as_deref(), Some("the window is gone"));
        assert!(run.root.join("clip.mp4").is_file());
    }

    use super::*;

    #[test]
    fn only_a_step_that_is_always_busy_holds_a_recording_up() {
        for (step_ms, frame_ms, busy) in [
            (17.5, 433.3, false),
            (19.1, 266.7, false),
            (10.0, 16.7, false),
            (20.0, 22.2, true),
            (38.0, 40.0, true),
        ] {
            assert_eq!(holds_up(step_ms, 1000.0 / frame_ms), busy, "{step_ms}");
        }
    }

    #[test]
    fn a_film_ends_with_its_play_and_is_in_no_ones_way() {
        const PID: u32 = 4_000_000_001;
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let film = |plays: Option<&str>| {
            let stop = Arc::<Stop>::default();
            let until = Arc::clone(&stop);
            let worker = thread::spawn(move || {
                while until.get().is_none() {
                    thread::sleep(Duration::from_millis(1));
                }
                bail!("no picture")
            });
            ACTIVE.lock_recover().push(ActiveRecording {
                id: format!("film of {plays:?}"),
                root: PathBuf::from("a project of its own"),
                output: PathBuf::from("out.mp4"),
                target: "play-client",
                window: String::new(),
                pid: Some(PID),
                fps: 60.0,
                started_unix_ms: 0,
                max_seconds: 10.0,
                event: None,
                stop: Arc::clone(&stop),
                worker: Some(worker),
                view: None,
                plays: plays.map(str::to_string),
                client: None,
                said: None,
            });
            stop
        };
        let stop = film(None);
        let refused = left_over(PID, &bridge).err().unwrap().to_string();
        assert!(refused.contains("is still active"), "{refused}");
        judge_ending(&bridge, &[json!({ "runtimeId": "another" })]);
        assert!(stop.get().is_none());
        stop.set(Instant::now()).unwrap();
        ACTIVE
            .lock_recover()
            .retain(|active| active.pid != Some(PID));

        let stop = film(Some("gone"));
        assert_eq!(
            left_over(PID, &bridge).unwrap().unwrap().id,
            "film of Some(\"gone\")"
        );
        stop.set(Instant::now()).unwrap();

        let stop = film(Some("ends"));
        judge_ending(&bridge, &[json!({ "runtimeId": "ends" })]);
        assert!(stop.get().is_some());
        ACTIVE
            .lock_recover()
            .retain(|active| active.pid != Some(PID));
    }

    #[test]
    fn few_pictures_without_a_window_are_not_blamed_on_a_quick_encoder() {
        let active = ActiveRecording {
            id: "rec-1".into(),
            root: PathBuf::from("."),
            output: PathBuf::from("out.mp4"),
            target: "play-client",
            window: "headless".into(),
            pid: None,
            fps: 60.0,
            started_unix_ms: 0,
            max_seconds: 10.0,
            event: None,
            stop: Arc::default(),
            worker: None,
            view: None,
            plays: None,
            client: None,
            said: None,
        };
        let finished = FinishedRecording {
            frame_cap_warning: None,
            captured: Captured::default(),
            ended_early: None,
            width: 1280,
            height: 720,
            frames: 12,
            duration_ms: 5200,
            resized_frames: 0,
            encode_ms: 17.5,
            capture_ms: None,
            encoder: "openh264",
            filmed: true,
            changes: None,
            uneven: None,
            audio: false,
            heard: None,
            audio_error: None,
        };
        let result = video(&active, finished);
        let note = result["note"].as_str().unwrap_or_default();
        assert!(note.contains("Studio drew no more"), "{result}");
        assert!(!note.contains("smaller window"), "{result}");
        assert!(result.get("encodeMs").is_none(), "{result}");
    }

    /// Gives its pictures in the order they refer to each other.
    struct Reordered {
        inner: Software,
        coded: Vec<Coded>,
    }

    const ORDER: [usize; 9] = [0, 4, 2, 1, 3, 8, 6, 5, 7];

    impl Coder for Reordered {
        fn name(&self) -> &'static str {
            "reordered"
        }

        fn ahead(&self) -> usize {
            2
        }

        fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>> {
            self.coded.extend(self.inner.code(planes)?);
            Ok(None)
        }

        fn rest(&mut self) -> Result<Option<Coded>> {
            let next = ORDER.iter().find_map(|picture| {
                let place = self.coded.iter().position(|of| of.picture == *picture)?;
                Some(self.coded.remove(place))
            });
            Ok(next)
        }
    }

    #[test]
    fn a_picture_that_is_coded_early_is_shown_at_its_own_time() -> Result<()> {
        let path = std::env::temp_dir().join(automation_token("recording-order"));
        let size = (64, 32);
        let coder = Reordered {
            inner: Software::new(size, &options(&path))?,
            coded: Vec::new(),
        };
        let mut video = Box::new(Written::new(Box::new(coder), size, &path, false)?);
        let shown = [0, 1, 2, 3, 5, 6, 7, 8, 9].map(|step| step * 1500);
        for at in shown {
            let at = Duration::from_secs_f64(f64::from(at) / 90_000.0);
            video.add(&vec![128; 64 * 32 * 3 / 2], at)?;
        }
        video.last(Duration::from_secs(1))?;
        video.end()?;
        let file = File::open(&path)?;
        let length = file.metadata()?.len();
        let mut read = mp4::Mp4Reader::read_header(std::io::BufReader::new(file), length)?;
        let mut before = None;
        for (place, picture) in ORDER.into_iter().enumerate() {
            let sample = read
                .read_sample(1, place as u32 + 1)?
                .context("no sample")?;
            assert!(before.is_none_or(|before| before < sample.start_time));
            before = Some(sample.start_time);
            assert!(sample.rendering_offset >= 0, "{place}");
            let at = sample.start_time as i64 + i64::from(sample.rendering_offset);
            assert_eq!(at, i64::from(shown[picture]), "{place}");
        }
        fs::remove_file(&path)?;
        Ok(())
    }

    /// A coder, and who waits until it has given everything back.
    struct Watched(Box<dyn Coder>, #[allow(dead_code)] mpsc::Sender<()>);

    impl Coder for Watched {
        fn name(&self) -> &'static str {
            self.0.name()
        }

        fn ahead(&self) -> usize {
            self.0.ahead()
        }

        fn code(&mut self, planes: &[u8]) -> Result<Option<Coded>> {
            self.0.code(planes)
        }

        fn rest(&mut self) -> Result<Option<Coded>> {
            self.0.rest()
        }
    }

    /// The media engine of a Mac, a graphics card, Windows or the processor.
    #[test]
    fn the_encoder_of_this_computer_films_what_it_was_given() -> Result<()> {
        use super::super::recording_review::tests::shown;

        let path = std::env::temp_dir().join(automation_token("recording-encoder"));
        // No multiple of what a graphics card or a Mac lays its rows out in.
        let (width, height) = (400, 176);
        let light = |picture: usize| 40 + (picture * 37 % 160) as u8;
        let film = |quality: f32, noise: bool| -> Result<u64> {
            let options = RecordingOptions {
                system_encoder: true,
                quality,
                ..options(&path)
            };
            let size = (width, height);
            let (held, gone) = mpsc::channel();
            let mut video: Box<dyn Video> = match fast_coder(size, &options) {
                Ok(coder) => Box::new(Written::new(
                    Box::new(Watched(coder, held)),
                    size,
                    &path,
                    false,
                )?),
                Err(error) if cfg!(target_os = "macos") => return Err(error),
                Err(_) => {
                    drop(held);
                    open_video(size, &options, &path, false)?.0
                }
            };
            let mut random = 1u32;
            for picture in 0..150 {
                let mut planes = vec![light(picture); width * height];
                for row in planes.chunks_exact_mut(width) {
                    row[width / 2..].fill(90);
                }
                if noise {
                    planes.iter_mut().for_each(|light| {
                        random = random.wrapping_mul(0x915f_77f5).wrapping_add(1);
                        *light = 60 + (random >> 26) as u8;
                    });
                }
                planes.extend([100, 160].repeat(width * height / 4));
                video.add(&planes, Duration::from_secs_f64(picture as f64 / 60.0))?;
            }
            video.last(Duration::from_secs_f64(2.5))?;
            video.end()?;
            // The library of a graphics card hangs in a program that ends
            // while it still closes.
            let _ = gone.recv();
            Ok(fs::metadata(&path)?.len())
        };
        film(80.0, false)?;
        let (pictures, keys) = shown(&path)?;
        assert_eq!(pictures.len(), 150);
        for (picture, (at, points)) in pictures.into_iter().enumerate() {
            assert_eq!(at, (picture as u64 * 100 + 3) / 6, "{picture}");
            for (shown, given) in points.into_iter().zip([light(picture), 90, 100, 160]) {
                assert!(shown.abs_diff(given) < 6, "{picture}: {shown}, not {given}");
            }
        }
        // Who looks at a place of the film waits for two seconds of it at most.
        assert!(keys.len() > 1 && keys[1] <= 121, "{keys:?}");
        let (coarse, fine) = (film(20.0, true)?, film(95.0, true)?);
        assert!(
            fine > coarse / 2 * 3,
            "{fine} bytes, {coarse} at less quality"
        );
        fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn a_filmed_recording_shows_each_picture_when_it_was_drawn() -> Result<()> {
        let output = std::env::temp_dir().join(automation_token("recording-filmed"));
        let options = RecordingOptions {
            filmed: true,
            ..options(&output)
        };
        let temp = temp_path_for(&output);
        let video = Box::new(written(&options, &temp, false)?);
        let drawn = |shade| picture(64, 32, |x, _| [x as u8, shade, 160, 255]);
        let at = Instant::now() - Duration::from_secs(1);
        // Drawn so slowly, though 60 a second were asked for.
        let shown = [0, 300, 500, 900];
        // The view was given back before the last one was drawn.
        let mut late = shown[1..].iter().chain(&[960]);
        let stop = Stop::from(at + Duration::from_millis(950));
        let (ready, began) = mpsc::sync_channel(1);
        let finished = drive_recording(
            video,
            (None, None, None),
            |take| match take {
                Take::Early | Take::Next => bail!("it takes another picture"),
                Take::Held => Ok(late
                    .next()
                    .map(|late| (drawn(*late as u8), at + Duration::from_millis(*late)))),
            },
            (drawn(0), at),
            &options,
            (&stop, ready, &temp),
        )?;
        assert_eq!(began.recv()??, at);
        assert_eq!((finished.frames, finished.ended_early), (4, None));
        assert_eq!(finished.duration_ms, 950);
        let file = File::open(&output)?;
        let length = file.metadata()?.len();
        let mut read = mp4::Mp4Reader::read_header(std::io::BufReader::new(file), length)?;
        for (sample, shown) in (1..).zip(shown) {
            let sample = read.read_sample(1, sample)?.context("no sample")?;
            let at = sample.start_time as i64 + i64::from(sample.rendering_offset);
            assert_eq!(at, shown as i64 * 90);
        }
        fs::remove_file(&output)?;
        Ok(())
    }

    #[test]
    fn a_film_tells_when_its_pictures_are_not_equally_far_apart_in_the_game() {
        let interval = Duration::from_secs_f64(1.0 / 60.0);
        let told = |apart: &dyn Fn(u64) -> u64| {
            let (mut spacing, mut at, mut last) = (Spacing::default(), 0, 0);
            for picture in 0..200 {
                let apart = apart(picture);
                at += apart;
                let step = (at as f64 * 60.0 / 1000.0).round() as u32;
                let shown = interval * (step - last);
                spacing.see(Duration::from_millis(apart), shown, interval);
                last = step;
            }
            spacing.uneven()
        };
        assert_eq!(told(&|picture| 16 + u64::from(picture % 3 != 0)), None);
        assert_eq!(told(&|picture| 33 + u64::from(picture % 3 == 0)), None);
        assert_eq!(told(&|picture| if picture == 90 { 300 } else { 17 }), None);
        assert_eq!(
            told(&|picture| if picture % 2 == 0 { 10 } else { 23 }),
            Some([10.0, 23.0])
        );
        assert_eq!(told(&|_| 22), Some([22.0, 22.0]));
    }

    #[test]
    fn the_game_draws_in_step_with_a_film() {
        #[cfg(any(windows, target_os = "macos"))]
        crate::tests::support::native_test_passes("renium-film-pace-test");
    }

    #[test]
    fn pictures_that_repeat_are_counted_while_the_picture_moves() {
        let seen = |every: u64| {
            let mut changes = Changes::default();
            for frame in 0..120 {
                let at = Duration::from_micros(frame * 16_667);
                changes.see(picture(2, 2, |_, _| [(frame / every) as u8; 4]), at);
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
        let started_elsewhere = turn(Path::new("a third project"));
        let _starts = started_elsewhere.lock_recover();
        for (name, review, bad_review) in [
            ("normal", true, false),
            ("system", true, false),
            ("video-only", false, false),
            ("blocked", true, true),
        ] {
            let output = root.join(format!("{name}.mp4"));
            let stop = Arc::<Stop>::default();
            let thread_stop = Arc::clone(&stop);
            let options = RecordingOptions {
                system_encoder: name == "system",
                fps: 30.0,
                ..options(&output)
            };
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            let worker = thread::spawn(move || {
                let mut frames = 0;
                let mut frame = |take| {
                    if take == Take::Held {
                        return Ok(None);
                    }
                    frames += 1;
                    if frames == 5 {
                        thread_stop.set(Instant::now()).unwrap();
                    }
                    let (width, height) = if frames == 4 { (97, 65) } else { (65, 33) };
                    let picture = picture(width, height, |_, _| [200, 80, 20, 255]);
                    Ok(Some((picture, Instant::now())))
                };
                let first = frame(Take::Next)?.unwrap();
                let temp = temp_path_for(&options.output);
                let result = record_file(frame, first, &options, &thread_stop, ready_tx, &temp);
                let _ = done_tx.send(());
                recording_with_cap_status(result, Some("Run `rbx fps default`".into()))
            });
            ready_rx.recv().unwrap().unwrap();
            ACTIVE.lock().unwrap().push(ActiveRecording {
                id: name.into(),
                root: root.clone(),
                output: output.clone(),
                target: "test",
                window: "synthetic capture".into(),
                pid: None,
                fps: 30.0,
                started_unix_ms: 0,
                max_seconds: 5.0,
                event: None,
                stop,
                worker: Some(worker),
                view: None,
                plays: None,
                client: None,
                said: None,
            });
            let other = Path::new("another project");
            assert!(end(&json!({"recordingId":"wrong"}), &bridge, &root).is_err());
            assert!(end(&json!({}), &bridge, other).is_err());
            done_rx.recv().unwrap();
            let (which, from) = match review {
                true => (json!({}), &*root),
                false => (json!({"recordingId":name}), other),
            };
            let mut result = end(&which, &bridge, from).unwrap();
            if review {
                let selection = crate::cli::ReviewSelection {
                    output: bad_review.then(|| root.join("sheet.txt")),
                    ..Default::default()
                };
                super::super::recording_review::attach_review(&mut result, Some(&selection));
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
            assert!(end(&json!({}), &bridge, &root).is_err());
        }
        assert!(
            fs::read_dir(&root)
                .unwrap()
                .all(|entry| entry.unwrap().path().extension() == Some("mp4".as_ref()))
        );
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

    /// A video that looks at how it is written.
    struct Checked {
        inner: Written,
        sound_fails: bool,
        studio: std::sync::Weak<()>,
        sound_after_last: Option<usize>,
    }

    impl Video for Checked {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn has_audio(&self) -> bool {
            true
        }
        fn add_audio(&mut self, pcm: &[i16]) -> Result<()> {
            ensure!(!self.sound_fails, "simulated AAC encoder failure");
            if let Some(sound) = &mut self.sound_after_last {
                *sound += pcm.len();
            }
            self.inner.add_audio(pcm)
        }
        fn add(&mut self, planes: &[u8], at: Duration) -> Result<()> {
            self.inner.add(planes, at)
        }
        fn last(&mut self, until: Duration) -> Result<()> {
            self.sound_after_last = Some(0);
            self.inner.last(until)
        }
        fn end(self: Box<Self>) -> Result<()> {
            ensure!(self.studio.upgrade().is_none(), "Studio still draws for it");
            let in_order = self.sound_fails || self.sound_after_last > Some(0);
            ensure!(
                in_order,
                "The last picture came after the rest of the sound"
            );
            Box::new(self.inner).end()
        }
    }

    #[test]
    fn a_burst_of_pictures_makes_the_film_no_longer() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-burst"));
        fs::create_dir_all(&root)?;
        let output = root.join("burst.mp4");
        let temp = temp_path_for(&output);
        let options = RecordingOptions {
            fps: 20.0,
            max_seconds: 1.0,
            filmed: true,
            ..options(&output)
        };
        let frame = |k: u32| picture(64, 32, |x, _| [(k * 8) as u8, x as u8, 120, 255]);
        let started = Instant::now() - Duration::from_millis(900);
        let (ready, _ready) = mpsc::sync_channel(1);
        let mut n = 0u32;
        let film = drive_recording(
            written(&options, &temp, false).map(Box::new)?,
            (None, None, None),
            |_| {
                n += 1;
                thread::sleep(Duration::from_millis(1));
                let at = started + Duration::from_millis(500) + Duration::from_millis(3) * n;
                Ok((n <= 30).then(|| (frame(n), at)))
            },
            (frame(0), started),
            &options,
            (&Stop::new(), ready, &temp),
        )?;
        assert_eq!((film.duration_ms, film.frames), (1000, 5));
        Ok(())
    }

    #[test]
    fn a_window_is_asked_for_no_more_pictures_than_the_film_takes() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-asks"));
        fs::create_dir_all(&root)?;
        let output = root.join("asks.mp4");
        let temp = temp_path_for(&output);
        let options = RecordingOptions {
            fps: 20.0,
            max_seconds: 0.5,
            ..options(&output)
        };
        let frame = |k: u32| picture(64, 32, |x, _| [(k * 8) as u8, x as u8, 120, 255]);
        let (ready, _ready) = mpsc::sync_channel(1);
        let mut asked = 0;
        let film = drive_recording(
            written(&options, &temp, false).map(Box::new)?,
            (None, None, None),
            |take| {
                asked += u32::from(take == Take::Next);
                Ok((take == Take::Next).then(|| (frame(asked), Instant::now())))
            },
            (frame(0), Instant::now()),
            &options,
            (&Stop::new(), ready, &temp),
        )?;
        assert!(asked <= 11, "{asked} for {} pictures", film.frames);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_window_is_asked_for_no_more_pictures_after_one_that_came_late() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-late"));
        fs::create_dir_all(&root)?;
        let output = root.join("asks.mp4");
        let temp = temp_path_for(&output);
        let options = RecordingOptions {
            fps: 20.0,
            max_seconds: 0.5,
            ..options(&output)
        };
        let frame = |k: u32| picture(64, 32, |x, _| [(k * 8) as u8, x as u8, 120, 255]);
        let (ready, _ready) = mpsc::sync_channel(1);
        let mut asked = 0;
        let film = drive_recording(
            written(&options, &temp, false).map(Box::new)?,
            (None, None, None),
            |take| {
                asked += u32::from(take == Take::Next);
                if asked == 3 {
                    thread::sleep(Duration::from_millis(200));
                }
                Ok((take == Take::Next).then(|| (frame(asked), Instant::now())))
            },
            (frame(0), Instant::now()),
            &options,
            (&Stop::new(), ready, &temp),
        )?;
        assert!(asked <= 11, "{asked} for {} pictures", film.frames);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn audio_write_failure_preserves_video_mp4_and_reports_reason() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-audio-fail"));
        fs::create_dir_all(&root)?;
        let output = root.join("video-preserved.mp4");
        let temp = temp_path_for(&output);
        let options = RecordingOptions {
            fps: 30.0,
            max_seconds: 30.0,
            audio: true,
            ..options(&output)
        };
        let (tap_tx, tap_rx) = mpsc::sync_channel(1);
        let _ = tap_tx.send(Ok(
            Box::new(SyntheticToneSource::new()) as Box<dyn AudioSource>
        ));
        let studio = Arc::new(());
        let video = Box::new(Checked {
            inner: written(&options, &temp, false)?,
            sound_fails: true,
            studio: Arc::downgrade(&studio),
            sound_after_last: None,
        });
        let (ready_tx, _ready_rx) = mpsc::sync_channel(1);
        let frame = |k: u32| picture(64, 32, |x, _| [((k * 17) % 255) as u8, x as u8, 200, 255]);
        let mut n = 0u32;
        let stop = &Stop::new();
        let res = drive_recording(
            video,
            (Some(tap_rx), None, None),
            move |t| {
                let _draws = &studio;
                if t == Take::Held {
                    Ok(None)
                } else {
                    n += 1;
                    if n == 12 {
                        stop.set(Instant::now()).unwrap();
                    }
                    Ok(Some((frame(n), Instant::now())))
                }
            },
            (frame(0), Instant::now()),
            &options,
            (stop, ready_tx, &temp),
        )?;
        assert!(output.is_file());
        assert!(res.frames > 1);
        assert!(!res.audio);
        let err = res
            .audio_error
            .as_deref()
            .context("expected audio_error on write failure")?;
        assert!(
            err.starts_with("Audio encoding failed; kept video only"),
            "unexpected audio_error: {err}"
        );
        Ok(())
    }

    #[test]
    fn late_tap_produces_full_length_audio_and_reports_start_ms() -> Result<()> {
        let root = std::env::temp_dir().join(automation_token("recording-late-tap"));
        fs::create_dir_all(&root)?;
        let output = root.join("late-tap.mp4");
        let temp = temp_path_for(&output);
        let options = RecordingOptions {
            fps: 30.0,
            max_seconds: 30.0,
            audio: true,
            ..options(&output)
        };
        let (delay_tx, delay_rx) = mpsc::sync_channel::<()>(1);
        let (tap_tx, tap_rx) = mpsc::sync_channel(1);
        let stop = Arc::new(Stop::new());
        let ends = stop.clone();
        thread::spawn(move || {
            let _ = delay_rx.recv();
            thread::sleep(Duration::from_millis(300));
            let _ = tap_tx.send(Ok(
                Box::new(SyntheticToneSource::new()) as Box<dyn AudioSource>
            ));
            thread::sleep(Duration::from_millis(700));
            let _ = ends.set(Instant::now());
        });
        let video = Box::new(Checked {
            inner: written(&options, &temp, true)?,
            sound_fails: false,
            studio: std::sync::Weak::new(),
            sound_after_last: None,
        });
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
                (&stop, ready_tx, &temp),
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
        let late = err
            .strip_prefix("Audio capture started ")
            .and_then(|rest| rest.strip_suffix(" ms into the recording"))
            .with_context(|| format!("unexpected audio_error: {err}"))?
            .parse::<f64>()?
            / 1000.0;
        let (heard, _) = res.heard.context("expected what was heard")?;
        let file = sound::of_video(File::open(&output)?)?;
        let (in_file, _) = file.context("expected a sound track")?;
        let first = |heard: &Value| heard["hits"][0].as_f64().context("expected the tone");
        let (begins, begins_in_file) = (first(&heard)?, first(&in_file)?);
        // A busy machine takes the sound up a while after it began.
        assert!(
            late >= 0.3 && (0.25..late + 0.05).contains(&begins),
            "the tone begins at {begins}, {err}"
        );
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
        Ok(())
    }
}
