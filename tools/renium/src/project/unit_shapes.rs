//! The shapes parts collide with, and what a ray or a moving shape meets
//! first: `rbx test --offline` answers Raycast and its relatives with them.

use anyhow::{Context, Result, ensure};

pub(super) type V = [f64; 3];

pub(super) fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub(super) fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub(super) fn scale(a: V, by: f64) -> V {
    a.map(|part| part * by)
}
pub(super) fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(super) fn length(a: V) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: V) -> V {
    scale(a, 1.0 / length(a).max(1e-300))
}

/// Where something is and how it is turned, by rows.
#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub(super) at: V,
    pub(super) turn: [V; 3],
}

impl Frame {
    pub(super) fn out(&self, v: V) -> V {
        self.turn.map(|row| dot(row, v))
    }
    pub(super) fn inward(&self, v: V) -> V {
        let t = &self.turn;
        [0, 1, 2].map(|i| t[0][i] * v[0] + t[1][i] * v[1] + t[2][i] * v[2])
    }
}

/// A convex body around its own middle.
#[derive(Clone)]
pub(super) enum Shape {
    Box(V),
    /// The radius, half the length along X.
    Cylinder(f64, f64),
    Ball(f64),
    Hull(Hull),
}

#[derive(Clone)]
pub(super) struct Hull {
    corners: Vec<V>,
    /// The way each side faces and how far out it is.
    sides: Vec<(V, f64)>,
}

impl Hull {
    /// The hull around corners, whose sides it finds from every three of them
    /// that have all others behind.
    pub(super) fn around(corners: Vec<V>) -> Option<Self> {
        let size = corners.iter().map(|c| length(*c)).fold(0.0, f64::max);
        let near = size.max(1e-3) * 1e-6;
        let mut faces = first_faces(&corners, near)?;
        for index in 0..corners.len() {
            let corner = corners[index];
            let seen = |face: &Face| dot(face.way, corner) - face.out > near;
            let (gone, kept): (Vec<_>, Vec<_>) = faces.into_iter().partition(seen);
            faces = kept;
            // The edges between what the corner sees and what it does not.
            let edges = gone.iter().flat_map(|face| face.edges());
            let edges = edges.collect::<std::collections::HashSet<_>>();
            for &(a, b) in &edges {
                if !edges.contains(&(b, a)) {
                    faces.extend(Face::of(&corners, [a, b, index]));
                }
            }
        }
        let mut sides = Vec::<(V, f64)>::new();
        for face in &faces {
            let same = |(way, _): &(V, f64)| dot(*way, face.way) > 1.0 - 1e-9;
            if !sides.iter().any(same) {
                let out = corners.iter().map(|c| dot(face.way, *c));
                sides.push((face.way, out.fold(f64::MIN, f64::max)));
            }
        }
        (sides.len() >= 4).then_some(Self { corners, sides })
    }

    fn sized(&self, by: V) -> Option<Self> {
        let corners = self.corners.iter();
        Self::around(corners.map(|c| [0, 1, 2].map(|i| c[i] * by[i])).collect())
    }
}

struct Face {
    of: [usize; 3],
    way: V,
    out: f64,
}

impl Face {
    fn of(corners: &[V], of: [usize; 3]) -> Option<Self> {
        let [a, b, c] = of.map(|index| corners[index]);
        let way = cross(sub(b, a), sub(c, a));
        if length(way) < 1e-14 {
            return None;
        }
        let way = unit(way);
        Some(Self {
            of,
            way,
            out: dot(way, a),
        })
    }

    fn edges(&self) -> [(usize, usize); 3] {
        let [a, b, c] = self.of;
        [(a, b), (b, c), (c, a)]
    }
}

/// The four sides between four corners that lie in no plane.
fn first_faces(corners: &[V], near: f64) -> Option<Vec<Face>> {
    let farthest = |far: &dyn Fn(V) -> f64| {
        let best = corners.iter().enumerate();
        let best = best.max_by(|one, other| far(*one.1).total_cmp(&far(*other.1)))?;
        (far(*best.1) > near).then_some(best.0)
    };
    let a = 0;
    let from = *corners.first()?;
    let b = farthest(&|c| length(sub(c, from)))?;
    let along = unit(sub(corners[b], from));
    let c = farthest(&|c| length(cross(sub(c, from), along)))?;
    let way = unit(cross(along, sub(corners[c], from)));
    let d = farthest(&|c| dot(sub(c, from), way).abs())?;
    let (b, c) = match dot(sub(corners[d], from), way) > 0.0 {
        true => (c, b),
        false => (b, c),
    };
    let faces = [[a, b, c], [a, d, b], [b, d, c], [c, d, a]];
    let faces = faces.map(|of| Face::of(corners, of));
    faces.into_iter().collect()
}

impl Shape {
    /// The corner of it that is farthest in a direction, and how far it is
    /// rounded beyond that.
    fn farthest(&self, way: V) -> V {
        match self {
            Self::Ball(_) => [0.0; 3],
            Self::Box(half) => [0, 1, 2].map(|i| half[i].copysign(way[i])),
            Self::Cylinder(radius, half) => {
                let round = (way[1] * way[1] + way[2] * way[2]).sqrt().max(1e-300);
                let [y, z] = [way[1], way[2]].map(|part| part / round * radius);
                [half.copysign(way[0]), y, z]
            }
            Self::Hull(hull) => {
                let corners = hull.corners.iter().copied();
                let better = |one: V, other: V| match dot(other, way) > dot(one, way) {
                    true => other,
                    false => one,
                };
                corners.reduce(better).unwrap_or_default()
            }
        }
    }

    pub(super) fn rounded(&self) -> f64 {
        match self {
            Self::Ball(radius) => *radius,
            _ => 0.0,
        }
    }

    /// How far along a way from `from`, as a share of it, the surface is met
    /// from outside, and how that faces.
    fn met(&self, from: V, way: V) -> Option<(f64, V)> {
        match self {
            Self::Box(half) => {
                let sides = (0..6).map(|side| {
                    let mut facing = [0.0; 3];
                    facing[side / 2] = if side % 2 == 0 { 1.0 } else { -1.0 };
                    (facing, half[side / 2])
                });
                met_sides(sides, from, way)
            }
            Self::Hull(hull) => met_sides(hull.sides.iter().copied(), from, way),
            Self::Ball(radius) => {
                let share = met_round(from, way, *radius)?.0;
                (share >= 0.0).then(|| (share, unit(add(from, scale(way, share)))))
            }
            Self::Cylinder(radius, half) => {
                let caps = [([1.0, 0.0, 0.0], *half), ([-1.0, 0.0, 0.0], *half)];
                let flat = |v: V| [0.0, v[1], v[2]];
                let (enters, leaves) = match length(flat(way)) < 1e-12 {
                    true if length(flat(from)) > *radius => return None,
                    true => (f64::MIN, f64::MAX),
                    false => met_round(flat(from), flat(way), *radius)?,
                };
                let (first, last, facing) = between_sides(caps.into_iter(), from, way)?;
                let (share, facing) = match enters > first {
                    true => (enters, unit(flat(add(from, scale(way, enters))))),
                    false => (first, facing),
                };
                (share >= 0.0 && share <= last.min(leaves)).then_some((share, facing))
            }
        }
    }
}

/// Where a line enters and leaves a ball around the middle.
fn met_round(from: V, way: V, radius: f64) -> Option<(f64, f64)> {
    let (a, b, c) = (dot(way, way), dot(from, way), dot(from, from));
    let under = b * b - a * (c - radius * radius);
    (a > 0.0 && under >= 0.0).then(|| ((-b - under.sqrt()) / a, (-b + under.sqrt()) / a))
}

fn between_sides(sides: impl Iterator<Item = (V, f64)>, from: V, way: V) -> Option<(f64, f64, V)> {
    let (mut first, mut last, mut facing) = (f64::MIN, f64::MAX, [0.0; 3]);
    for (side, out) in sides {
        let (above, falls) = (dot(side, from) - out, dot(side, way));
        if falls.abs() < 1e-12 {
            if above > 0.0 {
                return None;
            }
            continue;
        }
        let at = -above / falls;
        if falls > 0.0 {
            last = last.min(at);
        } else if at > first {
            (first, facing) = (at, side);
        }
    }
    (first <= last).then_some((first, last, facing))
}

fn met_sides(sides: impl Iterator<Item = (V, f64)>, from: V, way: V) -> Option<(f64, V)> {
    let (first, _, facing) = between_sides(sides, from, way)?;
    (first >= 0.0).then_some((first, facing))
}

/// The bodies one part collides with.
#[derive(Clone)]
pub(super) struct Body {
    pub(super) frame: Frame,
    /// Half the size of the box around it.
    pub(super) half: V,
    pub(super) shapes: std::rc::Rc<Vec<Shape>>,
}

/// What something met: how far it went, where and how the surface faces.
pub(super) struct Met {
    pub(super) distance: f64,
    pub(super) at: V,
    pub(super) facing: V,
}

/// Studio takes nothing that begins at a surface, or ends there.
const NEAR: f64 = 1e-4;

impl Body {
    /// Half the size of the upright box around it.
    pub(super) fn reach(&self) -> V {
        let half = self.half;
        (self.frame.turn).map(|row| (0..3).map(|i| row[i].abs() * half[i]).sum())
    }

    /// The box around it, which for a ball or a cylinder is that of the shape
    /// and not of the size its part has. A ball's is upright.
    pub(super) fn bounds(&self) -> Self {
        let mut frame = self.frame;
        if let [Shape::Ball(_)] = self.shapes[..] {
            frame.turn = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        }
        let half = match self.shapes[..] {
            [Shape::Ball(radius)] => [radius; 3],
            [Shape::Cylinder(radius, half)] => [half, radius, radius],
            _ => self.half,
        };
        Self {
            frame,
            half,
            shapes: std::rc::Rc::new(vec![Shape::Box(half)]),
        }
    }

    pub(super) fn ray(&self, from: V, way: V) -> Option<Met> {
        let (start, along) = (
            self.frame.inward(sub(from, self.frame.at)),
            self.frame.inward(way),
        );
        let far = length(way);
        let met = self
            .shapes
            .iter()
            .filter_map(|shape| shape.met(start, along));
        let met = met.filter(|(share, _)| share * far > NEAR * 0.01 && *share < 1.0 - 1e-7);
        let (share, facing) = met.min_by(|one, other| one.0.total_cmp(&other.0))?;
        Some(Met {
            distance: share * far,
            at: add(from, scale(way, share)),
            facing: self.frame.out(facing),
        })
    }

    /// What this body meets of another one on its way.
    pub(super) fn cast(&self, way: V, other: &Self) -> Option<Met> {
        let far = length(way);
        if far == 0.0 {
            return None;
        }
        let along = scale(way, 1.0 / far);
        let mut first: Option<Met> = None;
        for own in self.shapes.iter() {
            for shape in other.shapes.iter() {
                let most = first.as_ref().map_or(far, |met| met.distance);
                let met = cast((own, self.frame), along, most, (shape, other.frame));
                first = met.or(first);
            }
        }
        first
    }

    /// Whether both reach into each other, or with a slack above zero come as
    /// near as that. Corners have no gap below zero, so a slack below zero
    /// makes this body smaller instead.
    pub(super) fn overlaps(&self, other: &Self, slack: f64) -> bool {
        let widest = self.half.into_iter().fold(1e-3, f64::max);
        let mut frame = self.frame;
        frame.turn = frame
            .turn
            .map(|row| scale(row, 1.0 + slack.min(0.0) / widest));
        self.shapes.iter().any(|own| {
            (other.shapes.iter()).any(|shape| {
                let gap = gap((own, frame), (shape, other.frame));
                gap.0 - own.rounded() - shape.rounded() <= slack.max(0.0)
            })
        })
    }
}

fn cast(own: (&Shape, Frame), along: V, most: f64, other: (&Shape, Frame)) -> Option<Met> {
    let rounded = own.0.rounded() + other.0.rounded();
    let (mut gone, mut frame) = (0.0, own.1);
    for step in 0..256 {
        let (core, near) = gap((own.0, frame), other);
        let left = core - rounded;
        // Away from the other one, and towards this.
        let facing = unit(near.0);
        let closes = -dot(facing, along);
        if left <= NEAR {
            let at = add(near.1, scale(facing, other.0.rounded()));
            let met = Met {
                // The last bit, or a cast at a wall comes out short of it.
                distance: gone + if closes > 1e-3 { left / closes } else { 0.0 },
                at,
                facing,
            };
            return (step > 0 && core > 0.0).then_some(met);
        }
        if closes <= 1e-9 {
            return None;
        }
        // Nothing of the other is nearer than the plane between both.
        gone += (left - NEAR * 0.5) / closes;
        if gone >= most {
            return None;
        }
        frame.at = add(own.1.at, scale(along, gone));
    }
    None
}

/// The gap between two bodies without their rounding: how wide it is, which
/// way it leads from the second to the first, and where it begins on the
/// second. By Gilbert, Johnson and Keerthi.
fn gap(one: (&Shape, Frame), other: (&Shape, Frame)) -> (f64, (V, V)) {
    let farthest = |(shape, frame): (&Shape, Frame), way: V| {
        add(frame.at, frame.out(shape.farthest(frame.inward(way))))
    };
    let corner = |way: V| {
        let on = farthest(other, scale(way, -1.0));
        (sub(farthest(one, way), on), on)
    };
    let start = sub(other.1.at, one.1.at);
    let start = if length(start) < 1e-9 {
        [1.0, 0.0, 0.0]
    } else {
        start
    };
    let mut held = vec![corner(start)];
    let mut shares = vec![1.0];
    let mut nearest = held[0].0;
    for _ in 0..64 {
        let size = length(nearest);
        if size < 1e-9 {
            return (0.0, ([0.0; 3], held[0].1));
        }
        let next = corner(scale(nearest, -1.0));
        // Not nearer than what is known already.
        let gained = size * size - dot(nearest, next.0);
        if gained <= 1e-10 * size.max(1e-3) || held.iter().any(|(c, _)| *c == next.0) {
            break;
        }
        held.push(next);
        let Some((kept, new)) = nearest_of(&held) else {
            return (0.0, ([0.0; 3], held[0].1));
        };
        held = kept.iter().map(|(index, _)| held[*index]).collect();
        shares = kept.into_iter().map(|(_, share)| share).collect();
        if length(new) >= size {
            nearest = new;
            break;
        }
        nearest = new;
    }
    let on = held.iter().zip(&shares);
    let on = on.fold([0.0; 3], |sum, ((_, on), share)| {
        add(sum, scale(*on, *share))
    });
    (length(nearest), (nearest, on))
}

type Shares = Vec<(usize, f64)>;

/// The point of up to four corners' hull that is nearest to zero, with the
/// corners it lies between; None when zero is inside.
fn nearest_of(held: &[(V, V)]) -> Option<(Shares, V)> {
    let corners = held.iter().map(|(c, _)| *c).collect::<Vec<_>>();
    if corners.len() == 4 && holds_zero(&corners) {
        return None;
    }
    let mut best: Option<(Shares, V)> = None;
    for chosen in 1_usize..1 << corners.len() {
        let chosen = (0..corners.len()).filter(|index| chosen >> index & 1 == 1);
        let chosen = chosen.collect::<Vec<_>>();
        let Some(shares) = shares_of(&corners, &chosen) else {
            continue;
        };
        let point = (chosen.iter().zip(&shares)).fold([0.0; 3], |sum, (index, share)| {
            add(sum, scale(corners[*index], *share))
        });
        if best
            .as_ref()
            .is_none_or(|(_, held)| length(point) < length(*held))
        {
            best = Some((chosen.into_iter().zip(shares).collect(), point));
        }
    }
    best
}

fn holds_zero(c: &[V]) -> bool {
    let volume = |a: V, b: V, c: V, d: V| dot(sub(a, d), cross(sub(b, d), sub(c, d)));
    let zero = [0.0; 3];
    let whole = volume(c[0], c[1], c[2], c[3]);
    if whole.abs() < 1e-14 {
        return false;
    }
    let parts = [
        volume(zero, c[1], c[2], c[3]),
        volume(c[0], zero, c[2], c[3]),
        volume(c[0], c[1], zero, c[3]),
        volume(c[0], c[1], c[2], zero),
    ];
    parts.iter().all(|part| part / whole >= 0.0)
}

/// How much of each of one to three corners makes the point of their plane
/// nearest to zero, when that lies between them.
fn shares_of(corners: &[V], chosen: &[usize]) -> Option<Vec<f64>> {
    let shares = match *chosen {
        [_] => vec![1.0],
        [a, b] => {
            let (a, along) = (corners[a], sub(corners[b], corners[a]));
            let share = -dot(a, along) / dot(along, along).max(1e-300);
            vec![1.0 - share, share]
        }
        [a, b, c] => {
            let (a, ab, ac) = (
                corners[a],
                sub(corners[b], corners[a]),
                sub(corners[c], corners[a]),
            );
            let (bb, cc, bc) = (dot(ab, ab), dot(ac, ac), dot(ab, ac));
            let (b, c) = (-dot(a, ab), -dot(a, ac));
            let whole = bb * cc - bc * bc;
            if whole <= 1e-14 * bb * cc {
                return None;
            }
            let (b, c) = ((b * cc - c * bc) / whole, (c * bb - b * bc) / whole);
            vec![1.0 - b - c, b, c]
        }
        _ => return None,
    };
    (shares.iter().all(|share| *share >= 0.0)).then_some(shares)
}

/// The shape of a part of a class or `Enum.PartType` with this size.
pub(super) fn plain(kind: &str, size: V) -> Shape {
    let [x, y, z] = scale(size, 0.5);
    let corners = |corners: &[V]| {
        let sized = corners.iter().map(|c| [c[0] * x, c[1] * y, c[2] * z]);
        Hull::around(sized.collect()).map_or(Shape::Box([x, y, z]), Shape::Hull)
    };
    match kind {
        "Ball" => Shape::Ball(x.min(y).min(z)),
        "Cylinder" => Shape::Cylinder(y.min(z), x),
        // The slope rises to the back.
        "Wedge" => corners(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [-1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
        ]),
        "CornerWedge" => corners(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, -1.0],
        ]),
        _ => Shape::Box([x, y, z]),
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, left) = self
            .0
            .split_at_checked(count)
            .context("it ends too early")?;
        self.0 = left;
        Ok(taken)
    }
    fn number(&mut self) -> Result<usize> {
        let bytes = self.take(4)?.try_into()?;
        Ok(u32::from_le_bytes(bytes) as usize)
    }
    fn numbers(&mut self, count: usize) -> Result<Vec<usize>> {
        let bytes = self.take(count.checked_mul(4).context("too many numbers")?)?;
        let numbers = bytes.as_chunks::<4>().0.iter();
        Ok(numbers.map(|n| u32::from_le_bytes(*n) as usize).collect())
    }
    fn corners(&mut self, count: usize) -> Result<Vec<V>> {
        let bytes = self.take(count.checked_mul(12).context("too many corners")?)?;
        let numbers = bytes.as_chunks::<4>().0.iter();
        let numbers = numbers.map(|n| f64::from(f32::from_le_bytes(*n)));
        let numbers = numbers.collect::<Vec<_>>();
        Ok(numbers.as_chunks::<3>().0.to_vec())
    }
}

/// The hulls Studio saved for a union or a mesh, in the size it was made in;
/// None where it collides as its box. `rbx_mesh` by krakow10 describes the
/// format.
fn saved_hulls(data: &[u8]) -> Result<Option<Vec<Vec<V>>>> {
    let mut data = Reader(data);
    ensure!(data.take(6)? == b"CSGPHS", "it is no collision shape");
    let version = data.number()?;
    // A `BLOCK`, or the kind that is a box.
    match version {
        0 => return Ok(None),
        3..=5 => {}
        6 => drop(data.take(40)?),
        7 | 8 => {
            if data.take(1)? == [2] {
                return Ok(None);
            }
            data.take(if version == 7 { 40 } else { 1 })?;
        }
        _ => anyhow::bail!("its version {version} is not known"),
    }
    if version == 8 {
        return packed_hulls(data.0).map(Some);
    }
    let mut hulls = Vec::new();
    while !data.0.is_empty() {
        for _ in 0..2 {
            let size = data.number()?;
            data.take(size)?;
        }
        let numbers = data.number()?;
        ensure!(data.number()? == 4, "its corners are not known");
        hulls.push(data.corners(numbers / 3)?);
        let indices = data.number()?;
        data.numbers(indices)?;
    }
    Ok(Some(hulls))
}

const MOST_BYTES: u64 = 64 << 20;

fn packed_hulls(packed: &[u8]) -> Result<Vec<Vec<V>>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let unpacked = zstd::stream::read::Decoder::new(packed)?;
    unpacked.take(MOST_BYTES).read_to_end(&mut bytes)?;
    let mut data = Reader(&bytes);
    let head = data.numbers(9)?;
    let [hulls, corners, _, _, _, plain, bits, symbols, _] = head[..] else {
        anyhow::bail!("its head is not whole");
    };
    data.take(24)?;
    let mut found = Vec::new();
    if plain > 0 {
        let mut plain = Reader(data.take(plain)?);
        let ranges = plain.number()?;
        let ranges = plain.numbers(ranges)?;
        plain.numbers(ranges.last().copied().unwrap_or(0))?;
        let ranges = plain.number()?;
        let ranges = plain.numbers(ranges)?;
        let held = plain.corners(ranges.last().copied().unwrap_or(0) / 3)?;
        for range in ranges.windows(2) {
            let hull = held.get(range[0] / 3..range[1] / 3);
            found.push(hull.context("a hull has no corners")?.to_vec());
        }
    }
    let mut symbols = Symbols {
        words: data.take(symbols)?.as_chunks::<4>().0,
        at: 0,
        bits,
    };
    let corners = data.corners(corners)?;
    let mut left = &corners[..];
    for _ in 0..hulls {
        let (hull, others) = left
            .split_at_checked(symbols.corners_of_hull()?)
            .context("a hull has no corners")?;
        found.push(hull.to_vec());
        left = others;
    }
    Ok(found)
}

/// The steps in which the triangles of a hull were walked (Edgebreaker). Only
/// how many corners a hull has is asked of them.
struct Symbols<'a> {
    words: &'a [[u8; 4]],
    at: usize,
    bits: usize,
}

impl Symbols<'_> {
    fn bit(&mut self) -> Result<bool> {
        ensure!(self.at < self.bits, "its triangles end too early");
        let word = self.words.get(self.at / 32).context("it ends too early")?;
        // Each word begins with its highest bit, the last one with the
        // highest that is used.
        let used = (self.bits - self.at / 32 * 32).min(32);
        let bit = u32::from_le_bytes(*word) >> (used - 1 - self.at % 32) & 1;
        self.at += 1;
        Ok(bit == 1)
    }

    fn corners_of_hull(&mut self) -> Result<usize> {
        // The first triangle has three; each split opens a branch that ends.
        let (mut corners, mut open) = (3, 1);
        while open > 0 {
            if !self.bit()? {
                corners += 1;
                continue;
            }
            match (self.bit()?, self.bit()?) {
                (false, false) => open += 1,
                (true, true) => open -= 1,
                _ => {}
            }
        }
        Ok(corners)
    }
}

/// The shapes of a union or mesh of this size that was made in `made`, or
/// None when it collides as its box.
pub(super) fn saved(data: &[u8], size: V, made: V) -> Result<Option<Vec<Shape>>> {
    let Some(hulls) = saved_hulls(data)? else {
        return Ok(None);
    };
    let by = [0, 1, 2].map(|i| {
        if made[i] > 0.0 {
            size[i] / made[i]
        } else {
            1.0
        }
    });
    let hulls = hulls.into_iter().filter_map(Hull::around);
    let shapes = hulls.filter_map(|hull| hull.sized(by));
    let shapes = shapes.map(Shape::Hull).collect::<Vec<_>>();
    ensure!(!shapes.is_empty(), "it holds no body");
    Ok(Some(shapes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one Studio writes now is in scenarios/areas/same_shapes.rbxm.
    #[test]
    fn a_shape_is_read_in_every_format_studio_had() {
        let corners =
            [0, 1, 2, 3].map(|at| [1, 2, 3].map(|axis| if at == axis { 2.0 } else { 0.0 }));
        for (version, head) in [(3, 0), (5, 0), (6, 40), (7, 41)] {
            let mut data = b"CSGPHS".to_vec();
            let numbers = |numbers: &[u32]| {
                numbers
                    .iter()
                    .flat_map(|n| n.to_le_bytes())
                    .collect::<Vec<_>>()
            };
            data.extend(numbers(&[version]));
            data.resize(data.len() + head, 1);
            data.extend(numbers(&[4, 0, 4, 0, 12, 4]));
            data.extend(
                corners
                    .as_flattened()
                    .iter()
                    .flat_map(|n: &f32| n.to_le_bytes()),
            );
            data.extend(numbers(&[3, 0, 1, 2]));
            let shapes = saved(&data, [4.0, 2.0, 2.0], [2.0; 3]).unwrap().unwrap();
            let [Shape::Hull(hull)] = &shapes[..] else {
                panic!("version {version} holds one body");
            };
            assert_eq!(hull.corners[1], [4.0, 0.0, 0.0]);
            assert_eq!(hull.sides.len(), 4);
        }
        for of_box in [
            &b"CSGPHS\0\0\0\0BLOCK"[..],
            b"CSGPHS\x07\0\0\0\x02",
            b"CSGPHS\x08\0\0\0\x02",
        ] {
            assert!(saved(of_box, [1.0; 3], [1.0; 3]).unwrap().is_none());
        }
        assert!(saved(b"CSGPHS\x09\0\0\0\x01", [1.0; 3], [1.0; 3]).is_err());
    }

    const CORNERS: [V; 4] = [
        [0.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [0.0, 2.0, 0.0],
        [0.0, 0.0, 2.0],
    ];

    fn words(numbers: &[u32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_le_bytes()).collect()
    }

    fn corners() -> Vec<u8> {
        let numbers = CORNERS.iter().flatten();
        numbers.flat_map(|n| (*n as f32).to_le_bytes()).collect()
    }

    /// What a ray down at this place meets of the shape in twice its size.
    fn met_at(data: &[u8], x: f64, z: f64) -> Option<(f64, V)> {
        let shapes = saved(data, [4.0; 3], [2.0; 3]).unwrap().unwrap();
        assert_eq!(shapes.len(), 1);
        shapes[0].met([x, 10.0, z], [0.0, -10.0, 0.0])
    }

    fn is_the_corner_of_a_box(data: &[u8]) {
        let (share, facing) = met_at(data, 1.0, 1.0).unwrap();
        assert!((share - 0.8).abs() < 1e-6, "{share}");
        assert!(
            facing
                .iter()
                .all(|part| (part - 3f64.sqrt() / 3.0).abs() < 1e-6)
        );
        assert!(met_at(data, 2.5, 2.0).is_none());
    }

    #[test]
    fn a_saved_mesh_collides_as_its_hull_in_the_size_it_has_now() {
        let hull = [
            words(&[0, 0, 12, 4]),
            corners(),
            words(&[12, 0, 1, 2, 0, 3, 1, 1, 3, 2, 2, 3, 0]),
        ]
        .concat();
        let plain = [b"CSGPHS".to_vec(), words(&[3]), hull.clone()].concat();
        is_the_corner_of_a_box(&plain);
        is_the_corner_of_a_box(&[b"CSGPHS".to_vec(), words(&[6]), vec![0; 40], hull].concat());

        // One corner more than the first triangle, a branch, and both end.
        let (steps, count) = (0o477, 10);
        let head = words(&[1, 4, 0, 0, 0, 0, count, 4, 0]);
        let packed = [head, vec![0; 24], words(&[steps]), corners()].concat();
        let packed = zstd::encode_all(&packed[..], 3).unwrap();
        let packed = [b"CSGPHS".to_vec(), words(&[8]), vec![1, 0], packed].concat();
        is_the_corner_of_a_box(&packed);
    }

    #[test]
    fn a_saved_shape_that_is_a_box_or_damaged_is_told_from_one_with_a_hull() {
        let of = |parts: &[&[u8]]| [&[&b"CSGPHS"[..]], parts].concat().concat();
        let (size, made) = ([4.0; 3], [2.0; 3]);
        for data in [of(&[&words(&[0])]), of(&[&words(&[7]), &[2]])] {
            assert!(saved(&data, size, made).unwrap().is_none());
        }
        for (data, why) in [
            (b"something".to_vec(), "no collision shape"),
            (of(&[&words(&[9])]), "version 9"),
            (
                of(&[&words(&[3]), &words(&[0, 0, 12, 4, 0])]),
                "ends too early",
            ),
            (of(&[&words(&[3])]), "holds no body"),
        ] {
            let told = saved(&data, size, made).err().unwrap().to_string();
            assert!(told.contains(why), "{told}");
        }
    }
}
