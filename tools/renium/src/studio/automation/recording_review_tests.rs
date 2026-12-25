use super::*;
use std::path::PathBuf;

use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};
use openh264::encoder::{Encoder, EncoderConfig, IntraFramePeriod, Profile};
use openh264::formats::{RgbSliceU8, YUVBuffer};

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
    let sheet = review_selected(&video, None, None, None, &[6, 7, 12], &[]).unwrap();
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
    assert_eq!(milliseconds(1, 3), Some(333));
    assert_eq!(milliseconds(2, 3), Some(667));
    assert_eq!(milliseconds(989, 29_970), Some(33));
    assert_eq!(milliseconds(u64::MAX, 1), None);
}
