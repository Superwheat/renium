//! Finds where a picture of a film does not fit its neighbors: what is there
//! for a few pictures only, what flips with each picture, and what changes all
//! at once. What moves changes about as much from each picture to the next, so
//! only what stands out from that counts.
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
/// within so many steps of the film.
const BEFORE: usize = 5;
const AFTER: usize = 6;
const NEAR: u64 = 12;
/// The least a block changes, of 255, and how much more than around that time.
const LEAST: f32 = 4.0;
const STANDS_OUT: f32 = 2.2;
/// What shows longer than this is no glitch.
const SHORT: u64 = 6;
/// How many blocks a glitch covers at least, or where it is strong, and how
/// many what changes and stays: numbers and words on the screen change so too.
const SMALLEST: usize = 8;
const STRONG: (usize, f32) = (4, 25.0);
/// How much changes beside something that moves, as a share of what it does.
const PASSES: f32 = 0.2;
const LARGE: usize = BLOCKS / 33;
/// In how many pictures in a row a thinner strip flips at least: something
/// that shakes while it moves passes back over its edge once or twice.
const LASTS: usize = 4;
const MOST_TOLD: usize = 4;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    /// There for so many pictures, and then all is as before.
    Shows(u32),
    /// Two pictures in turn, until this one.
    Flips(u32),
    /// Something else at once, which stays.
    Stays,
}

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
}

#[derive(Default)]
pub(super) struct Jumps {
    seen: VecDeque<Seen>,
    frames: u32,
    found: Vec<Jump>,
}

/// The brightness of `points` of a picture, each from up to a dozen pixels.
fn shrunk(luma: &[u8], (width, height): (usize, usize)) -> Vec<u8> {
    let places = |index: usize, to: usize, from: usize, most: usize| {
        let (start, end) = (index * from / to, ((index + 1) * from).div_ceil(to));
        let count = (end - start).min(most);
        (0..count).map(move |at| start + (2 * at + 1) * (end - start) / (2 * count))
    };
    let columns = (0..WIDE)
        .map(|x| places(x, WIDE, width, 4).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let mut points = Vec::with_capacity(WIDE * HIGH);
    let mut sums = vec![0u32; WIDE];
    for y in 0..HIGH {
        sums.fill(0);
        let mut rows = 0;
        for row in places(y, HIGH, height, 3) {
            let row = &luma[row * width..][..width];
            for (sum, columns) in sums.iter_mut().zip(&columns) {
                *sum += columns.iter().map(|x| u32::from(row[*x])).sum::<u32>();
            }
            rows += 1;
        }
        let means = sums.iter().zip(&columns);
        points.extend(means.map(|(sum, columns)| (sum / (rows * columns.len() as u32)) as u8));
    }
    points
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

/// The heaviest group of blocks that touch each other, and what it weighs.
fn heaviest(marked: &[bool], weight: &[f32]) -> (Vec<usize>, f32) {
    let (mut left, mut best) = (marked.to_vec(), (Vec::new(), 0.0));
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
        if weighs > best.1 {
            best = (group, weighs);
        }
    }
    best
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

impl Jumps {
    /// Takes the next picture of the film, which is shown at this step.
    pub(super) fn see(&mut self, luma: &[u8], size: (usize, usize), step: u64) {
        self.frames += 1;
        let points = shrunk(luma, size);
        let change = match self.seen.back_mut() {
            // The same picture again is none of its own.
            Some(last) if last.points == points => {
                last.again += 1;
                last.until = step;
                return;
            }
            Some(last) => (0..BLOCKS)
                .map(|block| differs(&last.points, &points, block))
                .collect(),
            None => vec![0.0; BLOCKS],
        };
        self.seen.push_back(Seen {
            frame: self.frames,
            step,
            again: 0,
            until: step,
            points,
            change,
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
        let usual = |block: usize| {
            // One of them may be the way back.
            let (mut most, mut second) = (0.0f32, 0.0f32);
            for other in before.iter().chain(&after) {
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
            return self.add(at, &blocks, weight, Kind::Flips(self.seen[at].frame));
        }
        let (blocks, weight) =
            marked(&|block| this.change[block] > STANDS_OUT * late * usual(block));
        if !is_enough(&blocks, weight) {
            return;
        }
        let strength = weight / blocks.len() as f32;
        // A hand that swings past is quick and small, too.
        if blocks.len() < SMALLEST && strength < 2.0 * STANDS_OUT * mean(&blocks, usual) {
            return;
        }

        let is_camera = blocks.len() > BLOCKS / 4;
        // Also beside all that changes there, though too little to stand out.
        let whole = {
            let mut held = vec![0.0; BLOCKS];
            blocks.iter().for_each(|block| held[*block] = 1.0);
            let changed = this.change.iter().map(|change| *change > LEAST);
            heaviest(&changed.collect::<Vec<_>>(), &held).0
        };
        let moves = |pictures: usize| {
            let sides = [&before, &after].map(|side| {
                let near = &side[..pictures.min(side.len())];
                |block: usize| {
                    near.iter()
                        .fold(0.0, |most, other| other.change[block].max(most))
                }
            });
            // Something quick is at another place in the next picture, where all
            // was quiet until then.
            let goes_on = |to: usize| {
                let moved = (0..BLOCKS).filter(|block| {
                    let [to, from] = [to, 1 - to].map(|side| sides[side](*block));
                    to >= 0.5 * strength && to >= 2.0 * from.max(this.change[*block])
                });
                moved.count() * 5 >= blocks.len() * 2
            };
            // What moves changes what is beside it a picture earlier or later, much
            // or, unless it is the camera, more than on the other side of this moment.
            let passes = |blocks: &[usize]| {
                let beside = beside(blocks);
                let [one, two] = [0, 1].map(|side: usize| mean(&beside, &sides[side]));
                let (less, more) = (one.min(two), one.max(two));
                more >= PASSES * strength || !is_camera && more > LEAST + STANDS_OUT * less
            };
            passes(&blocks) || (0..2).any(goes_on) || passes(&whole)
        };
        if moves(1) {
            return;
        }

        let thick = is_thick(&blocks);
        let motion = if thick {
            0.5 * mean(&blocks, usual)
        } else {
            0.0
        };
        let alike = |one: &Seen, two: &Seen, pictures: usize| {
            let apart = mean(&blocks, |block| differs(&one.points, &two.points, block));
            apart < (0.35 * strength + pictures as f32 * motion).min(0.75 * strength)
        };
        let back = (after.iter().enumerate())
            .take_while(|(_, next)| next.step - this.step <= SHORT)
            .find(|(index, next)| alike(next, last, index + 2));
        if let Some((_, back)) = back {
            // A view that turns may stand still in every second picture.
            if moves(2) {
                return;
            }
            let shown = Kind::Shows(back.frame - this.frame);
            return self.add(at, &blocks, weight, shown);
        }
        let stays = after.iter().take(3).enumerate().next_back();
        let stood = before.iter().skip(1).enumerate().next_back();
        if blocks.len() >= LARGE
            && thick
            && later >= 2
            && stays.is_none_or(|(index, later)| alike(later, this, index + 1))
            && stood.is_none_or(|(index, earlier)| alike(earlier, last, index + 1))
        {
            self.add(at, &blocks, weight, Kind::Stays);
        }
    }

    fn add(&mut self, at: usize, blocks: &[usize], weight: f32, kind: Kind) {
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
            let alike = std::mem::discriminant(&known.kind) == std::mem::discriminant(&kind);
            if alike && shared(known.area, area) > 0.4 {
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
            again: 0,
            last: frame,
            back,
        });
    }
}

/// The ones worth telling, in the order of the film: what flashes before what
/// merely changes at once, and the heavier first. And how many more there are.
pub(super) fn worst(jumps: &[Jump]) -> (Vec<&Jump>, usize) {
    let mut order = jumps.iter().collect::<Vec<_>>();
    order.sort_by(|one, two| {
        let stays = |jump: &Jump| jump.kind == Kind::Stays;
        (stays(one).cmp(&stays(two))).then(two.weight.total_cmp(&one.weight))
    });
    let more = order.len().saturating_sub(MOST_TOLD);
    order.truncate(MOST_TOLD);
    order.sort_by_key(|jump| jump.frame);
    (order, more)
}

impl Jump {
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
            Kind::Stays => "changes all at once and stays".to_string(),
        };
        let again = match self.again {
            0 => String::new(),
            times => format!("; {times} more until {:.2} s", at(self.last)),
        };
        format!(
            "#{} {:.2} s, {place}: {what}{again}",
            self.frame,
            at(self.frame)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (640, 360);

    /// A film in which `draw` paints rectangles over a ground with a pattern
    /// that moves by `pan` pixels a picture.
    fn film(
        pictures: u32,
        pan: usize,
        draw: impl Fn(u32) -> Vec<([usize; 4], u8)>,
    ) -> Vec<(u32, Kind)> {
        let mut jumps = Jumps::default();
        for picture in 1..=pictures {
            let mut luma = vec![0; SIZE.0 * SIZE.1];
            for (at, pixel) in luma.iter_mut().enumerate() {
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
            jumps.see(&luma, SIZE, picture.into());
        }
        let found = jumps.end();
        found.iter().map(|jump| (jump.frame, jump.kind)).collect()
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
    fn what_changes_at_once_is_told_from_what_moves_or_fades() {
        let none: [(u32, Kind); 0] = [];
        let window = ([200, 80, 240, 200], 230);
        let opens = film(40, 0, |picture| {
            (picture >= 20).then_some(window).into_iter().collect()
        });
        assert_eq!(opens, [(20, Kind::Stays)]);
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
            again: 2,
            last: 200,
            back: 0,
        };
        let at = |frame: u32| f64::from(frame - 1) / 60.0;
        assert_eq!(
            jump.said((1920, 1080), at),
            "#73 1.20 s, 960,270,240,270: looks different for one frame, then as before; 2 more until 3.32 s"
        );
        assert_eq!(jump.frames(), [72, 73, 74]);
        let stays = Jump {
            kind: Kind::Stays,
            area: [0.0, 0.0, 1.0, 1.0],
            weight: 900.0,
            ..jump.clone()
        };
        let all = [stays, jump.clone(), jump.clone(), jump.clone(), jump];
        let (told, more) = worst(&all);
        assert_eq!((told.len(), more), (4, 1));
        assert!(told.iter().all(|jump| jump.kind == Kind::Shows(1)));
    }
}
