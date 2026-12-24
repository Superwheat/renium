//! What assets look like, side by side in one picture.
use std::io::Read;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use super::named::{ASKED_AT_ONCE, public};
use crate::cloud::{agent, read_many};
use crate::studio::automation::recording_review::Sheet;

const SIDE: usize = 250;
/// Light and dark textures both stand out on it, and so does a background
/// that should have been clear.
const GROUND: [u8; 3] = [74, 76, 84];
const MOST_BYTES: u64 = 4 * 1024 * 1024;

/// The addresses of Roblox's own pictures of `ids`; one it still draws is
/// waited for.
fn addresses(ids: &[(usize, u64)]) -> Result<Vec<Option<String>>> {
    let asked = ids.iter().map(|(_, id)| id.to_string());
    let asked = asked.collect::<Vec<_>>().join(",");
    let url = format!(
        "https://thumbnails.roblox.com/v1/assets?assetIds={asked}&returnPolicy=PlaceHolder&size={SIDE}x{SIDE}&format=Png"
    );
    let mut tries = 0;
    loop {
        let told = public(&url)?;
        let pictures = told["data"].as_array().context("Roblox gave no pictures")?;
        tries += 1;
        if tries < 4 && pictures.iter().any(|picture| picture["state"] == "Pending") {
            thread::sleep(Duration::from_millis(700));
            continue;
        }
        let address = |(_, id): &(usize, u64)| {
            let mut found = pictures.iter().filter(|picture| picture["targetId"] == *id);
            let picture = found.find(|picture| picture["state"] == "Completed")?;
            picture["imageUrl"].as_str().map(str::to_string)
        };
        return Ok(ids.iter().map(address).collect());
    }
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let answer = agent().get(url).timeout(Duration::from_secs(10)).call()?;
    answer
        .into_reader()
        .take(MOST_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The pixels of a PNG on the ground, at the size of a tile.
fn on_ground(png: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(png);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels)?;
    let samples = frame.color_type.samples();
    let solid = pixels[..frame.buffer_size()]
        .chunks_exact(samples)
        .flat_map(|pixel| {
            let (color, alpha) = match *pixel {
                [gray] => ([gray; 3], 255),
                [gray, alpha] => ([gray; 3], alpha),
                [r, g, b] => ([r, g, b], 255),
                [r, g, b, alpha] => ([r, g, b], alpha),
                _ => (GROUND, 255),
            };
            let alpha = u32::from(alpha);
            std::array::from_fn::<u8, 3, _>(|channel| {
                let over = u32::from(color[channel]) * alpha;
                ((over + u32::from(GROUND[channel]) * (255 - alpha)) / 255) as u8
            })
        })
        .collect::<Vec<_>>();
    let size = (frame.width as usize, frame.height as usize);
    ensure!(size.0.min(size.1) > 0, "The picture is empty");
    if size == (SIDE, SIDE) {
        return Ok(solid);
    }
    Ok(crate::system::picture::area_average(
        &solid,
        size,
        (SIDE, SIDE),
        3,
    ))
}

/// Writes Roblox's pictures of `ids` to `output`, each over its place in the
/// list and its id. Returns the ids it has no picture of.
pub(crate) fn sheet(ids: &[(usize, u64)], output: &Path) -> Result<Vec<u64>> {
    let addresses = addresses(ids)?;
    let drawn = read_many(ASKED_AT_ONCE, &addresses, |address| {
        on_ground(&fetch(address.as_deref().context("No picture")?)?)
    });
    let mut sheet = Sheet::new((SIDE, SIDE), ids.len(), true);
    let mut missing = Vec::new();
    for (index, ((place, id), (_, pixels))) in ids.iter().zip(drawn).enumerate() {
        match pixels {
            Ok(pixels) => sheet.add(index, &pixels, &format!("#{place} {id}")),
            Err(_) => missing.push(*id),
        }
    }
    sheet.save(output)?;
    Ok(missing)
}

#[test]
fn a_texture_is_drawn_on_the_ground_of_its_tile() {
    let texture = |kind: png::ColorType, side: u32, pixel: &[u8]| {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, side, side);
        encoder.set_color(kind);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels = pixel.repeat((side * side) as usize);
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        on_ground(&file).unwrap()
    };
    let side = SIDE as u32;
    for (kind, side, pixel, shown) in [
        (png::ColorType::Rgba, side, &[200, 100, 0, 0][..], GROUND),
        (
            png::ColorType::Rgba,
            420,
            &[200, 100, 0, 255],
            [200, 100, 0],
        ),
        (png::ColorType::GrayscaleAlpha, side, &[255, 0], GROUND),
        (png::ColorType::Rgb, side, &[9, 8, 7], [9, 8, 7]),
    ] {
        let tile = texture(kind, side, pixel);
        assert_eq!(tile.len(), SIDE * SIDE * 3);
        assert!(tile.chunks_exact(3).all(|pixel| pixel == shown), "{kind:?}");
    }
}
