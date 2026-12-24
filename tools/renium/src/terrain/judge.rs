//! What a player finds in a world: where he can stand, how far he gets from
//! his spawn on foot, and where the ground is missing.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use rayon::prelude::*;

use super::build::Chunks;
use super::grid::{self, SIDE, STUDS};
use super::things::{Bounds, Part, Store, Thing};
use crate::app::profile::span;

/// What a default character is: how high it jumps, how much room it needs
/// above its feet, and how much it climbs over 4 studs of ground by jumping
/// (without that 6; at 20 it slides back).
const JUMP: f32 = 7.;
const ROOM: f32 = 5.;
const CLIMB: f32 = 16.;
/// The cells a jump on the level goes over.
const LEAP: usize = 2;
pub(super) const MOST_COLUMNS: usize = 5120 * 5120;
/// Ground of fewer columns out of reach is a ledge, not a place.
const PLACE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Ground(u8),
    /// A block, by its color if it is seen.
    Part(Option<[u8; 3]>),
    /// The top of a mesh, whose sides are not known.
    Top(Option<[u8; 3]>),
    Water,
}

/// What fills a column from `low` to `high`, and the height a player has on it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Run {
    pub(super) low: f32,
    pub(super) high: f32,
    pub(super) kind: Kind,
    room: f32,
}

impl Run {
    fn new(low: f32, high: f32, kind: Kind) -> Self {
        Self {
            low,
            high,
            kind,
            room: f32::INFINITY,
        }
    }

    fn fills(&self) -> bool {
        matches!(self.kind, Kind::Ground(_) | Kind::Part(_))
    }

    fn is_ground(&self) -> bool {
        matches!(self.kind, Kind::Ground(_))
    }

    /// Whether a player on it gets onto `to`, one column on or further.
    fn leads_to(&self, to: &Self, beside: bool) -> bool {
        let climb = to.high - self.high;
        let most = match beside {
            true if self.is_ground() && to.is_ground() => CLIMB,
            true => JUMP,
            false => 3.,
        };
        let over = self.high.max(to.high) + ROOM;
        climb <= most && self.high + self.room >= over && to.high + to.room >= over
    }
}

/// The columns of the world: 4 studs a side, each with its runs from below.
pub(super) struct Layers {
    /// The first column, in cells.
    pub(super) from: [i32; 2],
    pub(super) wide: usize,
    pub(super) deep: usize,
    starts: Vec<u32>,
    runs: Vec<Run>,
}

/// The area `[x0, z0, x1, z1]` in studs, or all of the ground.
pub(super) fn layers(chunks: &Chunks, store: &Store, area: Option<[f32; 4]>) -> Result<Layers> {
    let _span = span("terrain columns");
    let mut tiles: BTreeMap<[i32; 2], Vec<(i32, &[u8])>> = BTreeMap::new();
    for ([x, y, z], raw) in chunks {
        tiles.entry([*x, *z]).or_default().push((*y, raw));
    }
    let side = SIDE as i32;
    let bound = |axis: usize| {
        let ends = tiles.keys().map(move |tile| tile[axis]);
        let ends = ends.fold((i32::MAX, i32::MIN), |(low, high), at| {
            (low.min(at), high.max(at))
        });
        (ends.0 * side, (ends.1 + 1) * side)
    };
    let ((x0, x1), (z0, z1)) = match area {
        Some(area) => {
            let cell = |studs: f32| (studs / STUDS).floor() as i32;
            let [x0, z0, x1, z1] = area.map(cell);
            ((x0.min(x1), x0.max(x1)), (z0.min(z1), z0.max(z1)))
        }
        None => (bound(0), bound(1)),
    };
    // One column more on every side shows where the ground ends.
    let [x0, x1, z0, z1] = [x0 - 1, x1 + 1, z0 - 1, z1 + 1];
    let (wide, deep) = ((x1 - x0) as usize, (z1 - z0) as usize);
    ensure!(
        wide.saturating_mul(deep) <= MOST_COLUMNS,
        "the ground spans {} x {} studs; look at a part of it with --area X1,Z1,X2,Z2",
        wide * 4,
        deep * 4
    );
    let column = |x: i32, z: i32| {
        let inside = x >= x0 && x < x1 && z >= z0 && z < z1;
        inside.then(|| (z - z0) as u32 * wide as u32 + (x - x0) as u32)
    };
    let mut found = tiles
        .par_iter()
        .flat_map_iter(|(tile, old)| {
            let columns: Vec<Option<u32>> = (0..SIDE * SIDE)
                .map(|at| {
                    column(
                        tile[0] * side + (at % SIDE) as i32,
                        tile[1] * side + (at / SIDE) as i32,
                    )
                })
                .collect();
            let near = columns.iter().any(Option::is_some);
            ground_runs(if near { old } else { &[] })
                .into_iter()
                .filter_map(move |(at, run)| Some((columns[at]?, run)))
        })
        .collect::<Vec<_>>();
    for part in store.parts.iter().filter(|part| part.solid) {
        let bounds = part.bounds();
        // Everyone can stand on the rim, so a plank counts on its way too.
        let rim = f64::from(STUDS) / 2.;
        let cells = |axis: usize| {
            let cell = |studs: f64| (studs / f64::from(STUDS) - 0.5) as i32;
            let low = (bounds.low[axis] - rim).max(f64::from([x0, 0, z0][axis]) * 4.);
            let high = (bounds.high[axis] + rim).min(f64::from([x1, 0, z1][axis]) * 4.);
            cell(low).saturating_sub(1)..=cell(high).saturating_add(1)
        };
        let color = part.color;
        for z in cells(2) {
            for x in cells(0) {
                let Some(at) = column(x, z) else { continue };
                let middle = [x, z].map(|cell| f64::from(cell) * 4. + 2.);
                let nearest = [0, 1].map(|i| {
                    let axis = i * 2;
                    let inner = (part.half[0].min(part.half[2]) / 2.).min(0.5);
                    let (low, high) = (bounds.low[axis] + inner, bounds.high[axis] - inner);
                    middle[i].max(low.min(high)).min(high.max(low))
                });
                let hit = part.upright(middle[0], middle[1]);
                if let Some([low, high]) = hit.filter(|_| part.block) {
                    found.push((at, Run::new(low as f32, high as f32, Kind::Part(color))));
                } else if (0..2).all(|i| (nearest[i] - middle[i]).abs() <= rim)
                    && let Some([_, high]) = hit.or_else(|| part.upright(nearest[0], nearest[1]))
                {
                    found.push((at, Run::new(high as f32, high as f32, Kind::Top(color))));
                }
            }
        }
    }
    found.par_sort_unstable_by(|a, b| {
        (a.0, a.1.high)
            .partial_cmp(&(b.0, b.1.high))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut starts = vec![0u32; wide * deep + 1];
    for (at, _) in &found {
        starts[*at as usize + 1] += 1;
    }
    for at in 0..wide * deep {
        starts[at + 1] += starts[at];
    }
    let mut runs = found.into_iter().map(|(_, run)| run).collect::<Vec<_>>();
    for ends in starts.windows(2) {
        let column = &mut runs[ends[0] as usize..ends[1] as usize];
        for at in 0..column.len() {
            let high = column[at].high;
            let others = column.iter().enumerate();
            let above = others.filter(|(other, run)| *other != at && run.high > high + 0.1);
            let room = above.map(|(_, run)| match run.kind {
                Kind::Ground(_) | Kind::Part(_) => run.low - high,
                // A player floats up from the bottom of deep water.
                Kind::Water if run.low < high + STUDS && run.high > high + STUDS => 0.,
                _ => f32::INFINITY,
            });
            column[at].room = room.fold(f32::INFINITY, f32::min);
        }
    }
    Ok(Layers {
        from: [x0, z0],
        wide,
        deep,
        starts,
        runs,
    })
}

/// The runs of ground and water in the chunks of one tile, by column.
fn ground_runs(old: &[(i32, &[u8])]) -> Vec<(usize, Run)> {
    let mut found = Vec::new();
    let mut open: Vec<Option<Run>> = vec![None; SIDE * SIDE];
    let mut last = None;
    for (chunk, raw) in old {
        let bottom = (chunk * SIDE as i32) as f32 * STUDS;
        if last.is_some_and(|last| last + 1 != *chunk) {
            close(&mut open, &mut found);
        }
        last = Some(*chunk);
        let whole = grid::uniform(raw).filter(|cell| cell.solid == 255);
        if let Some(cell) = whole.filter(|_| {
            open.iter()
                .all(|run| run.is_some_and(|run| run.is_ground()))
        }) {
            for run in open.iter_mut().flatten() {
                run.high = bottom + grid::CHUNK_STUDS + STUDS / 2.;
                run.kind = Kind::Ground(cell.material);
            }
            continue;
        }
        let cells = grid::decode(raw);
        for y in 0..SIDE {
            let middle = bottom + y as f32 * STUDS + STUDS / 2.;
            for (at, open) in open.iter_mut().enumerate() {
                let cell = cells[y * SIDE * SIDE + at];
                let part = |fill: u8| STUDS * f32::from(fill) / 255.;
                let run = match cell {
                    grid::Cell {
                        solid: 0, water: 0, ..
                    } => None,
                    grid::Cell {
                        solid: 0, water, ..
                    } => {
                        let level = middle - STUDS / 2. + part(water);
                        Some(Run::new(middle - STUDS / 2., level, Kind::Water))
                    }
                    cell => Some(Run::new(
                        middle - part(cell.solid),
                        middle + part(cell.solid),
                        Kind::Ground(cell.material),
                    )),
                };
                match (open.as_mut(), run) {
                    (Some(open), Some(run)) if open.is_ground() == run.is_ground() => {
                        (open.high, open.kind) = (run.high, run.kind);
                    }
                    (_, run) => {
                        found.extend(open.take().map(|run| (at, run)));
                        *open = run;
                    }
                }
            }
        }
    }
    close(&mut open, &mut found);
    found
}

fn close(open: &mut [Option<Run>], found: &mut Vec<(usize, Run)>) {
    let open = open.iter_mut().enumerate();
    found.extend(open.filter_map(|(at, run)| Some((at, run.take()?))));
}

/// Neighboring columns: how many, their box and the one nearest its middle.
struct Patch {
    columns: Vec<u32>,
    low: [usize; 2],
    high: [usize; 2],
}

/// Points all over a square around one, no further apart than a column is wide.
fn square([x, z]: [f64; 2], foot: f64) -> impl Iterator<Item = [f64; 2]> {
    let steps = (foot / 4.).ceil() as i32;
    let at = move |step: i32| f64::from(step) * foot / f64::from(steps.max(1));
    let rows = -steps..=steps;
    rows.flat_map(move |a| (-steps..=steps).map(move |b| [x + at(a), z + at(b)]))
}

impl Layers {
    /// The columns of the area without the ring around it.
    pub(super) fn asked(&self) -> impl Iterator<Item = usize> {
        let rows = 1..self.deep - 1;
        rows.flat_map(move |z| (1..self.wide - 1).map(move |x| z * self.wide + x))
    }

    /// The columns of a square around a point.
    pub(super) fn around(&self, at: [f64; 2], foot: f64) -> impl Iterator<Item = usize> {
        square(at, foot).filter_map(|[x, z]| self.column(x, z))
    }

    /// The heights of the ground under a square around a point.
    pub(super) fn under(&self, at: [f64; 2], foot: f64) -> impl Iterator<Item = f64> {
        square(at, foot).filter_map(|[x, z]| self.height(x, z))
    }

    pub(super) fn column(&self, x: f64, z: f64) -> Option<usize> {
        let cell =
            |studs: f64, from: i32| ((studs / f64::from(STUDS)).floor() as i64) - i64::from(from);
        let (x, z) = (cell(x, self.from[0]), cell(z, self.from[1]));
        let inside = x >= 0 && z >= 0 && x < self.wide as i64 && z < self.deep as i64;
        inside.then(|| z as usize * self.wide + x as usize)
    }

    pub(super) fn middle(&self, column: usize) -> [f32; 2] {
        let cell = |at: usize, from: i32| (at as i32 + from) as f32 * STUDS + STUDS / 2.;
        [
            cell(column % self.wide, self.from[0]),
            cell(column / self.wide, self.from[1]),
        ]
    }

    fn range(&self, column: usize) -> std::ops::Range<usize> {
        self.starts[column] as usize..self.starts[column + 1] as usize
    }

    pub(super) fn runs(&self, column: usize) -> &[Run] {
        &self.runs[self.range(column)]
    }

    /// The highest ground of a column.
    pub(super) fn ground(&self, column: usize) -> Option<&Run> {
        self.runs(column).iter().rev().find(|run| run.is_ground())
    }

    /// How high the ground lies at a point between the middles of columns.
    pub(super) fn height(&self, x: f64, z: f64) -> Option<f64> {
        let cell = |studs: f64| (studs / 4. - 0.5).floor() * 4. + 2.;
        let (left, top) = (cell(x), cell(z));
        let (across, down) = ((x - left) / 4., (z - top) / 4.);
        let mut height = 0.;
        for (at, share) in [
            ([left, top], (1. - across) * (1. - down)),
            ([left + 4., top], across * (1. - down)),
            ([left, top + 4.], (1. - across) * down),
            ([left + 4., top + 4.], across * down),
        ] {
            height += share * f64::from(self.ground(self.column(at[0], at[1])?)?.high);
        }
        Some(height)
    }

    /// How much the ground rises to a column from those left and above it.
    pub(super) fn slope(&self, column: usize) -> Option<[f32; 2]> {
        let (x, z) = (column % self.wide, column / self.wide);
        let own = self.ground(column)?.high;
        let from = |inside: bool, far: usize| {
            let other = inside.then(|| self.ground(column - far)).flatten();
            other.map_or(0., |other| (own - other.high) / STUDS)
        };
        Some([from(x > 0, 1), from(z > 0, self.wide)])
    }

    /// The column `far` columns away: left, right, up or down.
    fn step(&self, column: usize, direction: usize, far: usize) -> Option<usize> {
        let (x, z) = (column % self.wide, column / self.wide);
        match direction {
            0 => (x >= far).then(|| column - far),
            1 => (x + far < self.wide).then(|| column + far),
            2 => (z >= far).then(|| column - far * self.wide),
            _ => (z + far < self.deep).then(|| column + far * self.wide),
        }
    }

    /// The runs a player gets onto from `run`, or with `back` those he comes
    /// from. He leaps where he cannot walk there and back.
    fn ways(&self, (column, run): (u32, u32), back: bool, mut visit: impl FnMut((u32, u32))) {
        let own = &self.runs[run as usize];
        for direction in 0..4 {
            for far in 1..=LEAP + 1 {
                let Some(other) = self.step(column as usize, direction, far) else {
                    break;
                };
                let mut walks = false;
                for at in self.range(other) {
                    let to = &self.runs[at];
                    let (from, onto) = if back { (to, own) } else { (own, to) };
                    let over = own.high.max(to.high);
                    let clear = |part| {
                        let between = self.step(column as usize, direction, part);
                        let mut runs = between.into_iter().flat_map(|column| self.runs(column));
                        runs.all(|run| {
                            !run.fills() || run.high <= over + 1. || run.low >= over + ROOM
                        })
                    };
                    if to.room >= ROOM && from.leads_to(onto, far == 1) && (1..far).all(clear) {
                        walks |= far == 1 && onto.leads_to(from, true);
                        visit((other as u32, at as u32));
                    }
                }
                if walks {
                    break;
                }
            }
        }
    }

    fn walk(&self, start: &[(u32, u32)], back: bool) -> Vec<bool> {
        let mut seen = vec![false; self.runs.len()];
        let mut open = start.to_vec();
        for (_, run) in start {
            seen[*run as usize] = true;
        }
        while let Some(at) = open.pop() {
            self.ways(at, back, |next| {
                if !std::mem::replace(&mut seen[next.1 as usize], true) {
                    open.push(next);
                }
            });
        }
        seen
    }

    /// The patches of columns `of` holds for, largest first.
    fn patches(&self, of: impl Fn(usize) -> bool) -> Vec<Patch> {
        let mut seen = vec![false; self.wide * self.deep];
        let mut patches = Vec::new();
        for start in 0..seen.len() {
            if seen[start] || !of(start) {
                continue;
            }
            seen[start] = true;
            let mut patch = Patch {
                columns: vec![start as u32],
                low: [usize::MAX; 2],
                high: [0; 2],
            };
            let mut next = 0;
            while let Some(column) = patch.columns.get(next).map(|at| *at as usize) {
                next += 1;
                for (axis, at) in [column % self.wide, column / self.wide]
                    .into_iter()
                    .enumerate()
                {
                    patch.low[axis] = patch.low[axis].min(at);
                    patch.high[axis] = patch.high[axis].max(at);
                }
                for other in (0..4).filter_map(|direction| self.step(column, direction, 1)) {
                    if !seen[other] && of(other) {
                        seen[other] = true;
                        patch.columns.push(other as u32);
                    }
                }
            }
            patches.push(patch);
        }
        patches.sort_by_key(|patch| std::cmp::Reverse(patch.columns.len()));
        patches
    }

    /// The column of a patch that is nearest its middle.
    fn center(&self, patch: &Patch) -> usize {
        let middle: [usize; 2] = std::array::from_fn(|i| (patch.low[i] + patch.high[i]) / 2);
        let far = |column: &&u32| {
            let column = **column as usize;
            (column % self.wide).abs_diff(middle[0]) + (column / self.wide).abs_diff(middle[1])
        };
        patch
            .columns
            .iter()
            .min_by_key(far)
            .map_or(0, |column| *column as usize)
    }

    fn size(patch: &Patch) -> String {
        let [wide, deep] = std::array::from_fn(|i| (patch.high[i] - patch.low[i] + 1) * 4);
        format!("{wide}x{deep}")
    }
}

/// What is wrong with a column, as the map shows it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mark {
    Hole,
    Unreached,
    Trap,
}

pub(super) struct Verdict {
    pub(super) wrong: Vec<String>,
    pub(super) marks: BTreeMap<u32, Mark>,
    /// Where the players start.
    pub(super) spawns: Vec<usize>,
    pub(super) reached: Option<String>,
}

pub(super) fn judge(layers: &Layers, store: &Store) -> Verdict {
    let _span = span("terrain verdict");
    let (things, thing_of) = store.things();
    let mut judge = Judge {
        layers,
        store,
        things,
        thing_of,
        verdict: Verdict {
            wrong: Vec::new(),
            marks: BTreeMap::new(),
            spawns: Vec::new(),
            reached: None,
        },
    };
    let outside = judge.holes();
    judge.reach(&outside);
    judge.things_off_the_ground();
    judge.verdict
}

struct Judge<'a> {
    layers: &'a Layers,
    store: &'a Store,
    things: Vec<Thing>,
    /// The number of the thing each part belongs to.
    thing_of: Vec<usize>,
    verdict: Verdict,
}

impl Judge<'_> {
    /// Names a patch by its size and where it is, and counts the smaller ones.
    fn told(&self, places: &[Patch]) -> (String, String) {
        const NAMED: usize = 4;
        let at = |patch: &Patch| {
            let [x, z] = self.layers.middle(self.layers.center(patch));
            format!("{x},{z}")
        };
        let more = places.iter().skip(1).take(NAMED).map(at);
        let more = more.collect::<Vec<_>>().join(" ");
        let first = format!("{} studs at {}", Layers::size(&places[0]), at(&places[0]));
        let others = match places.len() - 1 {
            0 => String::new(),
            count if count > NAMED => format!("; {count} more, the largest at {more}"),
            count => format!("; {count} more at {more}"),
        };
        (first, others)
    }

    fn mark(&mut self, places: &[Patch], mark: Mark) {
        let columns = places.iter().flat_map(|patch| &patch.columns);
        self.verdict
            .marks
            .extend(columns.map(|column| (*column, mark)));
    }

    /// Things by their path, or by what holds them where that holds several.
    fn named(&self, things: impl Iterator<Item = usize>) -> String {
        let mut held: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
        for row in things {
            let holder = self.store.document.instances[row].parent_index;
            held.entry(holder).or_default().push(row);
        }
        let mut held = held.into_iter().collect::<Vec<_>>();
        held.sort_by_key(|(_, rows)| rows.len());
        let more = held.len().saturating_sub(4);
        let named = held
            .iter()
            .take(4)
            .map(|(holder, rows)| match (rows.as_slice(), holder) {
                (rows, Some(holder)) if rows.len() > 1 => {
                    let (holder, one) = (self.store.path(*holder), self.store.path(rows[0]));
                    let one = one.strip_prefix(&format!("{holder}.")).unwrap_or(&one);
                    format!("{} in {holder} (such as {one})", rows.len())
                }
                (rows, _) => self.store.path(rows[0]),
            });
        let named = named.chain((more > 0).then(|| format!("{more} more")));
        named.collect::<Vec<_>>().join(", ")
    }

    /// Gives what lies outside the ground.
    fn holes(&mut self) -> Vec<Patch> {
        let layers = self.layers;
        let dry = layers.patches(|column| layers.runs(column).is_empty());
        let (inner, outside): (Vec<_>, Vec<_>) = dry.into_iter().partition(|patch| {
            (0..2).all(|i| patch.low[i] > 0 && patch.high[i] + 1 < [layers.wide, layers.deep][i])
        });
        let wet = layers.patches(|column| {
            let runs = layers.runs(column);
            !runs.is_empty() && runs.iter().all(|run| run.kind == Kind::Water)
        });
        for (places, what) in [
            (
                inner,
                "the ground has a hole, through which players fall out of the world:",
            ),
            (
                wet,
                "the water has no ground under it, so whoever dives falls out of the world:",
            ),
        ] {
            if !places.is_empty() {
                let (first, others) = self.told(&places);
                self.verdict.wrong.push(format!("{what} {first}{others}"));
                self.mark(&places, Mark::Hole);
            }
        }
        outside
    }

    fn reach(&mut self, outside: &[Patch]) {
        let layers = self.layers;
        let mut start = Vec::new();
        let mut names = Vec::new();
        for row in self.store.of_class("SpawnLocation") {
            let Some(part) = self.store.parts.iter().find(|part| part.row == row) else {
                continue;
            };
            let [x, y, z] = part.place.position;
            let Some(column) = layers.column(x, z) else {
                continue;
            };
            let top = (y + part.half[1]) as f32;
            let runs = layers
                .range(column)
                .filter(|run| layers.runs[*run].room >= ROOM);
            let off = |run: &usize| (layers.runs[*run].high - top).abs();
            if let Some(run) = runs.min_by(|a, b| off(a).total_cmp(&off(b))) {
                start.push((column as u32, run as u32));
                names.push(self.store.path(row));
                self.verdict.spawns.push(column);
            }
        }
        let from = match names.as_slice() {
            [] => {
                let elsewhere = self.store.of_class("SpawnLocation").next().is_some();
                self.verdict.reached = Some(if elsewhere {
                    "not looked at: every SpawnLocation stands outside this area, and `rbx terrain` judges the whole world".into()
                } else {
                    "not looked at: Workspace has no SpawnLocation".into()
                });
                return;
            }
            [name] => name.clone(),
            [name, ..] => format!("{name} and the other {}", names.len() - 1),
        };
        let (reached, returns) =
            rayon::join(|| layers.walk(&start, false), || layers.walk(&start, true));
        self.unreached(&reached, &from);
        self.traps(&reached, &returns);
        self.edge(&reached, outside);
    }

    fn unreached(&mut self, reached: &[bool], from: &str) {
        let layers = self.layers;
        let holds = |run: &usize| layers.runs[*run].is_ground() && layers.runs[*run].room >= ROOM;
        let lost_at = |column: usize| {
            layers
                .range(column)
                .rev()
                .find(|run| holds(run) && !reached[*run])
        };
        let all = (0..layers.runs.len()).filter(holds).count();
        let got = (0..layers.runs.len())
            .filter(|run| holds(run) && reached[*run])
            .count();
        let share = got as f64 * 100. / all.max(1) as f64;
        self.verdict.reached = Some(format!("{share:.0}% of the ground is reached from {from}"));
        let mut places = layers.patches(|column| lost_at(column).is_some());
        places.retain(|patch| patch.columns.len() >= PLACE);
        if places.is_empty() {
            return;
        }
        self.mark(&places, Mark::Unreached);
        let there = self.things.iter().filter(|thing| {
            let [x, _, z] = thing.bounds.middle();
            let column = layers.column(x, z).filter(|column| {
                self.verdict.marks.get(&(*column as u32)) == Some(&Mark::Unreached)
            });
            let run = column
                .and_then(lost_at)
                .map(|run| f64::from(layers.runs[run].high));
            run.is_some_and(|ground| (ground - thing.bounds.low[1]).abs() < 8.)
        });
        let named = match self.named(there.map(|thing| thing.row)) {
            named if named.is_empty() => named,
            named => format!("; out of reach are {named}"),
        };
        let (first, others) = self.told(&places);
        self.verdict.wrong.push(format!(
            "ground that cannot be reached on foot from {from}: {first}{others}{named}"
        ));
    }

    fn traps(&mut self, reached: &[bool], returns: &[bool]) {
        let layers = self.layers;
        let mut traps = layers.patches(|column| {
            let mut runs = layers.range(column);
            runs.any(|run| reached[run] && !returns[run])
        });
        traps.retain(|patch| patch.columns.len() > 1);
        if !traps.is_empty() {
            let (first, others) = self.told(&traps);
            self.verdict.wrong.push(format!(
                "a pit or water that nobody gets out of on foot: {first}{others}"
            ));
            self.mark(&traps, Mark::Trap);
        }
    }

    /// Whether a player gets off the ground at its end, where no part stands
    /// in his way.
    fn edge(&mut self, reached: &[bool], outside: &[Patch]) {
        let layers = self.layers;
        let bounds = self
            .store
            .parts
            .iter()
            .filter(|part| part.solid)
            .map(Part::bounds);
        let bounds = bounds
            .filter(|own| own.high[1] - own.low[1] > 8.)
            .collect::<Vec<_>>();
        let open = |column: usize, beyond: usize| {
            let run = layers.range(column).rev().find(|run| reached[*run]);
            let Some(high) = run.map(|run| f64::from(layers.runs[run].high)) else {
                return false;
            };
            let [own, beyond] = [column, beyond].map(|at| layers.middle(at).map(f64::from));
            let near = |axis: usize, low: f64, high: f64| {
                let ends = [own[axis], beyond[axis] * 5. - own[axis] * 4.];
                low <= ends[0].max(ends[1]) + 1. && high >= ends[0].min(ends[1]) - 1.
            };
            !bounds.iter().any(|wall| {
                near(0, wall.low[0], wall.high[0])
                    && near(1, wall.low[2], wall.high[2])
                    && wall.low[1] < high + 3.
                    && wall.high[1] > high + 7.
            })
        };
        let left = outside.par_iter().find_map_first(|patch| {
            // Every eighth column finds a way that is wider than a door.
            patch.columns.iter().step_by(8).find_map(|beyond| {
                let beyond = *beyond as usize;
                let mut beside = (0..4).filter_map(|direction| layers.step(beyond, direction, 1));
                beside.find(|column| open(*column, beyond))
            })
        });
        if let Some(column) = left {
            let [x, z] = layers.middle(column);
            self.verdict.wrong.push(format!(
                "players get off the end of the ground and fall out of the world, as at {x},{z}; `walls = \"Workspace.Walls\"` in the world file keeps them in"
            ));
        }
    }

    /// Things that hang in the air without touching anything, and those the
    /// ground covers whole.
    fn things_off_the_ground(&mut self) {
        const NEAR: f64 = 64.;
        let bounds = self
            .store
            .parts
            .iter()
            .map(Part::bounds)
            .collect::<Vec<_>>();
        let judged = self
            .things
            .par_iter()
            .enumerate()
            .filter_map(|(number, thing)| {
                let own = &thing.bounds;
                let [x, _, z] = own.middle();
                let column = self.layers.column(x, z).filter(|_| thing.seen)?;
                let mut ground = (self.layers.runs(column).iter())
                    .filter(|run| run.is_ground())
                    .map(|run| [run.low, run.high].map(f64::from));
                if ground
                    .clone()
                    .any(|[low, high]| low < own.low[1] && high > own.high[1])
                {
                    return Some((thing.row, None));
                }
                let over = ground.rfind(|[_, high]| *high < own.low[1] + 1.);
                let over = own.low[1] - over?[1];
                let touches_ground = || {
                    let foot = (own.high[0] - own.low[0]).max(own.high[2] - own.low[2]) / 2.;
                    let mut columns = self.layers.around([x, z], foot);
                    columns.any(|column| {
                        let mut runs = self.layers.runs(column).iter();
                        runs.any(|run| {
                            f64::from(run.low) < own.high[1] + 1.
                                && f64::from(run.high) > own.low[1] - 1.
                                && !matches!(run.kind, Kind::Part(_) | Kind::Top(_))
                        })
                    })
                };
                let touches = |(thing, other): (&usize, &Bounds)| {
                    *thing != number
                        && (0..3).all(|i| {
                            other.low[i] < own.high[i] + 0.5 && other.high[i] > own.low[i] - 0.5
                        })
                };
                let hangs = (1.5..NEAR).contains(&over)
                    && !touches_ground()
                    && !self.thing_of.iter().zip(&bounds).any(touches);
                hangs.then_some((thing.row, Some(over)))
            });
        let judged = judged.collect::<Vec<_>>();
        let hanging = judged
            .iter()
            .filter(|(_, over)| over.is_some())
            .collect::<Vec<_>>();
        if let Some((row, Some(over))) = hanging.first() {
            let named = self.named(hanging.iter().map(|(row, _)| *row));
            let many = if hanging.len() == 1 {
                String::new()
            } else {
                format!(", {} by {over:.0} studs", self.store.path(*row))
            };
            self.verdict.wrong.push(format!(
                "{} hang{} in the air{}: {named}",
                hanging.len(),
                if hanging.len() == 1 { "s" } else { "" },
                many
            ));
        }
        let buried = judged
            .iter()
            .filter(|(_, over)| over.is_none())
            .collect::<Vec<_>>();
        if !buried.is_empty() {
            let named = self.named(buried.iter().map(|(row, _)| *row));
            self.verdict
                .wrong
                .push(format!("under the ground where nobody sees it: {named}"));
        }
    }
}
