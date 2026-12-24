//! `rbx terrain` on small worlds.

use std::fs;

use serde_json::{Value, json};

use super::{Fixture, with_values};
use crate::tests::support::{settings_document, settings_instance};

/// What the command says of the world of 512 studs a file describes: flat at
/// 8 studs where the file does not say otherwise.
fn told(fx: &Fixture, world: &str) -> Value {
    let code = format!(
        "local function within(x, z, size)
            return math.max(math.abs(x), math.abs(z + 100)) < size
        end
        return {{ size = 512, {world} }}"
    );
    let file = fx.root.join("world.luau");
    fs::write(&file, code).unwrap();
    let project = fx.path("renium.project.jsonc");
    let (file, map) = (file.to_string_lossy(), fx.path("map.png"));
    let run = fx.text(&["terrain", &file, "-o", &map, "--project", &project]);
    let mut value = match run.error {
        Some(error) => return json!(error),
        None => run.value,
    };
    assert!(fx.exists("map.png"));
    let fields = value.as_object_mut().unwrap();
    for name in ["ok", "path", "changedPaths"] {
        fields.remove(name);
    }
    value
}

#[test]
fn a_world_is_built_from_its_file_and_judged() {
    let fx = Fixture::new("terrain");
    let part = |id: &str, name: &str, class: &str, parent, size: [f64; 3], y: f64| {
        with_values(
            settings_instance(id, name, class, Some(parent)),
            &[
                (
                    "Size",
                    json!({"_type": "Vector3", "x": size[0], "y": size[1], "z": size[2]}),
                ),
                (
                    "CFrame",
                    json!({"_type": "CFrame", "components": [0, y, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]}),
                ),
            ],
            &[],
        )
    };
    fx.write_store(
        "Workspace",
        &settings_document(vec![
            settings_instance("ws", "Workspace", "Workspace", None),
            settings_instance("terrain", "Terrain", "Terrain", Some(0)),
            part("spawn", "Spawn", "SpawnLocation", 0, [12., 1., 12.], 8.5),
            part("lamp", "Lamp", "Part", 0, [2., 2., 2.], 30.),
        ]),
    );
    fx.write_store(
        "ServerStorage",
        &settings_document(vec![
            settings_instance("ss", "ServerStorage", "ServerStorage", None),
            settings_instance("pine", "Pine", "Model", Some(0)),
            part("trunk", "Trunk", "Part", 1, [2., 12., 2.], 6.),
        ]),
    );
    let edge = "players get off the end of the ground and fall out of the world, as at -254,-242; `walls = \"Workspace.Walls\"` in the world file keeps them in";
    let lamp = "1 hangs in the air: Workspace.Lamp";
    let on_foot = |share: u32| format!("{share}% of the ground is reached from Workspace.Spawn");
    let ground = |low: f64, high: f64, surface: &str| json!({"area": [-256, -256, 256, 256], "heights": [low, high], "surface": surface});
    for (world, expected) in [
        (
            "height = function(x, z) return if within(x, z, 40) then 60 elseif x > 200 then -20 else 8 end, water = 0",
            json!({
                "ground": ground(-20., 60., "Grass 89%, Water 11%"),
                "onFoot": on_foot(97),
                "looksWrong": [
                    "ground that cannot be reached on foot from Workspace.Spawn: 80x80 studs at -2,-102",
                    "a pit or water that nobody gets out of on foot: 56x512 studs at 226,-2",
                    edge,
                    lamp,
                ],
            }),
        ),
        (
            "height = function(x, z) if within(x, z, 40) then return nil end return 8, 'Sand' end",
            json!({
                "ground": ground(8., 8., "Sand 100%"),
                "onFoot": on_foot(100),
                "looksWrong": [
                    "the ground has a hole, through which players fall out of the world: 80x80 studs at -2,-102",
                    edge,
                    lamp,
                ],
            }),
        ),
        (
            "height = function(x, z) return if within(x, z, 40) then -60 else 8 end",
            json!({
                "ground": ground(-60., 8., "Grass 100%"),
                "onFoot": on_foot(100),
                "looksWrong": [
                    "a pit or water that nobody gets out of on foot: 80x80 studs at -2,-102",
                    edge,
                    lamp,
                ],
            }),
        ),
        (
            "height = function(x, z, y) return if within(x, z, 40) then 8 else nil end, place = { ['Workspace.Spawn'] = {100, 100}, ['Workspace.Lamp'] = {0, 0} }, walls = 'Workspace.Walls'",
            json!({
                "ground": ground(8., 8., "Grass 100%"),
                "onFoot": on_foot(100),
            }),
        ),
        (
            "props = { { copy = 'ServerStorage.Pine', into = 'Workspace.Trees', every = 32, where = function(x, z, y, slope, material) return x > 0 end } }",
            json!({
                "ground": ground(8., 8., "Grass 100%"),
                "onFoot": on_foot(100),
                "props": {"Workspace.Trees": 127},
            }),
        ),
        (
            "carve = { { {0, 8, -100, 20}, {0, 0, -60, 20} } }, surface = function(x, z, y, slope) return if slope > 40 then 'Rock' else 'Snow' end",
            json!({
                "ground": ground(-20., 8., "Snow 99%, Rock 1%"),
                "onFoot": on_foot(100),
                "looksWrong": [
                    "2 hang in the air, Workspace.Trees.Pine[49] by 25 studs: 2 in Workspace.Trees (such as Pine[49])",
                ],
            }),
        ),
        (
            "from = {-200, 100}, to = {-100, 200}, height = function(x, z) return 12, 'Mud' end",
            json!({
                "ground": {"area": [-200, 100, -100, 200], "heights": [12., 12.], "surface": "Mud 100%"},
                "onFoot": "not looked at: every SpawnLocation stands outside this area, and `rbx terrain` judges the whole world",
            }),
        ),
        (
            "from = {100, -200}, to = {164, -136}, height = function(x, z) return 24, 'Mud' end",
            json!({
                "ground": {"area": [100, -200, 164, -136], "heights": [24., 24.], "surface": "Mud 100%"},
                "onFoot": "not looked at: every SpawnLocation stands outside this area, and `rbx terrain` judges the whole world",
                "looksWrong": [
                    "under the ground where nobody sees it: 4 in Workspace.Trees (such as Pine[29])",
                ],
            }),
        ),
        (
            "height = function(x, z) return 8, 'Gras' end",
            json!("\"Gras\" is no terrain material: Grass, LeafyGrass? (height at -254, -254)"),
        ),
        (
            "height = function(x, z) return 8, 'Water' end",
            json!(
                "Water is no ground: height returns the water level as its third value, and `water = 0` sets one for the world (height at -254, -254)"
            ),
        ),
        (
            "hight = 3",
            json!(
                "a world has no \"hight\"; it has size, from, to, height, surface, water, under, floor, carve, fill, props, place, walls"
            ),
        ),
        (
            "props = { { copy = 'ServerStorage.Pine', into = 'Workspace', every = 32 } }",
            json!(
                "what a world file makes goes into a folder of Workspace, as in \"Workspace.Trees\", not into Workspace"
            ),
        ),
        (
            "walls = 'Workspace.Lamp'",
            json!(
                "Workspace.Lamp is a Part, and what a world file makes goes into a folder that it fills anew each time; name one of its own"
            ),
        ),
        (
            "walls = 'Workspace.New', props = { { copy = 'ServerStorage.Pine', into = 'Workspace.New', every = 32 } }",
            json!("walls and props both go into Workspace.New; name a folder for each"),
        ),
    ] {
        assert_eq!(told(&fx, world), expected, "{world}");
    }
}
