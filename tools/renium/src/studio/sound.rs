//! What a sound is like to the ear: how loud it is and when, where it sets in,
//! its hits and gaps, and faults such as clicks.

use std::io::ErrorKind;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// The level told of silence, in LUFS and dBFS.
const FLOOR: f64 = -70.0;
const STEPS_A_SECOND: usize = 100;
const JUMPS_A_STEP: usize = 10;
/// What ITU-R BS.1770 takes the loudness of a moment over: 400 ms.
const MOMENT: usize = 40;
/// A sound shorter than this many steps is as loud as its loudest moment.
const SHORT: usize = 300;
const LEVELS_TOLD: usize = 24;
const HITS_TOLD: usize = 16;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) enum AudioSampleFormat {
    I16,
    I24,
    I32,
    F32,
}

/// What a program hands the system to play at one time.
#[derive(Deserialize, Serialize)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) struct AudioPacket {
    pub(crate) qpc_ticks: i64,
    pub(crate) stream_id: u64,
    pub(crate) sample_rate: u32,
    pub(crate) frames: u32,
    pub(crate) channels: u16,
    pub(crate) format: AudioSampleFormat,
    pub(crate) silent: bool,
    pub(crate) payload: Vec<u8>,
}

/// How the listening to a program goes.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(crate) struct TapState {
    pub(crate) active: bool,
    pub(crate) dropped: u64,
    pub(crate) skipped_unknown: u64,
    pub(crate) read_faults: u64,
}

#[cfg(windows)]
pub(crate) fn qpc_now() -> i64 {
    let mut counter = 0i64;
    unsafe {
        windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut counter);
    }
    counter
}

#[cfg(windows)]
pub(crate) fn qpc_frequency() -> u64 {
    let mut freq = 0i64;
    unsafe {
        windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut freq);
    }
    freq.max(1) as u64
}

#[cfg(not(windows))]
pub(crate) fn qpc_now() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

#[cfg(not(windows))]
pub(crate) fn qpc_frequency() -> u64 {
    1_000_000_000
}

#[derive(Clone, Copy)]
struct Filter {
    b: [f64; 3],
    a: [f64; 2],
    held: [f64; 2],
}

impl Filter {
    fn next(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.held[0];
        self.held[0] = self.b[1] * x - self.a[0] * y + self.held[1];
        self.held[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The weighting of ITU-R BS.1770 at any sample rate, after which equal energy
/// is about equally loud: a shelf above 1.5 kHz and a cut below 40 Hz.
fn weighting(rate: f64) -> [Filter; 2] {
    let turn = |hertz: f64| (std::f64::consts::PI * hertz / rate).tan();
    let (k, q) = (turn(1_681.974_450_955_533), 0.707_175_236_955_419_6);
    let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
    let band = high.powf(0.499_666_774_154_541_6);
    let whole = 1.0 + k / q + k * k;
    let shelf = Filter {
        b: [
            (high + band * k / q + k * k) / whole,
            2.0 * (k * k - high) / whole,
            (high - band * k / q + k * k) / whole,
        ],
        a: [2.0 * (k * k - 1.0) / whole, (1.0 - k / q + k * k) / whole],
        held: [0.0; 2],
    };
    let (k, q) = (turn(38.135_470_876_024_44), 0.500_327_037_323_877_3);
    let whole = 1.0 + k / q + k * k;
    let cut = Filter {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / whole, (1.0 - k / q + k * k) / whole],
        held: [0.0; 2],
    };
    [shelf, cut]
}

/// 10 ms of a sound: its energy as the ear weighs it and on each side, and the
/// largest jump between two samples in each millisecond.
#[derive(Clone, Copy, Default)]
struct Step {
    weighed: f64,
    sides: [f64; 2],
    peak: f32,
    jumps: [f32; JUMPS_A_STEP],
    full: u32,
}

impl Step {
    fn level(&self) -> f64 {
        decibels(self.sides[0] + self.sides[1])
    }
}

/// What a recording holds and what is wrong with it.
pub(crate) type Recorded = (Value, Vec<String>);

/// Listens to a sound as its samples come.
pub(crate) struct Ear {
    frames_a_step: usize,
    filters: [[Filter; 2]; 2],
    first: Option<[f32; 2]>,
    last: [f32; 2],
    open: Step,
    at: usize,
    steps: Vec<Step>,
    breaks: Vec<(f64, f64)>,
}

fn decibels(energy: f64) -> f64 {
    (10.0 * energy.log10()).max(FLOOR)
}

fn tenth(value: f64) -> f64 {
    // Without the sign of a rounded -0.04.
    (value * 10.0).round() / 10.0 + 0.0
}

fn hundredth(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn seconds(step: usize) -> f64 {
    step as f64 / STEPS_A_SECOND as f64
}

impl Ear {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            frames_a_step: (rate as usize / STEPS_A_SECOND).max(JUMPS_A_STEP),
            filters: [weighting(f64::from(rate)); 2],
            first: None,
            last: [0.0; 2],
            open: Step::default(),
            at: 0,
            steps: Vec::new(),
            breaks: Vec::new(),
        }
    }

    /// Between these two samples nothing was played, because the program that
    /// plays the sound came too late.
    pub(crate) fn broke_off(&mut self, from: f64, to: f64) {
        let rate = (self.frames_a_step * STEPS_A_SECOND) as f64;
        let (from, to) = (from / rate, to / rate);
        match self.breaks.last_mut() {
            _ if to <= from => {}
            Some((_, end)) if (from - *end).abs() < 0.001 => *end = to,
            _ => self.breaks.push((from, to)),
        }
    }

    pub(crate) fn hear(&mut self, frames: impl IntoIterator<Item = [f32; 2]>) {
        for frame in frames {
            self.first.get_or_insert(frame);
            let jump = &mut self.open.jumps[self.at * JUMPS_A_STEP / self.frames_a_step];
            for (side, sample) in frame.into_iter().enumerate() {
                let sample = if sample.is_finite() { sample } else { 0.0 };
                let [shelf, cut] = &mut self.filters[side];
                self.open.weighed += cut.next(shelf.next(f64::from(sample))).powi(2);
                self.open.sides[side] += f64::from(sample).powi(2);
                self.open.peak = self.open.peak.max(sample.abs());
                self.open.full += u32::from(sample.abs() >= 0.9999);
                *jump = jump.max((sample - self.last[side]).abs());
                self.last[side] = sample;
            }
            self.at += 1;
            if self.at == self.frames_a_step {
                self.close();
            }
        }
    }

    fn close(&mut self) {
        let mut step = std::mem::take(&mut self.open);
        let frames = std::mem::take(&mut self.at).max(1) as f64;
        step.weighed /= frames;
        step.sides = step.sides.map(|energy| energy / frames);
        self.steps.push(step);
    }

    /// The loudness of `span` steps from `from` on, silence past the end
    /// included.
    fn loudness(&self, from: usize, span: usize) -> f64 {
        let heard = self.steps.iter().skip(from).take(span);
        let energy = heard.map(|step| step.weighed).sum::<f64>() / span.max(1) as f64;
        (decibels(energy) - 0.691).max(FLOOR)
    }

    /// The loudness of all of it: of a short sound its loudest moment, else
    /// that of the moments that are not pauses.
    fn overall(&self) -> f64 {
        let last = self.steps.len().saturating_sub(MOMENT);
        let moments = (0..=last).step_by(MOMENT / 4);
        let moments = moments.map(|from| self.loudness(from, MOMENT));
        if self.steps.len() < SHORT {
            return moments.fold(FLOOR, f64::max);
        }
        let moments = moments.collect::<Vec<_>>();
        let mean = |above: f64| {
            let heard = moments.iter().filter(|level| **level > above);
            let (sum, count) = heard.fold((0.0, 0), |(sum, count), level| {
                (sum + 10f64.powf(level / 10.0), count + 1)
            });
            decibels(sum / f64::from(count.max(1)))
        };
        mean(mean(FLOOR) - 10.0)
    }

    fn peak(&self) -> f64 {
        let peak = self.steps.iter().map(|step| step.peak).fold(0.0, f32::max);
        decibels(f64::from(peak).powi(2))
    }

    /// The first and the step after the last that are not silence beside the
    /// rest of it.
    fn sounding(&self) -> Option<(usize, usize)> {
        let loudest = self.steps.iter().map(Step::level).fold(FLOOR, f64::max);
        let heard = |step: &Step| step.level() > (loudest - 40.0).max(-60.0);
        let first = self.steps.iter().position(heard)?;
        Some((first, self.steps.iter().rposition(heard)? + 1))
    }

    /// The steps at which it grows by 9 dB over the 60 ms before.
    fn hits(&self) -> Vec<usize> {
        let loudest = self.steps.iter().map(Step::level).fold(FLOOR, f64::max);
        let energy = |step: &Step| step.sides[0] + step.sides[1];
        let mut hits = Vec::<usize>::new();
        for (at, step) in self.steps.iter().enumerate() {
            let before = &self.steps[at.saturating_sub(6)..at];
            let before = before.iter().map(energy).sum::<f64>() / 6.0;
            let fresh = hits.last().is_none_or(|last| at - last >= 8);
            if fresh && step.level() > (loudest - 20.0).max(-50.0) && energy(step) > 8.0 * before {
                hits.push(at);
            }
        }
        hits
    }

    /// The seconds at which a sample jumps far more than any near it.
    fn clicks(&self) -> Vec<f64> {
        let jumps = self.steps.iter().flat_map(|step| step.jumps);
        let jumps = jumps.collect::<Vec<_>>();
        let around = |from: usize, to: usize| {
            let near = jumps.get(from..to.min(jumps.len())).unwrap_or_default();
            near.iter().copied().fold(0.0, f32::max)
        };
        let clicks = jumps.iter().enumerate().filter(|(at, jump)| {
            let near =
                around(at.saturating_sub(20), at.saturating_sub(1)).max(around(at + 2, at + 21));
            **jump > 0.04 && **jump > 5.0 * near
        });
        clicks
            .map(|(at, _)| at as f64 / (STEPS_A_SECOND * JUMPS_A_STEP) as f64)
            .collect()
    }

    /// Whether a file begins, and whether it ends, in the middle of its wave: not
    /// where its end goes on at its beginning, as that of a loop does.
    fn cut(&self) -> (bool, bool) {
        let jumps = self.steps.iter().flat_map(|step| step.jumps);
        let jumps = jumps.collect::<Vec<_>>();
        let most = |near: &[f32]| near.iter().copied().fold(0.0, f32::max);
        let start = most(&jumps[1.min(jumps.len())..21.min(jumps.len())]);
        let end = most(&jumps[jumps.len().saturating_sub(20)..]);
        let clicks = |[left, right]: [f32; 2], near: f32| {
            let jump = left.abs().max(right.abs());
            jump > 0.04 && jump > 5.0 * near
        };
        let first = self.first.unwrap_or_default();
        let seam = [self.last[0] - first[0], self.last[1] - first[1]];
        if clicks(seam, start.max(end)) {
            (clicks(first, start), clicks(self.last, end))
        } else {
            (false, false)
        }
    }

    /// The spans of steps that `found` holds for, those less than 200 ms apart
    /// as one.
    fn spans(&self, found: impl Fn(&Step) -> bool) -> Vec<(usize, usize)> {
        let mut spans = Vec::<(usize, usize)>::new();
        for at in (0..self.steps.len()).filter(|at| found(&self.steps[*at])) {
            match spans.last_mut() {
                Some((_, end)) if at < *end + 20 => *end = at + 1,
                _ => spans.push((at, at + 1)),
            }
        }
        spans
    }

    /// What a recording holds, over its time and as a whole, and its faults.
    pub(crate) fn recording(mut self) -> Recorded {
        if self.at > 0 {
            self.close();
        }
        if self.sounding().is_none() {
            return (json!("nothing, all of it is silent"), Vec::new());
        }
        let span = [10, 25, 50, 100, 200, 500, 1000].into_iter();
        let mut span = span.filter(|span| self.steps.len().div_ceil(*span) <= LEVELS_TOLD);
        let span = span.next().unwrap_or(self.steps.len());
        let bins = (0..self.steps.len()).step_by(span);
        let levels = (bins.clone()).map(|from| {
            self.loudness(from, span.min(self.steps.len() - from))
                .round() as i64
        });
        let lean = bins.map(|from| {
            let bin = self.steps[from..].iter().take(span);
            let [left, right] = bin.fold([0.0; 2], |[left, right], step| {
                [left + step.sides[0], right + step.sides[1]]
            });
            match left + right > 1e-6 {
                true => (decibels(right) - decibels(left))
                    .clamp(-30.0, 30.0)
                    .round() as i64,
                false => 0,
            }
        });
        let lean = lean.collect::<Vec<_>>();
        let hits = self.hits().into_iter().map(seconds).collect::<Vec<_>>();
        let mut heard = json!({
            "lufs": tenth(self.overall()), "peakDb": tenth(self.peak()),
            "everySeconds": seconds(span), "levels": levels.collect::<Vec<_>>(),
        });
        if lean.iter().any(|lean| lean.abs() >= 3) {
            heard["rightOverLeftDb"] = json!(lean);
        }
        match hits.len() {
            0 => {}
            count if count > HITS_TOLD => heard["hits"] = json!(count),
            _ => heard["hits"] = json!(hits),
        }
        let span = |(from, to): &(usize, usize)| format!("{}-{}", seconds(*from), seconds(*to));
        let mut quiet = self.spans(|step| step.level() <= -60.0);
        quiet.retain(|(from, to)| to - from >= 30);
        if let Some(longest) = quiet.iter().max_by_key(|(from, to)| to - from) {
            heard["silent"] = json!(match quiet.len() {
                count if count > HITS_TOLD => format!("{count} times, longest {}", span(longest)),
                _ => quiet.iter().map(span).collect::<Vec<_>>().join(" "),
            });
        }
        let mut faults = Vec::new();
        let clipped = self.spans(|step| step.full >= 3);
        if !clipped.is_empty() {
            let spans = clipped.iter().take(5).map(span);
            faults.push(format!(
                "too loud, cut off at full scale (crackles) at {} s: turn the sounds or their group down",
                spans.collect::<Vec<_>>().join(" ")
            ));
        }
        let mut clicks = self.clicks();
        // A recording can begin in the middle of a sound.
        clicks.retain(|at| *at > 0.02);
        let mut breaks = self.breaks.clone();
        breaks.retain(|(from, to)| {
            let before = clicks.len();
            clicks.retain(|at| (at - from).abs().min((at - to).abs()) > 0.003);
            clicks.len() < before
        });
        if !breaks.is_empty() {
            let at = breaks.iter().take(8).map(|(from, _)| hundredth(*from));
            let longest = breaks
                .iter()
                .map(|(from, to)| to - from)
                .fold(0.0, f64::max);
            faults.push(format!(
                "Studio's sound broke off at {} s for up to {} ms: the computer was too busy, the game's sounds are not at fault",
                at.map(|at| at.to_string()).collect::<Vec<_>>().join(" "),
                (longest * 1000.0).round()
            ));
        }
        if !clicks.is_empty() {
            let at = clicks.iter().take(8).map(f64::to_string);
            let more = clicks.len().saturating_sub(8);
            let more = (more > 0).then(|| format!(" and {more} more"));
            faults.push(format!(
                "clicks at {}{} s: a sound begins or ends there in the middle of its wave; fade it over 50 ms",
                at.collect::<Vec<_>>().join(" "),
                more.unwrap_or_default()
            ));
        }
        (heard, faults)
    }
}

/// A sound file as it is, before any volume.
pub(crate) struct Heard {
    pub(crate) seconds: f64,
    pub(crate) lufs: f64,
    peak: f64,
    /// The silence before it sets in and after its end, in seconds.
    silence: (f64, f64),
    hits: Vec<f64>,
    /// How much louder it begins than it ends, in dB.
    fades: f64,
    /// Whether it begins, and whether it ends, in the middle of its wave.
    cut: (bool, bool),
}

impl Heard {
    /// What it is like, in a line, at `gain` dB.
    pub(crate) fn told(&self, gain: f64) -> String {
        let mut told = format!(
            "{} s, {} LUFS, peak {} dB",
            hundredth(self.seconds),
            tenth(self.lufs + gain),
            tenth(self.peak + gain)
        );
        let (before, after) = self.silence;
        if before >= 0.03 {
            told += &format!(", sets in after {before} s");
        }
        if self.seconds < 10.0 && (2..=HITS_TOLD).contains(&self.hits.len()) {
            let hits = self.hits.iter().map(f64::to_string).collect::<Vec<_>>();
            told += &format!(", {} hits at {}", hits.len(), hits.join(" "));
        }
        if self.seconds >= 2.0 {
            let pause = hundredth(before + after);
            told += &match (pause >= 0.05, self.fades.abs() >= 8.0) {
                (true, _) => format!(", looped it is silent for {pause} s"),
                (_, true) => format!(", looped it jumps by {} dB", self.fades.abs().round()),
                _ => ", loops evenly".to_string(),
            };
        }
        told
    }

    /// Why it clicks each time it plays.
    pub(crate) fn clicks(&self) -> Option<&'static str> {
        match self.cut {
            (true, true) => Some(
                "clicks as it begins and ends, both in the middle of its wave; fade 10 ms at each",
            ),
            (true, false) => {
                Some("clicks as it begins, in the middle of its wave; fade its first 10 ms")
            }
            (false, true) => {
                Some("clicks as it ends, in the middle of its wave; fade its last 10 ms")
            }
            (false, false) => None,
        }
    }

    /// What a player will hear as wrong in the file `name`, which takes the
    /// place of one that was `before` LUFS loud.
    pub(crate) fn faults(&self, name: &str, before: Option<f64>) -> Vec<String> {
        const APART: f64 = 8.0;
        let apart = before.map_or(0.0, |before| self.lufs - before);
        let louder = if apart > 0.0 { "louder" } else { "quieter" };
        let even = 10f64.powf(-apart / 20.0);
        let even = if even < 1.0 {
            hundredth(even)
        } else {
            tenth(even)
        };
        let apart = (apart.abs() >= APART).then(|| {
            let far = apart.abs().round();
            format!("{far} dB {louder} than the file before it; its Volume times {even} evens it")
        });
        let clicks = self.clicks().map(str::to_string);
        let faults = clicks.into_iter().chain(apart);
        faults.map(|fault| format!("{name}: {fault}")).collect()
    }
}

/// Decodes a sound file, or the sound of a video, and gives `hear` its sample
/// rate and frames in turn. False for a video without a sound.
fn decode(source: Box<dyn MediaSource>, mut hear: impl FnMut(u32, Vec<[f32; 2]>)) -> Result<bool> {
    let stream = MediaSourceStream::new(source, Default::default());
    let gapless = FormatOptions {
        enable_gapless: true,
        ..FormatOptions::default()
    };
    let probe = symphonia::default::get_probe();
    let probed = probe.format(&Hint::new(), stream, &gapless, &MetadataOptions::default());
    let mut format = probed
        .context("It is no sound file Renium reads (OGG, MP3, WAV, FLAC)")?
        .format;
    let track = format.tracks().iter();
    let Some(track) = track
        .into_iter()
        .find(|track| track.codec_params.sample_rate.is_some())
    else {
        return Ok(false);
    };
    let (id, codecs) = (track.id, symphonia::default::get_codecs());
    let mut decoder = codecs.make(&track.codec_params, &DecoderOptions::default())?;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) if packet.track_id() == id => packet,
            Ok(_) => continue,
            Err(Error::ResetRequired) => return Ok(true),
            Err(Error::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => {
                return Ok(true);
            }
            Err(error) => return Err(error.into()),
        };
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(Error::DecodeError(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let mut samples = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        samples.copy_interleaved_ref(decoded);
        let frames = samples.samples().chunks_exact(channels);
        let sides = frames.map(|frame| [frame[0], frame[frame.len().min(2) - 1]]);
        hear(spec.rate, sides.collect());
    }
}

/// Listens to all of a sound, and tells its seconds.
fn heard(source: Box<dyn MediaSource>) -> Result<Option<(Ear, f64)>> {
    let (mut heard, mut seconds) = (None::<Ear>, 0.0);
    let has_sound = decode(source, |rate, frames| {
        seconds += frames.len() as f64 / f64::from(rate);
        heard.get_or_insert_with(|| Ear::new(rate)).hear(frames);
    })?;
    let ear = has_sound.then(|| heard.context("It holds no sound"));
    Ok(ear.transpose()?.map(|ear| (ear, seconds)))
}

/// The sound of a file whose first sample played at `start`.
pub(crate) fn packets(file: std::fs::File, start: Instant) -> Result<Vec<AudioPacket>> {
    let a_second = qpc_frequency() as f64;
    let mut at = qpc_now() as f64 - start.elapsed().as_secs_f64() * a_second;
    let mut packets = Vec::new();
    decode(Box::new(file), |rate, frames| {
        packets.push(AudioPacket {
            qpc_ticks: at.round() as i64,
            stream_id: 0,
            sample_rate: rate,
            frames: frames.len() as u32,
            channels: 2,
            format: AudioSampleFormat::F32,
            silent: false,
            payload: (frames.as_flattened().iter())
                .flat_map(|sample| sample.to_le_bytes())
                .collect(),
        });
        at += frames.len() as f64 / f64::from(rate) * a_second;
    })?;
    Ok(packets)
}

pub(crate) fn listen(file: Vec<u8>) -> Result<Heard> {
    let decoded = heard(Box::new(std::io::Cursor::new(file)))?;
    let (mut ear, length) = decoded.context("It holds no sound")?;
    if ear.at > 0 {
        ear.close();
    }
    let (first, end) = ear.sounding().unwrap_or((0, ear.steps.len()));
    let edge = 50.min(end - first);
    Ok(Heard {
        seconds: length,
        lufs: ear.overall(),
        peak: ear.peak(),
        silence: (seconds(first), seconds(ear.steps.len() - end)),
        hits: ear.hits().into_iter().map(seconds).collect(),
        fades: ear.loudness(first, edge) - ear.loudness(end - edge, edge),
        cut: ear.cut(),
    })
}

/// What the sound of a video holds, and its faults; None where it has none.
pub(crate) fn of_video(file: std::fs::File) -> Result<Option<Recorded>> {
    Ok(heard(Box::new(file))?.map(|(ear, _)| ear.recording()))
}

/// Adds to a reply what was heard, as `key`, and what is wrong with it.
pub(crate) fn tell(result: &mut Value, key: &str, (heard, faults): Recorded) {
    result[key] = heard;
    if !faults.is_empty() {
        let mut wrong = faults;
        if let Some(Value::Array(known)) = result.get_mut("soundsWrong").map(Value::take) {
            wrong.extend(
                known
                    .into_iter()
                    .filter_map(|line| line.as_str().map(str::to_string)),
            );
        }
        result["soundsWrong"] = json!(wrong);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// `seconds` of 1 kHz at `level` dBFS on both sides.
    fn tone(seconds: f64, level: f64) -> Vec<[f32; 2]> {
        let peak = 10f64.powf(level / 20.0);
        let turn = std::f64::consts::TAU * 1000.0 / f64::from(RATE);
        let frames = 0..(seconds * f64::from(RATE)).round() as u32;
        (frames.map(|at| [(peak * (turn * f64::from(at)).sin()) as f32; 2])).collect()
    }

    fn heard(parts: &[Vec<[f32; 2]>]) -> (Value, Vec<String>) {
        let mut ear = Ear::new(RATE);
        for part in parts {
            ear.hear(part.iter().copied());
        }
        ear.recording()
    }

    pub(crate) fn wav(frames: &[[f32; 2]]) -> Vec<u8> {
        let size = frames.len() as u32 * 4;
        let mut file = [b"RIFF".as_slice(), &(36 + size).to_le_bytes(), b"WAVEfmt "].concat();
        file.extend(16u32.to_le_bytes());
        file.extend([1u16, 2].map(u16::to_le_bytes).concat());
        file.extend([RATE, RATE * 4].map(u32::to_le_bytes).concat());
        file.extend([4u16, 16].map(u16::to_le_bytes).concat());
        file.extend(b"data");
        file.extend(size.to_le_bytes());
        let samples = frames.iter().flatten();
        file.extend(samples.flat_map(|sample| ((sample * 32767.0) as i16).to_le_bytes()));
        file
    }

    #[test]
    fn a_recording_tells_its_loudness_over_time_and_its_faults() {
        let quiet = |seconds| tone(seconds, -200.0);
        // EBU Tech 3341: 1 kHz at -23 dBFS on both sides is -23 LUFS.
        let (even, faults) = heard(&[tone(4.0, -23.0)]);
        assert_eq!(
            (&even["lufs"], &even["peakDb"]),
            (&json!(-23.0), &json!(-23.0))
        );
        assert_eq!(faults, Vec::<String>::new());
        assert_eq!(even["everySeconds"], 0.25);
        assert!(even["silent"].is_null() && even["rightOverLeftDb"].is_null());

        let (parts, faults) = heard(&[quiet(0.5), tone(0.5, -20.0), quiet(1.0), tone(0.5, -30.0)]);
        assert_eq!(parts["hits"], json!([0.5, 2.0]));
        assert_eq!(parts["silent"], "0-0.5 1-2");
        assert_eq!(parts["levels"][2], -20);
        assert_eq!(parts["levels"][8], -30);
        assert_eq!(faults, Vec::<String>::new());

        let ticks = [tone(0.3, -20.0), quiet(0.7)].concat().repeat(17);
        let (ticks, _) = heard(&[ticks, quiet(1.0)]);
        assert_eq!(ticks["silent"], "17 times, longest 16.3-18");

        let mut cut = tone(1.000_25, -10.0);
        cut.extend(quiet(1.0));
        let (ends, faults) = heard(&[cut]);
        assert_eq!(ends["silent"], "1.01-2.01");
        assert!(
            faults.len() == 1 && faults[0].starts_with("clicks at 1 s"),
            "{faults:?}"
        );

        let begun = tone(1.0, -10.0).split_off(12);
        assert_eq!(heard(&[begun]).1, Vec::<String>::new());

        let loud = tone(1.0, 6.0)
            .into_iter()
            .map(|frame| frame.map(|x| x.clamp(-1.0, 1.0)));
        let faults = heard(&[loud.collect(), tone(1.0, -20.0)]).1;
        assert!(
            faults[0].contains("full scale (crackles) at 0-1 s"),
            "{faults:?}"
        );

        let left = tone(1.0, -20.0)
            .into_iter()
            .map(|[left, _]| [left, left / 4.0]);
        assert_eq!(heard(&[left.collect()]).0["rightOverLeftDb"][5], -12);
        assert_eq!(heard(&[quiet(1.0)]).0, "nothing, all of it is silent");
    }

    #[test]
    fn what_is_wrong_with_each_sound_stands_together() {
        let mut result = json!({ "ok": true });
        tell(&mut result, "music", (json!("even"), Vec::new()));
        assert_eq!(result, json!({ "ok": true, "music": "even" }));
        tell(
            &mut result,
            "shot",
            (json!("loud"), vec!["crackles".into()]),
        );
        tell(&mut result, "door", (json!("cut"), vec!["clicks".into()]));
        assert_eq!(result["soundsWrong"], json!(["clicks", "crackles"]));
    }

    #[test]
    fn a_sound_file_is_told_in_a_line() {
        let quiet = |seconds| tone(seconds, -200.0);
        let step = [
            quiet(0.12),
            tone(0.08, -10.0),
            quiet(0.3),
            tone(0.08, -10.0),
            quiet(0.1),
        ];
        for (sound, gain, told) in [
            (
                step.concat(),
                0.0,
                "0.68 s, -17 LUFS, peak -10 dB, sets in after 0.12 s, 2 hits at 0.12 0.5",
            ),
            (
                tone(3.0, -20.0),
                -6.0,
                "3 s, -26 LUFS, peak -26 dB, loops evenly",
            ),
            (
                [tone(3.0, -20.0), quiet(0.4)].concat(),
                0.0,
                "3.4 s, -20.2 LUFS, peak -20 dB, looped it is silent for 0.4 s",
            ),
            (
                [tone(3.0, -20.0), tone(1.0, -35.0)].concat(),
                0.0,
                "4 s, -20.2 LUFS, peak -20 dB, looped it jumps by 15 dB",
            ),
        ] {
            assert_eq!(listen(wav(&sound)).unwrap().told(gain), told);
        }
        assert!(listen(b"no sound at all".to_vec()).is_err());
    }

    #[test]
    fn a_file_cut_in_its_wave_clicks_unless_it_loops_there() {
        // 1 kHz: twelve frames are a quarter of its wave.
        let whole = tone(0.5, -10.0);
        let clicks = |from: usize, to: usize| {
            let frames = whole[from..whole.len() - to].to_vec();
            listen(wav(&frames)).unwrap().clicks()
        };
        assert_eq!(clicks(0, 0), None);
        assert!(clicks(0, 12).unwrap().starts_with("clicks as it ends"));
        assert!(clicks(12, 0).unwrap().starts_with("clicks as it begins, "));
        assert!(clicks(12, 12).unwrap().contains("begins and ends"));
        assert_eq!(clicks(12, 36), None, "a loop that goes on where it began");
        let quiet = listen(wav(&tone(0.5, -30.0)[..23_988])).unwrap();
        assert_eq!(quiet.clicks(), None);
        assert!(quiet.faults("hum.ogg", Some(quiet.lufs + 5.0)).is_empty());
        let quieter = quiet.faults("hum.ogg", Some(quiet.lufs + 20.0));
        let line = "hum.ogg: 20 dB quieter than the file before it; its Volume times 10 evens it";
        assert_eq!(quieter, [line]);
    }
}
