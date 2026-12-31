//! Pictures at the size a reply shows them.
use std::borrow::Cow;

use anyhow::{Context, Result, ensure};

/// Claude pays one token for each square of this many pixels a side that a
/// picture touches, and shrinks one with a longer side than `LONGEST`.
const SQUARE: usize = 28;
const LONGEST: usize = 1568;

/// The tokens a picture in a reply may cost. A 2199 x 886 capture goes out at
/// 1391 x 560, where random words in size 9 text were all read back; at 800
/// tokens size 11 text was misread, and the full capture costs twice as much.
const TOKENS: usize = 1000;

fn tokens(width: usize, height: usize) -> usize {
    width.div_ceil(SQUARE) * height.div_ceil(SQUARE)
}

/// The largest size within the budget that keeps the picture's shape, where
/// the picture is larger than that.
fn fitted(width: usize, height: usize) -> Option<(usize, usize)> {
    let fits = |w: usize, h: usize| tokens(w, h) <= TOKENS && w.max(h) <= LONGEST;
    if width == 0 || height == 0 || fits(width, height) {
        return None;
    }
    let shape = height as f64 / width as f64;
    let area = (TOKENS * SQUARE * SQUARE) as f64;
    let widest = ((area / shape).sqrt() as usize + SQUARE).min(width);
    (1..=widest)
        .rev()
        .map(|w| (w, ((w as f64 * shape).round() as usize).max(1)))
        .find(|&(w, h)| fits(w, h))
}

/// A PNG made small enough for a reply, with its width before and after;
/// `None` for one that is as it is.
pub(crate) fn for_reply(png: &[u8]) -> Result<Option<(Vec<u8>, usize, usize)>> {
    let mut decoder = png::Decoder::new(png);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("Not a PNG")?;
    let from = reader.info().size();
    let from = (from.0 as usize, from.1 as usize);
    let Some(to) = fitted(from.0, from.1) else {
        return Ok(None);
    };
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels)?;
    let small = area_average(&pixels, from, to, frame.color_type.samples());
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, to.0 as u32, to.1 as u32);
    encoder.set_color(frame.color_type);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(crate::studio::CAPTURE_PNG_FILTER);
    encoder.write_header()?.write_image_data(&small)?;
    Ok(Some((bytes, from.0, to.0)))
}

/// The pixels of a PNG with four channels, and its size.
pub(crate) fn rgba(png: &[u8]) -> Result<(Vec<u8>, (usize, usize))> {
    let mut decoder = png::Decoder::new(png);
    decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("Not a PNG")?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels)?;
    anyhow::ensure!(frame.color_type == png::ColorType::Rgba, "A PNG in gray");
    Ok((pixels, (frame.width as usize, frame.height as usize)))
}

/// The pixels each output pixel covers, with how much of each it covers, or
/// where it is one of more, the two it lies between; the shares of one output
/// pixel add up to `from`.
fn covered(from: usize, to: usize) -> Vec<Vec<(usize, u64)>> {
    if to > from {
        let between = |index: usize| {
            let past = ((2 * index + 1) * from).saturating_sub(to);
            let (at, share) = (past / (2 * to), past % (2 * to) * from / (2 * to));
            let next = (at + 1).min(from - 1);
            vec![(at, (from - share) as u64), (next, share as u64)]
        };
        return (0..to).map(between).collect();
    }
    (0..to)
        .map(|index| {
            let (start, end) = (index * from, (index + 1) * from);
            (start / to..end.div_ceil(to))
                .map(|at| {
                    let share = end.min((at + 1) * to) - start.max(at * to);
                    (at, share as u64)
                })
                .collect()
        })
        .collect()
}

/// `source` at another size, every output pixel the average of the area it
/// covers, which keeps thin UI strokes when shrinking.
pub(crate) fn area_average(
    source: &[u8],
    from: (usize, usize),
    to: (usize, usize),
    channels: usize,
) -> Vec<u8> {
    let across = covered(from.0, to.0);
    let narrowed = |row: usize| {
        let row = &source[row * from.0 * channels..][..from.0 * channels];
        let mut line = Vec::with_capacity(to.0 * channels);
        for pixels in &across {
            for channel in 0..channels {
                let shares = pixels.iter();
                line.push(
                    shares
                        .map(|(at, share)| u64::from(row[at * channels + channel]) * share)
                        .sum::<u64>(),
                );
            }
        }
        line
    };
    let whole = (from.0 * from.1) as u64;
    let mut output = Vec::with_capacity(to.0 * to.1 * channels);
    let mut last = (usize::MAX, Vec::new());
    for rows in covered(from.1, to.1) {
        let mut sums = vec![0; to.0 * channels];
        for (row, share) in rows {
            if last.0 != row {
                last = (row, narrowed(row));
            }
            for (sum, value) in sums.iter_mut().zip(&last.1) {
                *sum += value * share;
            }
        }
        output.extend(sums.iter().map(|sum| ((sum + whole / 2) / whole) as u8));
    }
    output
}

/// Left, top, width and height in pixels.
pub(crate) type Region = [usize; 4];

/// The part of a picture that `X,Y,WIDTH,HEIGHT` names, as shares of it: given
/// in its pixels, in those of a copy that is so many wide with `@WIDTH`, or as
/// shares already. None where it names something else.
fn named_part(crop: &str, (width, height): (usize, usize)) -> Option<[f64; 4]> {
    let (numbers, shown) = match crop.split_once('@') {
        Some((numbers, shown)) => (numbers, shown.trim().parse::<f64>().ok()?),
        None => (crop, width as f64),
    };
    let numbers = numbers.split(',').map(|number| number.trim().parse());
    let numbers = numbers.collect::<Result<Vec<f64>, _>>().ok()?;
    let [left, top, wide, high] = <[f64; 4]>::try_from(numbers).ok()?;
    if [left, top, wide, high].iter().all(|number| *number <= 1.0) {
        return Some([left, top, wide, high]);
    }
    let tall = shown * height as f64 / width as f64;
    Some([left / shown, top / tall, wide / shown, high / tall])
}

/// Whether `--crop` names a part of the picture and not something on the screen.
pub(crate) fn is_part(crop: &str) -> bool {
    named_part(crop, (1, 1)).is_some()
}

pub(crate) fn shares(crop: &str, size: (usize, usize)) -> Result<[f64; 4]> {
    let [left, top, wide, high] = named_part(crop, size).context(
        "--crop takes X,Y,WIDTH,HEIGHT here, in pixels, in those of a smaller copy (100,50,300,200@1148) or as shares of the picture (0.25,0,0.5,1)",
    )?;
    ensure!(
        left >= 0.0 && top >= 0.0 && left < 1.0 && top < 1.0 && wide > 0.0 && high > 0.0,
        "--crop {crop} is not in the picture, which has {}x{}",
        size.0,
        size.1
    );
    Ok([left, top, wide.min(1.0 - left), high.min(1.0 - top)])
}

pub(crate) fn region([left, top, wide, high]: [f64; 4], (width, height): (usize, usize)) -> Region {
    let along = |from: f64, length: f64, all: usize| {
        let start = ((from * all as f64).round() as usize).min(all - 1);
        let length = (length * all as f64).round() as usize;
        (start, length.clamp(1, all - start))
    };
    let ((left, wide), (top, high)) = (along(left, wide, width), along(top, high, height));
    [left, top, wide, high]
}

/// This part of a picture that is `width` wide.
pub(crate) fn cut(
    pixels: &[u8],
    (width, channels): (usize, usize),
    [left, top, wide, high]: Region,
) -> Cow<'_, [u8]> {
    if wide == width {
        return Cow::Borrowed(&pixels[top * width * channels..(top + high) * width * channels]);
    }
    let row = |y: usize| &pixels[(y * width + left) * channels..][..wide * channels];
    (top..top + high)
        .map(row)
        .collect::<Vec<_>>()
        .concat()
        .into()
}

/// The middle of a picture in the shape of `size` and at that size, and how
/// many times larger than drawn it came out.
pub(crate) fn cut_to(
    rgba: &[u8],
    (width, height): (usize, usize),
    size: (usize, usize),
) -> (Vec<u8>, f64) {
    let fits = (width as f64 / size.0 as f64).min(height as f64 / size.1 as f64);
    let side = |side: usize, most: usize| ((side as f64 * fits).round() as usize).clamp(1, most);
    let (across, down) = (side(size.0, width), side(size.1, height));
    let (left, top) = ((width - across) / 2, (height - down) / 2);
    let cut = cut(rgba, (width, 4), [left, top, across, down]);
    (area_average(&cut, (across, down), size, 4), 1. / fits)
}

/// Writes digits, letters (all as capitals) and `#`, `:`, `.`, `-` and `_` into
/// 8-bit pixels, 12 of them a character and 14 high; no system fonts are needed.
pub(crate) fn write_label(
    pixels: &mut [u8],
    (width, channels): (usize, usize),
    (x, y): (usize, usize),
    text: &str,
) {
    const GLYPHS: [(u8, [u8; 5]); 41] = [
        (b'0', [62, 81, 73, 69, 62]),
        (b'1', [0, 66, 127, 64, 0]),
        (b'2', [66, 97, 81, 73, 70]),
        (b'3', [33, 65, 69, 75, 49]),
        (b'4', [24, 20, 18, 127, 16]),
        (b'5', [39, 69, 69, 69, 57]),
        (b'6', [60, 74, 73, 73, 48]),
        (b'7', [1, 113, 9, 5, 3]),
        (b'8', [54, 73, 73, 73, 54]),
        (b'9', [6, 73, 73, 41, 30]),
        (b'#', [20, 127, 20, 127, 20]),
        (b':', [0, 54, 54, 0, 0]),
        (b'.', [0, 96, 96, 0, 0]),
        (b'-', [8, 8, 8, 8, 8]),
        (b'_', [64, 64, 64, 64, 64]),
        (b'A', [126, 17, 17, 17, 126]),
        (b'B', [127, 73, 73, 73, 54]),
        (b'C', [62, 65, 65, 65, 34]),
        (b'D', [127, 65, 65, 34, 28]),
        (b'E', [127, 73, 73, 73, 65]),
        (b'F', [127, 9, 9, 9, 1]),
        (b'G', [62, 65, 73, 73, 122]),
        (b'H', [127, 8, 8, 8, 127]),
        (b'I', [0, 65, 127, 65, 0]),
        (b'J', [32, 64, 65, 63, 1]),
        (b'K', [127, 8, 20, 34, 65]),
        (b'L', [127, 64, 64, 64, 64]),
        (b'M', [127, 2, 12, 2, 127]),
        (b'N', [127, 4, 8, 16, 127]),
        (b'O', [62, 65, 65, 65, 62]),
        (b'P', [127, 9, 9, 9, 6]),
        (b'Q', [62, 65, 81, 33, 94]),
        (b'R', [127, 9, 25, 41, 70]),
        (b'S', [70, 73, 73, 73, 49]),
        (b'T', [1, 1, 127, 1, 1]),
        (b'U', [63, 64, 64, 64, 63]),
        (b'V', [31, 32, 64, 32, 31]),
        (b'W', [63, 64, 56, 64, 63]),
        (b'X', [99, 20, 8, 20, 99]),
        (b'Y', [7, 8, 112, 8, 7]),
        (b'Z', [97, 81, 73, 69, 67]),
    ];
    for (index, byte) in text.bytes().enumerate() {
        let Some((_, glyph)) = GLYPHS
            .iter()
            .find(|(known, _)| *known == byte.to_ascii_uppercase())
        else {
            continue;
        };
        for (column, row) in (0..10).flat_map(|column| (0..14).map(move |row| (column, row))) {
            let px = x + index * 12 + column;
            if glyph[column / 2] & (1 << (row / 2)) != 0 && px < width {
                let at = ((y + row) * width + px) * channels;
                if let Some(pixel) = pixels.get_mut(at..at + 3) {
                    pixel.fill(235);
                }
            }
        }
    }
}

#[test]
fn a_label_shows_each_letter_and_number() {
    let drawn = (b'0'..=b'9')
        .chain(b'a'..=b'z')
        .chain(*b"-_:.#")
        .map(|byte| {
            let mut pixels = vec![0; 12 * 14 * 3];
            write_label(&mut pixels, (12, 3), (0, 0), &char::from(byte).to_string());
            assert!(pixels.contains(&235), "{}", char::from(byte));
            pixels
        });
    let drawn = drawn.collect::<std::collections::HashSet<_>>();
    assert_eq!(drawn.len(), 41);
}

#[test]
fn a_part_is_named_in_pixels_of_the_picture_or_of_a_copy_or_in_shares() {
    let size = (1920, 1080);
    for crop in [
        "480,270,960,540",
        "240,135,480,270@960",
        "0.25, 0.25, 0.5, 0.5",
    ] {
        assert_eq!(
            region(shares(crop, size).unwrap(), size),
            [480, 270, 960, 540],
            "{crop}"
        );
    }
    let past = shares("1800,1000,400,400", size).unwrap();
    assert_eq!(region(past, size), [1800, 1000, 120, 80]);
    assert_eq!(
        region(shares("0,0,1,1", size).unwrap(), size),
        [0, 0, 1920, 1080]
    );
    for crop in ["2000,0,10,10", "0,0,0,10", "-5,0,10,10"] {
        assert!(shares(crop, size).is_err(), "{crop}");
    }
    assert!(!is_part("Main.Shop") && !is_part("1,2,3") && is_part("1,2,3,4"));
    let pixels = (0..12).collect::<Vec<u8>>();
    assert_eq!(*cut(&pixels, (4, 1), [1, 1, 2, 2]), [5, 6, 9, 10]);
    assert_eq!(*cut(&pixels, (4, 1), [0, 1, 4, 1]), [4, 5, 6, 7]);
}

#[test]
fn a_picture_is_shrunk_to_the_budget_and_keeps_its_shape_and_colors() {
    for (size, expected) in [
        ((2199, 886), Some((1391, 560))),
        ((1920, 1080), Some((1148, 646))),
        ((3840, 2160), Some((1148, 646))),
        ((402, 874), None),
        ((896, 868), None),
        ((6000, 300), Some((1568, 78))),
    ] {
        let fitted = fitted(size.0, size.1);
        assert_eq!(fitted, expected, "{size:?}");
        let (width, height) = fitted.unwrap_or(size);
        assert!(tokens(width, height) <= TOKENS);
    }
    assert_eq!(
        area_average(&[0, 90, 30, 60, 60, 0], (3, 2), (2, 1), 1),
        [45, 35]
    );
    assert_eq!(area_average(&[9, 8, 7, 6], (1, 1), (1, 1), 4), [9, 8, 7, 6]);
    assert_eq!(
        area_average(&[0, 80, 80, 80], (4, 1), (8, 1), 1),
        [0, 20, 60, 80, 80, 80, 80, 80]
    );
    let gray = |light: [u8; 4]| light.iter().flat_map(|l| [*l; 4]).collect::<Vec<_>>();
    let row = gray([9, 40, 60, 9]);
    assert_eq!(cut_to(&row, (4, 1), (1, 1)).0, [40; 4]);
    let (large, times) = cut_to(&row, (4, 1), (4, 2));
    assert_eq!((large.len(), times), (32, 2.));

    let mut full = Vec::new();
    let mut encoder = png::Encoder::new(&mut full, 2199, 886);
    encoder.set_color(png::ColorType::Rgba);
    let pixels = [200, 100, 50, 255].repeat(2199 * 886);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    let (small, from, to) = for_reply(&full).unwrap().unwrap();
    assert_eq!((from, to), (2199, 1391));
    let mut reader = png::Decoder::new(&small[..]).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (1391, 560));
    assert!(pixels.chunks_exact(4).all(|p| p == [200, 100, 50, 255]));
    assert!(for_reply(&small).unwrap().is_none());
    assert!(for_reply(b"image").is_err());
}
