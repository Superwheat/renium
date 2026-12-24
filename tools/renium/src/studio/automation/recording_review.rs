use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result, bail};
use mp4::{MediaType, Mp4Reader, Mp4Track};
use openh264::decoder::{DecodeOptions, Decoder, Flush};
use openh264::formats::YUVSource;
use serde_json::{Value, json};

use crate::app::output::{automation_token, print_json_output};
use crate::cli::{RecordReviewArgs, ReviewSelection};
use crate::system::captures;
use crate::system::files::{canonical_path, replace_file_with_backup, sibling_temp_path};

const PAGE_SIZE: u32 = 12;
const TILE_WIDTH: usize = 480;
const TILE_HEIGHT: usize = 270;
const LABEL_HEIGHT: usize = 24;

struct Video {
    reader: Mp4Reader<BufReader<File>>,
    track_id: u32,
    width: usize,
    height: usize,
    times: Vec<u64>,
    duration_ms: u64,
    keys: Vec<u32>,
    headers: Vec<u8>,
    nal_length: usize,
}

fn timeline(track: &Mp4Track) -> Result<(Vec<u64>, u64)> {
    let count = track.sample_count() as usize;
    let scale = u64::from(track.timescale());
    if scale == 0 || count == 0 || count > 1_000_000 || !track.trafs.is_empty() {
        bail!("Review needs a nonempty, non-fragmented Renium MP4 (at most 1,000,000 frames)");
    }
    let table = &track.trak.mdia.minf.stbl;
    if table
        .ctts
        .as_ref()
        .is_some_and(|ctts| ctts.entries.iter().any(|entry| entry.sample_offset != 0))
    {
        bail!("Review does not support reordered video frames; use the original Renium recording");
    }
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
            times.push(milliseconds(ticks, scale).context("Recording timestamp overflow")?);
            ticks = ticks
                .checked_add(u64::from(entry.sample_delta))
                .context("Recording duration overflow")?;
        }
    }
    if times.len() != count {
        bail!("Recording frame count does not match its timing table");
    }
    Ok((
        times,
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
        let (times, duration_ms) = timeline(track)?;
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

    fn seek_point(&mut self, frame: u32, fed: u32) -> Result<u32> {
        loop {
            let at = self.keys.partition_point(|key| *key <= frame) - 1;
            let key = self.keys[at];
            if at == 0 || key <= fed + 1 {
                return Ok(key);
            }
            let sample = self
                .reader
                .read_sample(self.track_id, key)?
                .with_context(|| format!("Recording frame {key} is missing"))?;
            let mut bytes = &sample.bytes[..];
            let mut restarts = false;
            while bytes.len() > self.nal_length {
                let length = bytes[..self.nal_length]
                    .iter()
                    .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
                restarts |= bytes[self.nal_length] & 0x1f == 5;
                bytes = bytes.get(self.nal_length + length..).unwrap_or_default();
            }
            if restarts {
                return Ok(key);
            }
            self.keys.remove(at);
        }
    }

    fn render(&mut self, selected: &[u32], sheet: &mut Sheet) -> Result<()> {
        let count = self.times.len() as u32;
        let mut decoder = self.decoder()?;
        let (mut fed, mut shown) = (0, 0);
        let mut packet = Vec::new();
        let mut rgb = vec![0; self.width * self.height * 3];
        for &frame in selected {
            // Seek to the nearest keyframe instead of decoding the whole clip for each view.
            let key = self.seek_point(frame, fed)?;
            if key > fed + 1 {
                decoder = self.decoder()?;
                (fed, shown) = (key - 1, key - 1);
            }
            while shown < frame {
                let pictures = if fed < count {
                    fed += 1;
                    let sample = self
                        .reader
                        .read_sample(self.track_id, fed)?
                        .with_context(|| format!("Recording frame {fed} is missing"))?;
                    annex_b(&sample.bytes, self.nal_length, &mut packet)?;
                    decoder
                        .decode_with_options(
                            &packet,
                            DecodeOptions::new().flush_after_decode(Flush::NoFlush),
                        )
                        .with_context(|| format!("Could not decode recording frame {fed}"))?
                        .into_iter()
                        .collect()
                } else {
                    let left = decoder.flush_remaining().with_context(|| {
                        format!("Could not decode recording frame {}", shown + 1)
                    })?;
                    if left.is_empty() {
                        bail!("Recording frame {} produced no image", shown + 1);
                    }
                    left
                };
                for picture in pictures {
                    shown += 1;
                    if picture.dimensions() != (self.width, self.height) {
                        bail!("Recording dimensions changed at frame {shown}");
                    }
                    if let Ok(tile) = selected.binary_search(&shown) {
                        picture.write_rgb8(&mut rgb);
                        sheet.add(tile, &rgb, shown, self.times[(shown - 1) as usize]);
                    }
                }
            }
        }
        Ok(())
    }
}

fn annex_b(mut sample: &[u8], length_size: usize, output: &mut Vec<u8>) -> Result<()> {
    output.clear();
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
    Ok(())
}

fn selection(times: &[u64], page: Option<u32>, frame: Option<u32>) -> Result<Vec<u32>> {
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
    let mut frames = (0..PAGE_SIZE)
        .map(|index| {
            let target = last * u64::from(index) / u64::from(PAGE_SIZE - 1);
            times.partition_point(|time| *time <= target).max(1) as u32
        })
        .collect::<Vec<_>>();
    frames[0] = 1;
    frames.dedup();
    Ok(frames)
}

struct Sheet {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    source: (usize, usize),
    tile: (usize, usize),
    columns: usize,
    labels: bool,
    burnt: Vec<Burnt>,
}

/// How much of a frame is plain white, and how much runs out from there as
/// light does and the edge of a white panel does not, in percent.
#[derive(Clone, Copy)]
struct Burnt {
    frame: u32,
    white: usize,
    around: usize,
}

impl Burnt {
    fn of(frame: u32, pixels: &[u8]) -> Self {
        let (mut white, mut around) = (0, 0);
        for pixel in pixels.chunks_exact(3) {
            if super::looks::is_burnt(pixel) {
                white += 1;
            } else if pixel.iter().all(|channel| *channel >= 200) {
                around += 1;
            }
        }
        let share = |count: usize| count * 300 / pixels.len().max(1);
        Self {
            frame,
            white: share(white),
            around: share(around),
        }
    }
}

/// The frame that an effect turned the most white, against the clearest one.
fn washed_out(frames: &[Burnt]) -> Option<String> {
    let worst = frames.iter().max_by_key(|frame| frame.white)?;
    let least = frames.iter().map(|frame| frame.white).min()?;
    (worst.white >= least + 12 && worst.around * 6 >= worst.white).then(|| {
        format!(
            "frame {}: washed out, {}% of it is plain white against {least}% in the clearest; less LightEmission, Brightness, Rate or Size shows the colors",
            worst.frame, worst.white
        )
    })
}

impl Sheet {
    fn new(source: (usize, usize), count: usize, labels: bool) -> Self {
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
        let columns = count.min(3);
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
            burnt: Vec::with_capacity(count),
        }
    }

    fn add(&mut self, index: usize, source: &[u8], frame: u32, timestamp: u64) {
        let cell_width = self.width / self.columns;
        let left = (index % self.columns) * cell_width;
        let top =
            (index / self.columns) * (self.tile.1 + if self.labels { LABEL_HEIGHT } else { 0 });
        let tile = if self.tile == self.source {
            std::borrow::Cow::Borrowed(source)
        } else {
            crate::system::picture::area_average(source, self.source, self.tile, 3).into()
        };
        self.burnt.push(Burnt::of(frame, &tile));
        for (row, pixels) in tile.chunks_exact(self.tile.0 * 3).enumerate() {
            let offset = ((top + row) * self.width + left) * 3;
            self.pixels[offset..offset + pixels.len()].copy_from_slice(pixels);
        }
        if self.labels {
            self.label(
                left + 4,
                top + self.tile.1 + 4,
                &format!(
                    "#{frame} {}:{:02}.{:03}",
                    timestamp / 60_000,
                    timestamp / 1000 % 60,
                    timestamp % 1000
                ),
            );
        }
    }

    fn label(&mut self, x: usize, y: usize, text: &str) {
        // Five-column digits, #, colon and decimal point; no system fonts required.
        const GLYPHS: [[u8; 5]; 13] = [
            [62, 81, 73, 69, 62],
            [0, 66, 127, 64, 0],
            [66, 97, 81, 73, 70],
            [33, 65, 69, 75, 49],
            [24, 20, 18, 127, 16],
            [39, 69, 69, 69, 57],
            [60, 74, 73, 73, 48],
            [1, 113, 9, 5, 3],
            [54, 73, 73, 73, 54],
            [6, 73, 73, 41, 30],
            [20, 127, 20, 127, 20],
            [0, 54, 54, 0, 0],
            [0, 96, 96, 0, 0],
        ];
        for (index, byte) in text.bytes().enumerate() {
            let glyph = match byte {
                b'0'..=b'9' => usize::from(byte - b'0'),
                b'#' => 10,
                b':' => 11,
                b'.' => 12,
                _ => continue,
            };
            for (column, bits) in GLYPHS[glyph].iter().enumerate() {
                for row in 0..7 {
                    if bits & (1 << row) != 0 {
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let (px, py) = (x + index * 12 + column * 2 + dx, y + row * 2 + dy);
                                if px < self.width && py < self.height {
                                    let offset = (py * self.width + px) * 3;
                                    self.pixels[offset..offset + 3].fill(235);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn save(&self, output: &Path) -> Result<()> {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = sibling_temp_path(output);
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
            replace_file_with_backup(&temp, output, "recording review")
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
        selection(&video.times, page, frame)?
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
        "path": output, "mimeType": "image/png", "recording": file, "mode": mode,
        "width": sheet.width, "height": sheet.height,
        "sourceWidth": video.width, "sourceHeight": video.height,
        "totalFrames": total, "durationMs": video.duration_ms,
        "sampled": mode == "overview" && selected.len() < video.times.len(),
        "allFramesShown": selected.len() == video.times.len(),
        "looksWrong": washed_out(&sheet.burnt).map(|line| [line]),
        "frames": frames, "page": page, "totalPages": pages, "framesPerPage": PAGE_SIZE,
        "nextPage": page.filter(|page| *page < pages).map(|page| page + 1),
        "inspect": { "pageArgs": ["rf", file.to_string_lossy(), "--page", "1"],
            "frameArgs": ["rf", file.to_string_lossy(), "--frame", selected[0].to_string()] },
    }))
}

impl ReviewSelection {
    /// `from` is the time in the recording that its times count from.
    fn render(&self, file: &Path, from: u64) -> Result<Value> {
        let at_ms = self.at_ms.iter().map(|ms| ms + from).collect::<Vec<_>>();
        let mut review = review_selected(
            file,
            self.page,
            self.frame,
            self.output.as_deref(),
            &self.frames,
            &at_ms,
        )?;
        for frame in review["frames"].as_array_mut().into_iter().flatten() {
            if from > 0 {
                let at = frame["timestampMs"].as_i64().unwrap_or_default();
                frame["relativeMs"] = json!(at - from as i64);
            }
        }
        Ok(review)
    }
}

/// Reviews a recording that has just ended; its times count from the last input
/// sent while it ran.
pub(crate) fn attach_review(recording: &mut Value, selection: &ReviewSelection) {
    let input = recording["inputMs"].as_u64().unwrap_or(0);
    // Finalize first: review failures must leave a successful recording usable.
    let result = recording
        .get("path")
        .and_then(Value::as_str)
        .context("Recording response has no video path")
        .and_then(|path| selection.render(Path::new(path), input));
    match result {
        Ok(review) => recording["review"] = review,
        Err(error) => recording["reviewError"] = json!(format!("{error:#}")),
    }
}

pub(crate) fn command(args: RecordReviewArgs) -> Result<()> {
    print_json_output(&args.review.render(&args.file, 0)?, false)
}

#[cfg(test)]
#[path = "recording_review_tests.rs"]
mod tests;
