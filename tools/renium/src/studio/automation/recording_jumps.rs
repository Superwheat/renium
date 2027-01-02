//! Finds where a picture of a film does not fit its neighbors: what is there
//! for a few pictures only, what flips with each picture, and what changes all
//! at once. What moves changes about as much from each picture to the next, so
//! only what stands out from that counts. Small things that fly about change
//! every spot all the time, but not how a larger area looks as a whole, so what
//! comes and goes is seen in areas of several sizes.
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

const ACROSS: usize = 64;
const DOWN: usize = 36;
const BLOCKS: usize = ACROSS * DOWN;
/// A block is seen as so many points a side.
const POINTS: usize = 5;
const WIDE: usize = ACROSS * POINTS;
const HIGH: usize = DOWN * POINTS;
/// How many pictures before and after one are compared with it, all of them
/// within so many of the film's usual steps.
const BEFORE: usize = 5;
const AFTER: usize = 6;
const NEAR: u64 = 12;
/// Of how many pictures the usual step is taken.
const PACE: usize = 15;
/// The least a block changes, of 255, and how much more than around that time.
const LEAST: f32 = 4.0;
const STANDS_OUT: f32 = 2.2;
/// What shows longer than this is no glitch.
const SHORT: u64 = 6;
/// How many blocks a glitch covers at least, or where it is strong.
const SMALLEST: usize = 8;
const STRONG: (usize, f32) = (4, 25.0);
/// And how many where it is no matter what changes beside it.
const LARGE: usize = BLOCKS / 10;
/// How much changes beside something that moves, as a share of what it does.
const PASSES: f32 = 0.2;
/// How many blocks a side the areas have that are seen as a whole.
const SIDES: [usize; 3] = [3, 6, 10];
/// The least such an area changes at once, how much more than in any picture
/// around that, and what always changes a little.
const CHANGES: f32 = 5.0;
const CLEARLY: f32 = 4.5;
const NOISE: f32 = 0.6;
/// How much changes beside an edge that moves, as a share of what it does.
const EDGE: f32 = 0.28;
/// In how many pictures in a row a thinner strip flips at least: something
/// that shakes while it moves passes back over its edge once or twice.
const LASTS: usize = 4;
const MOST_TOLD: usize = 8;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    /// There for so many pictures, and then all is as before.
    Shows(u32),
    /// Two pictures in turn, until this one.
    Flips(u32),
    /// Something else at once, which stays.
    Stays,
    /// At once like what is around it, or no longer so.
    Goes,
    Comes,
    /// Goes back for a moment and on again, turns round at once, or stands and
    /// goes by turns, until this one.
    Back(u32),
    Round(u32),
    Steps(u32),
    /// Many things that stood go off together.
    Starts,
}

/// How bright a part is, its two colors, and how much it has of edges.
type Look = [f32; 4];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Jump {
    /// The picture, from 1.
    pub(super) frame: u32,
    pub(super) kind: Kind,
    /// Left, top, width and height as shares of the picture.
    pub(super) area: [f32; 4],
    /// How much changes, in blocks times brightness.
    weight: f32,
    /// At how many other places of the picture the same happens.
    #[serde(default)]
    elsewhere: u32,
    /// How often the same happens there again, and the last picture of that.
    #[serde(default)]
    again: u32,
    #[serde(default)]
    last: u32,
    /// The picture in which the last of them is over.
    #[serde(skip)]
    back: u32,
}

struct Seen {
    frame: u32,
    step: u64,
    /// How often it came again after that, and the step of the last time.
    again: u32,
    until: u64,
    points: Vec<u8>,
    /// How much each block differs from the picture before.
    change: Vec<f32>,
    /// How each block looks, and each area of `SIDES`, and how much that differs
    /// from the picture before.
    looks: Vec<Look>,
    areas: Vec<Look>,
    turns: Vec<f32>,
}

#[derive(Default)]
pub(super) struct Jumps {
    seen: VecDeque<Seen>,
    /// When the last picture came, how long the last ones took, and how many
    /// usual steps that makes since the first.
    came: Option<u64>,
    took: VecDeque<u64>,
    steps: u64,
    frames: u32,
    found: Vec<Jump>,
}

/// The brightness of the points of a picture, each from up to a dozen pixels.
fn shrunk(luma: &[u8], (width, height): (usize, usize)) -> Vec<u8> {
    let place = |index: usize, to: usize, from: usize, at: usize, count: usize| {
        let (start, end) = (index * from / to, ((index + 1) * from).div_ceil(to));
        start + (2 * at + 1) * (end - start) / (2 * count)
    };
    let columns = (0..WIDE)
        .map(|x| [0, 1, 2, 3].map(|at| place(x, WIDE, width, at, 4)))
        .collect::<Vec<_>>();
    let mut points = Vec::with_capacity(WIDE * HIGH);
    let mut sums = vec![0u32; WIDE];
    let rows = height.div_ceil(HIGH).clamp(1, 3);
    for y in 0..HIGH {
        sums.fill(0);
        for at in 0..rows {
            let row = &luma[place(y, HIGH, height, at, rows) * width..][..width];
            for (sum, columns) in sums.iter_mut().zip(&columns) {
                *sum += columns.map(|x| u32::from(row[x])).iter().sum::<u32>();
            }
        }
        points.extend(sums.iter().map(|sum| (sum / (4 * rows as u32)) as u8));
    }
    points
}

/// How each block looks in a picture in NV12 with these points.
fn looks(points: &[u8], colors: &[u8], (width, height): (usize, usize)) -> Vec<Look> {
    let (wide, high) = (width / 2, height / 2);
    let middle = |index: usize, to: usize, from: usize| (2 * index + 1) * from / (2 * to);
    let columns = (0..WIDE)
        .map(|x| 2 * middle(x, WIDE, wide))
        .collect::<Vec<_>>();
    let mut looks = vec![[0u32; 4]; BLOCKS];
    let mut edges = [0u8; WIDE];
    for y in 0..HIGH {
        let row = &points[y * WIDE..][..WIDE];
        let below = &points[(y + 1).min(HIGH - 1) * WIDE..][..WIDE];
        for (edge, (point, below)) in edges.iter_mut().zip(row.iter().zip(below)) {
            *edge = point.abs_diff(*below) / 2;
        }
        for (edge, pair) in edges.iter_mut().zip(row.windows(2)) {
            *edge += pair[0].abs_diff(pair[1]) / 2;
        }
        let looks = &mut looks[y / POINTS * ACROSS..][..ACROSS];
        let sum = |points: &[u8]| points.iter().map(|point| u32::from(*point)).sum::<u32>();
        let parts = row.chunks_exact(POINTS).zip(edges.chunks_exact(POINTS));
        for (look, (points, edges)) in looks.iter_mut().zip(parts) {
            look[0] += sum(points);
            look[3] += 2 * sum(edges);
        }
        if y % POINTS % 2 == 1 {
            continue;
        }
        let colors = &colors[middle(y, HIGH, high) * 2 * wide..][..2 * wide];
        for (look, columns) in looks.iter_mut().zip(columns.chunks_exact(POINTS)) {
            for x in columns {
                look[1] += u32::from(colors[*x]);
                look[2] += u32::from(colors[x + 1]);
            }
        }
    }
    let (all, colored) = (POINTS * POINTS, POINTS * POINTS.div_ceil(2));
    let mean = |sum: u32, of: usize| sum as f32 / of as f32;
    let looks = looks.into_iter().map(|[bright, one, two, edges]| {
        [
            mean(bright, all),
            mean(one, colored),
            mean(two, colored),
            mean(edges, all),
        ]
    });
    looks.collect()
}

/// Where the areas of each size begin.
fn corners() -> impl Iterator<Item = (usize, usize, usize)> {
    SIDES.into_iter().flat_map(|side| {
        (0..=DOWN - side).flat_map(move |y| (0..=ACROSS - side).map(move |x| (side, x, y)))
    })
}

fn areas(looks: &[Look]) -> Vec<Look> {
    const LINE: usize = ACROSS + 1;
    let mut sums = vec![[0.0f32; 4]; LINE * (DOWN + 1)];
    for y in 0..DOWN {
        let mut row = [0.0; 4];
        for x in 0..ACROSS {
            for at in 0..4 {
                row[at] += looks[y * ACROSS + x][at];
                sums[(y + 1) * LINE + x + 1][at] = sums[y * LINE + x + 1][at] + row[at];
            }
        }
    }
    let mut areas = Vec::with_capacity(first(SIDES.len()));
    for side in SIDES {
        let share = 1.0 / (side * side) as f32;
        for y in 0..=DOWN - side {
            let (above, below) = (
                &sums[y * LINE..][..LINE],
                &sums[(y + side) * LINE..][..LINE],
            );
            let above = above.iter().zip(&above[side..]);
            let below = below.iter().zip(&below[side..]);
            areas.extend(above.zip(below).map(|((one, two), (three, four))| -> Look {
                std::array::from_fn(|at| (four[at] - three[at] - two[at] + one[at]) * share)
            }));
        }
    }
    areas
}

fn apart(one: &Look, two: &Look) -> f32 {
    let pairs = one.iter().zip(two);
    pairs.fold(0.0, |most, (one, two)| most.max((one - two).abs()))
}

/// How much each block differs between two pictures.
fn all_differ(one: &[u8], two: &[u8]) -> Vec<f32> {
    let (mut sums, mut apart) = (vec![0u32; BLOCKS], [0u8; WIDE]);
    let rows = one.chunks_exact(WIDE).zip(two.chunks_exact(WIDE));
    for (y, (one, two)) in rows.enumerate() {
        for (apart, (one, two)) in apart.iter_mut().zip(one.iter().zip(two)) {
            *apart = one.abs_diff(*two);
        }
        let sums = &mut sums[y / POINTS * ACROSS..][..ACROSS];
        for (sum, apart) in sums.iter_mut().zip(apart.chunks_exact(POINTS)) {
            *sum += apart.iter().map(|apart| u32::from(*apart)).sum::<u32>();
        }
    }
    let mean = |sum: u32| sum as f32 / (POINTS * POINTS) as f32;
    sums.into_iter().map(mean).collect()
}

/// How much one block differs between two pictures.
fn differs(one: &[u8], two: &[u8], block: usize) -> f32 {
    let (left, top) = (block % ACROSS * POINTS, block / ACROSS * POINTS);
    let mut sum = 0u32;
    for y in top..top + POINTS {
        let at = y * WIDE + left;
        let pairs = one[at..at + POINTS].iter().zip(&two[at..at + POINTS]);
        sum += pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>();
    }
    sum as f32 / (POINTS * POINTS) as f32
}

fn mean(blocks: &[usize], of: impl Fn(usize) -> f32) -> f32 {
    blocks.iter().map(|block| of(*block)).sum::<f32>() / blocks.len() as f32
}

/// The blocks that touch one, itself too.
fn around(block: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (block % ACROSS, block / ACROSS);
    let columns = x.saturating_sub(1)..(x + 2).min(ACROSS);
    (y.saturating_sub(1)..(y + 2).min(DOWN))
        .flat_map(move |y| columns.clone().map(move |x| y * ACROSS + x))
}

/// Whether they fill a square of three blocks a side somewhere: the edge of
/// something that moves passes over a strip at once.
fn is_thick(blocks: &[usize]) -> bool {
    let mut held = vec![false; BLOCKS];
    blocks.iter().for_each(|block| held[*block] = true);
    (blocks.iter()).any(|block| around(*block).filter(|near| held[*near]).count() == 9)
}

/// The blocks near these which do not touch them.
fn beside(blocks: &[usize]) -> Vec<usize> {
    let mut near = vec![0u8; BLOCKS];
    blocks.iter().for_each(|block| near[*block] = 3);
    for step in [2, 1] {
        for block in 0..BLOCKS {
            if near[block] == 0 && around(block).any(|other| near[other] == step + 1) {
                near[block] = step;
            }
        }
    }
    (0..BLOCKS).filter(|block| near[*block] == 1).collect()
}

/// The groups of blocks that touch each other, and what each weighs.
fn groups(marked: &[bool], weight: &[f32]) -> Vec<(Vec<usize>, f32)> {
    let (mut left, mut all) = (marked.to_vec(), Vec::new());
    for block in 0..BLOCKS {
        if !std::mem::take(&mut left[block]) {
            continue;
        }
        let (mut group, mut next) = (vec![block], 0);
        while let Some(block) = group.get(next).copied() {
            for beside in around(block) {
                if std::mem::take(&mut left[beside]) {
                    group.push(beside);
                }
            }
            next += 1;
        }
        let weighs = group.iter().map(|block| weight[*block]).sum();
        all.push((group, weighs));
    }
    all
}

fn heaviest(marked: &[bool], weight: &[f32]) -> (Vec<usize>, f32) {
    let all = groups(marked, weight).into_iter();
    all.max_by(|one, two| one.1.total_cmp(&two.1))
        .unwrap_or_default()
}

fn area(blocks: &[usize]) -> [f32; 4] {
    let side = |of: fn(usize) -> usize, all: usize| {
        let least = blocks.iter().map(|block| of(*block)).min().unwrap_or(0);
        let most = blocks.iter().map(|block| of(*block)).max().unwrap_or(0);
        let all = all as f32;
        (least as f32 / all, (most + 1 - least) as f32 / all)
    };
    let (left, width) = side(|block| block % ACROSS, ACROSS);
    let (top, height) = side(|block| block / ACROSS, DOWN);
    [left, top, width, height]
}

/// How much two areas have in common, of what both cover.
fn shared(one: [f32; 4], two: [f32; 4]) -> f32 {
    let along = |at: usize| {
        let end = (one[at] + one[at + 2]).min(two[at] + two[at + 2]);
        (end - one[at].max(two[at])).max(0.0)
    };
    let both = along(0) * along(1);
    both / (one[2] * one[3] + two[2] * two[3] - both).max(f32::EPSILON)
}

/// Whether what changes in some blocks by so much is something that moves, by
/// so many pictures before and after.
fn moves(
    this: &Seen,
    (before, after): (&[&Seen], &[&Seen]),
    (blocks, strength): (&[usize], f32),
    pictures: usize,
) -> bool {
    let is_camera = blocks.len() > BLOCKS / 4;
    // Also beside all that changes there, though too little to stand out.
    let whole = {
        let mut held = vec![0.0; BLOCKS];
        blocks.iter().for_each(|block| held[*block] = 1.0);
        let changed = this.change.iter().map(|change| *change > LEAST);
        heaviest(&changed.collect::<Vec<_>>(), &held).0
    };
    let sides = [before, after].map(|side| {
        let near = &side[..pictures.min(side.len())];
        |block: usize| {
            near.iter()
                .fold(0.0, |most, other| other.change[block].max(most))
        }
    });
    // Something quick is at another place in the next picture, where all was
    // quiet until then.
    let goes_on = |to: usize| {
        let moved = (0..BLOCKS).filter(|block| {
            let [to, from] = [to, 1 - to].map(|side| sides[side](*block));
            to >= 0.5 * strength && to >= 2.0 * from.max(this.change[*block])
        });
        moved.count() * 5 >= blocks.len() * 2
    };
    // What moves changes what is beside it a picture earlier or later, much or,
    // unless it is the camera, more than on the other side of this moment.
    let passes = |blocks: &[usize]| {
        let beside = beside(blocks);
        let [one, two] = [0, 1].map(|side: usize| mean(&beside, sides[side]));
        let (less, more) = (one.min(two), one.max(two));
        more >= PASSES * strength || !is_camera && more > LEAST + STANDS_OUT * less
    };
    passes(blocks) || (0..2).any(goes_on) || passes(&whole)
}

fn same(one: Kind, two: Kind) -> bool {
    std::mem::discriminant(&one) == std::mem::discriminant(&two)
}

/// Some blocks, what they weigh, and what happens there.
type Found = (Vec<usize>, f32, Kind);

/// Where the areas of `SIDES[size]` begin in the list of all.
fn first(size: usize) -> usize {
    let areas = |side: &usize| (ACROSS - side + 1) * (DOWN - side + 1);
    SIDES[..size].iter().map(areas).sum()
}

/// Whether what changes in some blocks by so much is the edge of something that
/// moves: beside it as much changes a picture earlier or later.
fn is_edge(sides: [Option<&&Seen>; 2], blocks: &[usize], least: f32) -> bool {
    let (side, near) = (SIDES[1], beside(blocks));
    let around = |seen: &&Seen| {
        mean(&near, |block| {
            let corner = |at: usize, all: usize| at.saturating_sub(side / 2).min(all - side);
            let (x, y) = (corner(block % ACROSS, ACROSS), corner(block / ACROSS, DOWN));
            seen.turns[first(1) + y * (ACROSS - side + 1) + x]
        })
    };
    sides.into_iter().flatten().any(|seen| around(seen) > least)
}

/// Whether what changes in some blocks by so much is a thing on its way: a
/// picture earlier or later as much changes where all was quiet. What shows for
/// a moment only may be smaller there.
fn is_on_its_way(
    this: &Seen,
    sides: [Option<&&Seen>; 2],
    blocks: &[usize],
    turns: f32,
    shows: bool,
) -> bool {
    let (least, share) = if shows { (0.3, 0.3) } else { (0.5, 0.7) };
    let [one, two] = sides;
    [(one, two), (two, one)].into_iter().any(|(seen, other)| {
        let Some(seen) = seen else {
            return false;
        };
        let moved = (0..first(1)).filter(|at| {
            let other = other.map_or(0.0, |other| other.turns[*at]);
            let quiet = this.turns[*at].max(other);
            seen.turns[*at] >= (least * turns).max(2.0 * quiet)
        });
        moved.count() as f32 >= share * blocks.len() as f32
    })
}

/// The areas that look different from one picture to the next, though they
/// hardly change in the pictures before and after.
fn turned(
    this: &Seen,
    last: &Seen,
    (before, after): (&[&Seen], &[&Seen]),
    late: f32,
) -> Vec<Found> {
    // What stays, and what is back so many pictures later.
    let mut marked = vec![vec![0.0f32; BLOCKS]; 1 + SHORT as usize];
    for (index, (side, x, y)) in corners().enumerate() {
        let turns = this.turns[index];
        if turns < CHANGES {
            continue;
        }
        let (mut most, mut second, mut place) = (0.0, 0.0f32, usize::MAX);
        for (at, other) in after.iter().chain(before).enumerate() {
            let turns = other.turns[index];
            if turns > most {
                (second, most, place) = (most, turns, at);
            } else {
                second = second.max(turns);
            }
        }
        let clear = |usual: f32| turns > CLEARLY * late * (usual + NOISE);
        let later = if clear(most) {
            0
        } else {
            let back = after.get(place).filter(|back| {
                clear(second)
                    && back.step - this.step <= SHORT
                    && apart(&back.areas[index], &last.areas[index]) < 0.35 * turns
            });
            let Some(back) = back else {
                continue;
            };
            (back.frame - this.frame) as usize
        };
        for y in y..y + side {
            for held in &mut marked[later][y * ACROSS + x..][..side] {
                *held = held.max(turns);
            }
        }
    }
    let mut all = Vec::new();
    for (later, weight) in marked.iter().enumerate() {
        let held = weight.iter().map(|held| *held > 0.0).collect::<Vec<_>>();
        for (mut blocks, _) in groups(&held, weight) {
            // An area is larger than what changes in it.
            blocks.retain(|block| apart(&this.looks[*block], &last.looks[*block]) > LEAST);
            if blocks.is_empty() {
                continue;
            }
            let weighs = blocks.iter().map(|block| weight[*block]).sum::<f32>();
            let turns = weighs / blocks.len() as f32;
            // A view that turns may stand still in every second picture.
            let (near, edge) = if later > 0 {
                (2, 0.5 * EDGE)
            } else {
                (1, EDGE)
            };
            let moves = (0..near).any(|at| {
                let sides = [before.get(at), after.get(at)];
                blocks.len() <= BLOCKS / 4 && is_edge(sides, &blocks, edge * turns)
                    || is_on_its_way(this, sides, &blocks, turns, later > 0)
            });
            if moves || later == 0 && is_step(this, last, &blocks) {
                continue;
            }
            let kind = match later {
                0 => stays(this, last, &blocks),
                later => Kind::Shows(later as u32),
            };
            all.push((blocks, weighs, kind));
        }
    }
    all
}

/// Whether only the edge of something went on a little: a strip shows more of
/// what lies on one side of it and less of the other.
fn is_step(this: &Seen, last: &Seen, blocks: &[usize]) -> bool {
    const ABOUT: f32 = 2.0;
    let goes_on = |block: usize| {
        let (x, y) = (block % ACROSS, block / ACROSS);
        let ways = [(1, x, ACROSS), (ACROSS, y, DOWN)];
        ways.into_iter().any(|(by, at, all)| {
            if at == 0 || at + 1 == all {
                return false;
            }
            let sides = [&this.looks[block - by], &this.looks[block + by]];
            let shown = [&this.looks[block], &last.looks[block]];
            let apart = |of: [&Look; 2]| {
                apart(
                    &[of[0][0], of[0][1], of[0][2], 0.0],
                    &[of[1][0], of[1][1], of[1][2], 0.0],
                )
            };
            apart(sides) > apart(shown)
                && (0..3).all(|at| {
                    let (low, high) = (
                        sides[0][at].min(sides[1][at]),
                        sides[0][at].max(sides[1][at]),
                    );
                    shown
                        .iter()
                        .all(|look| (low - ABOUT..=high + ABOUT).contains(&look[at]))
                })
        })
    };
    !is_thick(blocks)
        && blocks.iter().filter(|block| goes_on(**block)).count() * 3 >= blocks.len() * 2
}

/// Whether what changes at once and stays is something that comes or goes.
fn stays(this: &Seen, last: &Seen, blocks: &[usize]) -> Kind {
    let around = beside(blocks);
    if blocks.len() > BLOCKS / 2 {
        return Kind::Stays;
    }
    let from_around = |seen: &Seen| {
        let [one, two] = [blocks, &around[..]].map(|blocks| -> Look {
            std::array::from_fn(|at| mean(blocks, |block| seen.looks[block][at]))
        });
        apart(&one, &two)
    };
    match (from_around(last), from_around(this)) {
        (before, after) if after < 0.5 * before => Kind::Goes,
        (before, after) if before < 0.5 * after => Kind::Comes,
        _ => Kind::Stays,
    }
}

impl Jumps {
    /// How many usual steps after the first a picture comes: a slow machine
    /// draws only every sixth picture or fewer, and still each one follows the
    /// one before.
    fn paced(&mut self, step: u64) -> u64 {
        if let Some(came) = self.came.replace(step) {
            let took = step - came;
            self.took.push_back(took);
            if self.took.len() > PACE {
                self.took.pop_front();
            }
            let mut all = Vec::from_iter(self.took.iter().copied());
            all.sort_unstable();
            let usual = all[(all.len() - 1) / 2].max(1);
            self.steps += ((took + usual / 2) / usual).max(1);
        }
        self.steps
    }

    /// Takes the next picture of the film in NV12, which is shown at this step.
    pub(super) fn see(&mut self, planes: &[u8], size: (usize, usize), step: u64) {
        self.frames += 1;
        let step = self.paced(step);
        let (luma, colors) = planes.split_at(size.0 * size.1);
        let points = shrunk(luma, size);
        let looks = looks(&points, colors, size);
        let change = match self.seen.back_mut() {
            // The same picture again is none of its own.
            Some(last) if last.points == points && last.looks == looks => {
                last.again += 1;
                last.until = step;
                return;
            }
            Some(last) => all_differ(&last.points, &points),
            None => vec![0.0; BLOCKS],
        };
        let areas = areas(&looks);
        let turns = match self.seen.back() {
            Some(last) => (areas.iter().zip(&last.areas))
                .map(|(this, last)| apart(this, last))
                .collect(),
            None => vec![0.0; areas.len()],
        };
        self.seen.push_back(Seen {
            frame: self.frames,
            step,
            again: 0,
            until: step,
            points,
            change,
            looks,
            areas,
            turns,
        });
        if self.seen.len() > AFTER {
            self.judge(self.seen.len() - 1 - AFTER);
        }
        if self.seen.len() > BEFORE + AFTER {
            self.seen.pop_front();
        }
    }

    /// What was found, in the order of the film.
    pub(super) fn end(mut self) -> Vec<Jump> {
        for at in self.seen.len().saturating_sub(AFTER)..self.seen.len() {
            self.judge(at);
        }
        self.found
    }

    fn judge(&mut self, at: usize) {
        let Some(last) = at.checked_sub(1).map(|last| &self.seen[last]) else {
            return;
        };
        let this = &self.seen[at];
        let before = (self.seen.range(..at).rev())
            .take_while(|other| this.step - other.until <= NEAR)
            .collect::<Vec<_>>();
        let after = (self.seen.range(at + 1..))
            .take_while(|other| other.step - this.step <= NEAR)
            .collect::<Vec<_>>();
        let pictures = |of: &[&Seen]| of.iter().map(|other| 1 + other.again).sum::<u32>();
        let later = this.again + pictures(&after);
        // Too few pictures around it to know what moves.
        if pictures(&before) < 2 || later == 0 {
            return;
        }
        // What moves goes further while pictures are missing.
        let late = match this.step - last.until {
            missing @ 1..=NEAR => missing.min(SHORT) as f32,
            _ => 1.0,
        };
        let glitch = self.glitch(at, (&before, &after), late);
        let mut all = Vec::new();
        if pictures(&before) >= 4 && later >= 3 {
            all = turned(this, last, (&before, &after), late);
        }
        if let Some((blocks, ..)) = &glitch {
            all.retain(|(others, ..)| !others.iter().any(|block| blocks.contains(block)));
        }
        all.extend(glitch);
        all.sort_by(|one, two| two.1.total_cmp(&one.1));
        while let Some((blocks, weight, kind)) = all.first().cloned() {
            let count = all.len();
            all.retain(|(_, _, other)| !same(*other, kind));
            self.add(at, &blocks, weight, kind, (count - all.len() - 1) as u32);
        }
    }

    /// What is there for some pictures only or flips with each, at one place.
    fn glitch(&self, at: usize, (before, after): (&[&Seen], &[&Seen]), late: f32) -> Option<Found> {
        let (this, last) = (&self.seen[at], &self.seen[at - 1]);
        let usual = |block: usize| {
            // One of them may be the way back.
            let (mut most, mut second) = (0.0f32, 0.0f32);
            for other in before.iter().chain(after) {
                let change = other.change[block];
                (most, second) = match change > most {
                    true => (change, most),
                    false => (most, second.max(change)),
                };
            }
            second
        };
        let turns_at = |at: usize, block: usize| {
            let around = (at.checked_sub(2))
                .and_then(|first| self.seen.get(first))
                .zip(self.seen.get(at + 1));
            let Some((earlier, next)) = around else {
                return false;
            };
            let (last, this) = (&self.seen[at - 1], &self.seen[at]);
            let (into, out) = (this.change[block], next.change[block]);
            let least = into.min(out).min(last.change[block]);
            least > LEAST
                && this.step - earlier.until <= NEAR
                && next.step - this.step <= NEAR
                && differs(&next.points, &last.points, block) < 0.3 * least
                && differs(&this.points, &earlier.points, block) < 0.3 * least
        };
        let turns = |block: usize| turns_at(at, block);
        let lasts = |block: usize| {
            let turning = |at: &usize| turns_at(*at, block);
            let after = (at..self.seen.len()).take_while(turning).count();
            after > 0 && after + (0..at).rev().take_while(turning).count() >= LASTS
        };
        let marked = |is: &dyn Fn(usize) -> bool| {
            let marked = (0..BLOCKS)
                .map(|block| this.change[block] > LEAST && is(block))
                .collect::<Vec<_>>();
            heaviest(&marked, &this.change)
        };
        let is_enough = |blocks: &[usize], weight: f32| {
            blocks.len() >= SMALLEST
                || blocks.len() >= STRONG.0 && weight >= STRONG.1 * blocks.len() as f32
        };

        // What goes back and forth between two places turns at both.
        let flips = |is: &dyn Fn(usize) -> bool| {
            let (blocks, weight) = marked(is);
            let all = (0..BLOCKS).filter(|block| is(*block)).count();
            let enough = all >= SMALLEST && blocks.len() >= STRONG.0 || is_enough(&blocks, weight);
            enough.then_some((blocks, weight))
        };
        let found = flips(&turns).and_then(|(blocks, weight)| match is_thick(&blocks) {
            true => Some((blocks, weight)),
            false => flips(&lasts),
        });
        if let Some((blocks, weight)) = found {
            return Some((blocks, weight, Kind::Flips(this.frame)));
        }
        let (blocks, weight) =
            marked(&|block| this.change[block] > STANDS_OUT * late * usual(block));
        if !is_enough(&blocks, weight) {
            return None;
        }
        let strength = weight / blocks.len() as f32;
        // A hand that swings past is quick and small, too.
        if blocks.len() < SMALLEST && strength < 2.0 * STANDS_OUT * mean(&blocks, usual) {
            return None;
        }

        let motion = if is_thick(&blocks) {
            0.5 * mean(&blocks, usual)
        } else {
            0.0
        };
        let alike = |one: &Seen, two: &Seen, pictures: usize| {
            let apart = mean(&blocks, |block| differs(&one.points, &two.points, block));
            apart < (0.35 * strength + pictures as f32 * motion).min(0.75 * strength)
        };
        let (_, back) = (after.iter().enumerate())
            .take_while(|(_, next)| next.step - this.step <= SHORT)
            .find(|(index, next)| alike(next, last, index + 2))?;
        // What goes back at once over so much of the picture is nothing that
        // moves past, though its edges change with it then. And a view that
        // turns may stand still in every second picture.
        let flashes = blocks.len() >= LARGE && is_thick(&blocks) && back.frame == after[0].frame;
        let moves = |pictures| moves(this, (before, after), (&blocks, strength), pictures);
        let passes = !flashes && (moves(1) || moves(2));
        (!passes).then(|| (blocks, weight, Kind::Shows(back.frame - this.frame)))
    }

    fn add(&mut self, at: usize, blocks: &[usize], weight: f32, kind: Kind, elsewhere: u32) {
        let (frame, area) = (self.seen[at].frame, area(blocks));
        let back = match kind {
            Kind::Shows(pictures) => frame + pictures,
            _ => 0,
        };
        // The way back from what showed for a moment stands out as well.
        if self.found.iter().any(|known| known.back == frame) {
            return;
        }
        for known in self.found.iter_mut().rev() {
            if let (Kind::Flips(until), Kind::Flips(frame)) = (&mut known.kind, kind)
                && frame <= *until + SHORT as u32
            {
                *until = frame;
                return;
            }
            // The larger one is not told as another of a small one.
            if same(known.kind, kind)
                && shared(known.area, area) > 0.4
                && weight < 2.0 * known.weight
            {
                known.again += 1;
                (known.last, known.back) = (frame, back);
                return;
            }
        }
        self.found.push(Jump {
            frame,
            kind,
            area,
            weight,
            elsewhere,
            again: 0,
            last: frame,
            back,
        });
    }
}

/// Which of them page `page` of the ones worth telling has, the heaviest on
/// the first and each page in the order of the film, and how many come after.
pub(super) fn worst(jumps: &[Jump], page: usize) -> (Vec<&Jump>, usize) {
    let mut order = jumps.iter().collect::<Vec<_>>();
    order.sort_by(|one, two| two.weight.total_cmp(&one.weight));
    let mut told = order.into_iter().skip((page - 1) * MOST_TOLD);
    let mut page = told.by_ref().take(MOST_TOLD).collect::<Vec<_>>();
    page.sort_by_key(|jump| jump.frame);
    (page, told.count())
}

impl Jump {
    pub(super) fn new(frame: u32, kind: Kind, area: [f32; 4], weight: f32) -> Self {
        Self {
            frame,
            kind,
            area,
            weight,
            elsewhere: 0,
            again: 0,
            last: frame,
            back: 0,
        }
    }

    /// Its area in a picture of this size, as `--crop` takes it.
    pub(super) fn region(&self, (width, height): (usize, usize)) -> [usize; 4] {
        let [left, top, wide, high] = self.area;
        let part = |share: f32, of: usize| (share * of as f32).round() as usize;
        [
            part(left, width),
            part(top, height),
            part(wide, width),
            part(high, height),
        ]
    }

    /// Whether some of it is in this part of the picture.
    pub(super) fn is_in(&self, part: [f64; 4]) -> bool {
        shared(self.area, part.map(|share| share as f32)) > 0.0
    }

    /// The last picture before it, the one it is seen in, and the first after.
    pub(super) fn frames(&self) -> [u32; 3] {
        let after = match self.kind {
            Kind::Shows(pictures) => pictures,
            _ => 1,
        };
        [self.frame - 1, self.frame, self.frame + after]
    }

    /// A line on it, with `at` telling when a picture is shown.
    pub(super) fn said(&self, size: (usize, usize), at: impl Fn(u32) -> f64) -> String {
        let [left, top, width, height] = self.region(size);
        let place = match self.area[2] * self.area[3] {
            0.6.. => "the whole picture".to_string(),
            _ => format!("{left},{top},{width},{height}"),
        };
        let what = match self.kind {
            Kind::Shows(1) => "looks different for one frame, then as before".to_string(),
            Kind::Shows(pictures) => {
                format!("looks different for {pictures} frames, then as before")
            }
            Kind::Flips(until) => {
                format!(
                    "flips between two looks with every frame until {:.2} s",
                    at(until)
                )
            }
            Kind::Stays => "changes all at once and stays so".to_string(),
            Kind::Goes => "something is gone all at once".to_string(),
            Kind::Comes => "something is there all at once".to_string(),
            Kind::Back(until) => format!(
                "what moves jerks back and goes on, until {:.2} s",
                at(until)
            ),
            Kind::Round(until) => {
                format!("what moves turns round at once, until {:.2} s", at(until))
            }
            Kind::Steps(until) => format!(
                "what moves stands and goes by turns until {:.2} s",
                at(until)
            ),
            Kind::Starts => "many things that stood start in the same frame".to_string(),
        };
        let elsewhere = match self.elsewhere {
            0 => String::new(),
            1 => " and at 1 more place".to_string(),
            places => format!(" and at {places} more places"),
        };
        let again = match self.again {
            0 => String::new(),
            times => format!("; {times} more until {:.2} s", at(self.last)),
        };
        format!(
            "#{} {:.2} s, {place}{elsewhere}: {what}{again}",
            self.frame,
            at(self.frame)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (640, 360);

    #[test]
    fn a_jump_is_told_for_the_part_of_the_picture_that_is_asked_for() {
        let mut jump = Jump::new(9, Kind::Shows(2), [0.25, 0.5, 0.25, 0.25], 1.0);
        for (part, is_in) in [
            ([0.0, 0.0, 1.0, 1.0], true),
            ([0.4, 0.6, 0.5, 0.1], true),
            ([0.5, 0.5, 0.5, 0.5], false),
            ([0.0, 0.0, 1.0, 0.5], false),
        ] {
            assert_eq!(jump.is_in(part), is_in, "{part:?}");
        }
        assert_eq!(jump.region((400, 200)), [100, 100, 100, 50]);
        assert_eq!(jump.frames(), [8, 9, 11]);
        jump.kind = Kind::Stays;
        assert_eq!(jump.frames(), [8, 9, 10]);
        let half = shared([0.0, 0.0, 0.5, 1.0], [0.25, 0.0, 0.5, 1.0]);
        assert!((half - 1.0 / 3.0).abs() < 1e-6, "{half}");
    }

    /// A film in which `draw` paints rectangles over a ground with a pattern
    /// that moves by `pan` pixels a picture.
    fn film(
        pictures: u32,
        pan: usize,
        draw: impl Fn(u32) -> Vec<([usize; 4], u8)>,
    ) -> Vec<(u32, Kind)> {
        paced(pictures, pan, u64::from, draw)
    }

    /// The same with each picture at the step that `at` gives.
    fn paced(
        pictures: u32,
        pan: usize,
        at: impl Fn(u32) -> u64,
        draw: impl Fn(u32) -> Vec<([usize; 4], u8)>,
    ) -> Vec<(u32, Kind)> {
        let mut jumps = Jumps::default();
        for picture in 1..=pictures {
            let mut luma = vec![128; SIZE.0 * SIZE.1 / 2 * 3];
            for (at, pixel) in luma.iter_mut().take(SIZE.0 * SIZE.1).enumerate() {
                let (x, y) = (at % SIZE.0 + pan * picture as usize, at / SIZE.0);
                *pixel = 60 + ((x / 40 + y / 40) % 4 * 20) as u8;
            }
            for ([left, top, width, height], color) in draw(picture) {
                for y in top..(top + height).min(SIZE.1) {
                    for x in left..(left + width).min(SIZE.0) {
                        luma[y * SIZE.0 + x] = color;
                    }
                }
            }
            jumps.see(&luma, SIZE, at(picture));
        }
        let found = jumps.end();
        found.iter().map(|jump| (jump.frame, jump.kind)).collect()
    }

    #[test]
    fn an_edge_that_goes_on_by_steps_is_no_jump_and_a_bar_in_another_color_is() {
        let step = film(40, 0, |picture| {
            let left = if picture < 20 { 480 } else { 482 };
            vec![([left, 111, 50, 48], 230)]
        });
        assert_eq!(step, []);
        let bar = film(40, 0, |picture| {
            let color = if picture < 20 { 230 } else { 150 };
            vec![([120, 200, 200, 10], color)]
        });
        assert!(matches!(bar[..], [(20, _)]), "{bar:?}");
    }

    #[test]
    fn what_shows_for_a_moment_is_found_also_while_the_camera_moves() {
        for pan in [0, 3] {
            for pictures in [1, 2, 3] {
                let flash = film(40, pan, |picture| {
                    let on = (20..20 + pictures).contains(&picture);
                    on.then_some(([300, 100, 120, 90], 240))
                        .into_iter()
                        .collect()
                });
                assert_eq!(flash, [(20, Kind::Shows(pictures))], "{pan} {pictures}");
            }
        }
        // A thing that is elsewhere for one picture.
        let astray = film(40, 0, |picture| {
            let left = if picture == 20 { 420 } else { 100 };
            vec![([left, 100, 80, 80], 230)]
        });
        assert_eq!(astray, [(20, Kind::Shows(1))]);
        // A view that turns with every second picture past something close by.
        let steps = [
            (20, 30),
            (70, 50),
            (140, 80),
            (240, 120),
            (380, 170),
            (560, 250),
        ];
        let past = film(40, 0, |picture| {
            let at = picture.checked_sub(15).map(|gone| gone as usize / 2);
            let near = at.and_then(|at| steps.get(at));
            (near.into_iter())
                .map(|(left, side)| ([*left, 100, *side, *side], 230))
                .chain([([0, 300, 20, 20], 60 + picture as u8)])
                .collect()
        });
        assert_eq!(past, [], "a view that turns in steps");
        // Beside sparks that never rest but in that very picture.
        let sparks = film(40, 0, |picture| {
            let bright = 100 + (45 * (picture - u32::from(picture == 20)) % 130) as u8;
            let spark = |at: usize| ([400, 100 + 40 * at, 40, 20], bright);
            let mut all = (0..6).map(spark).collect::<Vec<_>>();
            all.extend((picture == 20).then_some(([100, 100, 40, 40], 130)));
            all
        });
        assert_eq!(sparks, [(20, Kind::Shows(1))]);
    }

    #[test]
    fn a_large_flash_is_found_also_amid_smoke_that_never_rests() {
        let found = film(40, 0, |picture| {
            let smoke = 100 + 11 * (picture % 8).abs_diff(4) as u8;
            let flash = if picture == 20 { 150 } else { 130 };
            let rolls = 20 * picture.saturating_sub(20) as usize;
            vec![
                ([100, 60, 500, 290], smoke),
                ([190, 130, 300, 160], flash),
                ([100, 350 - rolls.min(290), 500, rolls.min(290)], 70),
            ]
        });
        assert!(found.contains(&(20, Kind::Shows(1))), "{found:?}");
    }

    #[test]
    fn what_changes_at_once_is_told_from_what_moves_or_fades() {
        let none: [(u32, Kind); 0] = [];
        let window = ([200, 80, 240, 200], 230);
        let opens = film(40, 0, |picture| {
            (picture >= 20).then_some(window).into_iter().collect()
        });
        assert_eq!(opens, [(20, Kind::Comes)]);
        let moves = |speed: usize| {
            film(40, 0, |picture| {
                vec![([speed * picture as usize, 100, 60, 90], 230)]
            })
        };
        for speed in [2, 9, 25, 60] {
            assert_eq!(moves(speed), none, "{speed}");
        }
        let starts = film(40, 0, |picture| {
            let gone = picture.saturating_sub(15) as usize;
            vec![([60 + 30 * gone.min(12), 100, 80, 90], 230)]
        });
        assert_eq!(starts, none, "it starts and ends at full speed");
        let eases = film(40, 0, |picture| {
            let gone = picture.saturating_sub(15).min(20) as i32;
            let left = 60.0 + 400.0 * (1.0 - 0.56f64.powi(gone));
            vec![([left as usize, 100, 80, 90], 230)]
        });
        assert_eq!(eases, none, "fast first, then slower");
        // Its first pictures change the bright sky far more than the dark wall.
        let slides = film(40, 0, |picture| {
            let gone = picture.saturating_sub(19) as i32;
            let bottom = (330.0 * (1.0 - 0.75f64.powi(gone))) as usize;
            let top = bottom.saturating_sub(160);
            let sky = ([0, 0, SIZE.0, 60], 230);
            let wall = ([0, 60, SIZE.0, 300], 60);
            vec![sky, wall, ([200, top, 240, bottom - top], 30)]
        });
        assert_eq!(slides, none, "a window that comes in from above");
        let fades = film(40, 0, |picture| {
            let bright = 60 + 12 * picture.saturating_sub(15).min(14) as u8;
            vec![([200, 80, 240, 200], bright)]
        });
        assert_eq!(fades, none);
        // The dark side of a block that turns passes over a strip of the sky,
        // and the bright front follows it.
        let edges = [
            (277, 298),
            (281, 301),
            (292, 310),
            (297, 313),
            (308, 321),
            (316, 327),
            (319, 330),
        ];
        let turns = film(40, 0, |picture| {
            let at = picture.saturating_sub(12) as usize;
            let (left, right) = edges[at.min(edges.len() - 1)];
            let sky = ([0, 0, SIZE.0, SIZE.1], 193);
            let front = ([190, 180, left - 190, 130], 104);
            vec![sky, front, ([left, 180, right - left, 130], 47)]
        });
        assert_eq!(turns, none, "a block that turns");
        assert_eq!(film(40, 7, |_| Vec::new()), none, "a camera that moves");
    }

    #[test]
    fn what_vanishes_among_things_that_fly_about_is_found() {
        let swarm = |picture: u32, count: usize| {
            let at = picture as usize;
            let one = move |index: usize| {
                let left = 340 + (index * 37 + at * (4 + index % 7)) % 220;
                let top = 60 + (index * 53 + at * (3 + index % 5)) % 200;
                ([left, top, 12, 8], 210 + (index % 3 * 20) as u8)
            };
            (0..count).map(one).collect::<Vec<_>>()
        };
        assert_eq!(film(60, 0, |picture| swarm(picture, 90)), []);
        let goes = film(60, 0, |picture| {
            swarm(picture, if picture < 30 { 90 } else { 15 })
        });
        assert_eq!(goes, [(30, Kind::Goes)]);
        let comes = film(60, 0, |picture| {
            swarm(picture, if picture < 30 { 0 } else { 60 })
        });
        assert_eq!(comes, [(30, Kind::Comes)]);
        let flash = film(60, 0, |picture| {
            let mut all = swarm(picture, 90);
            all.extend((picture == 30).then_some(([380, 80, 120, 90], 250)));
            all
        });
        assert_eq!(flash, [(30, Kind::Shows(1))]);
    }

    #[test]
    fn a_slow_machine_hides_nothing() {
        let lamp = ([60, 80, 90, 80], 230);
        let drawn = |picture: u32, lit: bool| {
            let moving = ([300 + 6 * picture as usize, 200, 60, 60], 200);
            Vec::from_iter([moving].into_iter().chain(lit.then_some(lamp)))
        };
        for every in [2, 6, 25] {
            let at = |picture: u32| u64::from(picture * every + picture % 3 * every / 4);
            let goes = paced(30, 0, at, |picture| drawn(picture, picture < 16));
            assert_eq!(goes, [(16, Kind::Goes)], "{every}");
            let flash = paced(30, 0, at, |picture| drawn(picture, picture == 16));
            assert_eq!(flash, [(16, Kind::Shows(1))], "{every}");
        }
    }

    #[test]
    fn another_color_of_the_same_brightness_is_found() {
        let mut jumps = Jumps::default();
        for picture in 1..=40 {
            let mut planes = vec![128; SIZE.0 * SIZE.1 / 2 * 3];
            let colors = &mut planes[SIZE.0 * SIZE.1..];
            for row in colors.chunks_exact_mut(SIZE.0).skip(40).take(50) {
                row[200..320].fill(if picture < 20 { 90 } else { 150 });
            }
            jumps.see(&planes, SIZE, picture);
        }
        let found = jumps.end();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].frame, found[0].kind), (20, Kind::Stays));
    }

    #[test]
    fn two_that_fight_over_a_place_are_told_once() {
        let fight = film(60, 0, |picture| {
            let left = match picture {
                20..40 if picture % 2 == 0 => 200,
                _ => 260,
            };
            vec![([left, 100, 90, 90], 230)]
        });
        assert_eq!(fight.len(), 1, "{fight:?}");
        assert!(
            matches!(fight[0], (20..24, Kind::Flips(36..41))),
            "{fight:?}"
        );
        // Something small and pale, which is at two places.
        let small = film(30, 0, |picture| {
            let left = match picture {
                15..23 if picture % 2 == 0 => 460,
                _ => 300,
            };
            vec![([left, 80, 20, 30], 87)]
        });
        assert!(
            matches!(small[..], [(15..18, Kind::Flips(20..24))]),
            "{small:?}"
        );
        // The upper edge of a head that shakes a little while it walks, and of
        // one that never stops.
        let shakes = |until: u32, slope: usize| {
            film(40, 0, |picture| {
                let up = (20..until).contains(&picture) && picture % 2 == 0;
                let top = |column| slope * column + if up { 110 } else { 120 };
                let column = |at| ([300 + 10 * at, top(at), 10, 230 - top(at)], 230);
                (0..8).map(column).collect()
            })
        };
        assert_eq!(shakes(24, 0), [], "a step or two");
        assert_eq!(shakes(24, 6), [], "and at a slant");
        let shaken = shakes(34, 0);
        assert!(
            matches!(shaken[..], [(20..24, Kind::Flips(30..35))]),
            "{shaken:?}"
        );
        let blinks = film(90, 0, |picture| {
            let on = [20, 40, 60].contains(&picture);
            on.then_some(([300, 100, 120, 90], 240))
                .into_iter()
                .collect()
        });
        assert_eq!(blinks, [(20, Kind::Shows(1))]);
    }

    #[test]
    fn a_line_names_the_picture_the_moment_and_the_place() {
        let jump = Jump {
            frame: 73,
            kind: Kind::Shows(1),
            area: [0.5, 0.25, 0.125, 0.25],
            weight: 1.0,
            elsewhere: 1,
            again: 2,
            last: 200,
            back: 0,
        };
        let at = |frame: u32| f64::from(frame - 1) / 60.0;
        assert_eq!(
            jump.said((1920, 1080), at),
            "#73 1.20 s, 960,270,240,270 and at 1 more place: looks different for one frame, then as before; 2 more until 3.32 s"
        );
        assert_eq!(jump.frames(), [72, 73, 74]);
        let stays = Jump {
            kind: Kind::Stays,
            area: [0.0, 0.0, 1.0, 1.0],
            weight: 900.0,
            ..jump.clone()
        };
        let all = [stays, jump.clone(), jump.clone(), jump.clone(), jump];
        let (told, more) = worst(&all, 1);
        assert_eq!((told.len(), more), (5, 0));
    }
}
