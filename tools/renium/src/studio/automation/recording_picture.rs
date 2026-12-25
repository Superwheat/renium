//! What a recording encodes: pictures in NV12, with the colors of HD video,
//! which are those of BT.709 from 16 to 235.
use std::sync::Arc;

use anyhow::{Result, ensure};
use rayon::prelude::*;

use crate::studio::film::Drawn;
use crate::studio::input::Pixels;

#[derive(Clone)]
pub(super) enum Picture {
    /// Four bytes a pixel, red first, or blue first as a window has them.
    Pixels {
        size: (usize, usize),
        bytes: Arc<Vec<u8>>,
        bgra: bool,
    },
    /// In NV12 already, as Studio's graphics card turned it.
    Drawn(Arc<Drawn>),
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        let (one, two) = (self.bytes(), other.bytes());
        self.size() == other.size() && (std::ptr::eq(one, two) || one == two)
    }
}

impl Picture {
    pub(super) fn new((width, height, bytes): Pixels, bgra: bool) -> Result<Self> {
        let size = (width as usize, height as usize);
        ensure!(
            bytes.len() == size.0 * size.1 * 4,
            "A recorded picture of {width}x{height} has {} bytes",
            bytes.len()
        );
        ensure!(size.0 > 1 && size.1 > 1, "Recording window is too small");
        let bytes = Arc::new(bytes);
        Ok(Self::Pixels { size, bytes, bgra })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            Self::Pixels { bytes, .. } => bytes,
            Self::Drawn(drawn) => drawn,
        }
    }

    /// Its size in a video, where both sides are even.
    pub(super) fn size(&self) -> (usize, usize) {
        let (width, height) = match self {
            Self::Pixels { size, .. } => *size,
            Self::Drawn(drawn) => (drawn.width, drawn.height),
        };
        (width & !1, height & !1)
    }

    /// Its planes in a video of this size, made in `room` where they have to be
    /// made. One of another size lies in the middle of black.
    pub(super) fn planes<'a>(&'a self, size: (usize, usize), room: &'a mut Vec<u8>) -> &'a [u8] {
        let (width, height) = size;
        if self.size() != size {
            let mut own = Vec::new();
            let own = self.planes(self.size(), &mut own);
            fit(own, self.size(), room, size);
            return room;
        }
        room.resize(width * height / 2 * 3, 0);
        match self {
            Self::Drawn(drawn) if drawn.pitch == width => return drawn,
            Self::Drawn(drawn) => {
                let rows = room.chunks_exact_mut(width);
                for (to, from) in rows.zip(drawn.chunks_exact(drawn.pitch)) {
                    to.copy_from_slice(&from[..width]);
                }
            }
            Self::Pixels { size, bytes, bgra } => turn(bytes, size.0, *bgra, room, width, height),
        }
        room
    }
}

fn turn(pixels: &[u8], across: usize, bgra: bool, out: &mut [u8], width: usize, height: usize) {
    let (red, blue) = if bgra { (2, 0) } else { (0, 2) };
    let (luma, chroma) = out.split_at_mut(width * height);
    (luma.par_chunks_mut(width * 2))
        .zip(chroma.par_chunks_mut(width))
        .zip(pixels.par_chunks(across * 8))
        .for_each(|((luma, chroma), rows)| {
            let (top, bottom) = rows.split_at(across * 4);
            let (luma_top, luma_bottom) = luma.split_at_mut(width);
            for left in (0..width).step_by(2) {
                let mut sum = [0i32; 3];
                for (row, luma) in [(top, &mut *luma_top), (bottom, &mut *luma_bottom)] {
                    for x in left..left + 2 {
                        let pixel = &row[x * 4..x * 4 + 4];
                        let [r, g, b] = [red, 1, blue].map(|at| i32::from(pixel[at]));
                        luma[x] = ((11966 * r + 40254 * g + 4064 * b + (33 << 15)) >> 16) as u8;
                        sum = [sum[0] + r, sum[1] + g, sum[2] + b];
                    }
                }
                let [r, g, b] = sum;
                let middle = 257 << 17;
                chroma[left] = ((28784 * b - 6596 * r - 22188 * g + middle) >> 18) as u8;
                chroma[left + 1] = ((28784 * r - 26145 * g - 2639 * b + middle) >> 18) as u8;
            }
        });
}

fn fit(from: &[u8], own: (usize, usize), to: &mut Vec<u8>, size: (usize, usize)) {
    let scale = (size.0 as f64 / own.0 as f64).min(size.1 as f64 / own.1 as f64);
    let side = |own: usize| ((own as f64 * scale) as usize & !1).max(2);
    let fitted = (side(own.0), side(own.1));
    let corner = (
        ((size.0 - fitted.0) / 2) & !1,
        ((size.1 - fitted.1) / 2) & !1,
    );
    to.clear();
    to.resize(size.0 * size.1, 16);
    to.resize(size.0 * size.1 / 2 * 3, 128);
    let (from_luma, from_chroma) = from.split_at(own.0 * own.1);
    let (luma, chroma) = to.split_at_mut(size.0 * size.1);
    // The two values of a chroma sample stay together.
    for (from, to, each, down) in [(from_luma, luma, 1, 1), (from_chroma, chroma, 2, 2)] {
        for row in 0..fitted.1 / down {
            let from_row = row * own.1 / fitted.1 * own.0;
            let to_row = (corner.1 / down + row) * size.0 + corner.0;
            for column in 0..fitted.0 / each {
                let source = from_row + column * own.0 / fitted.0 * each;
                let target = to_row + column * each;
                to[target..target + each].copy_from_slice(&from[source..source + each]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planes(width: u32, height: u32, pixel: [u8; 4], bgra: bool) -> Vec<u8> {
        let pixels = pixel.repeat((width * height) as usize);
        let picture = Picture::new((width, height, pixels), bgra).unwrap();
        let mut room = Vec::new();
        picture.planes((4, 2), &mut room).to_vec()
    }

    #[test]
    fn a_picture_has_the_colors_of_hd_video() {
        for (color, [y, u, v]) in [
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 0], [16, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([0, 0, 255], [32, 240, 118]),
        ] {
            let [r, g, b] = color;
            let expected = [y, y, y, y, y, y, y, y, u, v, u, v];
            assert_eq!(planes(5, 3, [r, g, b, 255], false), expected, "{color:?}");
            assert_eq!(planes(4, 2, [b, g, r, 255], true), expected, "{color:?}");
        }
    }

    #[test]
    fn a_picture_of_another_size_lies_in_the_middle() {
        let made = planes(2, 2, [255, 0, 0, 255], false);
        assert_eq!(made, [63, 63, 16, 16, 63, 63, 16, 16, 102, 240, 128, 128]);
    }
}
