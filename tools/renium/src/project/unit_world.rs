//! The parts of the place that `rbx test --offline` casts rays through.
//!
//! An instance is known by its number: its row and one for those of the
//! project's files, below zero for those a test makes.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use mlua::{Lua, Table, UserData, UserDataRef, Value, Vector};
use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{Instance, Ustr};
use rbx_reflection::ReflectionDatabase;

use super::unit_shapes::{self as shapes, Body, Frame, Met, Shape, V};
use super::unit_tests::{Place, saved_value};
use crate::rbx::decode::rbx_reflection_class_is_a;

struct Solid {
    id: i64,
    frame: Frame,
    half: V,
    /// `Enum.PartType`, or `Saved` for what the row `from` has as its shape.
    kind: String,
    from: usize,
    shape: OnceCell<(Rc<Vec<Shape>>, bool)>,
    collides: bool,
    queried: bool,
    group: String,
    low: V,
    high: V,
}

impl Solid {
    fn new(id: i64, kind: String, frame: Frame, size: V) -> Self {
        let mut made = Self {
            id,
            frame,
            half: shapes::scale(size, 0.5),
            kind,
            from: 0,
            shape: OnceCell::new(),
            collides: true,
            queried: true,
            group: String::new(),
            low: [0.0; 3],
            high: [0.0; 3],
        };
        let reach = made.around().reach();
        made.low = shapes::sub(frame.at, reach);
        made.high = shapes::add(frame.at, reach);
        made
    }

    /// The box around it.
    fn around(&self) -> Body {
        Body {
            frame: self.frame,
            half: self.half,
            shapes: Rc::new(vec![Shape::Box(self.half)]),
        }
    }

    fn body(&self, place: &Place) -> Body {
        let (shapes, _) = self.shape.get_or_init(|| self.shapes(place));
        Body {
            frame: self.frame,
            half: self.half,
            shapes: shapes.clone(),
        }
    }

    /// Whether its box stands in for a shape that no file holds.
    fn is_guessed(&self) -> bool {
        self.shape.get().is_some_and(|(_, guessed)| *guessed)
    }

    fn shapes(&self, place: &Place) -> (Rc<Vec<Shape>>, bool) {
        let size = shapes::scale(self.half, 2.0);
        if self.kind != "Saved" {
            return (Rc::new(vec![shapes::plain(&self.kind, size)]), false);
        }
        let value = |name: &str| place.at(self.from).ok()?.properties.get(&Ustr::from(name));
        let data = ["PhysicalConfigData", "PhysicsData"].map(|name| match value(name) {
            Some(Variant::SharedString(data)) => Some(data.data()),
            Some(Variant::BinaryString(data)) => Some(data.as_ref()),
            _ => None,
        });
        let data = data.into_iter().flatten().find(|data| !data.is_empty());
        let made = match value("InitialSize") {
            Some(Variant::Vector3(made)) => [made.x, made.y, made.z].map(f64::from),
            _ => size,
        };
        let asked_box =
            matches!(value("CollisionFidelity"), Some(Variant::Enum(kind)) if kind.to_u32() == 2);
        let saved = data.map(|data| shapes::saved(data, size, made));
        match saved {
            Some(Ok(Some(saved))) => (Rc::new(saved), false),
            Some(Ok(None)) => (Rc::new(vec![Shape::Box(self.half)]), false),
            _ => (Rc::new(vec![Shape::Box(self.half)]), !asked_box),
        }
    }
}

/// A piece of the search tree: a box around either two pieces or some parts.
struct Branch {
    low: V,
    high: V,
    /// The second of its two pieces, the first stands right behind it, or 0.
    other: usize,
    parts: std::ops::Range<usize>,
}

const IN_A_LEAF: usize = 6;

fn grow(low: &mut V, high: &mut V, by: (V, V)) {
    for axis in 0..3 {
        low[axis] = low[axis].min(by.0[axis]);
        high[axis] = high[axis].max(by.1[axis]);
    }
}

#[derive(Default)]
pub(super) struct World {
    is_ready: bool,
    /// The parents that are others than in the files; 0 for none.
    parents: HashMap<i64, i64>,
    solids: Vec<Solid>,
    places: HashMap<i64, usize>,
    order: Vec<usize>,
    tree: Vec<Branch>,
    /// Those that came or moved since the tree was made.
    loose: Vec<usize>,
    is_loose: Vec<bool>,
    /// The WorldModels, whose parts no cast from outside meets.
    apart: HashSet<i64>,
}

/// What a RaycastParams or OverlapParams lets through.
struct Filter {
    ids: HashSet<i64>,
    includes: bool,
    needs_collision: bool,
    takes_all: bool,
    blocked: HashSet<String>,
}
impl UserData for Filter {}

impl World {
    fn put(&mut self, solid: Solid) {
        let place = match self.places.get(&solid.id) {
            Some(place) => {
                let place = *place;
                self.solids[place] = solid;
                place
            }
            None => {
                self.places.insert(solid.id, self.solids.len());
                self.solids.push(solid);
                self.is_loose.push(false);
                self.solids.len() - 1
            }
        };
        if !std::mem::replace(&mut self.is_loose[place], true) {
            self.loose.push(place);
        }
    }

    /// Takes the parts among these rows of the files.
    pub(super) fn add_rows(&mut self, place: &Place, rows: std::ops::Range<usize>) {
        // Those of the files are taken when a cast first asks for them.
        let Ok(database) = rbx_reflection_database::get() else {
            return;
        };
        if !self.is_ready {
            return;
        }
        let mut kinds = HashMap::<Ustr, Option<&'static str>>::new();
        for row in rows {
            let (id, Ok(instance)) = (row as i64, place.at(row)) else {
                continue;
            };
            let kind = *kinds.entry(instance.class).or_insert_with(|| {
                kind_of(&instance.class, |base| {
                    rbx_reflection_class_is_a(database, &instance.class, base)
                })
            });
            match kind {
                Some("WorldModel") => drop(self.apart.insert(id)),
                Some(kind) if !self.places.contains_key(&id) => {
                    if let Some(solid) = saved_solid(instance, row, kind, database) {
                        self.put(solid);
                    }
                }
                _ => {}
            }
        }
    }

    fn settle(&mut self) {
        if self.loose.len() * 16 < self.solids.len().max(1024) && !self.solids.is_empty() {
            return;
        }
        self.loose.clear();
        self.is_loose.fill(false);
        self.order = (0..self.solids.len()).collect();
        self.tree.clear();
        if !self.order.is_empty() {
            self.divide(0..self.order.len());
        }
    }

    fn divide(&mut self, parts: std::ops::Range<usize>) {
        let (mut low, mut high) = ([f64::MAX; 3], [f64::MIN; 3]);
        for index in &self.order[parts.clone()] {
            let solid = &self.solids[*index];
            grow(&mut low, &mut high, (solid.low, solid.high));
        }
        let here = self.tree.len();
        self.tree.push(Branch {
            low,
            high,
            other: 0,
            parts: parts.clone(),
        });
        if parts.len() <= IN_A_LEAF {
            return;
        }
        let wide = [0, 1, 2].map(|axis| high[axis] - low[axis]);
        let axis = (0..3).fold(
            0,
            |best, axis| if wide[axis] > wide[best] { axis } else { best },
        );
        let solids = &self.solids;
        let middle = |index: &usize| solids[*index].low[axis] + solids[*index].high[axis];
        let half = parts.len() / 2;
        self.order[parts.clone()]
            .select_nth_unstable_by(half, |one, other| middle(one).total_cmp(&middle(other)));
        self.divide(parts.start..parts.start + half);
        self.tree[here].other = self.tree.len();
        self.divide(parts.start + half..parts.end);
    }

    /// Gives every part whose box a box of this reach touches on its way;
    /// `visit` returns the share of the way that is still of interest.
    fn on_way(&self, from: V, way: V, reach: V, mut visit: impl FnMut(&Solid) -> f64) {
        let mut most = 1.0;
        let touches = |low: V, high: V, most: f64| {
            let (mut first, mut last) = (0.0_f64, most);
            for axis in 0..3 {
                let (low, high) = (
                    low[axis] - reach[axis] - 1e-3 - from[axis],
                    high[axis] + reach[axis] + 1e-3 - from[axis],
                );
                if way[axis].abs() < 1e-12 {
                    if low > 0.0 || high < 0.0 {
                        return false;
                    }
                    continue;
                }
                let (one, other) = (low / way[axis], high / way[axis]);
                first = first.max(one.min(other));
                last = last.min(one.max(other));
            }
            first <= last
        };
        for index in &self.loose {
            let solid = &self.solids[*index];
            if touches(solid.low, solid.high, most) {
                most = visit(solid);
            }
        }
        let mut left = Vec::with_capacity(48);
        left.extend((!self.tree.is_empty()).then_some(0));
        while let Some(at) = left.pop() {
            let branch = &self.tree[at];
            if !touches(branch.low, branch.high, most) {
                continue;
            }
            if branch.other > 0 {
                left.extend([branch.other, at + 1]);
                continue;
            }
            for index in &self.order[branch.parts.clone()] {
                let solid = &self.solids[*index];
                if !self.is_loose[*index] && touches(solid.low, solid.high, most) {
                    most = visit(solid);
                }
            }
        }
    }

    fn lets_through(&self, place: &Place, solid: &Solid, root: i64, filter: &Filter) -> bool {
        // Studio leaves out a part without CanQuery only when nothing
        // collides with it either.
        if !(solid.collides || solid.queried && !filter.needs_collision || filter.takes_all)
            || filter.blocked.contains(&solid.group)
        {
            return false;
        }
        let (mut at, mut is_listed) = (solid.id, false);
        while at != root {
            if at == 0 || self.apart.contains(&at) {
                return false;
            }
            is_listed |= filter.ids.contains(&at);
            at = match self.parents.get(&at) {
                Some(parent) => *parent,
                None => {
                    let instance = usize::try_from(at).ok().and_then(|row| place.at(row).ok());
                    let parent = instance.and_then(|instance| place.row(instance.parent()));
                    parent.map_or(0, |row| row as i64)
                }
            };
        }
        (is_listed || filter.ids.contains(&root)) == filter.includes
    }
}

/// What a part of this class is met as: its `Shape`, or a kind of its own.
fn kind_of(class: &str, is_a: impl Fn(&str) -> bool) -> Option<&'static str> {
    Some(match class {
        "Terrain" => return None,
        "WedgePart" => "Wedge",
        "CornerWedgePart" => "CornerWedge",
        _ if is_a("WorldModel") => "WorldModel",
        _ if is_a("PartOperation") || is_a("MeshPart") => "Saved",
        _ if is_a("Part") => "Shape",
        _ if is_a("BasePart") => "Block",
        _ => return None,
    })
}

fn saved_solid(
    instance: &Instance,
    row: usize,
    kind: &str,
    database: &ReflectionDatabase<'_>,
) -> Option<Solid> {
    let value = |name: &str| saved_value(database, &instance.class, Some(instance), name);
    let (Some(Variant::CFrame(frame)), Some(Variant::Vector3(size))) =
        (value("CFrame"), value("Size"))
    else {
        return None;
    };
    let turn = frame.orientation;
    let numbers = |v: rbx_dom_weak::types::Vector3| [v.x, v.y, v.z].map(f64::from);
    let frame = Frame {
        at: numbers(frame.position),
        turn: [turn.x, turn.y, turn.z].map(numbers),
    };
    let kind = match (kind, value("Shape")) {
        ("Shape", Some(Variant::Enum(shape))) => {
            let shapes = &database.enums.get("PartType")?.items;
            let named = shapes.iter().find(|(_, value)| **value == shape.to_u32());
            named.map_or("Block", |(name, _)| *name)
        }
        ("Shape", _) => "Block",
        (kind, _) => kind,
    };
    let mut solid = Solid::new(row as i64, kind.to_string(), frame, numbers(*size));
    let is_on = |name: &str| !matches!(value(name), Some(Variant::Bool(false)));
    (solid.collides, solid.queried) = (is_on("CanCollide"), is_on("CanQuery"));
    if let Some(Variant::String(group)) = value("CollisionGroup") {
        solid.group.clone_from(group);
    }
    solid.from = row;
    Some(solid)
}

fn numbers(v: Vector) -> V {
    [v.x(), v.y(), v.z()].map(f64::from)
}

fn vector(v: V) -> Vector {
    let [x, y, z] = v.map(|part| part as f32);
    Vector::new(x, y, z)
}

/// A frame and a size as a test gives them: the twelve numbers of a CFrame
/// and three.
fn frame_and_size(given: &[f64]) -> mlua::Result<(Frame, V)> {
    let (numbers, _) = given.as_chunks::<3>();
    let [at, x, y, z, size] = numbers else {
        return Err(mlua::Error::runtime("a frame has 12 numbers, a size 3"));
    };
    let frame = Frame {
        at: *at,
        turn: [*x, *y, *z],
    };
    Ok((frame, *size))
}

type Shared = (Rc<RefCell<Place>>, Rc<RefCell<World>>);

fn part_id(given: &Value) -> Option<i64> {
    given.as_i64().or(given.as_f64().map(|id| id as i64))
}

/// What moves through the world, or stands in it: a part by its number, or a
/// shape with its frame and size.
fn body(world: &World, place: &Place, kind: &str, given: &Value) -> mlua::Result<Body> {
    if let Value::Table(given) = given {
        let given = given
            .sequence_values()
            .collect::<mlua::Result<Vec<f64>>>()?;
        let (frame, size) = frame_and_size(&given)?;
        let half = shapes::scale(size, 0.5);
        let shapes = Rc::new(vec![shapes::plain(kind, size)]);
        return Ok(Body {
            frame,
            half,
            shapes,
        });
    }
    let solid = part_id(given).and_then(|id| world.places.get(&id));
    let solid = solid.map(|at| &world.solids[*at]);
    let solid = solid.ok_or_else(|| mlua::Error::runtime("this part is gone"))?;
    Ok(solid.body(place))
}

/// A meeting as the tests read it: the part's number, how far, where, how the
/// surface faces, and whether its shape was guessed.
type Answer = (Option<i64>, f64, Vector, Vector, bool);

fn first_met(
    (place, world): (&Place, &World),
    (root, filter): (i64, &Filter),
    (from, way, reach): (V, V, V),
    own: Option<i64>,
    meets: impl Fn(&Solid) -> Option<Met>,
) -> Answer {
    let far = shapes::length(way);
    let mut best: Option<(Met, &Solid)> = None;
    world.on_way(from, way, reach, |solid| {
        let nearest = best.as_ref().map_or(f64::MAX, |(met, _)| met.distance);
        if own != Some(solid.id)
            && let Some(met) = meets(solid)
            && met.distance < nearest
            && world.lets_through(place, solid, root, filter)
        {
            // Parts live as long as the world does.
            best = Some((met, &world.solids[world.places[&solid.id]]));
        }
        best.as_ref().map_or(1.0, |(met, _)| met.distance / far)
    });
    let Some((met, solid)) = best else {
        return (None, 0.0, Vector::zero(), Vector::zero(), false);
    };
    {
        let guessed = solid.is_guessed();
        (
            Some(solid.id),
            met.distance,
            vector(met.at),
            vector(met.facing),
            guessed,
        )
    }
}

pub(super) fn add_to(lua: &Lua, host: &Table, shared: &Shared) -> mlua::Result<()> {
    let (_, world) = shared.clone();
    host.set(
        "moved",
        lua.create_function(move |_, (id, parent): (i64, i64)| {
            world.borrow_mut().parents.insert(id, parent);
            Ok(())
        })?,
    )?;
    let (_, world) = shared.clone();
    host.set(
        "apart",
        lua.create_function(move |_, id: i64| Ok(world.borrow_mut().apart.insert(id)))?,
    )?;
    // The parts of the files, then each one a test made or changed.
    let (place, world) = shared.clone();
    host.set(
        "solids",
        lua.create_function(move |_, changed: Vec<Table>| {
            let (mut world, place) = (world.borrow_mut(), place.borrow());
            for part in changed {
                let given = part.get::<Vec<f64>>("numbers")?;
                let (frame, size) = frame_and_size(&given)?;
                let mut solid = Solid::new(part.get("id")?, part.get("kind")?, frame, size);
                solid.from = part.get("from")?;
                solid.collides = part.get("collides")?;
                solid.queried = part.get("queried")?;
                solid.group = part.get("group")?;
                world.put(solid);
            }
            if !std::mem::replace(&mut world.is_ready, true) {
                world.add_rows(&place, 1..place.count() + 1);
            }
            world.settle();
            Ok(())
        })?,
    )?;
    host.set(
        "filter",
        lua.create_function(
            |_,
             (ids, includes, needs_collision, takes_all, blocked): (
                Vec<i64>,
                bool,
                bool,
                bool,
                Vec<String>,
            )| {
                Ok(Filter {
                    ids: ids.into_iter().collect(),
                    includes,
                    needs_collision,
                    takes_all,
                    blocked: blocked.into_iter().collect(),
                })
            },
        )?,
    )?;
    let (place, world) = shared.clone();
    host.set(
        "ray",
        lua.create_function(
            move |_, (root, filter, from, way): (i64, UserDataRef<Filter>, Vector, Vector)| {
                let (place, world) = (place.borrow(), world.borrow());
                let (from, way) = (numbers(from), numbers(way));
                let meets = |solid: &Solid| solid.body(&place).ray(from, way);
                let line = (from, way, [0.0; 3]);
                Ok(first_met(
                    (&place, &world),
                    (root, &filter),
                    line,
                    None,
                    meets,
                ))
            },
        )?,
    )?;
    let (place, world) = shared.clone();
    host.set(
        "sweep",
        lua.create_function(
            move |_,
                  (root, filter, kind, given, way): (
                i64,
                UserDataRef<Filter>,
                String,
                Value,
                Vector,
            )| {
                let (place, world) = (place.borrow(), world.borrow());
                let (body, way) = (body(&world, &place, &kind, &given)?, numbers(way));
                let own = part_id(&given);
                let meets = |solid: &Solid| body.cast(way, &solid.body(&place));
                let line = (body.frame.at, way, body.reach());
                Ok(first_met(
                    (&place, &world),
                    (root, &filter),
                    line,
                    own,
                    meets,
                ))
            },
        )?,
    )?;
    let (place, world) = shared.clone();
    host.set(
        "within",
        lua.create_function(
            move |_, (root, filter, kind, given): (i64, UserDataRef<Filter>, String, Value)| {
                let (place, world) = (place.borrow(), world.borrow());
                let body = body(&world, &place, &kind, &given)?;
                let own = part_id(&given);
                let mut found = Vec::new();
                world.on_way(body.frame.at, [0.0; 3], body.reach(), |solid| {
                    // By a part's own shape both have to reach into each
                    // other; by a box or ball the box around a part counts.
                    let overlaps = || match own {
                        Some(_) => body.overlaps(&solid.body(&place), -1e-3),
                        None => body.overlaps(&solid.body(&place).bounds(), 1e-4),
                    };
                    if own != Some(solid.id)
                        && world.lets_through(&place, solid, root, &filter)
                        && overlaps()
                    {
                        found.push(solid.id);
                    }
                    1.0
                });
                found.sort_unstable_by_key(|id| world.places[id]);
                Ok(found)
            },
        )?,
    )?;
    Ok(())
}
