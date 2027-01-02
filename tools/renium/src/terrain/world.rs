//! The world file: Luau that says how high the ground is, what it is made of
//! and what stands on it. Every thread runs the file in a state of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mlua::{Function, Lua, Table, Value};

use super::grid::{MATERIALS, SIDE, STUDS};
use super::judge::MOST_COLUMNS;
use crate::system::LockRecover;

const LONGEST_RUN: Duration = Duration::from_secs(300);
/// How far from a path its distance is known.
const REACH: f32 = 256.;
const BUCKET: f32 = 64.;
const FIELDS: [&str; 13] = [
    "size", "from", "to", "height", "surface", "water", "under", "floor", "carve", "fill", "props",
    "place", "walls",
];

/// A material under a name a world file may give it.
pub(super) fn material(name: &str) -> Result<u8> {
    let ground = &MATERIALS[2..];
    let found = ground
        .iter()
        .position(|known| known.eq_ignore_ascii_case(name));
    found.map(|at| at as u8 + 2).ok_or_else(|| {
        let near = crate::bytecode::closest_property_names(name, ground.iter().copied());
        let known = if near.is_empty() {
            ground.join(", ")
        } else {
            format!("{}?", near.join(", "))
        };
        match name {
            "Water" => anyhow!("Water is no ground: height returns the water level as its third value, and `water = 0` sets one for the world"),
            _ => anyhow!("{name:?} is no terrain material: {known}"),
        }
    })
}

/// A way of balls that is taken out of the ground or added to it.
pub(super) struct Shape {
    pub(super) points: Vec<[f32; 4]>,
    pub(super) material: Option<u8>,
}

pub(super) struct Props {
    pub(super) copy: Vec<String>,
    pub(super) into: String,
    pub(super) every: f64,
    pub(super) underwater: bool,
    pub(super) allowed: Option<Function>,
}

/// What the file says beside its functions.
pub(super) struct Plan {
    /// The corners of the area in cells.
    pub(super) from: [i32; 2],
    pub(super) to: [i32; 2],
    pub(super) water: Option<f32>,
    pub(super) under: u8,
    pub(super) floor: Option<f32>,
    /// `height` asks for x and z alone, so the ground in the area is made anew.
    pub(super) anew: bool,
    pub(super) carve: Vec<Shape>,
    pub(super) fill: Vec<Shape>,
}

impl Plan {
    /// The area in studs, `[x0, z0, x1, z1]`.
    pub(super) fn area(&self) -> [f32; 4] {
        let [x0, z0] = self.from;
        let [x1, z1] = self.to;
        [x0, z0, x1, z1].map(|cell| cell as f32 * STUDS)
    }
}

pub(super) struct World {
    lua: Lua,
    asked: Table,
    area: [f64; 4],
    shapes_ground: bool,
    pub(super) plan: Plan,
    pub(super) props: Vec<Props>,
    pub(super) place: Vec<(String, [f64; 2])>,
    /// The folder of the invisible walls around it.
    pub(super) walls: Option<String>,
}

/// What a tile of columns was or became: per column its height, its water
/// level (both NaN where there is none) and its material.
pub(super) type Tile = Vec<u8>;

pub(super) fn blank_tile() -> Tile {
    let mut tile = vec![0; SIDE * SIDE * 12];
    for column in tile.chunks_exact_mut(12) {
        write_column(column, f32::NAN, f32::NAN, 0);
    }
    tile
}

pub(super) fn write_column(column: &mut [u8], height: f32, water: f32, material: u8) {
    column[..4].copy_from_slice(&height.to_le_bytes());
    column[4..8].copy_from_slice(&water.to_le_bytes());
    column[8] = material;
}

pub(super) fn read_column(tile: &[u8], at: usize) -> (f32, f32, u8) {
    let number = |from: usize| f32::from_le_bytes(std::array::from_fn(|i| tile[from + i]));
    (number(at * 12), number(at * 12 + 4), tile[at * 12 + 8])
}

pub(super) struct Source {
    name: String,
    code: String,
    folder: PathBuf,
    /// Every thread asks for the same pictures.
    images: Arc<Mutex<HashMap<PathBuf, Arc<Image>>>>,
    printed: Arc<Mutex<Vec<String>>>,
    /// Where the world is, once a first run has told it.
    area: OnceLock<[f64; 4]>,
    started: Instant,
}

impl Source {
    pub(super) fn read(file: &Path) -> Result<Self> {
        let (name, code, folder) = if file == Path::new("-") {
            let code = crate::app::context::read_stdin_to_string()?;
            ("stdin".to_string(), code, PathBuf::from("."))
        } else {
            let code = std::fs::read_to_string(file)
                .with_context(|| format!("Failed to read {}", file.display()))?;
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let folder = file.parent().unwrap_or(Path::new("."));
            (name.into_owned(), code, folder.to_path_buf())
        };
        Ok(Self {
            name,
            code,
            folder,
            images: Arc::default(),
            printed: Arc::default(),
            area: OnceLock::new(),
            started: Instant::now(),
        })
    }

    pub(super) fn printed(&self) -> Vec<String> {
        std::mem::take(&mut self.printed.lock_recover())
    }

    /// Runs the file. What it prints is kept of the `first` run alone.
    pub(super) fn run(&self, first: bool) -> Result<World> {
        let load = |first: bool| self.load(first).map_err(|error| plain(&error));
        if self.area.get().is_none() {
            let world = load(false)?;
            let _ = self.area.set(world.area);
        }
        load(first)
    }

    fn load(&self, first: bool) -> mlua::Result<World> {
        let lua = Lua::new();
        lua.set_compiler(mlua::chunk::Compiler::new().set_optimization_level(2));
        let started = self.started;
        lua.set_interrupt(move |_| match started.elapsed() < LONGEST_RUN {
            true => Ok(mlua::VmState::Continue),
            false => Err(mlua::Error::runtime(
                "it ran for 300 s; make height cheaper or the area smaller",
            )),
        });
        let asked = self.prepare(&lua, first)?;
        let made = lua.load(&self.code).set_name(format!("={}", self.name));
        let made = match made.eval::<Value>()? {
            Value::Table(made) => made,
            other => {
                return Err(mlua::Error::runtime(format!(
                    "{} returns {}; it returns a table: `return {{ size = 2048, height = function(x, z) return 20, \"Grass\" end }}`",
                    self.name,
                    other.type_name()
                )));
            }
        };
        World::read(lua, asked, &made).map_err(mlua::Error::external)
    }

    fn prepare(&self, lua: &Lua, first: bool) -> mlua::Result<Table> {
        let host = lua.create_table()?;
        host.set("area", self.area.get().map(|area| area.to_vec()))?;
        host.set(
            "vectors",
            lua.create_function(|lua, meta: Table| {
                lua.set_type_metatable::<mlua::Vector>(Some(meta));
                Ok(())
            })?,
        )?;
        host.set(
            "unknown",
            lua.create_function(|_, name: String| {
                Ok(material(&name).err().map(|error| error.to_string()))
            })?,
        )?;
        host.set(
            "random",
            lua.create_function(|lua, seed: f64| {
                let mut chance = Chance::new(seed.to_bits());
                lua.create_function_mut(move |_, ()| Ok(chance.next()))
            })?,
        )?;
        host.set(
            "path",
            lua.create_function(|lua, points: Vec<mlua::Vector>| {
                let way = Way::new(points.iter().map(|p| [p.x(), p.y(), p.z()]).collect());
                lua.create_function(move |_, (x, z): (f32, f32)| Ok(way.nearest(x, z)))
            })?,
        )?;
        let materials = lua.create_table()?;
        for (number, name) in MATERIALS.iter().enumerate().skip(2) {
            materials.set(*name, number)?;
        }
        let print = lua.create_function({
            let printed = self.printed.clone();
            move |_, values: mlua::Variadic<Value>| {
                if first {
                    let words = values.iter().map(Value::to_string);
                    let words = words.collect::<mlua::Result<Vec<_>>>()?;
                    let mut printed = printed.lock_recover();
                    if printed.len() < 50 {
                        printed.push(words.join(" "));
                    }
                }
                Ok(())
            }
        })?;
        lua.globals().set("print", print)?;
        host.set(
            "image",
            lua.create_function({
                let (images, folder) = (self.images.clone(), self.folder.clone());
                move |lua, name: String| {
                    let path = folder.join(name);
                    let mut images = images.lock_recover();
                    let image = match images.get(&path) {
                        Some(image) => image.clone(),
                        None => Arc::new(Image::read(&path).map_err(mlua::Error::external)?),
                    };
                    images.insert(path, image.clone());
                    lua.create_function(move |_, (u, v): (f64, f64)| Ok(image.at(u, v)))
                }
            })?,
        )?;
        let asked: Table =
            (lua.load(include_str!("world.luau")).set_name("=world")).call((host, materials))?;
        asked.set(
            "names",
            lua.create_sequence_from(MATERIALS[1..].iter().copied())?,
        )?;
        Ok(asked)
    }
}

/// The error of a world file without the way it took through Renium.
fn plain(error: &mlua::Error) -> anyhow::Error {
    let text = error.to_string();
    let text = text.split("\nstack traceback").next().unwrap_or_default();
    let text = text.trim_start_matches("runtime error: ");
    anyhow!("{}", text.trim_start_matches("syntax error: ").trim())
}

impl World {
    fn read(lua: Lua, asked: Table, made: &Table) -> Result<Self> {
        for pair in made.pairs::<String, Value>() {
            let name = pair
                .context("a world file returns a table with named fields")?
                .0;
            ensure!(
                FIELDS.contains(&name.as_str()),
                "a world has no {name:?}; it has {}",
                FIELDS.join(", ")
            );
        }
        let corner = |name: &str| -> Result<Option<[f64; 2]>> {
            made.get::<Option<Table>>(name)?
                .map(|point| pair(&point).with_context(|| format!("{name} is {{x, z}}")))
                .transpose()
        };
        let (from, to) = match (corner("from")?, corner("to")?) {
            (Some(from), Some(to)) => (from, to),
            (None, None) => {
                let [wide, deep] = match made.get::<Value>("size")? {
                    Value::Table(size) => pair(&size).context("size is a number or {x, z}")?,
                    Value::Nil => bail!(
                        "a world needs its size in studs, as in `size = 2048`, or `from = {{x, z}}` and `to = {{x, z}}`"
                    ),
                    _ => [made.get("size").context("size is a number or {x, z}")?; 2],
                };
                ([-wide / 2., -deep / 2.], [wide / 2., deep / 2.])
            }
            _ => bail!("give both `from = {{x, z}}` and `to = {{x, z}}`"),
        };
        let [wide, deep]: [f64; 2] = std::array::from_fn(|axis| to[axis] - from[axis]);
        ensure!(
            wide > 0. && deep > 0. && wide * deep <= MOST_COLUMNS as f64 * 16.,
            "a world of {wide} x {deep} studs cannot be built; 20480 x 20480 is the largest"
        );
        let cells = |at: [f64; 2], round: fn(f64) -> f64| {
            at.map(|studs| round(studs / f64::from(STUDS)) as i32)
        };
        let anew = asked.get::<Function>("begin")?.call::<bool>(made)?;
        Ok(Self {
            area: [from[0], from[1], wide, deep],
            shapes_ground: made.contains_key("height")? || made.contains_key("surface")?,
            plan: Plan {
                from: cells(from, f64::floor),
                to: cells(to, f64::ceil),
                water: made.get("water")?,
                under: match made.get::<Option<String>>("under")? {
                    Some(name) => material(&name)?,
                    None => material("Rock")?,
                },
                floor: made.get("floor")?,
                anew,
                carve: shapes(made, "carve")?,
                fill: shapes(made, "fill")?,
            },
            props: made
                .get::<Option<Vec<Table>>>("props")?
                .unwrap_or_default()
                .iter()
                .map(Props::read)
                .collect::<Result<_>>()?,
            place: match made.get::<Option<Table>>("place")? {
                Some(places) => places
                    .pairs::<String, Table>()
                    .map(|entry| {
                        let (path, at) =
                            entry.context("place is { [\"Workspace.Shop\"] = {x, z} }")?;
                        Ok((path, pair(&at).context("a place is {x, z}")?))
                    })
                    .collect::<Result<_>>()?,
                None => Vec::new(),
            },
            walls: made
                .get("walls")
                .context("walls is the folder they go into: `walls = \"Workspace.Walls\"`")?,
            lua,
            asked,
        })
    }

    pub(super) fn changes_ground(&self) -> bool {
        self.shapes_ground || !self.plan.carve.is_empty() || !self.plan.fill.is_empty()
    }

    /// The new heights of the tile whose first cell is `corner`, NaN where the
    /// ground stays; `had` is the ground there was.
    pub(super) fn tile(&self, corner: [i32; 2], had: &Tile) -> Result<Tile> {
        self.ask("fill", corner, had, &blank_tile())
    }

    /// The tile with a material where `height` named none, by its slopes.
    pub(super) fn paint(&self, corner: [i32; 2], tile: &Tile, slopes: &[f32]) -> Result<Tile> {
        let slopes = slopes.iter().flat_map(|slope| slope.to_le_bytes());
        self.ask("paint", corner, &slopes.collect::<Vec<_>>(), tile)
    }

    fn ask(&self, what: &str, corner: [i32; 2], given: &[u8], tile: &Tile) -> Result<Tile> {
        let side = SIDE as i32;
        let first: [i32; 2] = std::array::from_fn(|i| (self.plan.from[i] - corner[i]).max(0));
        let last: [i32; 2] = std::array::from_fn(|i| (self.plan.to[i] - corner[i]).min(side) - 1);
        let run = || {
            // The same numbers whichever thread asks for the tile.
            let seed = i64::from(corner[0]) << 20 ^ i64::from(corner[1]);
            let math: Table = self.lua.globals().get("math")?;
            math.get::<Function>("randomseed")?.call::<()>(seed)?;
            let out = self.lua.create_buffer(tile)?;
            self.asked.get::<Function>(what)?.call::<()>((
                corner[0] * STUDS as i32,
                corner[1] * STUDS as i32,
                first[0],
                last[0],
                first[1],
                last[1],
                self.lua.create_buffer(given)?,
                &out,
            ))?;
            Ok(out.to_vec())
        };
        run().map_err(|error: mlua::Error| plain(&error))
    }
}

fn pair(point: &Table) -> Result<[f64; 2]> {
    let at = [point.get(1)?, point.get(2)?];
    ensure!(point.raw_len() == 2, "two numbers are needed");
    Ok(at)
}

fn shapes(made: &Table, field: &str) -> Result<Vec<Shape>> {
    let form = || {
        format!(
            "{field} is a list of ways, each a list of balls: `{field} = {{ {{ {{x, y, z, radius}}, {{x, y, z, radius}} }} }}`"
        )
    };
    let Some(ways) = made.get::<Option<Table>>(field)? else {
        return Ok(Vec::new());
    };
    ways.sequence_values::<Table>()
        .map(|way| {
            let way = way.with_context(form)?;
            let name: Option<String> = way.get("material").with_context(form)?;
            let points = way
                .sequence_values::<Vec<f32>>()
                .map(|ball| {
                    <[f32; 4]>::try_from(ball?).map_err(|_| anyhow!("a ball has four numbers"))
                })
                .collect::<Result<Vec<_>>>()
                .with_context(form)?;
            ensure!(!points.is_empty(), form());
            Ok(Shape {
                points,
                material: name.as_deref().map(material).transpose()?,
            })
        })
        .collect()
}

impl Props {
    fn read(entry: &Table) -> Result<Self> {
        let form = "an entry of props is `{ copy = \"ServerStorage.Props.Pine\", into = \"Workspace.Trees\", every = 24, where = function(x, z, y, slope, material) return material == \"Grass\" and slope < 30 end }`";
        for pair in entry.pairs::<String, Value>() {
            let name = pair.context(form)?.0;
            ensure!(
                matches!(
                    name.as_str(),
                    "copy" | "into" | "every" | "where" | "underwater"
                ),
                "props have no {name:?}; {form}"
            );
        }
        let copy = match entry.get::<Value>("copy").context(form)? {
            Value::Table(names) => names
                .sequence_values()
                .collect::<mlua::Result<_>>()
                .context(form)?,
            Value::String(name) => vec![name.to_str()?.to_string()],
            _ => bail!(form),
        };
        let every = entry.get::<f64>("every").context(form)?;
        ensure!(
            every >= 2.,
            "every is the distance between them in studs, 2 or more, got {every}"
        );
        Ok(Self {
            copy,
            into: entry.get("into").context(form)?,
            every,
            underwater: entry
                .get::<Option<bool>>("underwater")
                .context(form)?
                .unwrap_or_default(),
            allowed: entry.get("where").context(form)?,
        })
    }

    /// Whether one stands here: `where` gives true, false or a chance.
    pub(super) fn allows(
        &self,
        at: [f64; 3],
        slope: f64,
        material: &str,
        chance: f64,
    ) -> Result<bool> {
        let Some(allowed) = &self.allowed else {
            return Ok(true);
        };
        let [x, y, z] = at;
        let given = allowed.call::<Value>((x, z, y, slope, material));
        Ok(match given.map_err(|error| plain(&error))? {
            Value::Nil => false,
            Value::Boolean(allowed) => allowed,
            Value::Integer(share) => chance < share as f64,
            Value::Number(share) => chance < share,
            other => bail!(
                "where gives {}; it returns true, false or a chance from 0 to 1",
                other.type_name()
            ),
        })
    }
}

/// Numbers from 0 to 1 that a seed repeats.
pub(super) struct Chance(u64);

impl Chance {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(super) fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mixed = (mixed ^ mixed >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((mixed ^ mixed >> 31) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The pieces of a path, by the squares of the world they are near.
struct Way {
    points: Vec<[f32; 3]>,
    along: Vec<f32>,
    near: HashMap<[i32; 2], Vec<u32>>,
}

impl Way {
    fn new(points: Vec<[f32; 3]>) -> Self {
        let mut along = vec![0.];
        let mut near: HashMap<_, Vec<u32>> = HashMap::new();
        for (piece, ends) in points.windows(2).enumerate() {
            let [a, b] = [ends[0], ends[1]];
            along.push(along[piece] + (b[0] - a[0]).hypot(b[2] - a[2]));
            let bucket = |studs: f32| (studs / BUCKET).floor() as i32;
            for x in bucket(a[0].min(b[0]) - REACH)..=bucket(a[0].max(b[0]) + REACH) {
                for z in bucket(a[2].min(b[2]) - REACH)..=bucket(a[2].max(b[2]) + REACH) {
                    near.entry([x, z]).or_default().push(piece as u32);
                }
            }
        }
        Self {
            points,
            along,
            near,
        }
    }

    /// The distance to the middle of the path, its height there and how far
    /// along it that is.
    fn nearest(&self, x: f32, z: f32) -> (f32, f32, f32) {
        let square = [x, z].map(|studs| (studs / BUCKET).floor() as i32);
        let mut best = (REACH * REACH, 0., 0.);
        for piece in self.near.get(&square).into_iter().flatten() {
            let piece = *piece as usize;
            let (a, b) = (self.points[piece], self.points[piece + 1]);
            let (wide, deep) = (b[0] - a[0], b[2] - a[2]);
            let long = (wide * wide + deep * deep).max(1e-6);
            let t = (((x - a[0]) * wide + (z - a[2]) * deep) / long).clamp(0., 1.);
            let far = (a[0] + wide * t - x).powi(2) + (a[2] + deep * t - z).powi(2);
            if far < best.0 {
                let along = self.along[piece] + (self.along[piece + 1] - self.along[piece]) * t;
                best = (far, a[1] + (b[1] - a[1]) * t, along);
            }
        }
        match best.0 < REACH * REACH {
            true => (best.0.sqrt(), best.1, best.2),
            false => (f32::INFINITY, 0., 0.),
        }
    }
}

struct Image {
    wide: usize,
    tall: usize,
    channels: usize,
    samples: Vec<u16>,
}

impl Image {
    fn read(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)
            .with_context(|| format!("Failed to read the picture {}", path.display()))?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(png::Transformations::EXPAND);
        let read = || -> Result<Self> {
            let mut reader = decoder.read_info()?;
            let mut bytes = vec![0; reader.output_buffer_size()];
            let frame = reader.next_frame(&mut bytes)?;
            let samples = match frame.bit_depth {
                png::BitDepth::Sixteen => (bytes.chunks_exact(2))
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect(),
                _ => bytes.iter().map(|byte| u16::from(*byte) * 257).collect(),
            };
            Ok(Self {
                wide: frame.width as usize,
                tall: frame.height as usize,
                channels: frame.color_type.samples(),
                samples,
            })
        };
        read().with_context(|| format!("{} is no PNG that can be read", path.display()))
    }

    /// Brightness, red, green, blue and alpha at a place from 0 to 1, smooth
    /// between the pixels.
    fn at(&self, u: f64, v: f64) -> (f64, f64, f64, f64, f64) {
        let place = |share: f64, count: usize| {
            let at = (share * count as f64 - 0.5).clamp(0., count as f64 - 1.);
            (at as usize, (at as usize + 1).min(count - 1), at.fract())
        };
        let ((left, right, across), (top, bottom, down)) =
            (place(u, self.wide), place(v, self.tall));
        let channel = |channel: usize| {
            let pixel = |x: usize, y: usize| {
                f64::from(self.samples[(y * self.wide + x) * self.channels + channel])
            };
            let row = |y: usize| pixel(left, y) * (1. - across) + pixel(right, y) * across;
            (row(top) * (1. - down) + row(bottom) * down) / 65535.
        };
        let alpha = if self.channels.is_multiple_of(2) {
            channel(self.channels - 1)
        } else {
            1.
        };
        let [r, g, b] = match self.channels {
            1 | 2 => [channel(0); 3],
            _ => [channel(0), channel(1), channel(2)],
        };
        ((r + g + b) / 3., r, g, b, alpha)
    }
}
