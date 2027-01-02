use super::*;
use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
use openh264::encoder::{Encoder, EncoderConfig, IntraFramePeriod, Profile};
use openh264::formats::{RgbSliceU8, YUVBuffer};

fn review(
    video: &Path,
    page: Option<u32>,
    frame: Option<u32>,
    output: Option<PathBuf>,
) -> Result<Value> {
    let selection = ReviewSelection {
        page,
        frame,
        output,
        ..Default::default()
    };
    super::review(&[video], &selection, Tell::Pictures)
}

#[test]
fn a_film_goes_where_the_end_of_its_recording_says() {
    let fixture = Fixture::new();
    let film = fixture.video(5);
    let bytes = fs::read(&film).unwrap();
    let to = |path: PathBuf| ReviewSelection {
        output: Some(path),
        ..Default::default()
    };
    let place = fixture.0.join("a new folder").join("Film.MP4");
    let mut selection = to(place.clone());
    assert_eq!(
        film_path(&mut selection, true).unwrap(),
        Some(place.clone())
    );
    assert!(selection == ReviewSelection::default());
    for place in [&place, &place, &film] {
        let mut ended = json!({ "path": film });
        put_film(&mut ended, place).unwrap();
        assert_eq!(ended["path"], json!(place));
        assert_eq!(fs::read(place).unwrap(), bytes);
    }
    assert!(put_film(&mut json!({ "path": film }), &film.join("below.mp4")).is_err());
    assert!(put_film(&mut json!({ "video": false }), &place).is_err());
    assert_eq!(film_path(&mut to("sheet.png".into()), false).unwrap(), None);
    for (output, no_review) in [("sheet.png", true), ("film.mov", false), ("film", false)] {
        assert!(
            film_path(&mut to(output.into()), no_review).is_err(),
            "{output}"
        );
    }
}

/// When a film shows each picture, with its light on the left and on the right
/// and its two colors, and the pictures in the file that need no other.
pub(in super::super) type Shown = (Vec<(u64, [u8; 4])>, Vec<u32>);

pub(in super::super) fn shown(film: &Path) -> Result<Shown> {
    let mut video = Video::open(film)?;
    let all = (1..=video.times.len() as u32).collect::<Vec<_>>();
    let needed = video.needed(1, &all)?;
    let mut shown = video
        .times
        .iter()
        .map(|at| (*at, [0; 4]))
        .collect::<Vec<_>>();
    video.decode(&needed, |number, picture| {
        let (width, height) = picture.size;
        let light = |x| picture.planes[0][height / 2 * picture.strides[0] + x];
        let color =
            |plane: usize| picture.planes[plane][height / 4 * picture.strides[1] + width / 4];
        let points = [light(width / 4), light(width / 4 * 3), color(1), color(2)];
        shown[number as usize - 1].1 = points;
        Ok(())
    })?;
    Ok((shown, video.keys))
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(crate::app::output::automation_token("recording-review"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn video(&self, count: u32) -> PathBuf {
        self.video_sized(count, 64, 48)
    }

    fn video_sized(&self, count: u32, width: usize, height: usize) -> PathBuf {
        let path = self.0.join("clip with spaces.mp4");
        let mut encoder = Encoder::with_api_config(
            openh264::OpenH264API::from_source(),
            EncoderConfig::new()
                .profile(Profile::Baseline)
                .skip_frames(false)
                .intra_frame_period(IntraFramePeriod::from_num_frames(4)),
        )
        .unwrap();
        let mut writer = Mp4Writer::write_start(
            File::create(&path).unwrap(),
            &Mp4Config {
                major_brand: "isom".parse().unwrap(),
                minor_version: 512,
                compatible_brands: vec!["isom".parse().unwrap()],
                timescale: 1000,
            },
        )
        .unwrap();
        let mut start = 0;
        for index in 0..count {
            let color = if index % 2 == 0 {
                [240, 10, 10]
            } else {
                [10, 10, 240]
            };
            let mut rgb = color.repeat(width * height);
            if width >= 640 {
                // A moving bright square makes frame order visible in the contact sheet.
                let left = (index as usize * 13) % (width - 80);
                for y in height / 3..height / 3 + 80 {
                    for x in left..left + 80 {
                        rgb[(y * width + x) * 3..(y * width + x) * 3 + 3].fill(235);
                    }
                }
            }
            let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (width, height)));
            let bits = encoder.encode(&yuv).unwrap();
            let (mut sps, mut pps, mut bytes, mut sync) = (vec![], vec![], vec![], false);
            for layer in 0..bits.num_layers() {
                let layer = bits.layer(layer).unwrap();
                for nal in 0..layer.nal_count() {
                    let unit = layer.nal_unit(nal).unwrap();
                    let payload = if unit.starts_with(&[0, 0, 0, 1]) {
                        &unit[4..]
                    } else {
                        &unit[3..]
                    };
                    match payload[0] & 31 {
                        7 => sps = payload.to_vec(),
                        8 => pps = payload.to_vec(),
                        kind => {
                            sync |= kind == 5;
                            bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                            bytes.extend_from_slice(payload);
                        }
                    }
                }
            }
            if index == 0 {
                writer
                    .add_track(&TrackConfig::from(AvcConfig {
                        width: width as u16,
                        height: height as u16,
                        seq_param_set: sps,
                        pic_param_set: pps,
                    }))
                    .unwrap();
            }
            let duration = if index % 3 == 0 { 83 } else { 147 };
            writer
                .write_sample(
                    1,
                    &Mp4Sample {
                        start_time: start,
                        duration,
                        rendering_offset: 0,
                        is_sync: sync,
                        bytes: bytes.into(),
                    },
                )
                .unwrap();
            start += u64::from(duration);
        }
        writer.write_end().unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png_pixels(path: &Path) -> (png::OutputInfo, Vec<u8>) {
    let mut reader = png::Decoder::new(File::open(path).unwrap())
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).unwrap();
    (info, pixels)
}

#[test]
fn recording_review_covers_every_frame_with_timestamps_and_full_resolution() {
    let fixture = Fixture::new();
    let video = fixture.video(29);
    let original = fs::read(&video).unwrap();
    let overview = review(&video, None, None, None).unwrap();
    assert_eq!(overview["sampled"], true);
    assert_eq!(overview["frames"][0]["frame"], 1);
    assert_eq!(
        overview["frames"].as_array().unwrap().last().unwrap()["frame"],
        29
    );
    let mut numbers = Vec::new();
    for page in 1..=3 {
        let result = review(&video, Some(page), None, None).unwrap();
        assert_eq!(result["mode"], "page");
        assert_eq!(result["totalFrames"], 29);
        for item in result["frames"].as_array().unwrap() {
            numbers.push(item["frame"].as_u64().unwrap());
        }
        assert_eq!(
            result["nextPage"],
            if page < 3 {
                json!(page + 1)
            } else {
                Value::Null
            }
        );
    }
    assert_eq!(numbers, (1..=29).collect::<Vec<_>>());
    // Seek across GOPs, including the final P-frame; compare decoded colors, not only file existence.
    for frame in [1, 2, 12, 13, 28, 29] {
        let result = review(&video, None, Some(frame), None).unwrap();
        let (info, pixels) = png_pixels(Path::new(result["path"].as_str().unwrap()));
        assert_eq!((info.width, info.height), (64, 48));
        let expected_channel = if frame % 2 == 1 { 0 } else { 2 };
        assert!(
            pixels[expected_channel] > 190,
            "frame {frame}: {:?}",
            &pixels[..3]
        );
        assert!(pixels[1] < 50);
    }
    let second = review(&video, None, Some(2), None).unwrap();
    assert_eq!(second["frames"][0]["timestampMs"], 83);
    assert_eq!(fs::read(video).unwrap(), original);
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn the_overview_takes_keyframes_that_lie_close_by() {
    let times = (0..3600)
        .map(|frame| frame * 1000 / 60)
        .collect::<Vec<u64>>();
    let keys = (0..30).map(|key| key * 120 + 1).collect::<Vec<u32>>();
    let shown = selection(&times, &keys, None, None).unwrap();
    assert_eq!((shown.len(), shown[0], shown[11]), (12, 1, 3600));
    assert!(shown[..11].iter().all(|frame| keys.contains(frame)));
    let shown = selection(&times[..360], &keys[..3], None, None).unwrap();
    assert_eq!(shown[..5], [1, 33, 66, 98, 131]);
}

#[test]
fn recording_review_reads_a_stream_whose_pictures_arrive_one_sample_late() {
    let fixture = Fixture::new();
    let video = fixture.0.join("delayed.mp4");
    fs::write(&video, include_bytes!("fixtures/delayed-pictures.mp4")).unwrap();
    let lit = |path: &Value, x: usize| {
        let (info, pixels) = png_pixels(Path::new(path.as_str().unwrap()));
        assert_eq!((info.width, info.height), (192, 128));
        pixels[(64 * 192 + x) * 3 + 1] > 150
    };
    for (frame, inside, outside) in [(1, 28, 68), (7, 100, 60), (8, 112, 72), (12, 160, 120)] {
        let result = review(&video, None, Some(frame), None).unwrap();
        assert!(lit(&result["path"], inside), "frame {frame}");
        assert!(!lit(&result["path"], outside), "frame {frame}");
    }
    let picked = ReviewSelection {
        frames: vec![6, 7, 12],
        ..Default::default()
    };
    let sheet = super::review(&[&video], &picked, Tell::Pictures).unwrap();
    let frames = sheet["frames"].as_array().unwrap();
    assert_eq!(
        frames
            .iter()
            .map(|f| f["frame"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [6, 7, 12]
    );
    assert_eq!(review(&video, None, None, None).unwrap()["totalFrames"], 12);
}

/// The encoder of a Mac stores the pictures 1 2 3 4 5 as 1 5 3 2 4.
#[test]
fn a_film_of_a_mac_gives_the_picture_that_was_asked_for() {
    let fixture = Fixture::new();
    let video = fixture.0.join("layered.mp4");
    fs::write(&video, include_bytes!("fixtures/layered-pictures.mp4")).unwrap();
    // A white bar goes to the right, about 43 pixels with each picture.
    let bar = [414, 455, 498, 541, 583, 624, 667, 710, 754, 794, 837];
    for (frame, at) in (1..).zip(bar) {
        let result = review(&video, None, Some(frame), None).unwrap();
        let (info, pixels) = png_pixels(Path::new(result["path"].as_str().unwrap()));
        let row = &pixels[info.height as usize / 2 * info.width as usize * 3..];
        let lit = (0..info.width as usize).find(|x| row[x * 3] > 126).unwrap();
        let lit = lit * 1280 / info.width as usize;
        assert!(lit.abs_diff(at) < 8, "frame {frame}: {lit}, not {at}");
    }
}

#[test]
fn recording_review_seeks_only_to_keyframes_that_restart_the_stream() {
    let fixture = Fixture::new();
    let video = fixture.0.join("refresh.mp4");
    fs::write(
        &video,
        include_bytes!("fixtures/keyframes-without-restart.mp4"),
    )
    .unwrap();
    for (frame, inside, outside) in [(14, 38, 70), (30, 70, 40)] {
        let result = review(&video, None, Some(frame), None).unwrap();
        let (_, pixels) = png_pixels(Path::new(result["path"].as_str().unwrap()));
        let lit = |x: usize| pixels[(32 * 96 + x) * 3 + 1] > 150;
        assert!(lit(inside) && !lit(outside), "frame {frame}");
    }
    assert_eq!(review(&video, None, None, None).unwrap()["totalFrames"], 36);
}

#[test]
fn recording_review_refuses_a_trimmed_video_and_rounds_frame_times() {
    let fixture = Fixture::new();
    let video = fixture.0.join("trimmed.mp4");
    fs::write(&video, include_bytes!("fixtures/trimmed.mp4")).unwrap();
    let error = review(&video, None, None, None).unwrap_err();
    assert!(format!("{error:#}").contains("edit list"), "{error:#}");
    for (mark, at, value, cause) in [
        (b"avc1", 3, b'3', "avc1"),
        (b"stss", 15, 2, "starts with a keyframe"),
    ] {
        let mut film = include_bytes!("fixtures/keyframes-without-restart.mp4").to_vec();
        let found = film.windows(4).rposition(|bytes| bytes == mark).unwrap();
        film[found + at] = value;
        fs::write(&video, film).unwrap();
        let error = format!("{:#}", review(&video, None, None, None).unwrap_err());
        assert!(error.contains(cause), "{error}");
    }
    assert_eq!(milliseconds(1, 3), Some(333));
    assert_eq!(milliseconds(2, 3), Some(667));
    assert_eq!(milliseconds(989, 29_970), Some(33));
    assert_eq!(milliseconds(u64::MAX, 1), None);
}

fn selected(videos: &[&Path], selection: &ReviewSelection) -> Value {
    super::review(videos, selection, Tell::Pictures).unwrap()
}

fn numbers(value: &Value) -> Vec<u64> {
    let items = value.as_array().unwrap().iter();
    items.map(|item| item.as_u64().unwrap()).collect()
}

#[test]
fn films_stand_side_by_side_with_a_row_for_each_moment() {
    let fixture = Fixture::new();
    let long = fixture.0.join("long.mp4");
    fs::rename(fixture.video(29), &long).unwrap();
    let short = fixture.video(9);
    let compared = selected(&[&long, &short], &ReviewSelection::default());
    assert_eq!(compared["mode"], "compare");
    assert_eq!(compared["columns"].as_array().unwrap().len(), 2);
    let rows = numbers(&compared["rowsMs"]);
    assert_eq!((rows.len(), rows[0]), (4, 0));
    assert!(rows[3] <= 1100, "both films show {rows:?}");
    let at = ReviewSelection {
        at_ms: vec![100, 0],
        ..Default::default()
    };
    let picked = selected(&[&long, &short], &at);
    assert_eq!(
        numbers(&picked["rowsMs"]),
        [83, 0],
        "in the order asked for"
    );
    let (info, pixels) = png_pixels(Path::new(picked["path"].as_str().unwrap()));
    let row = info.height as usize / 2;
    let shown = |x: usize, y: usize| pixels[(y * info.width as usize + x) * 3];
    let half = info.width as usize / 2;
    assert!(shown(9, 9) < 60 && shown(half + 9, 9) < 60, "blue in both");
    assert!(shown(9, row + 9) > 190 && shown(half + 9, row + 9) > 190);
}

#[test]
fn a_part_and_many_moments_are_shown() {
    let fixture = Fixture::new();
    let video = fixture.video(29);
    let corner = ReviewSelection {
        frame: Some(1),
        crop: Some("0.5,0.5,0.5,0.5".into()),
        ..Default::default()
    };
    let corner = selected(&[&video], &corner);
    let (info, _) = png_pixels(Path::new(corner["path"].as_str().unwrap()));
    assert_eq!((info.width, info.height), (32, 24));
    let many = ReviewSelection {
        frames: (1..=20).collect(),
        ..Default::default()
    };
    let many = selected(&[&video], &many);
    assert_eq!(many["frames"].as_array().unwrap().len(), 20);
    assert_eq!(many["more"].as_array().unwrap().len(), 1);
    assert!(Path::new(many["more"][0].as_str().unwrap()).exists());
}

#[test]
fn where_a_film_stands_still_is_told() {
    let mut times = (0..100).map(|at| at * 50).collect::<Vec<u64>>();
    assert_eq!(super::gaps(&times, 5000), None);
    times.drain(41..47);
    assert_eq!(
        super::gaps(&times, 5400),
        Some(vec![
            "0.35 s without a new picture from 2.00 s".to_string(),
            "0.45 s without a new picture from 4.95 s".to_string(),
        ])
    );
    let slow = (0..20).map(|at| at * 1000).collect::<Vec<u64>>();
    assert_eq!(super::gaps(&slow, 20_000), None);
    let torn = (0..90).map(|at| at * 16 + at / 10 * 200);
    let told = super::gaps(&torn.collect::<Vec<u64>>(), 3056).unwrap();
    assert_eq!(told.len(), 6);
    assert_eq!(told[5], "and 3 shorter, 0.65 s in all");
}

#[test]
fn what_a_film_knows_is_told_and_shown_with_it() {
    use crate::studio::automation::recording_jumps::{Jump, Jumps, Kind};
    let fixture = Fixture::new();
    let video = fixture.video(29);
    let plain = fs::read(&video).unwrap();
    assert_eq!(Notes::of(&video), None);
    let mut jumps = Jumps::default();
    for step in 0..60u64 {
        let ground = 40 + (step / 4) as u8;
        let mut luma = vec![128; 640 * 360 / 2 * 3];
        luma[..640 * 360].fill(ground);
        if step == 20 {
            for row in luma.chunks_exact_mut(640).skip(100).take(120) {
                row[200..400].fill(220);
            }
        }
        jumps.see(&luma, (640, 360), step);
    }
    let mut jumps = jumps.end();
    assert_eq!(jumps.len(), 1);
    jumps.push(Jump::new(31, Kind::Back(34), [0.5, 0.25, 0.1, 0.2], 300.0));
    let notes = Notes {
        server_time: 1000.5,
        level: Some(8),
        jumps,
    };
    notes.add_to(&video).unwrap();
    assert_eq!(json!(Notes::of(&video)), json!(notes));
    assert!(fs::read(&video).unwrap().starts_with(&plain));
    let told = selected(&[&video], &ReviewSelection::default());
    let lines = told["jumps"].as_array().unwrap();
    let line = lines[0].as_str().unwrap();
    assert!(
        line.starts_with("#21 ") && line.contains("for one frame"),
        "{line}"
    );
    let line = lines[1].as_str().unwrap();
    assert!(
        line.starts_with("#31 ") && line.contains("32,12,6,10: what moves jerks back and goes on"),
        "{line}"
    );
    assert!(Path::new(told["jumpsPicture"].as_str().unwrap()).exists());
    let page = |jumps| ReviewSelection {
        jumps: Some(jumps),
        ..Default::default()
    };
    let first = selected(&[&video], &page(1));
    assert_eq!(first["jumps"], told["jumps"]);
    assert!(first["totalPages"].is_null(), "{first}");
    let past = selected(&[&video], &page(2));
    assert_eq!(past["jumps"], "no more than on the pages before");
    let length = told["durationMs"].as_f64().unwrap() / 1000.0;
    let [from, to] = [0, 1].map(|end| told["gameTime"][end].as_f64().unwrap());
    assert!(
        from == 1000.5 && (to - from - length).abs() < 0.002,
        "{told}"
    );
    assert_eq!(told["level"], 8);
    for selection in [None, Some(&ReviewSelection::default())] {
        let mut ended = json!({ "path": video });
        super::attach_review(&mut ended, selection);
        assert_eq!(ended["gameTime"], told["gameTime"]);
        assert_eq!(ended["level"], 8);
        assert!(ended["review"].get("level").is_none(), "{ended}");
    }
    let edit = Notes {
        level: Some(0),
        ..Default::default()
    };
    let elsewhere = Fixture::new();
    let other = elsewhere.video(29);
    edit.add_to(&other).unwrap();
    let both = selected(&[&video, &other], &ReviewSelection::default());
    assert_eq!(both["level"], json!([8, "automatic"]));
    assert_eq!(both["gameTime"][1], Value::Null);
    let at = |at| ReviewSelection {
        at_game: vec![at],
        ..Default::default()
    };
    assert_eq!(selected(&[&video], &at(1000.6))["frames"][0]["frame"], 2);
    let gone = super::review(&[&video], &at(999.0), Tell::Pictures).unwrap_err();
    assert!(gone.to_string().contains("is not in this film"), "{gone}");
}
