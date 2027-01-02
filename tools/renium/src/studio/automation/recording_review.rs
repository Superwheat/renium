use std::borrow::Cow;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail, ensure};
use mp4::{MediaType, Mp4Reader, Mp4Track};
use openh264::decoder::Decoder;
use openh264_sys2::SBufferInfo;
use rayon::prelude::*;
use serde_json::{Value, json};

use super::compact_json;
use super::recording_jumps::{Jump, worst};
use super::recording_notes::{Notes, level_said};
use crate::app::output::print_tables;
use crate::cli::{RecordReviewArgs, ReviewSelection};
use crate::studio::sound;
use crate::system::files::{canonical_path, publish_temp, temp_path_for};
use crate::system::picture::{Region, cut, region, shares, write_label};
use crate::system::{LockRecover, captures};

const PAGE_SIZE: u32 = 12;
/// The most moments of one call, on sheets of `PAGE_SIZE`.
const MOST: usize = 48;
const MOST_FILMS: usize = 4;
/// The largest sheet, which is still shown as it is.
const SHEET: (usize, usize) = (1440, 1176);
const TILE_WIDTH: usize = 480;
const TILE_HEIGHT: usize = 270;
const LABEL_HEIGHT: usize = 24;
/// Each decoder keeps some pictures at full size.
const DECODERS: usize = 3;

struct Video {
    reader: Mp4Reader<BufReader<File>>,
    track_id: u32,
    width: usize,
    height: usize,
    times: Vec<u64>,
    /// Which picture of the video each one in the file is, from 1.
    numbers: Vec<u32>,
    duration_ms: u64,
    keys: Vec<u32>,
    headers: Vec<u8>,
    nal_length: usize,
}

fn timeline(track: &Mp4Track) -> Result<(Vec<u64>, Vec<u32>, u64)> {
    let count = track.sample_count() as usize;
    let scale = u64::from(track.timescale());
    if scale == 0 || count == 0 || count > 1_000_000 || !track.trafs.is_empty() {
        bail!("Review needs a nonempty, non-fragmented Renium MP4 (at most 1,000,000 frames)");
    }
    let table = &track.trak.mdia.minf.stbl;
    if track
        .trak
        .edts
        .as_ref()
        .and_then(|edts| edts.elst.as_ref())
        .is_some_and(|elst| elst.entries.iter().any(|entry| entry.media_time != 0))
    {
        bail!(
            "Review does not support a trimmed or shifted video (MP4 edit list); use the original Renium recording"
        );
    }
    let mut times = Vec::with_capacity(count);
    let mut ticks = 0u64;
    for entry in &table.stts.entries {
        if entry.sample_delta == 0 || times.len() + entry.sample_count as usize > count {
            bail!("Invalid recording frame timing table");
        }
        for _ in 0..entry.sample_count {
            times.push(ticks);
            ticks = ticks
                .checked_add(u64::from(entry.sample_delta))
                .context("Recording duration overflow")?;
        }
    }
    // A picture that others refer to goes before them and is shown later.
    let offsets = table.ctts.iter().flat_map(|ctts| &ctts.entries);
    let offsets = offsets.flat_map(|entry| {
        std::iter::repeat_n(i64::from(entry.sample_offset), entry.sample_count as usize)
    });
    for (time, offset) in times.iter_mut().zip(offsets) {
        *time = time
            .checked_add_signed(offset)
            .context("Invalid recording frame time")?;
    }
    let mut shown = (0..times.len()).collect::<Vec<_>>();
    shown.sort_by_key(|at| times[*at]);
    let mut numbers = vec![0; times.len()];
    for (number, at) in (1..).zip(&shown) {
        numbers[*at] = number;
    }
    times.sort_unstable();
    let times = (times.into_iter())
        .map(|ticks| milliseconds(ticks, scale).context("Recording timestamp overflow"))
        .collect::<Result<Vec<_>>>()?;
    if times.len() != count {
        bail!("Recording frame count does not match its timing table");
    }
    Ok((
        times,
        numbers,
        milliseconds(ticks, scale).context("Recording duration overflow")?,
    ))
}

fn milliseconds(ticks: u64, scale: u64) -> Option<u64> {
    Some(ticks.checked_mul(1000)?.checked_add(scale / 2)? / scale)
}

impl Video {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("Could not open recording {}", path.display()))?;
        let length = file.metadata()?.len();
        let reader = Mp4Reader::read_header(BufReader::new(file), length).context(
            "Could not read this MP4; a recording still running is finished with rbx re",
        )?;
        let tracks = reader
            .tracks()
            .values()
            .filter(|track| track.media_type().ok() == Some(MediaType::H264))
            .collect::<Vec<_>>();
        if tracks.len() != 1 {
            bail!("Review needs exactly one H.264 (avc1) video track; use the original Renium MP4");
        }
        let track = tracks[0];
        let (width, height) = (usize::from(track.width()), usize::from(track.height()));
        if width == 0 || height == 0 || width * height > 33_554_432 {
            bail!("Recording dimensions are unsupported: {width}x{height}");
        }
        let (times, numbers, duration_ms) = timeline(track)?;
        let mut headers = Vec::new();
        let avcc = &track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .avc1
            .as_ref()
            .context("Missing H.264 configuration")?
            .avcc;
        for nal in avcc
            .sequence_parameter_sets
            .iter()
            .chain(&avcc.picture_parameter_sets)
        {
            headers.extend_from_slice(&[0, 0, 0, 1]);
            headers.extend_from_slice(&nal.bytes);
        }
        let keys = track.trak.mdia.minf.stbl.stss.as_ref().map_or_else(
            || (1..=track.sample_count()).collect(),
            |stss| stss.entries.clone(),
        );
        if keys.first().is_some_and(|key| *key > 1) {
            bail!("Review needs a video that starts with a keyframe; use the original Renium MP4");
        }
        if keys.first() != Some(&1)
            || keys.windows(2).any(|pair| pair[0] >= pair[1])
            || keys.last().is_some_and(|key| *key > track.sample_count())
        {
            bail!("Invalid recording keyframe table");
        }
        let track_id = track.track_id();
        let nal_length = usize::from(avcc.length_size_minus_one & 3) + 1;
        Ok(Self {
            reader,
            track_id,
            width,
            height,
            times,
            numbers,
            duration_ms,
            keys,
            headers,
            nal_length,
        })
    }

    fn decoder(&self) -> Result<Decoder> {
        let mut decoder = Decoder::new().context("Could not initialize recording decoder")?;
        decoder
            .decode(&self.headers)
            .context("Could not use the recording's H.264 parameters; review reads 8-bit 4:2:0 progressive video")?;
        Ok(decoder)
    }

    fn sample(&mut self, at: u32) -> Result<Vec<u8>> {
        let sample = self.reader.read_sample(self.track_id, at)?;
        let sample = sample.with_context(|| format!("Recording frame {at} is missing"))?;
        annex_b(&sample.bytes, self.nal_length)
    }

    /// The last keyframe that nothing from this frame on refers past.
    fn seek_point(&mut self, frame: u32) -> Result<u32> {
        loop {
            let at = self.keys.partition_point(|key| *key <= frame) - 1;
            let key = self.keys[at];
            if at == 0 || units(&self.sample(key)?).any(|unit| unit & 0x1f == 5) {
                return Ok(key);
            }
            self.keys.remove(at);
        }
    }

    /// Those from `key` on that show the wanted ones or are referred to, in the
    /// order of the file.
    fn needed(&mut self, key: u32, wanted: &[u32]) -> Result<Vec<(u32, Vec<u8>)>> {
        let (mut needed, mut left) = (Vec::new(), wanted.len());
        for at in key..=self.times.len() as u32 {
            let bytes = self.sample(at)?;
            let number = self.numbers[at as usize - 1];
            let shown = wanted.binary_search(&number).is_ok();
            if shown || units(&bytes).any(|unit| matches!(unit & 0x1f, 1..=5) && unit & 0x60 != 0) {
                needed.push((number, bytes));
            }
            left -= usize::from(shown);
            if left == 0 {
                break;
            }
        }
        Ok(needed)
    }

    fn decode(
        &self,
        needed: &[(u32, Vec<u8>)],
        mut show: impl FnMut(u32, &Drawn) -> Result<()>,
    ) -> Result<()> {
        let mut decoder = self.decoder()?;
        let mut left = needed.iter().map(|(number, _)| *number).collect::<Vec<_>>();
        let mut take = |picture: Drawn| {
            let number = picture.number;
            let at = left.iter().position(|one| *one == number);
            left.swap_remove(at.context("The recording has more frames than it says")?);
            if picture.size != (self.width, self.height) {
                bail!("Recording dimensions changed at frame {number}");
            }
            show(number, &picture)
        };
        for (number, bytes) in needed {
            drawn(&mut decoder, Some((*number, bytes)))
                .with_context(|| format!("Could not decode recording frame {number}"))?
                .map_or(Ok(()), &mut take)?;
        }
        while let Some(picture) =
            drawn(&mut decoder, None).context("Could not decode the last recording frames")?
        {
            take(picture)?;
        }
        match left.iter().min() {
            Some(number) => bail!("Recording frame {number} produced no image"),
            None => Ok(()),
        }
    }

    /// Hands over these frames, whole, with a label for each.
    fn render(
        &mut self,
        selected: &[u32],
        paint: &(dyn Fn(u32, &[u8], &str) + Sync),
    ) -> Result<()> {
        let mut runs: Vec<(u32, Vec<u32>)> = Vec::new();
        for &frame in selected {
            let key = self.seek_point(frame)?;
            match runs.last_mut().filter(|(last, _)| *last == key) {
                Some((_, wanted)) => wanted.push(frame),
                None => runs.push((key, vec![frame])),
            }
        }
        let runs = runs
            .into_iter()
            .map(|(key, wanted)| self.needed(key, &wanted));
        let runs = Mutex::new(runs.collect::<Result<Vec<_>>>()?);
        let video = &*self;
        let work = || {
            let mut rgb = vec![0; video.width * video.height * 3];
            while let Some(needed) = { runs.lock_recover().pop() } {
                video.decode(&needed, |number, picture| {
                    if selected.binary_search(&number).is_err() {
                        return Ok(());
                    }
                    write_rgb(picture, &mut rgb);
                    let at = video.times[number as usize - 1];
                    let (minutes, seconds) = (at / 60_000, at / 1000 % 60);
                    let label = format!("#{number} {minutes}:{seconds:02}.{:03}", at % 1000);
                    paint(number, &rgb, &label);
                    Ok(())
                })?;
            }
            Ok(())
        };
        std::thread::scope(|scope| {
            let workers = [(); DECODERS].map(|()| scope.spawn(work));
            workers
                .into_iter()
                .try_for_each(|worker| worker.join().map_err(|_| anyhow!("The decoder ended"))?)
        })
    }
}

/// A frame as the decoder holds it until it gets the next one.
struct Drawn<'a> {
    number: u32,
    size: (usize, usize),
    /// Of the light, and of both colors.
    strides: [usize; 2],
    planes: [&'a [u8]; 3],
}

/// Gives the decoder a frame, or none once it has all of them, and takes one
/// that it has ready. The decoder carries the number of each along, for it
/// hands over those of a Mac's film in another order than they are shown in.
fn drawn<'a>(decoder: &'a mut Decoder, frame: Option<(u32, &[u8])>) -> Result<Option<Drawn<'a>>> {
    let mut planes = [std::ptr::null_mut::<u8>(); 3];
    let mut info = SBufferInfo::default();
    // SAFETY: the decoder writes three planes of this layout, which stay until
    // it is used again, and nobody uses it while `Drawn` borrows it.
    unsafe {
        let api = decoder.raw_api();
        let state = match frame {
            Some((number, bytes)) => {
                info.uiInBsTimeStamp = number.into();
                let length = bytes.len().try_into()?;
                api.decode_frame_no_delay(
                    bytes.as_ptr(),
                    length,
                    planes.as_mut_ptr(),
                    &raw mut info,
                )
            }
            None => api.flush_frame(planes.as_mut_ptr(), &raw mut info),
        };
        ensure!(state == 0, "OpenH264 says {state:#x}");
        if info.iBufferStatus == 0 || planes.iter().any(|plane| plane.is_null()) {
            return Ok(None);
        }
        let shown = info.UsrData.sSystemBuffer;
        let [width, height] = [shown.iWidth, shown.iHeight].map(|side| side as usize);
        let strides = shown.iStride.map(|stride| stride as usize);
        let plane = |at: usize, size| std::slice::from_raw_parts(planes[at], size);
        Ok(Some(Drawn {
            number: info.uiOutYuvTimeStamp as u32,
            size: (width, height),
            strides,
            planes: [
                plane(0, height * strides[0]),
                plane(1, height / 2 * strides[1]),
                plane(2, height / 2 * strides[1]),
            ],
        }))
    }
}

/// `recording_picture` says which colors a recording has.
fn write_rgb(picture: &Drawn, rgb: &mut [u8]) {
    let (width, _) = picture.size;
    let [luma, blue] = picture.strides;
    let planes = picture.planes;
    let rows = rgb.par_chunks_exact_mut(width * 3).enumerate();
    rows.for_each(|(y, row)| {
        let luma = &planes[0][y * luma..];
        let [blue, red] = [1, 2].map(|plane| &planes[plane][y / 2 * blue..]);
        for (x, pixel) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let bright = (i32::from(luma[x]) - 16) * 76309 + 32768;
            let (b, r) = (i32::from(blue[x / 2]) - 128, i32::from(red[x / 2]) - 128);
            let sums = [
                bright + 117489 * r,
                bright - 13975 * b - 34925 * r,
                bright + 138438 * b,
            ];
            *pixel = sums.map(|sum| (sum >> 16).clamp(0, 255) as u8);
        }
    });
}

/// The first byte of each unit, which says what it is.
fn units(annex_b: &[u8]) -> impl Iterator<Item = u8> {
    let starts = memchr::memmem::find_iter(annex_b, &[0, 0, 1]);
    starts.filter_map(|at| annex_b.get(at + 3).copied())
}

fn annex_b(mut sample: &[u8], length_size: usize) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(sample.len() + 16);
    while !sample.is_empty() {
        let length_bytes = sample
            .get(..length_size)
            .context("Truncated recording NAL length")?;
        let length = length_bytes
            .iter()
            .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
        sample = &sample[length_size..];
        if length == 0 || length > sample.len() {
            bail!("Invalid recording NAL length {length}");
        }
        output.extend_from_slice(&[0, 0, 0, 1]);
        output.extend_from_slice(&sample[..length]);
        sample = &sample[length..];
    }
    if output.is_empty() {
        bail!("Recording contains an empty frame");
    }
    Ok(output)
}

fn selection(
    times: &[u64],
    keys: &[u32],
    page: Option<u32>,
    frame: Option<u32>,
) -> Result<Vec<u32>> {
    let count = times.len() as u32;
    if page.is_some() && frame.is_some() {
        bail!("Choose --page or --frame, not both");
    }
    if let Some(frame) = frame {
        if frame == 0 || frame > count {
            bail!("Frame {frame} is out of range; recording has frames 1..={count}");
        }
        return Ok(vec![frame]);
    }
    if let Some(page) = page {
        let pages = count.div_ceil(PAGE_SIZE);
        if page == 0 || page > pages {
            bail!("Page {page} is out of range; recording has pages 1..={pages}");
        }
        let start = (page - 1) * PAGE_SIZE + 1;
        return Ok((start..=(start + PAGE_SIZE - 1).min(count)).collect());
    }
    if count <= PAGE_SIZE {
        return Ok((1..=count).collect());
    }
    // Sample presentation time, not assumed FPS: slow captures have uneven timestamps.
    let last = *times.last().context("Recording has no frames")?;
    let apart = last / u64::from(PAGE_SIZE - 1);
    let mut frames = (0..PAGE_SIZE)
        .map(|index| {
            let target = last * u64::from(index) / u64::from(PAGE_SIZE - 1);
            // A keyframe needs no others to be decoded first.
            let off = |key: &u32| times[*key as usize - 1].abs_diff(target);
            match keys.iter().copied().min_by_key(off) {
                Some(key) if target < last && off(&key) <= apart / 4 => key,
                _ => times.partition_point(|time| *time <= target).max(1) as u32,
            }
        })
        .collect::<Vec<_>>();
    frames[0] = 1;
    frames.dedup();
    Ok(frames)
}

pub(crate) struct Sheet {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    source: (usize, usize),
    tile: (usize, usize),
    columns: usize,
    labels: bool,
}

/// A picture of this size as large as `room` lets it be, and at most `most`
/// times as large as it is.
fn scaled(size: (usize, usize), room: (usize, usize), most: f64) -> (usize, usize) {
    let scale = (room.0 as f64 / size.0 as f64)
        .min(room.1 as f64 / size.1 as f64)
        .min(most);
    let side = |side: usize| (side as f64 * scale).max(1.0) as usize;
    (side(size.0), side(size.1))
}

impl Sheet {
    pub(crate) fn new(source: (usize, usize), count: usize, labels: bool) -> Self {
        if !labels {
            return Self::of(source, source, count, count, false);
        }
        let tile = scaled(source, (TILE_WIDTH, TILE_HEIGHT), 1.0);
        let (tile, columns) = match (tile.0 <= TILE_HEIGHT, count) {
            (true, _) => (tile, 4),
            // They take no more room than in a row of three and one.
            (false, 4) => (scaled(source, (600, 338), 1.0), 2),
            _ => (tile, 3),
        };
        Self::of(source, tile, count.min(columns), count, true)
    }

    /// One that is filled as well as `count` pictures of this shape can.
    pub(crate) fn filled(
        source: (usize, usize),
        count: usize,
        columns: Option<usize>,
        most: f64,
    ) -> Self {
        let tile = |columns: usize| {
            let rows = count.div_ceil(columns);
            let room = (SHEET.0 / columns, SHEET.1 / rows - LABEL_HEIGHT);
            scaled(source, room, most)
        };
        let columns = columns.or_else(|| (1..=count.min(6)).max_by_key(|columns| tile(*columns)));
        let columns = columns.unwrap_or(1);
        Self::of(source, tile(columns), columns, count, true)
    }

    fn of(
        source: (usize, usize),
        tile: (usize, usize),
        columns: usize,
        count: usize,
        labels: bool,
    ) -> Self {
        // Keep labels readable even for portrait or very small recordings.
        let width = columns * tile.0.max(if labels { 240 } else { 1 });
        let height = count.div_ceil(columns) * (tile.1 + if labels { LABEL_HEIGHT } else { 0 });
        Self {
            pixels: vec![24; width * height * 3],
            width,
            height,
            source,
            tile,
            columns,
            labels,
        }
    }

    pub(crate) fn add(&mut self, index: usize, source: &[u8], label: &str) {
        self.add_sized(index, source, self.source, label);
    }

    pub(crate) fn add_sized(
        &mut self,
        index: usize,
        source: &[u8],
        size: (usize, usize),
        label: &str,
    ) {
        let cell_width = self.width / self.columns;
        let left = (index % self.columns) * cell_width;
        let top =
            (index / self.columns) * (self.tile.1 + if self.labels { LABEL_HEIGHT } else { 0 });
        let tile = match size == self.source {
            true => self.tile,
            false => scaled(size, self.tile, f64::INFINITY),
        };
        let pixels = if tile == size {
            Cow::Borrowed(source)
        } else {
            crate::system::picture::area_average(source, size, tile, 3).into()
        };
        for (row, pixels) in pixels.chunks_exact(tile.0 * 3).enumerate() {
            let offset = ((top + row) * self.width + left) * 3;
            self.pixels[offset..offset + pixels.len()].copy_from_slice(pixels);
        }
        if self.labels {
            write_label(
                &mut self.pixels,
                (self.width, 3),
                (left + 4, top + self.tile.1 + 4),
                // Not over the one beside it.
                label.get(..cell_width / 12).unwrap_or(label),
            );
        }
    }

    pub(crate) fn save(&self, output: &Path) -> Result<()> {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = temp_path_for(output);
        let result = (|| {
            let file = File::create(&temp)?;
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(file),
                self.width as u32,
                self.height as u32,
            );
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_filter(crate::studio::CAPTURE_PNG_FILTER);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&self.pixels)?;
            writer.finish()?;
            publish_temp(&temp, output)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn moment(times: &[u64], at_ms: u64) -> u32 {
    times.partition_point(|time| *time <= at_ms).max(1) as u32
}

/// One picture on a sheet.
struct Tile {
    film: usize,
    frame: u32,
    region: Region,
    sheet: usize,
    place: usize,
}

/// What to say of the pictures that do not fit their neighbors.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Tell {
    /// A line for each, which counts the time from here.
    Lines(u64),
    /// And, with an overview, a picture of them too.
    Pictures,
}

impl ReviewSelection {
    fn picks(&self) -> bool {
        !(self.frames.is_empty() && self.at_ms.is_empty() && self.at_game.is_empty())
    }

    /// The moments that were asked for one by one, in this order.
    fn picked(&self, video: &Video, notes: Option<&Notes>) -> Result<Vec<u32>> {
        let count = video.times.len() as u32;
        let mut frames = self.frames.clone();
        frames.extend(self.at_ms.iter().map(|at| moment(&video.times, *at)));
        for at in &self.at_game {
            let began = notes.map_or(0.0, |notes| notes.server_time);
            ensure!(
                began > 0.0,
                "This film does not know the time of the game, which `rbx rs` of 0.7.9 and later keeps in it; take --at-ms"
            );
            let ms = (at - began) * 1000.0;
            ensure!(
                (-20.0..=video.duration_ms as f64).contains(&ms),
                "--at-game {at} is not in this film, which shows {began:.3} to {:.3} by workspace:GetServerTimeNow()",
                began + video.duration_ms as f64 / 1000.0
            );
            frames.push(moment(&video.times, ms.max(0.0).round() as u64));
        }
        ensure!(
            frames.len() <= MOST && frames.iter().all(|frame| (1..=count).contains(frame)),
            "Use `rbx rf FILE --frames 1,2` with up to {MOST} frames from 1 to {count}"
        );
        Ok(frames)
    }

    fn output_for(&self, mode: &str, films: &[PathBuf]) -> Result<PathBuf> {
        let output = match &self.output {
            Some(output) => std::path::absolute(output)?,
            None => captures::new_file(mode, "png")?,
        };
        ensure!(
            output
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png")),
            "Recording review output must be a .png file"
        );
        ensure!(
            !canonical_path(&output).is_ok_and(|output| films.contains(&output)),
            "Review output cannot replace the recording"
        );
        Ok(output)
    }
}

/// Up to four moments that films of different lengths have in common.
fn common(videos: &[Video]) -> Vec<u64> {
    let last = videos.iter().filter_map(|video| video.times.last());
    let last = last.min().copied().unwrap_or_default();
    (0..4).map(|index| last * index / 3).collect()
}

/// A sheet with the picture before, at and after each of these jumps, and which
/// part of which picture of a film with `last` pictures stands where on it.
fn jump_sheet(told: &[&Jump], size: (usize, usize), last: u32, sheet: usize) -> (Sheet, Vec<Tile>) {
    // Many of them stand two in a row.
    let (across, wide) = if told.len() > 3 { (6, 240) } else { (3, 320) };
    let tile = (wide, wide * 9 / 16);
    let frames = told.iter().flat_map(|jump| {
        let region = around(jump.region(size), size);
        jump.frames().map(|frame| (frame.clamp(1, last), region))
    });
    let tiles = frames.enumerate().map(|(place, (frame, region))| Tile {
        film: 0,
        frame,
        region,
        sheet,
        place,
    });
    (
        Sheet::of(tile, tile, across, 3 * told.len(), true),
        tiles.collect(),
    )
}

pub(crate) fn review(files: &[&Path], selection: &ReviewSelection, tell: Tell) -> Result<Value> {
    let files = files.iter().map(|file| {
        canonical_path(file).with_context(|| format!("Recording not found: {}. Pass the video path returned by re, or select frames directly with re --at-ms 0,500", file.display()))
    });
    let files = files.collect::<Result<Vec<_>>>()?;
    let videos = files.iter().map(|file| Video::open(file));
    let mut videos = videos.collect::<Result<Vec<_>>>()?;
    let first = videos.first().context("Name a film")?;
    let size = (first.width, first.height);
    let several = videos.len() > 1;
    let picks = selection.picks();
    let mode = match selection {
        _ if several => "compare",
        _ if picks => "selection",
        ReviewSelection { jumps: Some(_), .. } => "jumps",
        ReviewSelection { frame: Some(_), .. } => "frame",
        ReviewSelection { page: Some(_), .. } => "page",
        _ => "overview",
    };
    ensure!(
        !several || videos.len() <= MOST_FILMS && selection.page.or(selection.jumps).is_none(),
        "Up to {MOST_FILMS} films stand side by side, at moments you name with --at-ms, --at-game or --frames, or at four of their own; --page and --jumps take one film"
    );
    let notes = files.iter().map(|file| Notes::of(file)).collect::<Vec<_>>();
    let mut shown = Vec::new();
    for (video, notes) in videos.iter().zip(&notes) {
        shown.push(if mode == "jumps" {
            Vec::new()
        } else if picks {
            selection.picked(video, notes.as_ref())?
        } else if several && selection.frame.is_none() {
            let moments = common(&videos).into_iter();
            moments.map(|at| moment(&video.times, at)).collect()
        } else {
            self::selection(&video.times, &video.keys, selection.page, selection.frame)?
        });
    }
    if let [frames] = &mut shown[..]
        && picks
    {
        frames.sort_unstable();
        frames.dedup();
    }
    let output = selection.output_for(mode, &files)?;

    let crop = selection.crop.as_deref();
    let part = crop.map(|crop| shares(crop, size)).transpose()?;
    let region_of = |video: &Video| {
        let whole = [0.0, 0.0, 1.0, 1.0];
        region(part.unwrap_or(whole), (video.width, video.height))
    };
    let regions = videos.iter().map(region_of).collect::<Vec<_>>();
    let source = (regions[0][2], regions[0][3]);
    let rows = shown[0].len();
    let count = rows * shown.len();
    let a_sheet = PAGE_SIZE as usize / shown.len() * shown.len();
    let mut tiles = Vec::with_capacity(count);
    for place in 0..count {
        let (film, row) = (place % shown.len(), place / shown.len());
        tiles.push(Tile {
            film,
            frame: shown[film][row],
            region: regions[film],
            sheet: place / a_sheet,
            place: place % a_sheet,
        });
    }
    let mut sheets = Vec::new();
    for start in (0..count).step_by(a_sheet) {
        let count = (count - start).min(a_sheet);
        sheets.push(if several {
            Sheet::filled(
                source,
                count,
                Some(shown.len()),
                if crop.is_some() { 2.0 } else { 1.0 },
            )
        } else if mode == "frame" {
            Sheet::new(source, 1, false)
        } else if crop.is_some() {
            Sheet::filled(source, count, None, 2.0)
        } else {
            Sheet::new(source, count, true)
        });
    }
    let jumps = notes[0].iter().flat_map(|notes| notes.jumps.clone());
    let jumps = jumps
        .filter(|jump| part.is_none_or(|part| jump.is_in(part)))
        .collect::<Vec<_>>();
    let page = selection.jumps.unwrap_or(1) as usize;
    let (told, _) = worst(&jumps, page);
    if mode == "jumps" && told.is_empty() {
        let none = match (&notes[0], jumps.len()) {
            (None, _) => "not known: only a film of `rbx rs` has them",
            (_, 0) => "none",
            _ => "no more than on the pages before",
        };
        return Ok(json!({ "recording": files[0], "mode": mode, "jumps": none }));
    }
    let mut jumps_at = None;
    if tell == Tell::Pictures && ["overview", "jumps"].contains(&mode) && !told.is_empty() {
        jumps_at = Some(sheets.len());
        let last = videos[0].times.len() as u32;
        let (sheet, own) = jump_sheet(&told, size, last, sheets.len());
        sheets.push(sheet);
        tiles.extend(own);
    }

    let sheets = Mutex::new(sheets);
    for (film, video) in videos.iter_mut().enumerate() {
        let own = tiles.iter().filter(|tile| tile.film == film);
        let mut wanted = own.clone().map(|tile| tile.frame).collect::<Vec<_>>();
        wanted.sort_unstable();
        wanted.dedup();
        let own = own.collect::<Vec<_>>();
        let width = video.width;
        video.render(&wanted, &|number, rgb, label| {
            for tile in own.iter().filter(|tile| tile.frame == number) {
                let pixels = cut(rgb, (width, 3), tile.region);
                let size = (tile.region[2], tile.region[3]);
                let sheet = &mut sheets.lock_recover()[tile.sheet];
                sheet.add_sized(tile.place, &pixels, size, label);
            }
        })?;
    }
    let sheets = sheets
        .into_inner()
        .unwrap_or_else(|sheets| sheets.into_inner());
    let mut paths = Vec::new();
    for (index, sheet) in sheets.iter().enumerate() {
        let path = match index {
            0 => output.clone(),
            _ => output.with_extension(format!("{}.png", index + 1)),
        };
        sheet.save(&path)?;
        paths.push(json!(path));
    }

    let mut result = json!({ "path": paths[0], "mode": mode });
    if let Some(index) = jumps_at.filter(|_| mode == "overview") {
        result["jumpsPicture"] = paths.remove(index);
    }
    if paths.len() > 1 {
        result["more"] = json!(paths[1..]);
    }
    say_conditions(&mut result, &videos, &notes);
    let video = &videos[0];
    let from = match tell {
        Tell::Lines(from) => from,
        Tell::Pictures => 0,
    };
    if let Some(lines) = lines(video, &jumps, page, from) {
        result["jumps"] = json!(lines);
    }
    if several {
        let at = |frame: &u32| video.times[*frame as usize - 1];
        result["columns"] = json!(files);
        result["rowsMs"] = json!(shown[0].iter().map(at).collect::<Vec<_>>());
        return Ok(result);
    }
    let total = video.times.len() as u32;
    let pages = total.div_ceil(PAGE_SIZE);
    let frames = shown[0].iter().map(|&number| {
        json!({
            "frame": number, "timestampMs": video.times[(number - 1) as usize],
        })
    });
    let (page, sheet) = (selection.page, &sheets[0]);
    // These pages are of the pictures, not of the jumps.
    let paged = (mode != "jumps").then(|| (frames.collect::<Vec<_>>(), pages));
    let more = json!({
        "recording": files[0], "width": sheet.width, "height": sheet.height,
        "sourceWidth": video.width, "sourceHeight": video.height,
        "totalFrames": total, "durationMs": video.duration_ms,
        "sampled": mode == "overview" && shown[0].len() < video.times.len(),
        "frames": paged.as_ref().map(|paged| &paged.0), "page": page,
        "totalPages": paged.as_ref().map(|paged| paged.1),
        "nextPage": page.filter(|page| *page < pages).map(|page| page + 1),
    });
    if let (Some(result), Value::Object(more)) = (result.as_object_mut(), more) {
        result.extend(more);
    }
    Ok(result)
}

/// The least a film stands still before that is told, and how many of its usual
/// steps from picture to picture that is at least.
const GAP: (u64, u64) = (100, 3);
const MOST_GAPS: usize = 5;

/// When a film has no new picture for far longer than usual.
fn gaps(times: &[u64], duration_ms: u64) -> Option<Vec<String>> {
    let ends = times.iter().skip(1).chain([&duration_ms]);
    let steps = (times.iter().zip(ends))
        .map(|(from, to)| (*from, to.saturating_sub(*from)))
        .collect::<Vec<_>>();
    let mut usual = steps.iter().map(|(_, step)| *step).collect::<Vec<_>>();
    usual.sort_unstable();
    let least = GAP.0.max(GAP.1 * usual[usual.len() / 2]);
    let mut gaps = (steps.into_iter())
        .filter(|(_, step)| *step > least)
        .collect::<Vec<_>>();
    gaps.sort_by_key(|(_, step)| std::cmp::Reverse(*step));
    let rest = gaps.split_off(gaps.len().min(MOST_GAPS));
    gaps.sort_unstable();
    let seconds = |ms: u64| ms as f64 / 1000.0;
    let mut told = (gaps.into_iter())
        .map(|(from, step)| {
            format!(
                "{:.2} s without a new picture from {:.2} s",
                seconds(step),
                seconds(from)
            )
        })
        .collect::<Vec<_>>();
    if !rest.is_empty() {
        let all = rest.iter().map(|(_, step)| *step).sum();
        told.push(format!(
            "and {} shorter, {:.2} s in all",
            rest.len(),
            seconds(all)
        ));
    }
    Some(told).filter(|told| !told.is_empty())
}

/// Adds when in the game's time each film runs, the graphics level it was drawn
/// at and where it stands still: a list where there are several.
fn say_conditions(result: &mut Value, videos: &[Video], notes: &[Option<Notes>]) {
    let films = videos.iter().zip(notes);
    let clocks = films.map(|(video, notes)| {
        let time = notes.as_ref()?.game_time(video.duration_ms)?;
        Some(json!(time))
    });
    let levels = notes
        .iter()
        .map(|notes| Some(level_said(notes.as_ref()?.level?)));
    for (key, of) in [
        ("gameTime", clocks.collect::<Vec<_>>()),
        ("level", levels.collect()),
        (
            "gaps",
            videos
                .iter()
                .map(|video| Some(json!(gaps(&video.times, video.duration_ms)?)))
                .collect(),
        ),
    ] {
        match &of[..] {
            [one] if one.is_some() => result[key] = json!(one),
            [_, _, ..] if of.iter().any(Option::is_some) => result[key] = json!(of),
            _ => {}
        }
    }
}

/// A line on each jump of this page, with its seconds counted from `from_ms`.
fn lines(video: &Video, jumps: &[Jump], page: usize, from_ms: u64) -> Option<Vec<String>> {
    let at = |frame: u32| {
        let at = video.times.get(frame as usize - 1).copied();
        (at.unwrap_or(video.duration_ms) as f64 - from_ms as f64) / 1000.0
    };
    let size = (video.width, video.height);
    let (told, more) = worst(jumps, page);
    let mut lines = (told.iter().map(|jump| jump.said(size, at))).collect::<Vec<_>>();
    if more > 0 {
        lines.push(format!(
            "and {more} smaller: `rbx rf FILE --jumps {}`",
            page + 1
        ));
    }
    Some(lines).filter(|lines| !lines.is_empty())
}

/// The part of a picture that shows an area with what is around it.
fn around([left, top, wide, high]: Region, (width, height): (usize, usize)) -> Region {
    let across = (wide * 3 / 2).max(high * 8 / 3).max(width / 4).min(width);
    let down = (across * 9 / 16).clamp(1, height);
    let start = |from: usize, length: usize, shown: usize, all: usize| {
        (from + length / 2)
            .saturating_sub(shown / 2)
            .min(all - shown)
    };
    let (x, y) = (
        start(left, wide, across, width),
        start(top, high, down, height),
    );
    [x, y, across, down]
}

#[test]
fn samples_follow_variable_frame_times() {
    let times = [0, 25, 90];
    let at = [0, 55, 75, 90].map(|at| moment(&times, at));
    assert_eq!(at, [1, 2, 2, 3]);
}

/// Where `re -o` wants the film itself, and not a picture of it.
pub(super) fn film_path(
    selection: &mut ReviewSelection,
    no_review: bool,
) -> Result<Option<PathBuf>> {
    let ends_with = |end: &str| {
        let output = selection.output.as_ref().and_then(|path| path.extension());
        output.is_some_and(|found| found.eq_ignore_ascii_case(end))
    };
    if ends_with("mp4") {
        return Ok(selection.output.take().map(super::absolute_from_cwd));
    }
    ensure!(
        selection.output.is_none() || ends_with("png") && !no_review,
        "The recording goes on: `rbx re -o film.mp4` ends it and puts the film there, `rbx re -o sheet.png` the picture of it"
    );
    Ok(None)
}

/// Puts the film that just ended at `to`.
pub(super) fn put_film(recording: &mut Value, to: &Path) -> Result<()> {
    let from = (recording["path"].as_str().map(PathBuf::from))
        .with_context(|| format!("This recording has no film to put at {}", to.display()))?;
    let is_there = (fs::canonicalize(&from).ok())
        .zip(fs::canonicalize(to).ok())
        .is_some_and(|(from, to)| from == to);
    if !is_there {
        to.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::copy(&from, to))
            .with_context(|| {
                let (from, to) = (from.display(), to.display());
                format!("The film is at {from} and could not be put at {to}")
            })?;
        recording["path"] = json!(to);
    }
    Ok(())
}

/// Tells of what was just recorded, with a picture of it unless there is none
/// asked for.
pub(super) fn attach_review(recording: &mut Value, selection: Option<&ReviewSelection>) {
    // Finalize first: review failures must leave a successful recording usable.
    let path = recording["path"].as_str().map(PathBuf::from);
    let Some(path) = path else {
        recording["reviewError"] = json!("Recording response has no video path");
        return;
    };
    let Some(selection) = selection else {
        let Ok(video) = Video::open(&path) else {
            return;
        };
        let notes = Notes::of(&path).unwrap_or_default();
        for (key, told) in [
            (
                "gameTime",
                notes.game_time(video.duration_ms).map(Value::from),
            ),
            ("level", notes.level.map(level_said)),
            ("jumps", lines(&video, &notes.jumps, 1, 0).map(Value::from)),
            (
                "gaps",
                gaps(&video.times, video.duration_ms).map(Value::from),
            ),
        ] {
            if let Some(told) = told {
                recording[key] = told;
            }
        }
        return;
    };
    match review(&[&path], selection, Tell::Pictures) {
        Ok(mut review) => {
            for key in ["gameTime", "level", "jumps", "jumpsPicture", "gaps"] {
                if !review[key].is_null() {
                    recording[key] = review[key].take();
                }
            }
            recording["review"] = compact_json(review);
        }
        Err(error) => recording["reviewError"] = json!(format!("{error:#}")),
    }
}

pub(crate) fn command(args: RecordReviewArgs) -> Result<()> {
    let is_video = |file: &String| file.to_ascii_lowercase().ends_with(".mp4");
    let videos = match &args.files[..] {
        files if files.iter().all(is_video) => files.iter().map(Path::new).collect::<Vec<_>>(),
        files if files.iter().any(is_video) => {
            bail!("rf takes films or sounds, not both at once: `rbx rf A.mp4 B.mp4`")
        }
        sounds if args.review == ReviewSelection::default() => {
            return crate::automation::sounds::command(sounds);
        }
        _ => bail!(
            "--page, --frame, --frames, --at-ms, --at-game, --jumps, --crop and -o are for a video: `rbx rf A.mp4 --page 1`"
        ),
    };
    let mut result = compact_json(review(&videos, &args.review, Tell::Pictures)?);
    let [video] = videos[..] else {
        return print_tables(&result);
    };
    match File::open(video)
        .map_err(Into::into)
        .and_then(sound::of_video)
    {
        Ok(Some(heard)) => sound::tell(&mut result, "heard", heard),
        Ok(None) => {}
        Err(error) => result["soundError"] = json!(format!("{error:#}")),
    }
    print_tables(&result)
}

#[cfg(test)]
#[path = "recording_review_tests.rs"]
pub(super) mod tests;
