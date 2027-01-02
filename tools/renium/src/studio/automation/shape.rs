//! Judges the shape of a thing by its triangles, as a camera sees them that
//! goes around it: where one looks through faces that are drawn on one side
//! only, where faces in one plane flicker, and what touches nothing.
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};

use rayon::prelude::*;
use serde::Deserialize;

use super::*;
use crate::rbx::union::{self, Union};
use crate::system::vector::{Vector, cross, dot, length, plus, unit};

type Line = (f64, String);

/// So many rays look along each side of a view.
const RAYS: usize = 192;
/// Studs of free way in front of a face that a camera needs to look at it.
const ROOM: f64 = 2.5;
/// Faces so near to each other flicker, in studs.
const SAME_PLANE: f64 = 0.002;
/// A mesh with more loose pieces than this is made that way: leaves, gravel.
const MOST_PIECES: usize = 12;
const MOST_LOOSE: usize = 5;
/// How many things of a folder one picture shows, as in the plugin.
const SHOWN: usize = 6;
/// How long the things of a folder are judged, at most.
const MOST_TIME: Duration = Duration::from_secs(40);
/// By their numbers.
const SIDES: [&str; 6] = ["Right", "Left", "Top", "Bottom", "Back", "Front"];

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Part {
    path: String,
    /// Block, Wedge, CornerWedge, Cylinder, Ball, Mesh, Union, or Box for a shape
    /// that Studio does not hand out.
    kind: String,
    /// Its position and then the rows of its rotation.
    at: Vec<f64>,
    size: Vector,
    color: Vector,
    /// It is a union that keeps the colors of its parts.
    colored: bool,
    look: String,
    /// One sees through it.
    clear: bool,
    double_sided: bool,
    /// It is not of the thing but beside it.
    near: bool,
    /// Which of the meshes, or of the unions.
    mesh: usize,
}

impl Part {
    fn out(&self, point: Vector) -> Vector {
        [0, 1, 2].map(|row| self.at[row] + dot(point, self.row(row)))
    }

    fn inside(&self, point: Vector) -> Vector {
        let away = plus(point, [self.at[0], self.at[1], self.at[2]], -1.);
        [0, 1, 2].map(|axis| (0..3).map(|row| away[row] * self.row(row)[axis]).sum())
    }

    fn row(&self, row: usize) -> Vector {
        [0, 1, 2].map(|axis| self.at[3 + 3 * row + axis])
    }

    /// How far its real surface is from its triangles.
    fn slack(&self) -> f64 {
        match self.kind.as_str() {
            "Ball" | "Cylinder" => 0.01 * self.size[1].min(self.size[2]),
            _ => 0.,
        }
    }

    /// The number of the side that a face with this `normal` is on.
    fn side(&self, normal: Vector) -> usize {
        let out = [0, 1, 2].map(|axis| {
            let across = [0, 1, 2].map(|row| self.row(row)[axis]);
            dot(across, normal)
        });
        let axis = (0..3).max_by(|a, b| out[*a].abs().total_cmp(&out[*b].abs()));
        let axis = axis.unwrap_or(0);
        2 * axis + usize::from(out[axis] < 0.)
    }

    fn looks_like(&self, other: &Self) -> bool {
        let apart = (0..3).map(|part| (self.color[part] - other.color[part]).abs());
        self.look == other.look && apart.sum::<f64>() < 10.
    }
}

/// The corners and faces of a part in studs from its middle.
type Faces = (Vec<Vector>, Vec<[u32; 3]>);

fn faces(part: &Part, meshes: &[Faces]) -> Option<Faces> {
    let half = part.size.map(|side| side / 2.);
    let corner = |index: usize| {
        [0, 1, 2].map(|axis| {
            if index >> axis & 1 == 1 {
                half[axis]
            } else {
                -half[axis]
            }
        })
    };
    let solid = |corners: Vec<Vector>, sides: &[&[u32]]| {
        let count = corners.len() as f64;
        let middle = corners
            .iter()
            .fold([0.; 3], |sum, at| plus(sum, *at, 1. / count));
        let mut faces = Vec::new();
        for side in sides {
            for next in side.windows(2).skip(1) {
                let [a, b, c] = [side[0], next[0], next[1]].map(|at| corners[at as usize]);
                let out = cross(plus(b, a, -1.), plus(c, a, -1.));
                faces.push(match dot(out, plus(a, middle, -1.)) > 0. {
                    true => [side[0], next[0], next[1]],
                    false => [side[0], next[1], next[0]],
                });
            }
        }
        (corners, faces)
    };
    let corners = |count: usize| (0..count).map(corner).collect::<Vec<_>>();
    Some(match part.kind.as_str() {
        "Block" | "Box" => solid(
            corners(8),
            &[
                &[0, 1, 5, 4],
                &[2, 3, 7, 6],
                &[0, 2, 6, 4],
                &[1, 3, 7, 5],
                &[0, 1, 3, 2],
                &[4, 5, 7, 6],
            ],
        ),
        "Wedge" => {
            let mut corners = corners(8);
            corners.drain(2..4);
            solid(
                corners,
                &[
                    &[0, 1, 3, 2],
                    &[2, 3, 5, 4],
                    &[0, 1, 5, 4],
                    &[0, 2, 4],
                    &[1, 3, 5],
                ],
            )
        }
        "CornerWedge" => solid(
            [0, 1, 4, 5, 3].map(corner).to_vec(),
            &[
                &[0, 1, 3, 2],
                &[1, 3, 4],
                &[0, 1, 4],
                &[0, 2, 4],
                &[2, 3, 4],
            ],
        ),
        "Cylinder" => {
            const SIDES: u32 = 32;
            let across = half[1].min(half[2]);
            let ring = |x: f64| {
                (0..SIDES).map(move |side| {
                    let (up, along) =
                        (f64::from(side) / f64::from(SIDES) * std::f64::consts::TAU).sin_cos();
                    [x, across * up, across * along]
                })
            };
            let sides = (0..SIDES).map(|side| {
                let next = (side + 1) % SIDES;
                vec![side, next, SIDES + next, SIDES + side]
            });
            let sides = sides.chain([(0..SIDES).collect(), (SIDES..2 * SIDES).collect()]);
            let sides = sides.collect::<Vec<_>>();
            let sides = sides.iter().map(Vec::as_slice).collect::<Vec<_>>();
            solid(ring(-half[0]).chain(ring(half[0])).collect(), &sides)
        }
        "Ball" => {
            const ROUND: u32 = 24;
            let across = half[0].min(half[1]).min(half[2]);
            let turn = |step: u32| f64::from(step) / f64::from(ROUND) * std::f64::consts::TAU;
            let corners = (0..=ROUND / 2).flat_map(|up| {
                (0..ROUND).map(move |side| {
                    let ((wide, high), (z, x)) = (turn(up).sin_cos(), turn(side).sin_cos());
                    [across * wide * x, across * high, across * wide * z]
                })
            });
            let sides = (0..ROUND / 2).flat_map(|up| {
                (0..ROUND).map(move |side| {
                    let next = (side + 1) % ROUND;
                    let [low, high] = [up * ROUND, (up + 1) * ROUND];
                    vec![low + side, low + next, high + next, high + side]
                })
            });
            let sides = sides.collect::<Vec<_>>();
            let sides = sides.iter().map(Vec::as_slice).collect::<Vec<_>>();
            solid(corners.collect(), &sides)
        }
        _ => {
            let (corners, faces) = meshes.get(part.mesh)?;
            let (low, high) = bounds(corners.iter().copied());
            let place = |at: &Vector| {
                [0, 1, 2].map(|axis| {
                    let wide = (high[axis] - low[axis]).max(1e-9);
                    ((at[axis] - low[axis]) / wide - 0.5) * part.size[axis]
                })
            };
            (corners.iter().map(place).collect(), faces.clone())
        }
    })
}

/// Whether every edge has a face on both sides, and each piece shows its outer
/// side: then nobody outside sees the inner one. `known` has the first corner at
/// each place, and `sets` tells which corners hang together.
fn is_closed(
    corners: &[Vector],
    faces: &[[u32; 3]],
    known: &HashMap<[i64; 3], usize>,
    sets: &mut Sets,
) -> bool {
    let first = |corner: u32| known[&place(corners[corner as usize])];
    let (mut edges, mut filled) = (HashMap::new(), HashMap::new());
    for face in faces {
        let own = face.map(first);
        for side in 0..3 {
            let (one, two) = (own[side], own[(side + 1) % 3]);
            *edges.entry((one.min(two), one.max(two))).or_insert(0) += one.cmp(&two) as i32;
        }
        let [a, b, c] = face.map(|corner| corners[corner as usize]);
        *filled.entry(sets.of(own[0])).or_insert(0.) += dot(a, cross(b, c));
    }
    edges.values().all(|left| *left == 0) && filled.values().all(|filled| *filled > 0.)
}

/// Corners at one place are one.
fn place(corner: Vector) -> [i64; 3] {
    corner.map(|part| (part * 1e4).round() as i64)
}

fn bounds(points: impl Iterator<Item = Vector>) -> (Vector, Vector) {
    points.fold(
        ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
        |(low, high), at| {
            (
                [0, 1, 2].map(|axis| low[axis].min(at[axis])),
                [0, 1, 2].map(|axis| high[axis].max(at[axis])),
            )
        },
    )
}

struct Triangle {
    at: [Vector; 3],
    normal: Vector,
    part: usize,
    shell: usize,
}

impl Triangle {
    /// How far along `way` from `from` it is met.
    fn met(&self, from: Vector, way: Vector) -> Option<f64> {
        let [a, b, c] = self.at;
        let (one, two) = (plus(b, a, -1.), plus(c, a, -1.));
        let across = cross(way, two);
        let volume = dot(one, across);
        if volume.abs() < 1e-14 {
            return None;
        }
        let away = plus(from, a, -1.);
        let u = dot(away, across) / volume;
        let beside = cross(away, one);
        let v = dot(way, beside) / volume;
        (u >= 0. && v >= 0. && u + v <= 1.).then(|| dot(two, beside) / volume)
    }

    fn away(&self, point: Vector) -> f64 {
        let flat = dot(plus(point, self.at[0], -1.), self.normal);
        let on = plus(point, self.normal, -flat);
        let within = (0..3).all(|side| {
            let (a, b) = (self.at[side], self.at[(side + 1) % 3]);
            dot(cross(plus(b, a, -1.), plus(on, a, -1.)), self.normal) >= 0.
        });
        if within { flat.abs() } else { f64::INFINITY }
    }

    fn edges(&self) -> [(Vector, Vector); 3] {
        [0, 1, 2].map(|side| {
            (
                self.at[side],
                plus(self.at[(side + 1) % 3], self.at[side], -1.),
            )
        })
    }

    /// How far the nearest points of both are from each other.
    fn gap(&self, other: &Self) -> f64 {
        let pierces = |one: &Self, two: &Self| {
            let mut edges = one.edges().into_iter();
            edges.any(|(from, way)| {
                two.met(from, way)
                    .is_some_and(|at| (0. ..=1.).contains(&at))
            })
        };
        if pierces(self, other) || pierces(other, self) {
            return 0.;
        }
        let corners = self.at.iter().map(|at| other.away(*at));
        let corners = corners.chain(other.at.iter().map(|at| self.away(*at)));
        let edges = self.edges().into_iter();
        let edges = edges.flat_map(|one| other.edges().map(|two| edges_apart(one, two)));
        corners.chain(edges).fold(f64::INFINITY, f64::min)
    }
}

fn edges_apart((p, d): (Vector, Vector), (q, e): (Vector, Vector)) -> f64 {
    let r = plus(p, q, -1.);
    let (a, b, c) = (dot(d, d).max(1e-18), dot(d, e), dot(e, e).max(1e-18));
    let (f, g) = (dot(d, r), dot(e, r));
    let least = a * c - b * b;
    let s = match least > 1e-12 * a * c {
        true => ((b * g - f * c) / least).clamp(0., 1.),
        false => 0.,
    };
    let t = ((b * s + g) / c).clamp(0., 1.);
    let s = ((b * t - f) / a).clamp(0., 1.);
    length(plus(plus(r, d, s), e, -t))
}

/// Where the way from `from` enters a box and where it leaves it, which is
/// before that where it misses the box.
fn crossed((low, high): (Vector, Vector), from: Vector, way: Vector) -> (f64, f64) {
    let (mut first, mut last) = (f64::NEG_INFINITY, f64::INFINITY);
    for axis in 0..3 {
        let one = (low[axis] - from[axis]) / way[axis];
        let two = (high[axis] - from[axis]) / way[axis];
        first = first.max(one.min(two));
        last = last.min(one.max(two));
    }
    (first, last)
}

/// A box of the tree: its triangles, or where it has none itself the two boxes
/// in it, the first right behind it.
struct Node {
    low: Vector,
    high: Vector,
    second: usize,
    own: std::ops::Range<usize>,
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    order: Vec<usize>,
}

impl Tree {
    fn new(triangles: &[Triangle]) -> Self {
        let mut tree = Self {
            nodes: Vec::new(),
            order: (0..triangles.len()).collect(),
        };
        if !triangles.is_empty() {
            tree.grow(triangles, 0..triangles.len());
        }
        tree
    }

    fn grow(&mut self, triangles: &[Triangle], own: std::ops::Range<usize>) {
        let corners = self.order[own.clone()]
            .iter()
            .flat_map(|index| triangles[*index].at);
        let (low, high) = bounds(corners);
        let index = self.nodes.len();
        self.nodes.push(Node {
            low,
            high,
            second: 0,
            own: own.clone(),
        });
        if own.len() <= 4 {
            return;
        }
        let axis = (0..3).max_by(|a, b| (high[*a] - low[*a]).total_cmp(&(high[*b] - low[*b])));
        let middle = |index: &usize| {
            triangles[*index]
                .at
                .iter()
                .map(|at| at[axis.unwrap_or(0)])
                .sum::<f64>()
        };
        let half = own.len() / 2;
        self.order[own.clone()]
            .select_nth_unstable_by(half, |a, b| middle(a).total_cmp(&middle(b)));
        self.nodes[index].own = 0..0;
        self.grow(triangles, own.start..own.start + half);
        self.nodes[index].second = self.nodes.len();
        self.grow(triangles, own.start + half..own.end);
    }

    /// Tells `each` the triangles in the boxes that `enters` lets it into.
    fn walk(&self, enters: impl Fn(&Node) -> bool, mut each: impl FnMut(usize)) {
        let mut open = vec![0; usize::from(!self.nodes.is_empty())];
        while let Some(index) = open.pop() {
            let node = &self.nodes[index];
            if !enters(node) {
                continue;
            } else if node.own.is_empty() {
                open.extend([node.second, index + 1]);
            } else {
                self.order[node.own.clone()]
                    .iter()
                    .for_each(|index| each(*index));
            }
        }
    }

    /// Tells `each` what may be met along `way`, up to where `far` says then.
    fn along(
        &self,
        from: Vector,
        way: Vector,
        near: f64,
        far: &Cell<f64>,
        each: impl FnMut(usize),
    ) {
        let enters = |node: &Node| {
            let (first, last) = crossed((node.low, node.high), from, way);
            first.max(near) <= last.min(far.get()) + 1e-9
        };
        self.walk(enters, each);
    }

    fn around(&self, low: Vector, high: Vector, by: f64, each: impl FnMut(usize)) {
        let touches = |node: &Node| {
            (0..3)
                .all(|axis| node.low[axis] <= high[axis] + by && node.high[axis] >= low[axis] - by)
        };
        self.walk(touches, each);
    }
}

/// Which pieces hang together.
struct Sets(Vec<usize>);

impl Sets {
    fn of(&mut self, mut index: usize) -> usize {
        while self.0[index] != index {
            self.0[index] = self.0[self.0[index]];
            index = self.0[index];
        }
        index
    }

    fn join(&mut self, one: usize, two: usize) {
        let (one, two) = (self.of(one), self.of(two));
        self.0[one.max(two)] = one.min(two);
    }
}

/// What one ray sees.
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    Nothing,
    /// The face of a shell.
    Front(usize),
    /// The side of a part that is not drawn.
    Back(usize),
    /// A part of the thing and another one, in one plane, on this side of it.
    Both(usize, usize, usize),
}

/// Where one kind of spot is seen: how much of it from the side that shows the
/// most, and between which points of its part.
#[derive(Clone, Copy)]
struct Region {
    /// In square studs.
    area: f64,
    /// How many there are apart from each other, of which this is the largest.
    places: usize,
    out: Vector,
    low: Vector,
    high: Vector,
}

impl Region {
    /// How large it is, in studs: flat, or the box around it.
    fn sides(&self) -> String {
        let mut sides = [0, 1, 2].map(|axis| self.high[axis] - self.low[axis]);
        sides.sort_by(|a, b| b.total_cmp(a));
        let flat = sides[2] < 0.1 * sides[0];
        let sides = &sides[..if flat { 2 } else { 3 }];
        let sides = sides.iter().map(|side| studs(*side)).collect::<Vec<_>>();
        format!("{} studs", sides.join(" x "))
    }

    fn middle(&self) -> String {
        let at = [0, 1, 2].map(|axis| studs((self.low[axis] + self.high[axis]) / 2.));
        at.join(", ")
    }
}

/// What the plugin tells of one thing.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Thing {
    path: String,
    parts: Vec<Part>,
    /// It has too many parts.
    large: bool,
    /// How many bytes `data` has unpacked: for each mesh the counts of its
    /// corners and faces, then both.
    bytes: usize,
    data: String,
}

/// The unions of a model file in their order, each where its form is known.
fn unions(file: &str) -> Result<Vec<Option<Union>>> {
    use rbx_dom_weak::types::Variant;
    if file.is_empty() {
        return Ok(Vec::new());
    }
    let file = rbx_binary::from_reader(base64::decode(file)?.as_slice())?;
    let read = |one: &rbx_dom_weak::types::Ref| {
        let one = file.get_by_ref(*one)?;
        ["SolidMeshHolder", "MeshData2", "MeshData"]
            .iter()
            .find_map(|name| match one.properties.get(&(*name).into())? {
                Variant::NetAssetRef(data) => union::read(data.data()),
                Variant::SharedString(data) => union::read(data.data()),
                Variant::BinaryString(data) => union::read(data.as_ref()),
                _ => None,
            })
    };
    Ok(file.root().children().iter().map(read).collect())
}

impl Thing {
    fn meshes(&mut self, unions: &[Option<Union>]) -> Result<Vec<Faces>> {
        let data = zstd::bulk::decompress(&base64::decode(&self.data)?, self.bytes)?;
        let words = data
            .chunks_exact(4)
            .map(|word| [word[0], word[1], word[2], word[3]]);
        let mut words = words.collect::<Vec<_>>().into_iter();
        let mut meshes = Vec::new();
        while let Some(corners) = words.next().map(u32::from_le_bytes) {
            let faces = words
                .next()
                .map(u32::from_le_bytes)
                .context("A mesh has no faces")?;
            let mut three = || {
                let three = [words.next(), words.next(), words.next()];
                anyhow::Ok(three.map(|word| word.unwrap_or([255; 4])))
            };
            let corners = (0..corners)
                .map(|_| Ok(three()?.map(|word| f64::from(f32::from_le_bytes(word)))))
                .collect::<Result<Vec<_>>>()?;
            let faces = (0..faces)
                .map(|_| Ok(three()?.map(u32::from_le_bytes)))
                .collect::<Result<Vec<_>>>()?;
            let known = |face: &[u32; 3]| face.iter().all(|at| (*at as usize) < corners.len());
            anyhow::ensure!(faces.iter().all(known), "A mesh came incomplete");
            meshes.push((corners, faces));
        }
        for part in self.parts.iter_mut().filter(|part| part.kind == "Union") {
            let Some(Some(union)) = unions.get(part.mesh) else {
                part.kind = "Box".into();
                continue;
            };
            (part.kind, part.mesh) = ("Mesh".into(), meshes.len());
            meshes.push((union.corners.clone(), union.faces.clone()));
            if part.colored {
                part.color = union.color;
            }
        }
        Ok(meshes)
    }
}

/// Triangles that hang together.
#[derive(Default)]
struct Piece<'a> {
    area: f64,
    held: bool,
    own: Vec<&'a Triangle>,
}

/// A part, and what it shares a plane with on which of its sides.
type Fault = (usize, Option<(usize, usize)>);

/// What is seen from one or several sides: regions by what is wrong there, and
/// how often each shell shows.
type Seen = (BTreeMap<Fault, Region>, Vec<usize>);

fn studs(length: f64) -> String {
    let tens = if length.abs() < 1. { 100. } else { 10. };
    format!("{}", (length * tens).round() / tens + 0.)
}

/// The sides all around a thing that it is looked at from. Its front is -Z.
fn sides() -> Vec<Vector> {
    let steps = || [-1., 0., 1.].into_iter();
    let all = steps().flat_map(|x| steps().flat_map(move |y| steps().map(move |z| [x, y, z])));
    all.filter(|out| *out != [0.; 3]).map(unit).collect()
}

fn from_where(out: Vector) -> String {
    let word = |axis: usize, less: &'static str, more: &'static str| match out[axis] {
        side if side < -0.3 => Some(less),
        side if side > 0.3 => Some(more),
        _ => None,
    };
    let words = [
        word(1, "below", "above"),
        word(2, "the front", "behind"),
        word(0, "the left", "the right"),
    ];
    words
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" and ")
}

pub(super) struct Shape {
    parts: Vec<Part>,
    triangles: Vec<Triangle>,
    tree: Tree,
    shells: usize,
    /// One may see the side of a face that is not drawn.
    open: bool,
    /// Faces of two parts lie in one plane.
    flat: bool,
    /// The box around the thing, and the one with what is beside it.
    own: (Vector, Vector),
    all: (Vector, Vector),
}

impl Shape {
    fn new(parts: Vec<Part>, meshes: &[Faces]) -> Self {
        let mut shape = Self {
            parts,
            triangles: Vec::new(),
            tree: Tree::default(),
            shells: 0,
            open: false,
            flat: false,
            own: Default::default(),
            all: Default::default(),
        };
        for (index, part) in shape.parts.iter().enumerate() {
            let Some((corners, faces)) = faces(part, meshes) else {
                continue;
            };
            let mut known = HashMap::new();
            let mut sets = Sets((0..corners.len()).collect());
            for (index, at) in corners.iter().enumerate() {
                let first = *known.entry(place(*at)).or_insert(index);
                sets.join(first, index);
            }
            for [a, b, c] in &faces {
                sets.join(*a as usize, *b as usize);
                sets.join(*a as usize, *c as usize);
            }
            shape.open |= part.kind == "Mesh"
                && !(part.near || part.double_sided)
                && !is_closed(&corners, &faces, &known, &mut sets);
            let mut shells = HashMap::new();
            for face in faces {
                let at = face.map(|corner| part.out(corners[corner as usize]));
                let normal = cross(plus(at[1], at[0], -1.), plus(at[2], at[0], -1.));
                if length(normal) < 1e-12 {
                    continue;
                }
                let next = shape.shells + shells.len();
                let shell = *shells.entry(sets.of(face[0] as usize)).or_insert(next);
                shape.triangles.push(Triangle {
                    at,
                    normal: unit(normal),
                    part: index,
                    shell,
                });
            }
            shape.shells += shells.len();
        }
        shape.tree = Tree::new(&shape.triangles);
        shape.flat = shape.triangles.iter().any(|one| {
            let (low, high) = bounds(one.at.into_iter());
            let mut flat = false;
            shape.tree.around(low, high, SAME_PLANE, |index| {
                flat |= shape.in_one_plane(one, &shape.triangles[index]);
            });
            flat
        });
        let corners = |near: bool| {
            let counted = |one: &&Triangle| near || !shape.parts[one.part].near;
            bounds(
                shape
                    .triangles
                    .iter()
                    .filter(counted)
                    .flat_map(|one| one.at),
            )
        };
        (shape.own, shape.all) = (corners(false), corners(true));
        shape
    }

    fn part_of(&self, triangle: usize) -> &Part {
        &self.parts[self.triangles[triangle].part]
    }

    /// The first face behind `near` that one does not see through.
    fn first(&self, from: Vector, way: Vector, near: f64) -> Option<(usize, f64)> {
        let (far, mut found) = (Cell::new(f64::INFINITY), None);
        self.tree.along(from, way, near, &far, |index| {
            if let Some(at) = self.triangles[index].met(from, way)
                && at > near
                && at < far.get()
                && !self.part_of(index).clear
            {
                far.set(at);
                found = Some((index, at));
            }
        });
        found
    }

    /// Whether both look the same way in one plane, but not the same.
    fn in_one_plane(&self, one: &Triangle, two: &Triangle) -> bool {
        let (part, by) = (&self.parts[one.part], &self.parts[two.part]);
        one.part != two.part
            && !(part.near && by.near)
            && !(part.clear || by.clear || part.kind == "Box" || by.kind == "Box")
            && dot(one.normal, two.normal) > 0.9999
            && dot(one.normal, plus(two.at[0], one.at[0], -1.)).abs() <= 2. * SAME_PLANE
            && !part.looks_like(by)
    }

    /// What lies in one plane with the face that is met at `at`, looks
    /// different and is drawn there too.
    fn flickers(&self, from: Vector, way: Vector, (one, at): (usize, f64)) -> Option<Spot> {
        let (first, mut found) = (&self.triangles[one], None);
        let level = dot(first.normal, way).abs();
        if !self.flat || level < 0.15 {
            return None;
        }
        let far = Cell::new(at + SAME_PLANE / level);
        self.tree
            .along(from, way, at - SAME_PLANE / level, &far, |index| {
                let other = &self.triangles[index];
                let (part, by) = (&self.parts[first.part], &self.parts[other.part]);
                if self.in_one_plane(first, other)
                    && other
                        .met(from, way)
                        .is_some_and(|met| (met - at).abs() <= SAME_PLANE / level)
                {
                    let (one, two) = (first.part, other.part);
                    let turned = part.near || !by.near && two < one;
                    let (one, two) = if turned { (two, one) } else { (one, two) };
                    found = Some(Spot::Both(one, two, self.parts[one].side(first.normal)));
                }
            });
        found
    }

    /// What a camera sees that looks along `way` from anywhere on it where it
    /// has room before the box of the thing, and how far from `from` that is.
    fn look(&self, from: Vector, way: Vector) -> (Spot, f64) {
        let (mut near, mut free) = (0., Some(f64::NEG_INFINITY));
        let (enters, _) = crossed(self.own, from, way);
        while let Some((index, at)) = self.first(from, way, near) {
            let part = self.part_of(index);
            let front = dot(self.triangles[index].normal, way) < 0.;
            let seen = free.is_some_and(|free| enters - free >= ROOM);
            if seen
                && front
                && let Some(both) = self.flickers(from, way, (index, at))
            {
                return (both, at);
            } else if !part.near {
                let spot = match seen {
                    false => Spot::Nothing,
                    true if front || part.double_sided || part.kind != "Mesh" => {
                        Spot::Front(self.triangles[index].shell)
                    }
                    true => Spot::Back(self.triangles[index].part),
                };
                return (spot, at);
            }
            free = (!front || part.kind == "Mesh").then_some(at);
            near = at + 1e-4;
        }
        (Spot::Nothing, 0.)
    }
}

impl Shape {
    /// What is wrong in the view from `out`.
    fn view(&self, out: Vector) -> Seen {
        let own = self.own;
        let way = out.map(|part| -part);
        let level = if out[1].abs() > 0.99 {
            [0., 0., 1.]
        } else {
            [0., 1., 0.]
        };
        let right = unit(cross(level, out));
        let up = cross(out, right);
        let middle = [0, 1, 2].map(|axis| (own.0[axis] + own.1[axis]) / 2.);
        let reach = |along: Vector, (low, high): (Vector, Vector)| {
            (0..3)
                .map(|axis| {
                    let (one, two) = (low[axis] - middle[axis], high[axis] - middle[axis]);
                    (one * along[axis]).max(two * along[axis])
                })
                .sum::<f64>()
        };
        let (wide, tall) = (reach(right, own), reach(up, own));
        let step = (2. * wide.max(tall) / RAYS as f64).max(1e-6);
        let [columns, rows] = [wide, tall].map(|side| (2. * side / step).ceil().max(1.) as usize);
        let far = plus(middle, out, reach(out, self.all) + 1.);
        let ray = |column: usize, row: usize| {
            let across = (column as f64 + 0.5) * step - wide;
            plus(
                plus(far, right, across),
                up,
                (row as f64 + 0.5) * step - tall,
            )
        };
        let spots = (0..rows * columns)
            .map(|index| self.look(ray(index % columns, index / columns), way))
            .collect::<Vec<_>>();
        let mut shells = vec![0; self.shells];
        let mut hang = Sets((0..rows * columns).collect());
        let mut blocks: Vec<Option<(Fault, Vector, Vector)>> = vec![None; rows * columns];
        for row in 0..rows {
            for column in 0..columns {
                let index = row * columns + column;
                let spot = spots[index].0;
                // One ray alone may slip through a seam.
                let (key, size) = match spot {
                    Spot::Nothing => continue,
                    Spot::Front(shell) => {
                        shells[shell] += 1;
                        continue;
                    }
                    Spot::Back(part) => ((part, None), 3),
                    Spot::Both(part, other, side) => ((part, Some((other, side))), 2),
                };
                let block = (0..size * size).map(|at| (column + at % size, row + at / size));
                let alike = |(column, row): (usize, usize)| {
                    column < columns && row < rows && spots[row * columns + column].0 == spot
                };
                if !block.clone().all(alike) {
                    continue;
                }
                let points = block.map(|(column, row)| {
                    let at = plus(ray(column, row), way, spots[row * columns + column].1);
                    self.parts[key.0].inside(at)
                });
                let (low, high) = bounds(points);
                for before in [(column > 0).then(|| index - 1), index.checked_sub(columns)] {
                    if let Some(before) = before
                        && blocks[before].is_some_and(|(other, ..)| other == key)
                    {
                        hang.join(before, index);
                    }
                }
                blocks[index] = Some((key, low, high));
            }
        }
        let mut places = BTreeMap::new();
        for (index, block) in blocks.into_iter().enumerate() {
            let Some((key, low, high)) = block else {
                continue;
            };
            let region = places.entry((key, hang.of(index))).or_insert(Region {
                area: 0.,
                places: 1,
                out,
                low,
                high,
            });
            region.area += step * step;
            (region.low, region.high) = bounds([region.low, region.high, low, high].into_iter());
        }
        let mut regions = BTreeMap::new();
        for ((key, _), region) in places {
            let largest: &mut Region = regions.entry(key).or_insert(Region {
                places: 0,
                ..region
            });
            let places = largest.places + 1;
            if region.area > largest.area {
                *largest = region;
            }
            largest.places = places;
        }
        (regions, shells)
    }

    /// What is wrong with the thing at `path`, the worst first. Parts that share
    /// a plane are `told` once, whichever of them is looked at.
    fn judge(&self, path: &str, told: &mut HashSet<[String; 2]>) -> Vec<Line> {
        if self.own.0[0] > self.own.1[0] {
            return Vec::new();
        }
        let most = (0.002 * length(plus(self.own.1, self.own.0, -1.))).max(0.02);
        let pieces = self.pieces(most);
        if !self.open && !self.flat && pieces.len() == 1 {
            return Vec::new();
        }
        let seen = sides().into_par_iter().map(|out| self.view(out));
        let (regions, shells) = seen.reduce(
            || (BTreeMap::new(), vec![0; self.shells]),
            |(mut regions, shells), (more, others)| {
                for (key, region) in more {
                    let known: &mut Region = regions.entry(key).or_insert(region);
                    if region.area > known.area {
                        *known = region;
                    }
                }
                let shells = shells.iter().zip(others).map(|(one, two)| one + two);
                (regions, shells.collect())
            },
        );
        let mut fronts = vec![0; self.parts.len()];
        let mut owners = vec![0; self.shells];
        for one in &self.triangles {
            owners[one.shell] = one.part;
        }
        for (shell, count) in shells.iter().enumerate() {
            fronts[owners[shell]] += count;
        }
        let mut lines = Vec::new();
        let wide = length(plus(self.own.1, self.own.0, -1.));
        let mut say = |weight: f64, region: &Region, part: &Part, text: String| {
            let share = (region.area / (wide * wide).max(1e-9)).min(1.);
            lines.push((weight + 8. * share, format!("{}: {text}", part.path)));
        };
        let regions = regions.into_iter().collect::<Vec<_>>();
        for alike in regions.chunk_by(|((one, two), _), ((part, other), _)| {
            (one, two.map(|two| two.0)) == (part, other.map(|other| other.0))
        }) {
            let Some(((index, other), region)) =
                (alike.iter()).max_by(|a, b| a.1.area.total_cmp(&b.1.area))
            else {
                continue;
            };
            let part = &self.parts[*index];
            let from = from_where(region.out);
            if let Some((other, _)) = other {
                let by = &self.parts[*other].path;
                let mut pair = [part.path.clone(), by.clone()];
                pair.sort();
                if !told.insert(pair) {
                    continue;
                }
                let sides = alike
                    .iter()
                    .filter_map(|((_, other), _)| Some(other.as_ref()?.1));
                let sides = sides.map(|side| SIDES[side]).collect::<Vec<_>>();
                let sides = match sides.split_last() {
                    Some((last, sides)) if part.kind == "Block" && !sides.is_empty() => {
                        format!("its {} and {last} sides each lie", sides.join(", "))
                    }
                    Some((side, _)) if part.kind == "Block" => format!("its {side} side lies"),
                    _ => "a face of it lies".to_string(),
                };
                let text = format!(
                    "{sides} in the same plane as {by} over {} and in another look, so both flicker there, seen from {from}; move or resize one by 0.05",
                    region.sides()
                );
                say(74., region, part, text);
                continue;
            }
            let [least, .., most] = {
                let mut size = part.size;
                size.sort_by(f64::total_cmp);
                size
            };
            let text = if least < 0.02 * most {
                format!(
                    "from {from} nothing shows of it: its faces are drawn on their other side only; turn it round or set DoubleSided"
                )
            } else if fronts[*index] == 0 {
                "is inside out: its faces are drawn on their inner side only, so one looks through it; turn them over".into()
            } else {
                let places = match region.places {
                    1 => String::new(),
                    count => format!(" in {count} places, the largest"),
                };
                format!(
                    "from {from} one looks through it{places} over {}, around {} in it: the faces there are drawn on their other side only; close it there, turn them over or set DoubleSided",
                    region.sides(),
                    region.middle()
                )
            };
            say(76., region, part, text);
        }
        lines.extend(self.loose(path, &shells, (&pieces, most)));
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        lines
    }

    fn beside(&self, one: &Triangle) -> bool {
        self.parts[one.part].near
    }

    fn apart(&self, one: &Triangle, two: &Triangle) -> f64 {
        one.gap(two) - self.parts[one.part].slack() - self.parts[two.part].slack()
    }

    /// The pieces of the thing whose triangles are at most `most` apart, the
    /// largest first. What is held is so by what is beside the thing.
    fn pieces(&self, most: f64) -> Vec<Piece<'_>> {
        let mut sets = Sets((0..self.shells).collect());
        let mut held = vec![false; self.shells];
        let own = || self.triangles.iter().filter(|one| !self.beside(one));
        let mut join = |sets: &mut Sets, shell: usize, two: &Triangle| match self.beside(two) {
            true => held[shell] = true,
            false => sets.join(shell, two.shell),
        };
        for one in own() {
            let (low, high) = bounds(one.at.into_iter());
            self.tree
                .around(low, high, most + self.parts[one.part].slack(), |index| {
                    let two = &self.triangles[index];
                    if sets.of(one.shell) != sets.of(two.shell) && self.apart(one, two) <= most {
                        join(&mut sets, one.shell, two);
                    }
                });
        }
        // What is inside of glass or of a shape nobody knows is held by it.
        for (index, part) in self.parts.iter().enumerate() {
            if !(part.clear || part.kind == "Box") {
                continue;
            }
            let Some(two) = self.triangles.iter().find(|two| two.part == index) else {
                continue;
            };
            for one in own() {
                let at = part.inside(one.at[0]);
                if (0..3).all(|axis| at[axis].abs() <= part.size[axis] / 2. + most) {
                    join(&mut sets, one.shell, two);
                }
            }
        }
        let mut pieces = BTreeMap::<usize, Piece>::new();
        for one in own() {
            let [a, b, c] = one.at;
            let piece = pieces.entry(sets.of(one.shell)).or_default();
            piece.area += length(cross(plus(b, a, -1.), plus(c, a, -1.)));
            piece.held |= held[one.shell];
            piece.own.push(one);
        }
        let mut pieces = pieces.into_values().collect::<Vec<_>>();
        pieces.sort_by(|a, b| b.area.total_cmp(&a.area));
        pieces
    }

    /// Pieces that show and touch neither the rest nor what is beside the thing.
    /// Where nothing is beside it, what reaches as low as the rest stands.
    fn loose(&self, path: &str, seen: &[usize], (pieces, most): (&[Piece], f64)) -> Vec<Line> {
        let (low, high) = self.own;
        let wide = length(plus(high, low, -1.));
        let alone = !self.parts.iter().any(|part| part.near);
        let stands = |one: &&Triangle| alone && one.at.iter().any(|at| at[1] <= low[1] + most);
        let mut many = vec![0; self.parts.len()];
        pieces.iter().for_each(|piece| many[piece.own[0].part] += 1);
        let loose = (pieces.iter().skip(1))
            .filter(|piece| {
                !piece.held
                    && many[piece.own[0].part] <= MOST_PIECES
                    && piece.own.iter().any(|one| seen[one.shell] >= 4)
                    && !piece.own.iter().any(stands)
            })
            .collect::<Vec<_>>();
        let mut lines = Vec::new();
        for piece in loose.iter().take(MOST_LOOSE) {
            let first = piece.own[0];
            let part = &self.parts[first.part];
            let (gap, by) = self.nearest(piece, most, wide);
            let of_part = |one: &&&Triangle| one.part == first.part;
            let mine = piece.own.iter().filter(of_part).count();
            let whole = mine
                == self
                    .triangles
                    .iter()
                    .filter(|one| one.part == first.part)
                    .count();
            let what = if whole {
                "touches nothing else".to_string()
            } else {
                let corners = piece.own.iter().filter(of_part).flat_map(|one| one.at);
                let (low, high) = bounds(corners.map(|at| part.inside(at)));
                let region = Region {
                    area: 0.,
                    places: 1,
                    out: low,
                    low,
                    high,
                };
                let (sides, middle) = (region.sides(), region.middle());
                format!("a piece of it, {sides} around {middle} in it, touches nothing else")
            };
            let by = if by == part.path {
                "the rest of it"
            } else {
                by
            };
            let gap = studs(gap);
            lines.push((
                72.,
                format!("{}: {what} of {path}, {gap} studs from {by}", part.path),
            ));
        }
        if loose.len() > MOST_LOOSE {
            let more = loose.len() - MOST_LOOSE;
            lines.push((
                71.,
                format!("{path}: {more} smaller pieces touch nothing else either"),
            ));
        }
        lines
    }

    /// How far the rest of the thing is from `piece`, and which part of it.
    fn nearest(&self, piece: &Piece, most: f64, wide: f64) -> (f64, &str) {
        let (low, high) = bounds(piece.own.iter().flat_map(|one| one.at));
        let shells = piece
            .own
            .iter()
            .map(|one| one.shell)
            .collect::<HashSet<_>>();
        let (mut nearest, mut around) = ((f64::INFINITY, ""), most);
        while nearest.0 > around && around < wide {
            around *= 2.;
            self.tree.around(low, high, around, |index| {
                let two = &self.triangles[index];
                if self.beside(two) || shells.contains(&two.shell) {
                    return;
                }
                let gaps = piece.own.iter().map(|one| self.apart(one, two));
                let gap = gaps.fold(f64::INFINITY, f64::min);
                if gap < nearest.0 {
                    nearest = (gap, &self.parts[two.part].path);
                }
            });
        }
        nearest
    }
}

/// Adds to what is `seen` what is wrong with the shape of the thing at `path`,
/// or of the things in that folder: of all of them, and in a further picture,
/// from the one with the number `first` on, of those it shows.
pub(super) fn judge(
    bridge: &BridgeServer,
    runtime: (BridgeTarget, Option<&str>),
    path: &str,
    first: usize,
    seen: &mut Value,
) {
    let most = (first > 1).then_some(SHOWN);
    let (lines, more) = shapes(bridge, runtime, path, first, most).unwrap_or_else(|error| {
        (
            vec![(0., format!("could not judge the shape: {error:#}"))],
            Vec::new(),
        )
    });
    let lines = lines
        .into_iter()
        .map(|(weight, line)| json!({ "w": weight, "t": line }));
    match seen["world"].as_array_mut() {
        Some(world) => world.extend(lines),
        None => seen["world"] = lines.collect(),
    }
    let looked = seen["looked"].as_str().map(str::to_string);
    let looked = looked.into_iter().chain(more).collect::<Vec<_>>();
    if !looked.is_empty() {
        seen["looked"] = json!(looked.join("; "));
    }
}

fn shapes(
    bridge: &BridgeServer,
    (target, player): (BridgeTarget, Option<&str>),
    path: &str,
    first: usize,
    most: Option<usize>,
) -> Result<(Vec<Line>, Vec<String>)> {
    let (mut lines, mut unread, mut more) = (Vec::new(), Vec::new(), Vec::new());
    let (mut next, mut told, start) = (Some(first), HashSet::new(), Instant::now());
    while let Some(number) = next {
        if start.elapsed() > MOST_TIME {
            more.push(format!(
                "the shapes from thing {number} on were not judged in {} s; --around {number} goes on",
                MOST_TIME.as_secs()
            ));
            break;
        }
        let answer = bridge.call_for_selector_with_timeout(
            "looks",
            json!({ "shape": path, "first": number, "most": most.map(|most| first + most - number) }),
            target,
            player,
            Some(Duration::from_secs(60)),
        )?;
        ensure_plugin_api_ok(&answer)?;
        let unions = unions(answer["unions"].as_str().unwrap_or_default())?;
        for thing in answer["things"]
            .as_array()
            .context("Studio gave no shapes")?
        {
            let mut thing = Thing::deserialize(thing)?;
            if thing.large {
                let path = &thing.path;
                more.push(format!(
                    "{path} has too many parts to judge: name things in it"
                ));
            }
            let meshes = thing.meshes(&unions)?;
            let unknown = |part: &&Part| part.kind == "Box" && !part.near;
            unread.extend((thing.parts.iter().filter(unknown)).map(|part| part.path.clone()));
            lines.extend(Shape::new(thing.parts, &meshes).judge(&thing.path, &mut told));
        }
        next = answer["next"].as_u64().map(|next| next as usize);
    }
    if let Some(one) = unread.first() {
        let others = match unread.len() {
            1 => String::new(),
            2 => " and one more part".into(),
            count => format!(" and {} more parts", count - 1),
        };
        more.push(format!(
            "Studio does not give out the triangles of {one}{others}, mostly meshes of other creators, so their faces were not judged"
        ));
    }
    Ok((lines, more))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(path: &str, kind: &str, at: Vector, size: Vector) -> Part {
        Part {
            path: path.into(),
            kind: kind.into(),
            at: [at.to_vec(), vec![1., 0., 0., 0., 1., 0., 0., 0., 1.]].concat(),
            size,
            ..Part::default()
        }
    }

    /// The faces of a block, without those on `left_out`.
    fn cube(left_out: &[usize]) -> Faces {
        let (corners, faces) = faces(&part("", "Block", [0.; 3], [1.; 3]), &[]).unwrap();
        let faces = faces.chunks_exact(2).enumerate();
        let faces = faces
            .filter(|(side, _)| !left_out.contains(side))
            .flat_map(|(_, two)| two);
        (corners, faces.copied().collect())
    }

    fn turned((corners, faces): Faces) -> Faces {
        (
            corners,
            faces.into_iter().map(|[a, b, c]| [a, c, b]).collect(),
        )
    }

    fn told(parts: Vec<Part>, meshes: &[Faces]) -> Vec<String> {
        let lines = Shape::new(parts, meshes).judge("Thing", &mut HashSet::new());
        lines.into_iter().map(|(_, line)| line).collect()
    }

    #[test]
    fn a_place_is_told_by_two_sides_where_it_is_flat() {
        let sides = |high: Vector| {
            Region {
                area: 1.,
                places: 1,
                out: [0., 0., 1.],
                low: [0.; 3],
                high,
            }
            .sides()
        };
        assert_eq!(sides([3., 0.01, 4.]), "4 x 3 studs");
        assert_eq!(sides([3., 2., 4.]), "4 x 3 x 2 studs");
    }

    #[test]
    fn every_shape_of_a_part_is_closed_and_drawn_outside() {
        for kind in ["Block", "Wedge", "CornerWedge", "Cylinder", "Ball"] {
            let one = part("One", kind, [3., 4., 5.], [2., 2., 2.]);
            let shape = Shape::new(vec![part("One", kind, [3., 4., 5.], [2., 2., 2.])], &[]);
            let volume = shape
                .triangles
                .iter()
                .map(|one| dot(one.at[0], cross(one.at[1], one.at[2])) / 6.);
            let (volume, whole) = (
                volume.sum::<f64>(),
                match kind {
                    "Block" => 8.,
                    "Wedge" => 4.,
                    "CornerWedge" => 8. / 3.,
                    "Cylinder" => 2. * std::f64::consts::PI,
                    _ => 4. / 3. * std::f64::consts::PI,
                },
            );
            assert!(
                (volume - whole).abs() < 0.05 * whole,
                "{kind}: {volume} of {whole}"
            );
            assert_eq!(told(vec![one], &[]), [""; 0], "{kind}");
        }
    }

    #[test]
    fn faces_that_are_not_drawn_are_named_where_one_sees_them() {
        let can = || part("Can", "Mesh", [0., 1., 0.], [2., 2., 2.]);
        assert_eq!(told(vec![can()], &[cube(&[])]), [""; 0]);
        let open = |mesh: Faces| Shape::new(vec![can()], &[mesh]).open;
        assert!(!open(cube(&[])) && open(cube(&[0])) && open(turned(cube(&[]))));
        let told_of = |mesh: Faces, more: Vec<Part>| {
            told(std::iter::once(can()).chain(more).collect(), &[mesh])
        };
        let inside_out = told_of(turned(cube(&[])), vec![]);
        assert!(
            inside_out[0].starts_with("Can: is inside out"),
            "{inside_out:?}"
        );
        let open = told_of(cube(&[0]), vec![]);
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(open[0].starts_with("Can: from below"), "{open:?}");
        let floor = Part {
            near: true,
            ..part("Floor", "Block", [0., -8., 0.], [500., 16., 500.])
        };
        assert_eq!(
            told_of(cube(&[0]), vec![floor]),
            [""; 0],
            "it stands on its open side"
        );
        let wall = |z: f64| Part {
            near: true,
            ..part("Wall", "Block", [0., 0., z], [50., 50., 1.])
        };
        assert_eq!(
            told_of(cube(&[5]), vec![wall(2.5)]),
            [""; 0],
            "its open side is at a wall"
        );
        assert_eq!(
            told_of(cube(&[5]), vec![wall(6.)]).len(),
            1,
            "one can stand behind it"
        );
        let both = Part {
            double_sided: true,
            ..can()
        };
        assert_eq!(told(vec![both], &[cube(&[0])]), [""; 0]);
        let post = part("Post", "Block", [0., 3., 0.], [1., 2., 1.]);
        let beside = told(vec![post, can()], &[cube(&[0])]);
        assert!(beside[0].starts_with("Can: from below"), "{beside:?}");
        let sheet = (
            [[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].to_vec(),
            vec![[0, 1, 2], [0, 2, 3]],
        );
        let poster = told(
            vec![part("Poster", "Mesh", [0.; 3], [2., 3., 0.001])],
            &[sheet],
        );
        assert!(
            poster[0].starts_with("Poster: from the front") && poster.len() == 1,
            "{poster:?}"
        );
    }

    #[test]
    fn faces_in_one_plane_flicker_where_both_show_and_differ() {
        let frame = || part("Frame", "Block", [0.; 3], [4., 4., 1.]);
        let strap = |z: f64, color: f64| Part {
            color: [color; 3],
            ..part("Strap", "Block", [0., 0., z], [1., 6., 1.])
        };
        let flat = told(vec![frame(), strap(0., 200.)], &[]);
        assert!(
            flat[0].starts_with(
                "Frame: its Back and Front sides each lie in the same plane as Strap over 4 x "
            ),
            "{flat:?}"
        );
        assert_eq!(flat.len(), 1);
        assert_eq!(
            told(vec![frame(), strap(0., 0.)], &[]),
            [""; 0],
            "they look alike"
        );
        assert_eq!(told(vec![frame(), strap(0.05, 200.)], &[]).len(), 0);
        let wall = |z: f64| Part {
            near: true,
            ..part("Wall", "Block", [0., 0., z], [50., 50., 1.])
        };
        assert_eq!(
            told(vec![frame(), strap(0., 200.), wall(2.), wall(-2.)], &[]),
            [""; 0],
            "nobody can stand between it and the walls"
        );
        let cover = |z: f64| part("Cover", "Block", [0., 0., z], [8., 8., 1.]);
        assert_eq!(
            told(vec![frame(), strap(0., 200.), cover(1.), cover(-1.)], &[]),
            [""; 0]
        );
        let wedge = Part {
            color: [90.; 3],
            ..part("Ramp", "Wedge", [0.; 3], [4., 4., 1.])
        };
        assert!(told(vec![frame(), wedge], &[])[0].contains("in the same plane as Ramp"));
    }

    #[test]
    fn a_piece_that_touches_nothing_is_named_with_its_gap() {
        let table = || part("Table", "Block", [0., 2., 0.], [6., 1., 6.]);
        let lamp = |y: f64| part("Lamp", "Ball", [0., y, 0.], [1., 1., 1.]);
        assert_eq!(told(vec![table(), lamp(3.)], &[]), [""; 0]);
        assert_eq!(
            told(vec![table(), lamp(3.3)], &[]),
            ["Lamp: touches nothing else of Thing, 0.29 studs from Table"]
        );
        let chair = part("Chair", "Block", [6., 2., 0.], [1., 1., 1.]);
        assert_eq!(
            told(vec![table(), chair], &[]),
            [""; 0],
            "both stand on the ground"
        );
        let ceiling = Part {
            near: true,
            ..part("Ceiling", "Block", [0., 5., 0.], [50., 1., 50.])
        };
        assert_eq!(
            told(vec![table(), lamp(4.), ceiling], &[]),
            [""; 0],
            "it hangs there"
        );
        let (mut corners, mut sides) = cube(&[]);
        let count = corners.len() as u32;
        let chip = corners
            .iter()
            .map(|at| at.map(|part| part * 0.1 + 0.7))
            .collect::<Vec<_>>();
        sides.extend(sides.clone().iter().map(|face| face.map(|at| at + count)));
        corners.extend(chip);
        let chipped = told(
            vec![part("Rock", "Mesh", [0.; 3], [1.25; 3])],
            &[(corners, sides)],
        );
        assert_eq!(chipped.len(), 1);
        assert!(chipped[0].starts_with("Rock: a piece of it, 0.1 x 0.1 x 0.1 studs around 0.57, 0.57, 0.57 in it, touches nothing else of Thing"), "{chipped:?}");
    }

    #[test]
    fn what_the_plugin_packs_is_read_back() {
        let mut data = [1_u32, 1]
            .iter()
            .flat_map(|count| count.to_le_bytes())
            .collect::<Vec<_>>();
        data.extend([1_f32, 2., 3.].iter().flat_map(|at| at.to_le_bytes()));
        data.extend([0_u32; 3].iter().flat_map(|at| at.to_le_bytes()));
        let packed = |data: &[u8]| Thing {
            bytes: data.len(),
            data: base64::encode(zstd::bulk::compress(data, 1).unwrap()),
            ..Thing::default()
        };
        assert_eq!(
            packed(&data).meshes(&[]).unwrap(),
            [(vec![[1., 2., 3.]], vec![[0; 3]])]
        );
        assert!(packed(&data[..20]).meshes(&[]).is_err());
    }

    #[test]
    fn a_union_has_its_own_faces_and_colors() {
        let mut file = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
        for data in [union::tests::small(), b"a form of tomorrow".to_vec()] {
            let data = rbx_dom_weak::types::SharedString::new(data);
            let one = rbx_dom_weak::InstanceBuilder::new("UnionOperation");
            file.insert(file.root_ref(), one.with_property("MeshData2", data));
        }
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &file, file.root().children()).unwrap();
        let one = |mesh: usize, colored: bool| Part {
            mesh,
            colored,
            ..part("Cut", "Union", [0.; 3], [1.; 3])
        };
        let mut thing = Thing {
            data: base64::encode(zstd::bulk::compress(&[], 1).unwrap()),
            parts: vec![one(1, true), one(0, true), one(0, false)],
            ..Thing::default()
        };
        assert_eq!(
            thing
                .meshes(&unions(&base64::encode(bytes)).unwrap())
                .unwrap()[0]
                .1,
            [[0, 2, 1]]
        );
        let told = |part: &Part| (part.kind.clone(), part.color);
        let gray = part("Cut", "Union", [0.; 3], [1.; 3]).color;
        assert_eq!(
            thing.parts.iter().map(told).collect::<Vec<_>>(),
            [
                ("Box".into(), gray),
                ("Mesh".into(), [200., 100., 0.]),
                ("Mesh".into(), gray)
            ]
        );
    }
}
