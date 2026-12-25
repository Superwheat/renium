//! `rbx terrain`: builds the ground of a world from a file that describes it,
//! puts things on it, and judges and draws the world as the project saves it.

mod build;
mod grid;
mod judge;
mod map;
mod things;
mod world;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::app::output::{automation_token, print_json_output};
use crate::bytecode::add_batch::{BatchOp, run_batch};
use crate::bytecode::missing::add_engine_instances;
use crate::bytecode::resolve_bytecode_cli_settings_file;
use crate::editor::native_roots::smooth_grid_chunks;
use crate::project::package_links::LinkCFrame;
use crate::rbx::encode::json_binary_payload;
use crate::system::captures;
use build::Chunks;
use judge::{Kind, Layers};
use things::{Model, Store};
use world::{Chance, Plan, Props, Source, World};

#[derive(clap::Parser)]
pub(crate) struct TerrainArgs {
    #[arg(
        help = "Luau file that describes the world, - for stdin: builds its ground and puts its things on it. Without one the saved world is judged as it is",
        value_name = "WORLD.luau"
    )]
    world: Option<PathBuf>,
    #[arg(
        help = "Judge and draw only this area, in studs",
        long,
        allow_hyphen_values = true,
        value_name = "X1,Z1,X2,Z2"
    )]
    area: Option<String>,
    #[arg(
        help = "Where to write the map; without it the picture stays out of the project",
        short,
        long,
        value_name = "MAP.png"
    )]
    output: Option<PathBuf>,
    #[arg(help = "Push the built world to Studio", long, requires = "world")]
    push: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pretty: bool,
}

impl TerrainArgs {
    pub(crate) fn only_reads(&self) -> bool {
        self.world.is_none()
    }
}

pub(crate) fn run(args: &TerrainArgs) -> Result<()> {
    let area = args.area.as_deref().map(read_area).transpose()?;
    let mut answer = Map::new();
    let built = (args.world.as_deref())
        .map(|file| build_world(file, args.push, &mut answer))
        .transpose()?;
    let store = Store::open("Workspace")?;
    let bytes = smooth_grid(&store);
    let chunks = chunks_of(&bytes)?;
    ensure!(
        !chunks.is_empty(),
        "Workspace.Terrain is empty in the saved place. `rbx terrain WORLD.luau` builds a world (`rbx terrain --help` shows such a file); a map of parts is judged by `rbx sc --look-at Workspace`"
    );
    let layers = judge::layers(&chunks, &store, area.or(built))?;
    let verdict = judge::judge(&layers, &store);
    let path = match &args.output {
        Some(path) => path.clone(),
        None => captures::new_file(&format!("{}.png", automation_token("terrain")))?,
    };
    let terrain = store.of_class("Terrain").next();
    let terrain = terrain.map(|row| &store.document.instances[row]);
    map::draw(&layers, &map::Colors::of(terrain), &verdict, &path)?;

    let mut result = Map::new();
    result.insert("ok".into(), json!(true));
    result.insert("path".into(), json!(path));
    result.insert("ground".into(), ground(&layers));
    result.extend(answer);
    if let Some(reached) = verdict.reached {
        result.insert("onFoot".into(), json!(reached));
    }
    if !verdict.wrong.is_empty() {
        result.insert("looksWrong".into(), json!(verdict.wrong));
    }
    print_json_output(&Value::Object(result), args.pretty)
}

fn read_area(text: &str) -> Result<[f32; 4]> {
    let numbers = text.split(',').map(|part| part.trim().parse::<f32>().ok());
    let numbers = numbers.collect::<Option<Vec<_>>>();
    let numbers = numbers.and_then(|numbers| <[f32; 4]>::try_from(numbers).ok());
    numbers.context(
        "--area takes four numbers in studs, two opposite corners: --area -500,-500,500,500",
    )
}

fn smooth_grid(store: &Store) -> Vec<u8> {
    let terrain = store.of_class("Terrain").next();
    let value = terrain.and_then(|row| store.document.instances[row].properties.get("SmoothGrid"));
    value
        .and_then(|value| json_binary_payload(value, "BinaryString"))
        .unwrap_or_default()
}

/// The saved Workspace, and in it the Terrain that every place has.
fn workspace_with_terrain(push: bool) -> Result<(Store, String)> {
    let (file, _) = resolve_bytecode_cli_settings_file(None, Some("Workspace"), None)?;
    let saved = file
        .exists()
        .then(|| Store::open("Workspace"))
        .transpose()?;
    let terrain = |store: &Store| store.of_class("Terrain").next().map(|row| store.path(row));
    if let Some(store) = saved
        && let Some(path) = terrain(&store)
    {
        return Ok((store, path));
    }
    add_engine_instances(&file, &["Workspace.Terrain"], push)?;
    let store = Store::open("Workspace")?;
    let path =
        terrain(&store).context("Workspace has no Terrain; `rbx pl -s Workspace` pulls it")?;
    Ok((store, path))
}

fn chunks_of(bytes: &[u8]) -> Result<Chunks<'_>> {
    let chunks = smooth_grid_chunks(bytes)?.into_iter();
    Ok(chunks.map(|(at, raw)| (at, Cow::Borrowed(raw))).collect())
}

/// The lowest and the highest ground, or none where there is no ground.
fn heights(layers: &Layers) -> Option<[f32; 2]> {
    let heights = layers.asked();
    let heights = heights.filter_map(|column| Some(layers.ground(column)?.high));
    heights.fold(None, |ends, high| {
        let [low, top] = ends.unwrap_or([high; 2]);
        Some([low.min(high), top.max(high)])
    })
}

/// How high the ground lies and what it is made of, as seen from above.
fn ground(layers: &Layers) -> Value {
    let mut shares = BTreeMap::<&str, usize>::new();
    let mut all = 0;
    for column in layers.asked() {
        let Some(ground) = layers.ground(column) else {
            continue;
        };
        let top = layers.runs(column).last();
        let name = match (top.map(|run| run.kind), ground.kind) {
            (Some(Kind::Water), _) => "Water",
            (_, Kind::Ground(material)) => grid::MATERIALS[usize::from(material)],
            _ => continue,
        };
        *shares.entry(name).or_default() += 1;
        all += 1;
    }
    let mut shares = shares.into_iter().collect::<Vec<_>>();
    shares.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let shares = shares.into_iter().map(|(name, count)| {
        let share = count as f64 * 100. / f64::from(all.max(1));
        format!(
            "{name} {}%",
            if share < 1. {
                "<1".into()
            } else {
                format!("{share:.0}")
            }
        )
    });
    let studs = |cells: i32| cells * grid::STUDS as i32;
    let [x0, z0] = layers.from.map(|cell| studs(cell + 1));
    let [x1, z1] =
        [(x0, layers.wide), (z0, layers.deep)].map(|(from, cells)| from + studs(cells as i32 - 2));
    json!({
        "area": [x0, z0, x1, z1],
        "heights": heights(layers).map(|ends| ends.map(f32::round)),
        "surface": shares.collect::<Vec<_>>().join(", "),
    })
}

/// Builds the world of `file` into the project and gives its area.
fn build_world(file: &Path, push: bool, answer: &mut Map<String, Value>) -> Result<[f32; 4]> {
    let source = Source::read(file)?;
    let world = source.run(true)?;
    let (store, terrain) = workspace_with_terrain(push)?;
    let bytes = smooth_grid(&store);
    let before = chunks_of(&bytes)?;
    let mut furnishing = Furnishing::new(store, &world)?;
    let mut ops = Vec::new();
    let made = match world.changes_ground() {
        true => {
            let made = build::build(&source, &world.plan, before)?;
            ops.push(json!({"op": "set", "path": terrain, "props": {
                "SmoothGrid": {"_type": "BinaryString", "base64": base64::encode(grid::join(&made))},
                "PhysicsGrid": {"_type": "BinaryString", "base64": ""},
            }}));
            made
        }
        false => before,
    };
    let area = world.plan.area();
    if !world.props.is_empty() || !world.place.is_empty() || world.walls.is_some() {
        let layers = judge::layers(&made, &furnishing.store, Some(area))?;
        furnishing.place(&layers, &mut ops)?;
        furnishing.walls(&layers, &mut ops)?;
        let counts = furnishing.scatter(&layers, &mut ops)?;
        if !counts.is_empty() {
            answer.insert("props".into(), json!(counts));
        }
    }
    ensure!(
        !ops.is_empty(),
        "{} describes no ground and no things; give it `height`, `carve`, `fill`, `props`, `place` or `walls`",
        file.display()
    );
    let ops = ops.into_iter().map(BatchOp::read).collect();
    let done = run_batch(ops, None, Path::new("."), push, false)?;
    let told = done.as_object().into_iter().flatten();
    let told = told.filter(|(name, _)| {
        !matches!(
            name.as_str(),
            "ok" | "ops" | "stores" | "applied" | "truncated"
        )
    });
    answer.extend(told.map(|(name, value)| (name.clone(), value.clone())));
    let printed = source.printed();
    if !printed.is_empty() {
        answer.insert("printed".into(), json!(printed));
    }
    Ok(area)
}

/// Puts the things of a world file on its ground.
struct Furnishing<'w> {
    world: &'w World,
    /// Workspace without what this run places anew.
    store: Store,
    placed: Vec<(&'w str, Model, [f64; 2])>,
    others: HashMap<String, Store>,
}

impl<'w> Furnishing<'w> {
    fn new(mut store: Store, world: &'w World) -> Result<Self> {
        let mut anew = Vec::new();
        let mut placed = Vec::new();
        for (path, at) in &world.place {
            let row = store.find(path)?;
            placed.push((path.as_str(), store.model(row)?, *at));
            anew.push(row);
        }
        let mut copies = HashMap::<&str, HashSet<&str>>::new();
        for props in &world.props {
            let names = props
                .copy
                .iter()
                .map(|path| path.rsplit('.').next().unwrap_or(path));
            copies.entry(&props.into).or_default().extend(names);
        }
        if let Some(walls) = &world.walls {
            ensure!(
                copies.insert(walls, HashSet::from(["Wall"])).is_none(),
                "walls and props both go into {walls}; name a folder for each"
            );
        }
        for (into, names) in copies {
            ensure!(
                into.starts_with("Workspace."),
                "what a world file makes goes into a folder of Workspace, as in \"Workspace.Trees\", not into {into}"
            );
            let Ok(row) = store.find(into) else { continue };
            let class = &store.document.instances[row].class_name;
            ensure!(
                class == "Folder",
                "{into} is a {class}, and what a world file makes goes into a folder that it fills anew each time; name one of its own"
            );
            let own = store
                .children(row)
                .iter()
                .map(|row| store.document.instances[*row].name.as_str());
            if let Some(other) = own.into_iter().find(|name| !names.contains(name)) {
                bail!(
                    "{into} holds {other}, which the world file does not put there, and it fills that folder anew each time; name a folder of its own"
                );
            }
            anew.push(row);
        }
        store.leave_out(&anew);
        Ok(Self {
            world,
            store,
            placed,
            others: HashMap::new(),
        })
    }

    /// Existing things go where `place` says, onto the highest ground under
    /// them, so none of them is buried.
    fn place(&self, layers: &Layers, ops: &mut Vec<Value>) -> Result<()> {
        for (path, model, [x, z]) in &self.placed {
            let y = layers
                .under([*x, *z], model.foot)
                .fold(f64::NEG_INFINITY, f64::max);
            ensure!(
                y.is_finite(),
                "place puts {path} at {x}, {z}, where there is no ground"
            );
            let place = model.on([*x, y, *z], 0.);
            ops.push(json!({"op": "set", "path": path, "props": {"CFrame": place}}));
        }
        Ok(())
    }

    fn model(&mut self, path: &str) -> Result<Model> {
        let service = path.split('.').next().unwrap_or_default();
        if service == "Workspace" {
            return self.store.model(self.store.find(path)?);
        }
        if !self.others.contains_key(service) {
            self.others.insert(service.into(), Store::open(service)?);
        }
        let store = &self.others[service];
        store.model(store.find(path)?)
    }

    /// An empty folder, in place of the one an earlier run filled.
    fn folder(&self, path: &str, ops: &mut Vec<Value>) -> String {
        if self.store.find(path).is_ok() {
            ops.push(json!({"op": "remove", "path": path}));
        }
        let (parent, name) = path.rsplit_once('.').unwrap_or_default();
        let folder = format!("world{}", ops.len());
        ops.push(
            json!({"op": "add", "parent": parent, "name": name, "class": "Folder", "ref": folder}),
        );
        format!("#{folder}")
    }

    /// Walls that nobody sees, on every side of the area and as high as
    /// nobody jumps from its highest ground.
    fn walls(&self, layers: &Layers, ops: &mut Vec<Value>) -> Result<()> {
        const THICK: f64 = 16.;
        const LONGEST: f64 = 2048.;
        let Some(path) = &self.world.walls else {
            return Ok(());
        };
        let ends = heights(layers).context("there is no ground for walls to stand around")?;
        let [low, high] = ends.map(f64::from);
        let tall = (high - low + 200.).min(LONGEST);
        let folder = self.folder(path, ops);
        let [x0, z0, x1, z1] = self.world.plan.area().map(f64::from);
        for (turned, from, to, across) in [
            (false, x0 - THICK, x1 + THICK, z0 - THICK / 2.),
            (false, x0 - THICK, x1 + THICK, z1 + THICK / 2.),
            (true, z0, z1, x0 - THICK / 2.),
            (true, z0, z1, x1 + THICK / 2.),
        ] {
            let count = ((to - from) / LONGEST).ceil();
            let long = (to - from) / count;
            for piece in 0..count as usize {
                let along = from + (piece as f64 + 0.5) * long;
                let mut at = [along, low + tall / 2., across];
                let mut size = [long, tall, THICK];
                if turned {
                    at.swap(0, 2);
                    size.swap(0, 2);
                }
                ops.push(
                    json!({"op": "add", "parent": folder, "name": "Wall", "class": "Part", "props": {
                        "Anchored": true, "CanQuery": false, "CanTouch": false, "CastShadow": false,
                        "Position": at, "Size": size, "Transparency": 1,
                    }}),
                );
            }
        }
        Ok(())
    }

    /// The copies of every entry of `props`, by the folder they go into.
    fn scatter(
        &mut self,
        layers: &Layers,
        ops: &mut Vec<Value>,
    ) -> Result<BTreeMap<String, usize>> {
        let world = self.world;
        let mut taken = vec![false; layers.wide * layers.deep];
        for (_, model, [x, z]) in &self.placed {
            for column in layers.around([*x, *z], model.foot.max(4.)) {
                taken[column] = true;
            }
        }
        let mut folders = BTreeMap::new();
        for (number, props) in world.props.iter().enumerate() {
            let (folder, all) = folders
                .entry(&props.into)
                .or_insert_with(|| (self.folder(&props.into, ops), 0));
            let folder = folder.clone();
            let models = props.copy.iter().map(|path| Ok((path, self.model(path)?)));
            let models = models.collect::<Result<Vec<_>>>()?;
            *all += scatter(
                &world.plan,
                number,
                props,
                &models,
                layers,
                &mut taken,
                |path, place| {
                    let name = path.rsplit('.').next();
                    ops.push(json!({"op": "clone", "path": path, "name": name, "parent": folder, "props": {"CFrame": place}}));
                },
            )?;
        }
        let counts = folders.into_iter();
        Ok(counts.map(|(into, (_, all))| (into.clone(), all)).collect())
    }
}

impl Model {
    /// The CFrame that puts it with its bottom at a point, turned by `turn`.
    fn on(&self, position: [f64; 3], turn: f64) -> Value {
        let (sin, cos) = turn.sin_cos();
        let [x, _, z] = self.bounds.middle();
        let bottom = LinkCFrame {
            position: [-x, -self.bounds.low[1], -z],
            ..LinkCFrame::IDENTITY
        };
        let place = LinkCFrame {
            position,
            rotation: [[cos, 0., sin], [0., 1., 0.], [-sin, 0., cos]],
        };
        place.then(bottom).then(self.pivot).to_json(false)
    }
}

/// Puts the copies of one entry on a grid, each moved by up to a quarter of
/// its square. A square always decides the same, whatever the area is.
fn scatter(
    plan: &Plan,
    number: usize,
    props: &Props,
    models: &[(&String, Model)],
    layers: &Layers,
    taken: &mut [bool],
    mut put: impl FnMut(&str, Value),
) -> Result<usize> {
    let every = props.every;
    let [x0, z0, x1, z1] = plan
        .area()
        .map(|studs| (f64::from(studs) / every).floor() as i64);
    let mut count = 0;
    for (square_x, square_z) in (z0..=z1).flat_map(|z| (x0..=x1).map(move |x| (x, z))) {
        let seed = (square_x as u64) << 32 ^ square_z as u64 & 0xFFFF_FFFF ^ (number as u64) << 57;
        let mut chance = Chance::new(seed);
        let mut within = |square: i64| (square as f64 + 0.25 + chance.next() / 2.) * every;
        let (x, z) = (within(square_x), within(square_z));
        let Some(column) = layers.column(x, z) else {
            continue;
        };
        let (Some(ground), Some(y)) = (layers.ground(column), layers.height(x, z)) else {
            continue;
        };
        let water = layers
            .runs(column)
            .iter()
            .rev()
            .find(|run| run.kind == Kind::Water);
        let depth = water.map_or(0., |water| f64::from(water.high) - y).max(0.);
        if (depth > 0.5) != props.underwater {
            continue;
        }
        let Kind::Ground(material) = ground.kind else {
            continue;
        };
        let rise = |a: [f64; 2], b: [f64; 2]| {
            let ends = layers.height(a[0], a[1]).zip(layers.height(b[0], b[1]));
            ends.map_or(0., |(a, b)| (b - a) / 8.)
        };
        let steep = rise([x - 4., z], [x + 4., z]).hypot(rise([x, z - 4.], [x, z + 4.]));
        let material = grid::MATERIALS[usize::from(material)];
        if !props.allows(
            [x, y, z],
            steep.atan().to_degrees(),
            material,
            chance.next(),
        )? {
            continue;
        }
        let (path, model) = &models[(chance.next() * models.len() as f64) as usize];
        let foot = model.foot.min(8.);
        let free = |column: usize| {
            let mut runs = layers.runs(column).iter();
            let on = layers
                .ground(column)
                .map_or(f32::INFINITY, |ground| ground.high + 0.5);
            !taken[column]
                && !runs
                    .any(|run| matches!(run.kind, Kind::Part(_) | Kind::Top(_)) && run.high > on)
        };
        if !layers.around([x, z], foot).all(free) {
            continue;
        }
        let y = layers.under([x, z], foot).fold(y, f64::min);
        if y + (model.bounds.high[1] - model.bounds.low[1]) <= f64::from(ground.high) {
            continue;
        }
        for column in layers.around([x, z], foot) {
            taken[column] = true;
        }
        put(
            path,
            model.on([x, y, z], chance.next() * std::f64::consts::TAU),
        );
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::things::Bounds;

    #[test]
    fn scatter_skips_spots_that_would_bury_a_short_prop() -> Result<()> {
        let dir = crate::tests::support::temp_dir("terrain-scatter-slope");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&dir);
        });
        let file = dir.join("slope.luau");
        std::fs::write(
            &file,
            "return { from = { -32, -32 }, to = { 32, 32 }, height = function(x) return 40 + x * 1.5 end, surface = function() return 'Rock' end }",
        )?;
        let source = Source::read(&file)?;
        let world = source.run(true)?;
        let chunks = build::build(&source, &world.plan, BTreeMap::new())?;
        let store = Store {
            file: PathBuf::new(),
            document: crate::settings::bytecode::SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances: vec![crate::settings::bytecode::SettingsBytecodeInstance::new(
                    "ws".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                )],
            },
            children: vec![Vec::new()],
            parts: Vec::new(),
        };
        let layers = judge::layers(&chunks, &store, Some(world.plan.area()))?;
        let props = Props {
            copy: vec!["ServerStorage.Boulder".into()],
            into: "Workspace.Rocks".into(),
            every: 12.,
            underwater: false,
            allowed: None,
        };
        let model = Model {
            bounds: Bounds {
                low: [-4., 0., -4.],
                high: [4., 2., 4.],
            },
            foot: 4.,
            pivot: LinkCFrame::IDENTITY,
        };
        let mut taken = vec![false; layers.wide * layers.deep];
        let mut buried = 0;
        let placed = scatter(
            &world.plan,
            0,
            &props,
            &[(&props.copy[0], model)],
            &layers,
            &mut taken,
            |_, cframe| {
                let c = cframe["components"].as_array().unwrap();
                let (x, y, z) = (
                    c[0].as_f64().unwrap(),
                    c[1].as_f64().unwrap(),
                    c[2].as_f64().unwrap(),
                );
                if let Some(col) = layers.column(x, z)
                    && let Some(ground) = layers.ground(col)
                    && y + 2. <= f64::from(ground.high)
                {
                    buried += 1;
                }
            },
        )?;
        assert_eq!(buried, 0, "scattered {placed} boulders and buried {buried}");
        Ok(())
    }
}
