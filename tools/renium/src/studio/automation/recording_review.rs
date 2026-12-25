use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use mp4::{MediaType, Mp4Reader, Mp4Track};
use openh264::decoder::{DecodeOptions, Decoder, Flush};
use openh264::formats::YUVSource;
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::app::output::{automation_token, print_tables};
use crate::cli::{RecordReviewArgs, ReviewSelection};
use crate::studio::sound;
use crate::system::files::{canonical_path, publish_temp, temp_path_for};
use crate::system::picture::write_number;
use crate::system::{LockRecover, captures};

const PAGE_SIZE: u32 = 12;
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
        mut show: impl FnMut(u32, &openh264::decoder::DecodedYUV) -> Result<()>,
    ) -> Result<()> {
        let mut decoder = self.decoder()?;
        let mut numbers = needed.iter().map(|(number, _)| *number).collect::<Vec<_>>();
        numbers.sort_unstable();
        let mut numbers = numbers.into_iter();
        let mut take = |picture: &openh264::decoder::DecodedYUV| {
            let number = numbers
                .next()
                .context("The recording has more frames than it says")?;
            if picture.dimensions() != (self.width, self.height) {
                bail!("Recording dimensions changed at frame {number}");
            }
            show(number, picture)
        };
        for (number, bytes) in needed {
            let options = DecodeOptions::new().flush_after_decode(Flush::NoFlush);
            let picture = decoder
                .decode_with_options(bytes, options)
                .with_context(|| format!("Could not decode recording frame {number}"))?;
            picture.iter().try_for_each(&mut take)?;
        }
        loop {
            let left = decoder
                .flush_remaining()
                .context("Could not decode the last recording frames")?;
            if left.is_empty() {
                break;
            }
            left.iter().try_for_each(&mut take)?;
        }
        match numbers.next() {
            Some(number) => bail!("Recording frame {number} produced no image"),
            None => Ok(()),
        }
    }

    fn render(&mut self, selected: &[u32], sheet: &mut Sheet) -> Result<()> {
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
        let sheet = Mutex::new(sheet);
        let video = &*self;
        let work = || {
            let mut rgb = vec![0; video.width * video.height * 3];
            while let Some(needed) = { runs.lock_recover().pop() } {
                video.decode(&needed, |number, picture| {
                    let Ok(tile) = selected.binary_search(&number) else {
                        return Ok(());
                    };
                    write_rgb(picture, &mut rgb);
                    let at = video.times[number as usize - 1];
                    let (minutes, seconds) = (at / 60_000, at / 1000 % 60);
                    let label = format!("#{number} {minutes}:{seconds:02}.{:03}", at % 1000);
                    sheet.lock_recover().add(tile, &rgb, &label);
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

/// `recording_picture` says which colors a recording has.
fn write_rgb(picture: &impl YUVSource, rgb: &mut [u8]) {
    let (width, _) = picture.dimensions();
    let (luma, blue, red) = picture.strides();
    let planes = (picture.y(), picture.u(), picture.v());
    let rows = rgb.par_chunks_exact_mut(width * 3).enumerate();
    rows.for_each(|(y, row)| {
        let luma = &planes.0[y * luma..];
        let (blue, red) = (&planes.1[y / 2 * blue..], &planes.2[y / 2 * red..]);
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

impl Sheet {
    pub(crate) fn new(source: (usize, usize), count: usize, labels: bool) -> Self {
        let scale = if labels {
            (TILE_WIDTH as f64 / source.0 as f64)
                .min(TILE_HEIGHT as f64 / source.1 as f64)
                .min(1.0)
        } else {
            1.0
        };
        let tile = (
            (source.0 as f64 * scale).max(1.0) as usize,
            (source.1 as f64 * scale).max(1.0) as usize,
        );
        let columns = count.min(if tile.0 <= TILE_HEIGHT { 4 } else { 3 });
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
        let cell_width = self.width / self.columns;
        let left = (index % self.columns) * cell_width;
        let top =
            (index / self.columns) * (self.tile.1 + if self.labels { LABEL_HEIGHT } else { 0 });
        let tile = if self.tile == self.source {
            std::borrow::Cow::Borrowed(source)
        } else {
            crate::system::picture::area_average(source, self.source, self.tile, 3).into()
        };
        for (row, pixels) in tile.chunks_exact(self.tile.0 * 3).enumerate() {
            let offset = ((top + row) * self.width + left) * 3;
            self.pixels[offset..offset + pixels.len()].copy_from_slice(pixels);
        }
        if self.labels {
            write_number(
                &mut self.pixels,
                (self.width, 3),
                (left + 4, top + self.tile.1 + 4),
                label,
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

#[cfg(test)]
pub(crate) fn review(
    file: &Path,
    page: Option<u32>,
    frame: Option<u32>,
    output: Option<&Path>,
) -> Result<Value> {
    review_selected(file, page, frame, output, &[], &[])
}

fn sample_frames(times: &[u64], frames: &[u32], at_ms: &[u64]) -> Result<Vec<u32>> {
    let mut selected = frames.to_vec();
    selected.extend(
        at_ms
            .iter()
            .map(|t| times.partition_point(|time| time <= t).max(1) as u32),
    );
    selected.sort_unstable();
    selected.dedup();
    anyhow::ensure!(
        !selected.is_empty()
            && selected.len() <= PAGE_SIZE as usize
            && selected[0] > 0
            && selected[selected.len() - 1] as usize <= times.len(),
        "Use `rbx rf FILE --frames 1,2` with up to {PAGE_SIZE} frames from 1 to {}",
        times.len()
    );
    Ok(selected)
}

#[test]
fn samples_follow_variable_frame_times() {
    assert_eq!(
        sample_frames(&[0, 25, 90], &[], &[0, 55, 75, 90]).unwrap(),
        [1, 2, 3]
    );
    assert!(sample_frames(&[0], &[0], &[]).is_err());
}

pub(crate) fn review_selected(
    file: &Path,
    page: Option<u32>,
    frame: Option<u32>,
    output: Option<&Path>,
    frames: &[u32],
    at_ms: &[u64],
) -> Result<Value> {
    let file =
        canonical_path(file).with_context(|| format!("Recording not found: {}. Pass the video path returned by re, or select frames directly with re --at-ms 0,500", file.display()))?;
    let mut video = Video::open(&file)?;
    let custom = !frames.is_empty() || !at_ms.is_empty();
    let selected = if custom {
        sample_frames(&video.times, frames, at_ms)?
    } else {
        selection(&video.times, &video.keys, page, frame)?
    };
    let mode = if custom {
        "selection"
    } else if frame.is_some() {
        "frame"
    } else if page.is_some() {
        "page"
    } else {
        "overview"
    };
    let output = match output {
        Some(output) => std::path::absolute(output)?,
        None => captures::new_file(&format!("{}.png", automation_token(mode)))?,
    };
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        bail!("Recording review output must be a .png file");
    }
    if canonical_path(&output).ok().as_ref() == Some(&file) {
        bail!("Review output cannot replace the recording");
    }
    let mut sheet = Sheet::new((video.width, video.height), selected.len(), frame.is_none());
    video.render(&selected, &mut sheet)?;
    sheet.save(&output)?;
    let total = video.times.len() as u32;
    let pages = total.div_ceil(PAGE_SIZE);
    let frames = selected
        .iter()
        .map(|&number| {
            json!({
                "frame": number, "timestampMs": video.times[(number - 1) as usize],
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "path": output, "recording": file, "mode": mode,
        "width": sheet.width, "height": sheet.height,
        "sourceWidth": video.width, "sourceHeight": video.height,
        "totalFrames": total, "durationMs": video.duration_ms,
        "sampled": mode == "overview" && selected.len() < video.times.len(),
        "frames": frames, "page": page, "totalPages": pages,
        "nextPage": page.filter(|page| *page < pages).map(|page| page + 1),
    }))
}

impl ReviewSelection {
    fn render(&self, file: &Path) -> Result<Value> {
        review_selected(
            file,
            self.page,
            self.frame,
            self.output.as_deref(),
            &self.frames,
            &self.at_ms,
        )
    }
}

pub(super) fn attach_review(recording: &mut Value, selection: &ReviewSelection) {
    // Finalize first: review failures must leave a successful recording usable.
    let result = recording
        .get("path")
        .and_then(Value::as_str)
        .context("Recording response has no video path")
        .and_then(|path| selection.render(Path::new(path)));
    match result {
        Ok(review) => recording["review"] = review,
        Err(error) => recording["reviewError"] = json!(format!("{error:#}")),
    }
}

pub(crate) fn command(args: RecordReviewArgs) -> Result<()> {
    let is_video = |file: &String| file.to_ascii_lowercase().ends_with(".mp4");
    let video = match &args.files[..] {
        [video] if is_video(video) => Path::new(video),
        files if files.iter().any(is_video) => {
            bail!("rf takes one video at a time: `rbx rf A.mp4`, and again for the next")
        }
        sounds if args.review == ReviewSelection::default() => {
            return crate::automation::sounds::command(sounds);
        }
        _ => bail!(
            "--page, --frame, --frames, --at-ms and -o are for a video: `rbx rf A.mp4 --page 1`"
        ),
    };
    let mut result = args.review.render(video)?;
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
mod tests;
