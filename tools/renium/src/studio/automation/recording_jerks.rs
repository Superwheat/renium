//! Follows small points from picture to picture of a film and finds motion that
//! does not run on: what goes back for a moment and on again, and what stands
//! and goes by turns beside what moves evenly.
use std::ops::RangeInclusive;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;

use super::recording_jumps::{Jump, Kind};
use crate::system::give_way;

/// What a picture is made smaller to, at most this wide.
const WIDEST: usize = 1280;
/// The side of the squares of which each has one point that is followed, and
/// half the side of what is compared around a point.
const CELL: usize = 14;
const REACH: usize = 3;
const SIDE: usize = 2 * REACH + 1;
const AREA: usize = SIDE * SIDE;
const LEVELS: usize = 3;
const MOST_POINTS: usize = 1500;
/// A square is searched for a new point every so many pictures.
const ROUND: u32 = 4;
/// How many pictures of a point are kept at least, and how many after one have
/// to be known before it is judged.
const KEPT: usize = 32;
const LATER: usize = 14;
/// How far a point goes from one picture to the next that stands, and one that
/// moves.
const RESTS: f32 = 0.15;
const MOVES: f32 = 0.7;
/// And at least how far one that goes by steps. At low graphics levels Studio
/// draws slow edges in steps of two pixels.
const STEPS: f32 = 2.5;
/// How long things stood that start together, how long they have to go on, how
/// many points that are, and how near something is that still stands.
const STOOD: usize = 10;
const AFTER: usize = 4;
const TOGETHER: usize = 8;
const AMID: f32 = 40.0;

/// How many pictures wait for the search at most, and after how many times the
/// usual pause between two what moves is somewhere else altogether.
const WAITING: usize = 30;
const PAUSE: u64 = 3;

/// A picture of the film made smaller.
struct Small {
    frame: u32,
    step: u64,
    size: (usize, usize),
    pixels: Vec<u8>,
}

/// Searches a film while it is made, on a thread of its own that gives way to
/// the game.
pub(super) struct Jerks {
    pictures: SyncSender<Small>,
    search: JoinHandle<Vec<Jump>>,
    frames: u32,
}

impl Jerks {
    pub(super) fn start() -> Self {
        let (pictures, come) = sync_channel::<Small>(WAITING);
        let search = std::thread::spawn(move || {
            give_way();
            let mut search = Search::default();
            come.iter().for_each(|small| search.see(&small));
            search.end()
        });
        Self {
            pictures,
            search,
            frames: 0,
        }
    }

    /// Takes the next picture of the film, which is shown at this step. Where
    /// the search is too far behind it goes without this one.
    pub(super) fn see(&mut self, luma: &[u8], size: (usize, usize), step: u64) {
        self.frames += 1;
        let small = Small::of(luma, size, (self.frames, step));
        let _ = self.pictures.try_send(small);
    }

    pub(super) fn end(self) -> Vec<Jump> {
        drop(self.pictures);
        self.search.join().unwrap_or_default()
    }
}

impl Small {
    fn of(luma: &[u8], (width, height): (usize, usize), (frame, step): (u32, u64)) -> Self {
        let by = width.div_ceil(WIDEST).max(1);
        let size = (width / by, height / by);
        let luma = &luma[..width * height];
        let pixels = match by {
            // Written out, so that each is as fast as it can be.
            1 => luma.to_vec(),
            2 => smaller(luma, width, 2),
            by => smaller(luma, width, by),
        };
        Self {
            frame,
            step,
            size,
            pixels,
        }
    }
}

/// Each pixel from four of the square of pixels it stands for.
#[inline(always)]
fn smaller(luma: &[u8], width: usize, by: usize) -> Vec<u8> {
    let wide = width / by;
    let mut pixels = vec![0; luma.len() / width / by * wide];
    let rows = luma.chunks_exact(width * by);
    for (pixels, rows) in pixels.chunks_exact_mut(wide).zip(rows) {
        let pairs = (rows.chunks_exact(by)).zip(rows[by / 2 * width..].chunks_exact(by));
        for (pixel, (one, two)) in pixels.iter_mut().zip(pairs) {
            let sum = [one[0], one[by / 2], two[0], two[by / 2]].map(u16::from);
            *pixel = (sum.iter().sum::<u16>() / 4) as u8;
        }
    }
    pixels
}

struct Picture {
    width: usize,
    height: usize,
    pixels: Vec<f32>,
}

impl Picture {
    fn half(&self) -> Self {
        let (width, height) = (self.width / 2, self.height / 2);
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            let [one, two] =
                [2 * y, 2 * y + 1].map(|y| &self.pixels[y * self.width..][..2 * width]);
            let pairs = one.chunks_exact(2).zip(two.chunks_exact(2));
            pixels.extend(pairs.map(|(one, two)| (one[0] + one[1] + two[0] + two[1]) * 0.25));
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// The square around a place, `out` more on each side, or None where it is
    /// not all in the picture.
    fn square<const WIDE: usize, const ALL: usize>(&self, at: [f32; 2]) -> Option<[f32; ALL]> {
        let half = (WIDE / 2) as f32;
        let (left, top) = (at[0] - half, at[1] - half);
        if !(left >= 0.0 && top >= 0.0) {
            return None;
        }
        let (x, y) = (left as usize, top as usize);
        if x + WIDE >= self.width || y + WIDE >= self.height {
            return None;
        }
        let (right, down) = (left - x as f32, top - y as f32);
        let parts = [
            (1.0 - right) * (1.0 - down),
            right * (1.0 - down),
            (1.0 - right) * down,
            right * down,
        ];
        let mut square = [0.0; ALL];
        for row in 0..WIDE {
            let one = &self.pixels[(y + row) * self.width + x..][..WIDE + 1];
            let two = &self.pixels[(y + row + 1) * self.width + x..][..WIDE + 1];
            let out = &mut square[row * WIDE..][..WIDE];
            for at in 0..WIDE {
                out[at] = one[at] * parts[0]
                    + one[at + 1] * parts[1]
                    + two[at] * parts[2]
                    + two[at + 1] * parts[3];
            }
        }
        Some(square)
    }
}

type Levels = [Picture; LEVELS];

fn levels(small: &Small) -> Levels {
    let first = Picture {
        width: small.size.0,
        height: small.size.1,
        pixels: small.pixels.iter().map(|pixel| f32::from(*pixel)).collect(),
    };
    let second = first.half();
    let third = second.half();
    [first, second, third]
}

/// Where what is at `from` in one picture is in another, looked for around
/// `near`, and how much it differs there.
fn follow(one: &Levels, two: &Levels, from: [f32; 2], near: [f32; 2]) -> Option<([f32; 2], f32)> {
    const ROOM: usize = SIDE + 2;
    let mut moved = [near[0] - from[0], near[1] - from[1]];
    let mut differs = 0.0;
    for level in (0..LEVELS).rev() {
        let scale = 1.0 / (1 << level) as f32;
        let at = from.map(|at| (at + 0.5) * scale - 0.5);
        let Some(seen) = one[level].square::<ROOM, { ROOM * ROOM }>(at) else {
            if level == 0 {
                return None;
            }
            continue;
        };
        let (mut look, mut along, mut down) = ([0.0f32; AREA], [0.0f32; AREA], [0.0f32; AREA]);
        let (mut xx, mut xy, mut yy, mut mean) = (0.0, 0.0, 0.0, 0.0);
        for y in 0..SIDE {
            for x in 0..SIDE {
                let (place, index) = ((y + 1) * ROOM + x + 1, y * SIDE + x);
                look[index] = seen[place];
                mean += seen[place];
                along[index] = (seen[place + 1] - seen[place - 1]) * 0.5;
                down[index] = (seen[place + ROOM] - seen[place - ROOM]) * 0.5;
                xx += along[index] * along[index];
                xy += along[index] * down[index];
                yy += down[index] * down[index];
            }
        }
        mean /= AREA as f32;
        let size = xx * yy - xy * xy;
        if size < 1.0 {
            if level == 0 {
                return None;
            }
            continue;
        }
        let mut offset = moved.map(|moved| moved * scale);
        for _ in 0..10 {
            let Some(there) =
                two[level].square::<SIDE, AREA>([at[0] + offset[0], at[1] + offset[1]])
            else {
                if level == 0 {
                    return None;
                }
                break;
            };
            let lighter = there.iter().sum::<f32>() / AREA as f32 - mean;
            let (mut right, mut lower) = (0.0, 0.0);
            differs = 0.0;
            for index in 0..AREA {
                let apart = there[index] - lighter - look[index];
                right += apart * along[index];
                lower += apart * down[index];
                differs += apart.abs();
            }
            differs = differs / AREA as f32 + lighter.abs() * 0.3;
            let step = [
                (yy * right - xy * lower) / size,
                (xx * lower - xy * right) / size,
            ];
            offset = [offset[0] - step[0], offset[1] - step[1]];
            if step[0].abs().max(step[1].abs()) < 0.02 {
                break;
            }
        }
        moved = offset.map(|offset| offset / scale);
    }
    Some(([from[0] + moved[0], from[1] + moved[1]], differs))
}

/// Whether nothing changed around a place.
fn rests(one: &Levels, two: &Levels, at: [f32; 2]) -> bool {
    let squares = [one, two].map(|picture| picture[0].square::<SIDE, AREA>(at));
    let [Some(one), Some(two)] = squares else {
        return false;
    };
    let pairs = one.iter().zip(&two);
    pairs.map(|(one, two)| (one - two).abs()).sum::<f32>() < 0.8 * AREA as f32
}

/// How a point of the ground goes from one picture to the next.
type Turn = [f32; 6];
const STILL: Turn = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

fn turned(turn: &Turn, at: [f32; 2]) -> [f32; 2] {
    [0, 3].map(|row| turn[row] * at[0] + turn[row + 1] * at[1] + turn[row + 2])
}

fn apart(one: [f32; 2], two: [f32; 2]) -> f32 {
    (one[0] - two[0]).hypot(one[1] - two[1])
}

/// How the camera moved, the way in which most points went, and whether that is
/// at least half of all.
fn camera(pairs: &[([f32; 2], [f32; 2])], last: &Turn) -> (Turn, bool) {
    const NEAR: f32 = 0.6;
    let middle = |axis: usize| {
        let mut moved = (pairs.iter())
            .map(|(from, to)| to[axis] - from[axis])
            .collect::<Vec<_>>();
        let half = moved.len() / 2;
        moved.select_nth_unstable_by(half, f32::total_cmp);
        moved[half]
    };
    if pairs.len() < 12 {
        return (STILL, false);
    }
    let fits = |turn: &Turn| {
        pairs
            .iter()
            .filter(|(from, to)| apart(turned(turn, *from), *to) < NEAR)
            .count()
    };
    let slid = [1.0, 0.0, middle(0), 0.0, 1.0, middle(1)];
    // A few more points are no reason to believe that the camera moves.
    let mut best = STILL;
    let mut most = fits(&STILL) * 6 / 5 + 3;
    for start in [*last, slid] {
        let mut turn = start;
        for _ in 0..4 {
            turn = fitted(pairs, &turn, NEAR).unwrap_or(turn);
        }
        let count = fits(&turn);
        if count > most {
            (best, most) = (turn, count);
        }
    }
    (best, fits(&best) * 2 >= pairs.len())
}

fn fitted(pairs: &[([f32; 2], [f32; 2])], turn: &Turn, near: f32) -> Option<Turn> {
    let mut sums = [[0.0f64; 5]; 3];
    let mut count = 0;
    for (from, to) in pairs {
        if apart(turned(turn, *from), *to) > 2.0 * near {
            continue;
        }
        count += 1;
        let row = [f64::from(from[0]), f64::from(from[1]), 1.0];
        for (sums, of) in sums.iter_mut().zip(row) {
            for (sum, with) in
                sums.iter_mut()
                    .zip([row[0], row[1], 1.0, to[0].into(), to[1].into()])
            {
                *sum += of * with;
            }
        }
    }
    if count < 12 {
        return None;
    }
    for at in 0..3 {
        let first = sums[at][at];
        if first.abs() < 1e-6 {
            return None;
        }
        sums[at].iter_mut().for_each(|sum| *sum /= first);
        let held = sums[at];
        for other in (0..3).filter(|other| *other != at) {
            let by = sums[other][at];
            for (sum, held) in sums[other].iter_mut().zip(held) {
                *sum -= by * held;
            }
        }
    }
    let [x, y, z] = sums;
    Some([x[3], y[3], z[3], x[4], y[4], z[4]].map(|part| part as f32))
}

/// A point that is followed, where it was in the last pictures, and how much of
/// that the camera did not do.
struct Point {
    places: Vec<[f32; 2]>,
    way: Vec<[f32; 2]>,
    /// The picture the first of them belongs to.
    first: u32,
    /// The next picture to judge, and when it stood still between two moves:
    /// how often, and the last time.
    judge: u32,
    stood: u32,
    last: u32,
}

impl Point {
    fn new(at: [f32; 2], frame: u32) -> Self {
        Self {
            places: vec![at],
            way: vec![[0.0; 2]],
            first: frame,
            judge: frame,
            stood: 0,
            last: 0,
        }
    }

    fn at(&self) -> [f32; 2] {
        self.places[self.places.len() - 1]
    }

    /// Where it is next if it goes on like this.
    fn next(&self) -> [f32; 2] {
        let before = self.before(1);
        let at = self.at();
        [2.0 * at[0] - before[0], 2.0 * at[1] - before[1]]
    }

    /// Where it was so many pictures ago, or at first.
    fn before(&self, pictures: usize) -> [f32; 2] {
        self.places[self.places.len().saturating_sub(pictures + 1)]
    }

    /// Where else it may be in the next picture: back where it was, and where
    /// it would be if it had not gone back in the last one.
    fn jerked(&self) -> [[f32; 2]; 2] {
        let (one, two) = (self.before(1), self.before(2));
        [one, [0, 1].map(|axis| 3.0 * one[axis] - 2.0 * two[axis])]
    }

    fn go(&mut self, there: [f32; 2], ground: [f32; 2]) {
        let way = self.way[self.way.len() - 1];
        (self.way).push([way[0] + there[0] - ground[0], way[1] + there[1] - ground[1]]);
        self.places.push(there);
        if self.way.len() > 2 * KEPT {
            self.way.drain(..KEPT);
            self.places.drain(..KEPT);
            self.first += KEPT as u32;
        }
    }

    fn step(&self, at: usize) -> f32 {
        apart(self.way[at - 1], self.way[at])
    }

    fn rests(&self, mut pictures: RangeInclusive<usize>) -> bool {
        pictures.all(|at| self.step(at) < RESTS)
    }

    /// Whether it stood until the picture before the last few, and went off in
    /// the next one.
    fn starts(&self) -> bool {
        let Some(at) = self.way.len().checked_sub(1 + AFTER) else {
            return false;
        };
        at >= STOOD
            && self.step(at + 1) > MOVES
            && apart(self.way[at], self.way[at + AFTER]) > MOVES * AFTER as f32
            && self.rests(at + 1 - STOOD..=at)
    }

    /// What is wrong with its way in the pictures that have `LATER` more after
    /// them, or in all of them.
    fn judged(&mut self, all: bool) -> Vec<Wrong> {
        let until = (self.way.len()).saturating_sub(if all { 1 } else { LATER });
        let mut found = Vec::new();
        for at in (self.judge.saturating_sub(self.first) as usize).max(1)..until {
            let frame = self.first + at as u32;
            self.judge = frame + 1;
            let mut tell = |way, points| {
                found.push(Wrong {
                    way,
                    frame: frame + 1,
                    at: self.places[at],
                    points,
                });
            };
            if let Some(on) = back(&self.way, at) {
                tell(Way::Back, 1);
                self.judge = self.first + on as u32;
                break;
            }
            if turns_round(&self.way, at) {
                tell(Way::Round, 1);
                self.judge += 5;
                break;
            }
            if self.step(at) > STEPS {
                let stands = |at: &usize| self.step(*at) < RESTS;
                let still = (at + 1..self.way.len()).take_while(stands).count();
                let goes_on = self.way.len() > at + still + 1 && self.step(at + still + 1) > STEPS;
                if goes_on && (2..LATER - 1).contains(&still) {
                    self.stood = if frame - self.last > 20 {
                        1
                    } else {
                        self.stood + 1
                    };
                    self.last = frame;
                    if self.stood >= 3 {
                        tell(Way::Steps, u32::from(self.stood == 3));
                    }
                }
            }
        }
        found
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Back for a moment, and on again.
    Back,
    /// Thrown round from one picture to the next.
    Round,
    /// Stands and goes by turns.
    Steps,
    /// Many things that stood go off in the same picture.
    Starts,
}

impl Way {
    /// How many pictures apart those that belong together are at most, of how
    /// many points it is believed, and in how many pictures.
    fn asks(self) -> (u32, u32, u32) {
        match self {
            Self::Back => (6, 5, 1),
            Self::Round => (15, 6, 3),
            Self::Steps => (10, 6, 1),
            Self::Starts => (0, 1, 1),
        }
    }
}

/// What is wrong with the way of one point, the first picture of that, where it
/// is then, and 0 points where it was told before and only goes on.
struct Wrong {
    way: Way,
    frame: u32,
    at: [f32; 2],
    points: u32,
}

/// Motion that does not run on, of so many points from one picture to another.
struct Jerk {
    way: Way,
    frame: u32,
    until: u32,
    points: u32,
    /// Left, top, right and bottom in the smaller picture.
    area: [f32; 4],
    /// In how many pictures it happens.
    pictures: u32,
}

#[derive(Default)]
struct Search {
    last: Option<Levels>,
    /// The step of the last picture, and how long it came after the one before.
    came: u64,
    took: u64,
    size: [f32; 2],
    points: Vec<Point>,
    view: Option<Point>,
    camera: Option<Turn>,
    frames: u32,
    open: Vec<Jerk>,
    found: Vec<Jerk>,
}

impl Search {
    fn see(&mut self, small: &Small) {
        let took = small.step - self.came;
        let follows = small.frame == self.frames + 1 && took <= PAUSE * self.took.max(1);
        (self.frames, self.came, self.took) = (small.frame, small.step, took);
        self.size = [small.size.0, small.size.1].map(|side| side as f32);
        let this = levels(small);
        match self.last.take() {
            Some(last) if follows => self.go_on(&last, &this),
            _ => {
                for point in std::mem::take(&mut self.points) {
                    self.leave(point);
                }
                self.view = None;
            }
        }
        self.look(&this);
        self.last = Some(this);
    }

    fn go_on(&mut self, last: &Levels, this: &Levels) {
        let seek = |point: &Point, next: [f32; 2]| {
            let from = point.at();
            let (there, differs) = follow(last, this, from, next)?;
            let near = [0, 1].map(|axis| there[axis] + from[axis] - next[axis]);
            let (back, _) = follow(this, last, there, near)?;
            (differs < 9.0 && apart(back, from) < 0.4).then_some(there)
        };
        let mut there = (self.points.iter())
            .map(|point| {
                let from = point.at();
                if rests(last, this, from) {
                    return Some(from);
                }
                seek(point, point.next())
            })
            .collect::<Vec<_>>();
        // What jerks back fast is far from there, but all of it as far.
        let jerked = (self.points.iter().enumerate())
            .filter(|(index, point)| {
                there[*index].is_none() && apart(point.before(1), point.at()) > REACH as f32
            })
            .filter_map(|(index, point)| {
                let there = (point.jerked().into_iter()).find_map(|next| seek(point, next))?;
                let next = point.next();
                Some((index, there, [there[0] - next[0], there[1] - next[1]]))
            })
            .collect::<Vec<_>>();
        for (index, place, by) in &jerked {
            let alike = jerked.iter().filter(|other| apart(other.2, *by) < 1.0);
            if alike.count() >= Way::Back.asks().1 as usize {
                there[*index] = Some(*place);
            }
        }
        let pairs = (self.points.iter().zip(&there))
            .filter_map(|(point, there)| Some((point.at(), (*there)?)))
            .collect::<Vec<_>>();
        let (camera, is_sure) = camera(&pairs, self.camera.as_ref().unwrap_or(&STILL));
        self.camera = Some(camera);
        let mut found = Vec::new();
        let mut kept = Vec::with_capacity(pairs.len());
        for (mut point, there) in std::mem::take(&mut self.points).into_iter().zip(there) {
            if let Some(there) = there {
                point.go(there, turned(&camera, point.at()));
                found.extend(point.judged(false));
                kept.push(point);
            } else {
                found.extend(point.judged(true));
            }
        }
        self.points = kept;
        let started = (self.points.iter())
            .filter(|point| point.starts())
            .map(|point| point.places[point.places.len() - 1 - AFTER])
            .collect::<Vec<_>>();
        // Of something large that moves no part has things that stand around it.
        let stands = |point: &&Point| {
            let last = point.way.len() - 1;
            last >= STOOD && point.rests(last + 1 - STOOD.min(last)..=last)
        };
        let standing = (self.points.iter().filter(stands))
            .map(Point::at)
            .collect::<Vec<_>>();
        let amid = (started.iter())
            .filter(|at| standing.iter().any(|other| apart(**at, *other) < AMID))
            .count();
        if started.len() >= TOGETHER && amid * 2 > started.len() {
            let frame = self.frames - AFTER as u32 + 1;
            self.found.push(Jerk {
                way: Way::Starts,
                frame,
                until: frame,
                points: started.len() as u32,
                area: started.iter().fold(NOWHERE, |area, at| with(area, *at)),
                pictures: 1,
            });
        }
        for wrong in found {
            self.add(&wrong);
        }
        self.close(self.frames.saturating_sub(40));
        if !is_sure {
            self.view = None;
            return;
        }
        let size = self.size;
        let middle = size.map(|side| side / 2.0);
        let view = (self.view).get_or_insert_with(|| Point::new([0.0; 2], self.frames - 1));
        let moved = turned(&camera, middle);
        let at = view.at();
        view.go([0, 1].map(|axis| at[axis] + moved[axis] - middle[axis]), at);
        for Wrong { way, frame, .. } in view.judged(false) {
            if way == Way::Back {
                self.found.push(Jerk {
                    way,
                    frame,
                    until: frame,
                    points: self.points.len() as u32,
                    area: [0.0, 0.0, size[0], size[1]],
                    pictures: 1,
                });
            }
        }
    }

    /// Judges the rest of the way of a point that is followed no longer.
    fn leave(&mut self, mut point: Point) {
        for wrong in point.judged(true) {
            self.add(&wrong);
        }
    }

    /// Takes a point with something wrong to others of that moment.
    fn add(&mut self, wrong: &Wrong) {
        let Wrong {
            way,
            frame,
            at,
            points,
        } = *wrong;
        let (near, ..) = way.asks();
        let together = self.open.iter_mut().find(|open| {
            open.way == way && frame <= open.until + near && frame + near >= open.frame
        });
        match together {
            Some(open) => {
                open.pictures += u32::from(frame < open.frame || frame > open.until);
                open.frame = open.frame.min(frame);
                open.until = open.until.max(frame);
                open.points += points;
                open.area = with(open.area, at);
            }
            None => self.open.push(Jerk {
                way,
                frame,
                until: frame,
                points,
                area: with(NOWHERE, at),
                pictures: 1,
            }),
        }
    }

    /// Keeps what ended before a picture and is enough to be believed.
    fn close(&mut self, before: u32) {
        for jerk in self.open.extract_if(.., |open| open.until < before) {
            let (_, points, pictures) = jerk.way.asks();
            if jerk.points >= points && jerk.pictures >= pictures {
                self.found.push(jerk);
            }
        }
    }

    /// Takes new points where there are none.
    fn look(&mut self, this: &Levels) {
        let picture = &this[0];
        let (across, down) = (picture.width / CELL, picture.height / CELL);
        let mut held = vec![false; across * down];
        // Of two that came to the same place one is enough.
        let mut kept = Vec::with_capacity(self.points.len());
        let mut found = Vec::new();
        for mut point in std::mem::take(&mut self.points) {
            let at = point.at();
            let (x, y) = (at[0] as usize / CELL, at[1] as usize / CELL);
            let place = y.min(down - 1) * across + x.min(across - 1);
            if std::mem::replace(&mut held[place], true)
                && (kept.iter().rev().take(2 * across))
                    .any(|other: &Point| apart(other.at(), at) < 3.0)
            {
                found.extend(point.judged(true));
            } else {
                kept.push(point);
            }
        }
        self.points = kept;
        for wrong in found {
            self.add(&wrong);
        }
        for (place, is_held) in held.into_iter().enumerate() {
            let (x, y) = (place % across, place / across);
            let is_due = (x + 2 * y) as u32 % ROUND == self.frames % ROUND;
            if is_held || !is_due || self.points.len() >= MOST_POINTS {
                continue;
            }
            if let Some(at) = corner(picture, [x * CELL, y * CELL]) {
                self.points.push(Point::new(at, self.frames));
            }
        }
    }

    fn end(mut self) -> Vec<Jump> {
        for point in std::mem::take(&mut self.points) {
            self.leave(point);
        }
        self.close(u32::MAX);
        let size = self.size;
        self.found.iter().map(|jerk| jerk.told(size)).collect()
    }
}

impl Jerk {
    fn told(&self, [width, height]: [f32; 2]) -> Jump {
        const AROUND: f32 = 12.0;
        /// What a point counts beside what changes all at once.
        const WEIGHT: f32 = 60.0;
        let [left, top] = [self.area[0], self.area[1]].map(|side| (side - AROUND).max(0.0));
        let right = (self.area[2] + AROUND).min(width);
        let bottom = (self.area[3] + AROUND).min(height);
        let area = [
            left / width,
            top / height,
            (right - left) / width,
            (bottom - top) / height,
        ];
        let kind = match self.way {
            Way::Back => Kind::Back(self.until),
            Way::Round => Kind::Round(self.until),
            Way::Steps => Kind::Steps(self.until),
            Way::Starts => Kind::Starts,
        };
        Jump::new(self.frame, kind, area, self.points as f32 * WEIGHT)
    }
}

const NOWHERE: [f32; 4] = [f32::MAX, f32::MAX, 0.0, 0.0];

/// An area with a place in it too.
fn with(area: [f32; 4], [x, y]: [f32; 2]) -> [f32; 4] {
    [
        area[0].min(x),
        area[1].min(y),
        area[2].max(x),
        area[3].max(y),
    ]
}

/// Until when what moved until `at` goes back there, before it goes on.
fn back(way: &[[f32; 2]], at: usize) -> Option<usize> {
    const LEAST: f32 = 1.2;
    if at < 3 {
        return None;
    }
    let here = way[at];
    let came = [here[0] - way[at - 3][0], here[1] - way[at - 3][1]];
    let length = came[0].hypot(came[1]);
    if length < 2.0 {
        return None;
    }
    let along = |from: [f32; 2], to: [f32; 2]| {
        ((to[0] - from[0]) * came[0] + (to[1] - from[1]) * came[1]) / length
    };
    // It came all the way in this direction.
    if (at - 2..=at).any(|at| along(way[at - 1], way[at]) < 0.1 * length) {
        return None;
    }
    if !flips(way, at) {
        return None;
    }
    let until = way.len().min(at + 7);
    let (turn, most) = (at + 1..until)
        .map(|next| (next, -along(here, way[next])))
        .max_by(|one, two| one.1.total_cmp(&two.1))?;
    if most < LEAST.max(0.15 * length) {
        return None;
    }
    let until = way.len().min(turn + 7);
    let on = (turn + 1..until).find(|next| along(way[turn], way[*next]) > LEAST.max(0.6 * most))?;
    (turn - 1..=turn + 1).any(|at| flips(way, at)).then_some(on)
}

/// Whether what moved there goes the other way in the very next picture. What
/// runs round in a circle turns a little in each.
fn flips(way: &[[f32; 2]], at: usize) -> bool {
    const LEAST: f32 = 0.6;
    let Some([from, here, to]) = way.get(at - 1..=at + 1).and_then(|way| way.first_chunk()) else {
        return false;
    };
    let (came, goes) = (
        [here[0] - from[0], here[1] - from[1]],
        [to[0] - here[0], to[1] - here[1]],
    );
    let (one, two) = (came[0].hypot(came[1]), goes[0].hypot(goes[1]));
    one.min(two) > LEAST && came[0] * goes[0] + came[1] * goes[1] < -0.4 * one * two
}

/// Whether what moved steadily is thrown round at `at`.
fn turns_round(way: &[[f32; 2]], at: usize) -> bool {
    if at < 5 || at + 6 >= way.len() {
        return false;
    }
    let between = |from: usize, to: usize| [0, 1].map(|axis| way[to][axis] - way[from][axis]);
    let (came, goes) = (between(at - 5, at), between(at + 1, at + 6));
    let (one, two) = (came[0].hypot(came[1]), goes[0].hypot(goes[1]));
    one.min(two) >= 5.0
        && came[0] * goes[0] + came[1] * goes[1] < -0.6 * one * two
        && (at..at + 2).any(|at| flips(way, at))
}

/// The place in a square that is easiest to find again, such as a corner or a
/// small thing.
fn corner(picture: &Picture, [left, top]: [usize; 2]) -> Option<[f32; 2]> {
    const LEAST: f32 = 60.0;
    let (left, top) = (left.max(REACH + 3), top.max(REACH + 3));
    let right = (left + CELL).min(picture.width - REACH - 3);
    let bottom = (top + CELL).min(picture.height - REACH - 3);
    let wide = CELL + 4;
    let mut slopes = [[0.0f32; 3]; (CELL + 4) * (CELL + 4)];
    for y in top - 2..bottom + 2 {
        for x in left - 2..right + 2 {
            let at = y * picture.width + x;
            let along = (picture.pixels[at + 1] - picture.pixels[at - 1]) * 0.5;
            let down =
                (picture.pixels[at + picture.width] - picture.pixels[at - picture.width]) * 0.5;
            slopes[(y + 2 - top) * wide + x + 2 - left] =
                [along * along, along * down, down * down];
        }
    }
    let (mut best, mut place) = (LEAST, None);
    for y in (top..bottom).step_by(2) {
        for x in (left..right).step_by(2) {
            let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
            for row in 0..5 {
                for [one, two, three] in &slopes[(y - top + row) * wide + x - left..][..5] {
                    xx += one;
                    xy += two;
                    yy += three;
                }
            }
            let half = (xx + yy) * 0.5;
            let least = half - ((xx - yy) * (xx - yy) * 0.25 + xy * xy).sqrt();
            if least > best {
                (best, place) = (least, Some([x as f32, y as f32]));
            }
        }
    }
    place
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (640, 360);
    type Dots = Vec<[f32; 2]>;

    /// What is found in a film of 90 pictures with small bright things where
    /// `dots` has them, over a ground with a pattern that has gone
    /// by `pan` pixels.
    fn film(pan: impl Fn(u32) -> f32, dots: impl Fn(u32) -> Dots) -> Vec<(u32, Kind)> {
        film_over(1.0, pan, dots)
    }

    /// The same over a ground with a pattern that is so strong.
    fn film_over(
        depth: f32,
        pan: impl Fn(u32) -> f32,
        dots: impl Fn(u32) -> Dots,
    ) -> Vec<(u32, Kind)> {
        let mut search = Search::default();
        for picture in 1..=90 {
            let gone = pan(picture);
            let mut luma = Vec::with_capacity(SIZE.0 * SIZE.1);
            for y in 0..SIZE.1 {
                let down = [0.31, 0.083].map(|wave| (y as f32 * wave).sin());
                luma.extend((0..SIZE.0).map(|x| {
                    let along = [0.27, 0.071].map(|wave| ((x as f32 + gone) * wave).sin());
                    (80.0 + depth * (along[0] * down[0] * 28.0 + along[1] * down[1] * 30.0)) as u8
                }));
            }
            for [x, y] in dots(picture) {
                for row in (y - 6.0).max(0.0) as usize..((y + 7.0) as usize).min(SIZE.1) {
                    for column in (x - 6.0).max(0.0) as usize..((x + 7.0) as usize).min(SIZE.0) {
                        let far = (column as f32 - x).hypot(row as f32 - y);
                        let pixel = &mut luma[row * SIZE.0 + column];
                        *pixel += ((4.5 - far).clamp(0.0, 1.0) * (230.0 - f32::from(*pixel))) as u8;
                    }
                }
            }
            search.see(&Small::of(&luma, SIZE, (picture, picture.into())));
        }
        let found = search.end();
        found.iter().map(|jump| (jump.frame, jump.kind)).collect()
    }

    /// Two rows of twelve things below each other, each `way` pixels along.
    fn row(way: f32) -> Dots {
        let place = |at: usize| {
            let (x, y) = ((at % 4) * 31 + at / 12 * 190, at % 12 * 26);
            [60.0 + way + x as f32, 30.0 + y as f32]
        };
        (0..24).map(place).collect()
    }

    #[test]
    fn a_wide_picture_is_searched_at_a_part_of_its_size() {
        for (width, by) in [(1280, 1), (1284, 2), (2564, 3)] {
            let size = (width, 7);
            // Every pixel tells in which square of pixels it is.
            let of = |x: usize, y: usize| (x / by % 16 * 16 + y / by) as u8;
            let luma = (0..width * 7).map(|at| of(at % width, at / width));
            let small = Small::of(&luma.collect::<Vec<_>>(), size, (4, 5));
            assert_eq!(
                (small.size, small.frame, small.step),
                ((width / by, 7 / by), 4, 5)
            );
            let squares = (0..small.size.0 * small.size.1)
                .map(|at| of(at % small.size.0 * by, at / small.size.0 * by));
            assert_eq!(small.pixels, squares.collect::<Vec<_>>(), "{width}");
        }
        // Four pixels of each square count, and all of them alike.
        let luma = [10, 20, 30, 40, 50, 60, 70, 80];
        assert_eq!(smaller(&luma, 4, 2), [35, 55]);
    }

    #[test]
    fn what_moves_evenly_is_no_jerk() {
        for pan in [0.0, 1.3] {
            let on = |picture: u32| row(3.0 * picture as f32);
            assert_eq!(film(|at| pan * at as f32, on), [], "straight on, {pan}");
            let round = |picture: u32| {
                let circle = |at: u32| {
                    let turn = picture as f32 * (0.05 + at as f32 * 0.008) + at as f32;
                    let [x, y] = [
                        80.0 + (at % 5) as f32 * 120.0,
                        70.0 + (at / 5) as f32 * 110.0,
                    ];
                    [x + 40.0 * turn.cos(), y + 40.0 * turn.sin()]
                };
                (0..15).map(circle).collect()
            };
            assert_eq!(
                film(|at| pan * at as f32, round),
                [],
                "round and round, {pan}"
            );
            let falls = |picture: u32| {
                let falls = |at: u32| {
                    let gone = ((picture + 9 * at) % 60) as f32;
                    [40.0 + at as f32 * 45.0, 10.0 + gone * gone * 0.09]
                };
                (0..12).map(falls).collect()
            };
            assert_eq!(film(|at| pan * at as f32, falls), [], "falling, {pan}");
            let swings = |picture: u32| row(100.0 + 50.0 * (picture as f32 * 0.1).sin());
            assert_eq!(film(|at| pan * at as f32, swings), [], "to and fro, {pan}");
        }
    }

    #[test]
    fn what_jerks_back_is_found_also_while_the_camera_moves() {
        for pan in [0.0, 1.3] {
            let found = film(
                |at| pan * at as f32,
                |picture| {
                    let back = match picture {
                        50 => 6.0,
                        51 => 12.0,
                        52 => 9.0,
                        _ => 0.0,
                    };
                    row(3.0 * picture as f32 - back)
                },
            );
            assert!(
                matches!(found[..], [(50, Kind::Back(50))]),
                "{pan}: {found:?}"
            );
            // So fast that it is then far from where it would go on to.
            let found = film_over(
                0.2,
                |at| pan * at as f32,
                |picture| {
                    let (slow, fast) = (picture.min(26) as f32, picture.max(26) - 26);
                    let back = if picture == 50 { 13.0 } else { 0.0 };
                    row(slow * slow / 8.0 + 6.5 * fast as f32 - back)
                },
            );
            assert!(
                matches!(found[..], [(50, Kind::Back(50))]),
                "fast, {pan}: {found:?}"
            );
            let found = film(
                |at| pan * at as f32,
                |picture| row(3.0 * picture.min(90 - picture) as f32),
            );
            assert_eq!(found, [], "all at once the other way, {pan}");
        }
    }

    #[test]
    fn a_view_that_jerks_back_is_found() {
        let found = film(
            |picture| 2.5 * picture as f32 - if picture == 40 { 6.0 } else { 0.0 },
            |_| Dots::new(),
        );
        assert!(matches!(found[..], [(40, Kind::Back(40))]), "{found:?}");
    }

    #[test]
    fn what_stands_and_goes_by_turns_is_found() {
        for pan in [0.0, 1.3] {
            let found = film(
                |at| pan * at as f32,
                |picture| row(6.0 * (picture / 4) as f32 - pan * picture as f32),
            );
            assert!(
                matches!(found[..], [(_, Kind::Steps(until))] if until > 70),
                "{pan}: {found:?}"
            );
        }
    }

    #[test]
    fn many_that_start_together_beside_others_that_stand_are_found() {
        let blocks = |together: bool| {
            film(
                |_| 0.0,
                move |picture| {
                    let things = (0..40).map(|at| {
                        let [x, y] = [
                            30.0 + (at % 10) as f32 * 30.0,
                            100.0 + (at / 10) as f32 * 30.0,
                        ];
                        let goes = match at % 2 {
                            0 if together => 40,
                            0 => 30 + at,
                            _ => 1000,
                        };
                        [x, y - 1.5 * picture.saturating_sub(goes) as f32]
                    });
                    things.collect()
                },
            )
        };
        assert_eq!(blocks(true), [(41, Kind::Starts)]);
        assert_eq!(blocks(false), []);
    }
}
