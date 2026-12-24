//! Turns the heights and shapes of a world file into voxels. Ground that lies
//! at a height h fills the cells whose middle is under it: a cell with its
//! middle at c is (h - c) / 4 full, as Studio draws and collides it. Water
//! stands as high as its cells are full.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Barrier, OnceLock};

use anyhow::{Result, anyhow, ensure};
use rayon::prelude::*;

use super::grid::{self, CHUNK_STUDS, Cell, SIDE, STUDS};
use super::world::{Plan, Shape, Source, Tile, World, blank_tile, read_column, write_column};
use crate::app::profile::span;

pub(super) type Chunks<'a> = BTreeMap<[i32; 3], Cow<'a, [u8]>>;

/// The material of the surface goes this deep, `under` lies below it.
const SKIN: f32 = 8.;
/// What lies this far under the lowest ground is air.
const DEPTH: f32 = 16.;

fn chunk_of(studs: f32) -> i32 {
    (studs / CHUNK_STUDS).floor() as i32
}

/// The middle of cell `y` of chunk `chunk`.
fn middle(chunk: i32, y: usize) -> f32 {
    (chunk * SIDE as i32 + y as i32) as f32 * STUDS + STUDS / 2.
}

fn share(studs: f32) -> u8 {
    ((studs / STUDS).clamp(0., 1.) * 255.).round() as u8
}

impl Shape {
    fn low(&self) -> f32 {
        let lows = self.points.iter().map(|[_, y, _, r]| y - r);
        lows.fold(f32::INFINITY, f32::min)
    }

    /// Its balls joined two by two, with the box of cells around each pair.
    fn pieces(&self) -> impl Iterator<Item = ([[f32; 4]; 2], [[i32; 2]; 3])> {
        (0..self.points.len().max(2) - 1).map(|at| {
            let ends = [
                self.points[at],
                self.points[(at + 1).min(self.points.len() - 1)],
            ];
            let radius = ends[0][3].max(ends[1][3]) + SKIN + STUDS;
            let span = std::array::from_fn(|axis| {
                let (a, b) = (ends[0][axis], ends[1][axis]);
                [a.min(b) - radius, a.max(b) + radius].map(|studs| (studs / STUDS).floor() as i32)
            });
            (ends, span)
        })
    }
}

/// How far a point is outside the joined balls, negative inside them.
fn outside([a, b]: [[f32; 4]; 2], at: [f32; 3]) -> f32 {
    let way: [f32; 3] = std::array::from_fn(|i| b[i] - a[i]);
    let from: [f32; 3] = std::array::from_fn(|i| at[i] - a[i]);
    let dot = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let t = (dot(from, way) / dot(way, way).max(1e-6)).clamp(0., 1.);
    let off: [f32; 3] = std::array::from_fn(|i| from[i] - way[i] * t);
    dot(off, off).sqrt() - (a[3] + (b[3] - a[3]) * t)
}

/// The old chunks of one tile, by their height.
type Old<'a> = [(i32, &'a [u8])];

/// The uppermost ground and water of every column.
fn tops(old: &Old) -> Tile {
    let mut tile = blank_tile();
    for (chunk, raw) in old {
        let cells = grid::decode(raw);
        for y in 0..SIDE {
            for (at, column) in tile.chunks_exact_mut(12).enumerate() {
                let cell = cells[y * SIDE * SIDE + at];
                let (height, water, material) = read_column(column, 0);
                let middle = middle(*chunk, y);
                if cell.solid > 0 {
                    let height = middle + STUDS * f32::from(cell.solid) / 255.;
                    write_column(column, height, f32::NAN, cell.material);
                } else if cell.water > 0 {
                    let level = middle - STUDS / 2. + STUDS * f32::from(cell.water) / 255.;
                    write_column(column, height, level.max(water), material);
                }
            }
        }
    }
    tile
}

/// How steep the new ground of a tile is, in degrees for each column.
fn slopes(tile: [i32; 2], tiles: &[[i32; 2]], heights: &[OnceLock<Tile>]) -> Vec<f32> {
    let side = SIDE as i32;
    let near = |x: i32, z: i32| {
        let other = [tile[0] + x.div_euclid(side), tile[1] + z.div_euclid(side)];
        let held = heights[tiles.binary_search(&other).ok()?].get()?;
        let at = z.rem_euclid(side) * side + x.rem_euclid(side);
        let (height, ..) = read_column(held, at as usize);
        (!height.is_nan()).then_some(height)
    };
    let slope = |at: i32| {
        let (x, z) = (at % side, at / side);
        let own = near(x, z).unwrap_or(0.);
        let rise = |a: Option<f32>, b: Option<f32>| {
            let studs = (a.is_some() as i32 + b.is_some() as i32).max(1) as f32 * STUDS;
            (b.unwrap_or(own) - a.unwrap_or(own)) / studs
        };
        let across = rise(near(x - 1, z), near(x + 1, z));
        let down = rise(near(x, z - 1), near(x, z + 1));
        across.hypot(down).atan().to_degrees()
    };
    (0..side * side).map(slope).collect()
}

/// The chunks of `old` with what the world file makes of them.
pub(super) fn build<'a>(source: &Source, plan: &Plan, old: Chunks<'a>) -> Result<Chunks<'a>> {
    let side = SIDE as i32;
    let mut tiles = BTreeSet::new();
    let mut cover = |[x0, x1]: [i32; 2], [z0, z1]: [i32; 2]| {
        for x in x0.div_euclid(side)..=x1.div_euclid(side) {
            tiles.extend((z0.div_euclid(side)..=z1.div_euclid(side)).map(|z| [x, z]));
        }
    };
    cover(
        [plan.from[0], plan.to[0] - 1],
        [plan.from[1], plan.to[1] - 1],
    );
    for shape in plan.carve.iter().chain(&plan.fill) {
        shape.pieces().for_each(|(_, [x, _, z])| cover(x, z));
    }
    let tiles = tiles.into_iter().collect::<Vec<_>>();
    let mut held: HashMap<[i32; 2], Vec<(i32, &[u8])>> = HashMap::new();
    for ([x, y, z], raw) in &old {
        held.entry([*x, *z]).or_default().push((*y, raw));
    }
    let held = |tile: &[i32; 2]| held.get(tile).map_or(&[][..], Vec::as_slice);

    let _span = span("terrain heights");
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = threads.min(tiles.len());
    let heights = tiles.iter().map(|_| OnceLock::new()).collect::<Vec<_>>();
    let shaped = Barrier::new(threads);
    let run = |thread: usize| {
        let own = || (tiles.iter().enumerate()).skip(thread).step_by(threads);
        let shape = || -> Result<World> {
            let world = source.run(false)?;
            for (at, tile) in own() {
                let before = match plan.anew {
                    true => blank_tile(),
                    false => tops(held(tile)),
                };
                let _ = heights[at].set(world.tile(tile.map(|at| at * side), &before)?);
            }
            Ok(world)
        };
        let world = shape();
        // A surface is chosen by its slope, which the tiles beside it share.
        shaped.wait();
        let world = world?;
        let paint = own().map(|(at, tile)| {
            let slopes = slopes(*tile, &tiles, &heights);
            let height = heights[at].get().cloned().unwrap_or_default();
            Ok((at, world.paint(tile.map(|at| at * side), &height, &slopes)?))
        });
        paint.collect::<Result<Vec<_>>>()
    };
    let mut surfaces = std::thread::scope(|scope| {
        let run = &run;
        let threads = (0..threads).map(|thread| scope.spawn(move || run(thread)));
        let threads = threads.collect::<Vec<_>>().into_iter();
        let made = threads.map(|thread| thread.join().map_err(|_| anyhow!("a thread failed"))?);
        made.collect::<Result<Vec<_>>>()
    })?
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    surfaces.sort_unstable_by_key(|(at, _)| *at);
    let height_of = |tile: usize| &surfaces[tile].1;

    let _span = span("terrain voxels");
    let lowest = (0..tiles.len())
        .into_par_iter()
        .map(|tile| {
            let columns = (0..SIDE * SIDE).map(|at| read_column(height_of(tile), at).0);
            columns.fold(f32::INFINITY, f32::min)
        })
        .reduce(|| f32::INFINITY, f32::min);
    let shapes = plan.carve.iter().chain(&plan.fill);
    let lowest = shapes.map(Shape::low).fold(lowest, f32::min);
    ensure!(
        lowest.is_finite(),
        "the world file changes nothing: height gives nil everywhere, and it has no carve or fill"
    );
    let floor = plan.floor.unwrap_or(lowest - DEPTH);
    let made = tiles
        .par_iter()
        .enumerate()
        .flat_map_iter(|(at, tile)| fill_tile(plan, *tile, height_of(at), held(tile), floor))
        .collect::<Vec<_>>();
    let mut chunks = old.clone();
    chunks.retain(|[x, _, z], _| tiles.binary_search(&[*x, *z]).is_err());
    chunks.extend(made.into_iter().map(|(at, raw)| (at, Cow::Owned(raw))));
    Ok(chunks)
}

fn fill_tile(
    plan: &Plan,
    tile: [i32; 2],
    heights: &Tile,
    old: &Old,
    floor: f32,
) -> Vec<([i32; 3], Vec<u8>)> {
    let corner = tile.map(|at| at * SIDE as i32);
    let had = if plan.anew { blank_tile() } else { tops(old) };
    let inside = |x: usize, z: usize| {
        let at = [corner[0] + x as i32, corner[1] + z as i32];
        (0..2).all(|i| at[i] >= plan.from[i] && at[i] < plan.to[i])
    };
    let columns = (0..SIDE * SIDE)
        .map(|at| {
            let (height, water, material) = read_column(heights, at);
            let (before, ..) = read_column(&had, at);
            let water = if water.is_nan() && plan.water.is_some_and(|level| level > height) {
                plan.water.unwrap_or(f32::NAN)
            } else {
                water
            };
            let cleared = plan.anew && inside(at % SIDE, at / SIDE);
            (height, water, material, before, cleared)
        })
        .collect::<Vec<_>>();
    let shaped = columns.iter().filter(|column| !column.0.is_nan());
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for (height, water, _, before, _) in shaped {
        low = low.min(if before.is_nan() {
            floor
        } else {
            height.min(*before) - SKIN
        });
        high = high.max(height.max(*water));
    }
    let mut levels = old.iter().map(|(y, _)| *y).collect::<BTreeSet<_>>();
    if low <= high {
        levels.extend(chunk_of(low)..=chunk_of(high));
    }
    for (_, [_, [bottom, top], _]) in plan.fill.iter().flat_map(Shape::pieces) {
        let chunk = |cell: i32| cell.div_euclid(SIDE as i32);
        levels.extend(chunk(bottom)..=chunk(top));
    }
    let mut made = Vec::new();
    for level in levels {
        let raw = old.iter().find(|(y, _)| *y == level).map(|(_, raw)| *raw);
        let before = raw.map_or_else(grid::air, grid::decode);
        let mut cells = before.clone();
        for y in 0..SIDE {
            let middle = middle(level, y);
            for (at, column) in columns.iter().enumerate() {
                let cell = &mut cells[y * SIDE * SIDE + at];
                fill_cell(plan, column, middle, floor, cell);
            }
        }
        for (shapes, adds) in [(&plan.fill, true), (&plan.carve, false)] {
            for shape in shapes {
                apply_shape(
                    plan,
                    shape,
                    adds,
                    [corner[0], level * SIDE as i32, corner[1]],
                    &mut cells,
                );
            }
        }
        let place = [tile[0], level, tile[1]];
        match raw.filter(|_| cells == before) {
            Some(raw) => made.push((place, raw.to_vec())),
            None => made.extend(grid::encode(&cells).map(|raw| (place, raw))),
        }
    }
    made
}

fn fill_cell(
    plan: &Plan,
    &(height, water, material, before, cleared): &(f32, f32, u8, f32, bool),
    middle: f32,
    floor: f32,
    cell: &mut Cell,
) {
    if cleared {
        *cell = Cell::default();
    }
    if height.is_nan() || !before.is_nan() && middle < height.min(before) - SKIN {
        return;
    }
    let solid = if before.is_nan() && middle < floor {
        0
    } else {
        share(height - middle)
    };
    *cell = Cell {
        solid,
        material: match solid {
            0 => 0,
            _ if height - middle > SKIN => plan.under,
            _ => material,
        },
        water: match solid {
            255 => 0,
            _ if !water.is_nan() && middle > floor => share(water - middle + STUDS / 2.),
            _ => cell.water,
        },
    };
}

fn apply_shape(plan: &Plan, shape: &Shape, adds: bool, corner: [i32; 3], cells: &mut [Cell]) {
    for (ends, span) in shape.pieces() {
        let [xs, ys, zs]: [std::ops::Range<i32>; 3] = std::array::from_fn(|axis| {
            let local = |cell: i32| (cell - corner[axis]).clamp(0, SIDE as i32);
            local(span[axis][0])..local(span[axis][1] + 1)
        });
        for y in ys {
            for z in zs.clone() {
                for x in xs.clone() {
                    let at = [corner[0] + x, corner[1] + y, corner[2] + z]
                        .map(|cell| cell as f32 * STUDS + STUDS / 2.);
                    let outside = outside(ends, at);
                    let cell = &mut cells[grid::index(x as usize, y as usize, z as usize)];
                    if adds {
                        let solid = share(-outside);
                        if solid > cell.solid {
                            cell.solid = solid;
                            cell.material = shape.material.unwrap_or(plan.under);
                        }
                    } else {
                        cell.solid = cell.solid.min(share(outside));
                        if let Some(material) = shape.material.filter(|_| outside < SKIN) {
                            cell.material = material;
                        }
                    }
                    match cell.solid {
                        0 => cell.material = 0,
                        255 => cell.water = 0,
                        _ => {}
                    }
                }
            }
        }
    }
}
