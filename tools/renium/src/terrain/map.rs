//! The world from above, north (-Z) at the top: the ground in the colors of
//! its materials with its slopes shaded, what stands on it, and in signal
//! colors what is wrong with it.

use std::path::Path;

use anyhow::Result;
use rayon::prelude::*;
use serde_json::Value;

use super::grid::{MATERIALS, STUDS};
use super::judge::{Kind, Layers, Mark, Verdict};
use crate::app::profile::span;
use crate::project::place_diff_values::{ALL_TERRAIN_MATERIALS, decode_material_colors};
use crate::rbx::encode::json_numbers;
use crate::settings::bytecode::SettingsBytecodeInstance;
use crate::studio::input::write_png;
use crate::system::picture::write_number;

const SIDE: usize = 1024;
const NOTHING: [f32; 3] = [18., 18., 22.];

pub(super) struct Colors {
    ground: [[u8; 3]; MATERIALS.len()],
    water: [f32; 3],
}

impl Colors {
    pub(super) fn of(terrain: Option<&SettingsBytecodeInstance>) -> Self {
        let value = |name: &str| terrain?.properties.get(name);
        let given: Option<_> = value("MaterialColors").and_then(decode_material_colors);
        let mut ground = [[0; 3]; MATERIALS.len()];
        for material in ALL_TERRAIN_MATERIALS {
            let color = match &given {
                Some(colors) => colors.get_color(material),
                None => material.default_color(),
            };
            let name = format!("{material:?}");
            if let Some(at) = MATERIALS.iter().position(|known| *known == name) {
                ground[at] = [color.r, color.g, color.b];
            }
        }
        let water: Option<&Value> = value("WaterColor");
        let water = water.and_then(|color| json_numbers(color, "Color3", ["r", "g", "b"]));
        Self {
            ground,
            water: water
                .unwrap_or([0.05, 0.33, 0.36])
                .map(|share| share as f32 * 255.),
        }
    }

    fn column(&self, layers: &Layers, column: usize) -> [f32; 3] {
        let runs = layers.runs(column);
        let unseen = |kind| matches!(kind, Kind::Part(None) | Kind::Top(None));
        let Some(top) = runs.iter().rev().find(|run| !unseen(run.kind)) else {
            return NOTHING;
        };
        let shade = |color: [u8; 3]| {
            let light = 1. + layers.slope(column).map_or(0., |[x, z]| (x + z) * 0.35);
            color.map(|channel| f32::from(channel) * light.clamp(0.45, 1.5))
        };
        match top.kind {
            Kind::Ground(material) => shade(self.ground[usize::from(material)]),
            Kind::Part(color) | Kind::Top(color) => color.unwrap_or_default().map(f32::from),
            Kind::Water => {
                let bed = runs.iter().rev().find(|run| run.kind != Kind::Water);
                let Some(bed) = bed else { return self.water };
                let deep = ((top.high - bed.high) / 40.).clamp(0.35, 1.);
                let bed = match bed.kind {
                    Kind::Ground(material) => shade(self.ground[usize::from(material)]),
                    _ => NOTHING,
                };
                std::array::from_fn(|i| bed[i] + (self.water[i] - bed[i]) * deep)
            }
        }
    }
}

/// The distance of the coordinate lines, in studs: 1, 2 or 5 of a power of 10.
fn line_distance(studs: f32) -> i32 {
    let mut distance = 10;
    loop {
        for part in [1, 2, 5] {
            if studs / (distance * part) as f32 <= 8. {
                return distance * part;
            }
        }
        distance *= 10;
    }
}

pub(super) fn draw(layers: &Layers, colors: &Colors, verdict: &Verdict, path: &Path) -> Result<()> {
    let _span = span("terrain map");
    let longest = layers.wide.max(layers.deep);
    let shrink = longest.div_ceil(SIDE);
    let grow = (SIDE / longest).max(1);
    let (wide, deep) = (
        layers.wide.div_ceil(shrink) * grow,
        layers.deep.div_ceil(shrink) * grow,
    );
    let mut pixels = vec![255u8; wide * deep * 4];
    pixels
        .par_chunks_exact_mut(wide * 4)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
                let mut sum = [0.; 3];
                let mut count = 0.;
                for z in (y / grow * shrink..)
                    .take(shrink)
                    .take_while(|z| *z < layers.deep)
                {
                    for x in (x / grow * shrink..)
                        .take(shrink)
                        .take_while(|x| *x < layers.wide)
                    {
                        let color = colors.column(layers, z * layers.wide + x);
                        sum = std::array::from_fn(|i| sum[i] + color[i]);
                        count += 1.;
                    }
                }
                pixel[..3].copy_from_slice(&sum.map(|sum| (sum / count).clamp(0., 255.) as u8));
            }
        });
    let mut paint = |x: i64, y: i64, color: [u8; 3], share: f32| {
        if x < 0 || y < 0 || x >= wide as i64 || y >= deep as i64 {
            return;
        }
        let pixel = &mut pixels[(y as usize * wide + x as usize) * 4..][..3];
        for (channel, new) in pixel.iter_mut().zip(color) {
            *channel = (f32::from(*channel) * (1. - share) + f32::from(new) * share) as u8;
        }
    };
    let corner = |column: usize| {
        let at = [column % layers.wide, column / layers.wide];
        at.map(|at| (at / shrink * grow) as i64)
    };
    for (column, mark) in &verdict.marks {
        let color = match mark {
            Mark::Hole => [255, 0, 255],
            Mark::Unreached => [255, 30, 30],
            Mark::Trap => [255, 150, 0],
        };
        let [x, y] = corner(*column as usize);
        // Of a far world every column of a pixel paints it again.
        let share = if shrink > 1 { 0.4 } else { 0.6 };
        for (dx, dy) in (0..grow as i64).flat_map(|dy| (0..grow as i64).map(move |dx| (dx, dy))) {
            paint(x + dx, y + dy, color, share);
        }
    }
    let studs = |cell: usize| cell as f32 * STUDS;
    let distance = line_distance(studs(longest));
    let mut numbers = Vec::new();
    for (axis, (from, cells)) in [(layers.from[0], layers.wide), (layers.from[1], layers.deep)]
        .into_iter()
        .enumerate()
    {
        let from = from * STUDS as i32;
        let mut line = (from + distance - 1).div_euclid(distance) * distance;
        while ((line - from) as f32) < studs(cells) {
            let at = (line - from) as usize / 4 / shrink * grow;
            for along in 0..[deep, wide][axis] as i64 {
                let (x, y) = if axis == 0 {
                    (at as i64, along)
                } else {
                    (along, at as i64)
                };
                paint(x, y, [0; 3], 0.22);
            }
            // The corner belongs to the numbers along the top.
            match axis {
                0 => numbers.push((at + 3, 2, line)),
                _ if at > 14 => numbers.push((2, at + 3, line)),
                _ => {}
            }
            line += distance;
        }
    }
    for spawn in &verdict.spawns {
        let [x, y] = corner(*spawn);
        for along in -8..=8 {
            for across in -2..=2 {
                let color = if i64::abs(across) < 2 && i64::abs(along) < 8 {
                    [255; 3]
                } else {
                    [0; 3]
                };
                paint(x + along, y + across, color, 1.);
                if i64::abs(along) > 2 {
                    paint(x + across, y + along, color, 1.);
                }
            }
        }
    }
    for (x, y, number) in &numbers {
        for across in 0..number.to_string().len() * 12 + 2 {
            for down in 0..16 {
                paint((x + across) as i64 - 2, (y + down) as i64 - 1, [0; 3], 0.55);
            }
        }
    }
    for (x, y, number) in numbers {
        write_number(&mut pixels, (wide, 4), (x, y), &number.to_string());
    }
    write_png(path, wide as u32, deep as u32, &pixels, None)
}
