//! The pictures of several places, or of one in several states or at several
//! graphics levels, side by side (`rbx sc --visit`, `--states`, `--levels`).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use super::{compact_json, recording_review::Sheet};

/// How many pictures stand on one sheet.
const A_SHEET: usize = 12;

struct Tile {
    pixels: Vec<u8>,
    size: (usize, usize),
    label: String,
}

/// What the game is brought into before its pictures are taken.
pub(super) struct State {
    pub(super) name: String,
    pub(super) luau: String,
}

impl State {
    pub(super) fn new(asked: &str) -> Result<Self> {
        let named = asked
            .split_once('=')
            .map(|(name, luau)| (name.trim(), luau));
        let plain = |name: &str| {
            let fits = |of: char| of.is_alphanumeric() || " -_".contains(of);
            !name.is_empty() && name.len() <= 40 && name.chars().all(fits)
        };
        match named.filter(|(name, luau)| plain(name) && !luau.starts_with('=')) {
            Some((name, luau)) => Ok(Self {
                name: name.to_string(),
                luau: super::returning_luau_body(luau, "--states")?,
            }),
            None => bail!(
                "--states takes a name and the Luau that makes the state: 'dark=workspace.Lamp.Light.Enabled = false', not {asked:?}"
            ),
        }
    }
}

/// What the pictures show and what is wrong there, and why a place has none.
#[derive(Default)]
pub(super) struct Visits {
    tiles: Vec<Tile>,
    visited: Vec<Value>,
    missing: Map<String, Value>,
    wrong: Vec<String>,
}

/// A path without the numbers of alike siblings, which change as a client gets
/// and loses what is near.
fn without_numbers(path: &Value) -> Option<String> {
    let numbers = regex::Regex::new(r"\[\d+\]").ok()?;
    Some(numbers.replace_all(path.as_str()?, "").into_owned())
}

impl Visits {
    /// Takes the pictures that `shoot` makes at each level, or one where there
    /// are none, out of their files, and gives what the first of them says.
    fn take(
        &mut self,
        (state, number): (Option<&str>, Option<usize>),
        levels: &[u8],
        shoot: impl Fn(Option<u8>) -> Result<Value>,
    ) -> Result<Value> {
        let asked = levels.iter().map(|level| Some(*level));
        let asked = asked.chain(levels.is_empty().then_some(None));
        let shots = asked.map(|level| {
            let shot = shoot(level)?;
            let path = shot["path"].as_str().context("There is no picture")?;
            let (pixels, size) = crate::system::picture::rgba(&fs::read(path)?)?;
            let _ = fs::remove_file(path);
            let pixels = pixels.chunks_exact(4).flat_map(|pixel| &pixel[..3]);
            let label = [number, level.map(usize::from)];
            let label = label.into_iter().flatten().map(|part| part.to_string());
            let label = label.collect::<Vec<_>>().join(":");
            let label = [state.unwrap_or_default(), &label].join(" ");
            let tile = Tile {
                pixels: pixels.copied().collect(),
                size,
                label: label.trim().to_string(),
            };
            Ok((shot, tile))
        });
        let (mut shots, tiles): (Vec<_>, Vec<_>) =
            shots.collect::<Result<Vec<_>>>()?.into_iter().unzip();
        self.tiles.extend(tiles);
        Ok(shots.swap_remove(0))
    }

    fn hears(&mut self, state: Option<&str>, shot: &Value) {
        let lines = shot["looksWrong"].as_array().into_iter().flatten();
        for line in lines.filter_map(Value::as_str) {
            // What is wrong in one state is as a rule wrong in the next one.
            if self.wrong.iter().any(|known| known.ends_with(line)) {
                continue;
            }
            self.wrong.push(match state {
                Some(state) => format!("{state}: {line}"),
                None => line.to_string(),
            });
        }
    }

    /// The view as it is, and what it says.
    pub(super) fn show(
        &mut self,
        state: Option<&str>,
        levels: &[u8],
        shoot: impl Fn(Option<u8>) -> Result<Value>,
    ) -> Result<Value> {
        let shot = self.take((state, None), levels, shoot)?;
        self.hears(state, &shot);
        Ok(shot)
    }

    pub(super) fn add(
        &mut self,
        (state, place, number): (Option<&str>, &str, usize),
        levels: &[u8],
        shoot: impl Fn(Option<u8>) -> Result<Value>,
    ) {
        if self.missing.contains_key(place) {
            return;
        }
        let mut shot = match self.take((state, Some(number)), levels, shoot) {
            Ok(shot) => shot,
            Err(error) => {
                let why = json!(format!("{error:#}"));
                self.missing.entry(place).or_insert(why);
                return;
            }
        };
        self.hears(state, &shot);
        let view = shot["view"].take();
        if self.visited.iter().any(|known| known["picture"] == number) {
            return;
        }
        self.visited.push(compact_json(json!({
            "picture": number,
            "place": place,
            "is": without_numbers(&view["lookAt"]).filter(|path| path != place),
            "from": view["from"],
            "note": view["note"],
        })));
    }

    pub(super) fn told(&mut self) -> Result<Value> {
        let lines = self.missing.iter();
        let lines = lines.map(|(place, why)| format!("{place}: {}", why.as_str().unwrap_or("")));
        ensure!(!self.tiles.is_empty(), lines.collect::<Vec<_>>().join("\n"));
        let missing = std::mem::take(&mut self.missing);
        Ok(json!({
            "visited": std::mem::take(&mut self.visited),
            "missing": Some(missing).filter(|missing| !missing.is_empty()),
        }))
    }

    /// Puts the pictures on sheets, a row for what differs in its level alone,
    /// and each into a file of its own where `output` is a folder.
    pub(super) fn write(self, levels: usize, output: &Path, result: &mut Value) -> Result<()> {
        let first = self.tiles.first().context("There is no picture")?;
        let folder = output.extension().is_none();
        let sheet = |index: usize| match (folder, index) {
            (true, _) => output.join(format!("all{}.png", index + 1)),
            (false, 0) => output.to_path_buf(),
            (false, _) => output.with_extension(format!("{}.png", index + 1)),
        };
        if folder {
            fs::create_dir_all(output)?;
            for tile in &self.tiles {
                let name = output.join(format!("{}.png", tile.label.replace(':', " ")));
                let mut alone = Sheet::new(tile.size, 1, false);
                alone.add(0, &tile.pixels, "");
                alone.save(&name)?;
            }
            result["pictures"] = json!(output.display().to_string());
        }
        let columns = (1..=A_SHEET).contains(&levels).then_some(levels);
        let a_sheet = A_SHEET / columns.unwrap_or(1) * columns.unwrap_or(1);
        let mut paths = Vec::new();
        for (index, tiles) in self.tiles.chunks(a_sheet).enumerate() {
            let mut all = Sheet::filled(first.size, tiles.len(), columns, 1.0);
            for (index, tile) in tiles.iter().enumerate() {
                all.add_sized(index, &tile.pixels, tile.size, &tile.label);
            }
            all.save(&sheet(index))?;
            paths.push(json!(sheet(index).display().to_string()));
        }
        result["path"] = paths.remove(0);
        if !paths.is_empty() {
            result["more"] = json!(paths);
        }
        if !self.wrong.is_empty() {
            result["looksWrong"] = json!(self.wrong);
        }
        Ok(())
    }
}

#[test]
fn places_stand_side_by_side_and_the_missing_ones_are_named() -> Result<()> {
    let folder = std::env::temp_dir().join(format!("renium-visits-{}", std::process::id()));
    fs::create_dir_all(&folder)?;
    let shoot = |name: &'static str| {
        let path = folder.join(format!("{name}.png"));
        move |level: Option<u8>| {
            ensure!(level != Some(21), "the game moved the player away");
            crate::studio::input::write_png(&path, 4, 2, &[90; 32], None)?;
            Ok(json!({
                "path": path,
                "view": { "lookAt": format!("Workspace.{name}[3]"), "from": [1., 2., 3.] },
                "looksWrong": ["the light is off"],
            }))
        }
    };
    let gone = |_: Option<u8>| -> Result<Value> { anyhow::bail!("nothing has @Kind=attic") };
    let output = folder.join("all.png");
    let mut visits = Visits::default();
    visits.add((None, "@Kind=attic", 1), &[], gone);
    visits.add((None, "@Kind=lab", 2), &[], shoot("Lab"));
    visits.add((None, "Hall", 3), &[], shoot("Hall"));
    let mut told = visits.told()?;
    visits.write(0, &output, &mut told)?;
    assert_eq!(told["visited"][1]["picture"], 3);
    assert_eq!(told["visited"][0]["is"], "Workspace.Lab");
    assert_eq!(
        told["missing"],
        json!({ "@Kind=attic": "nothing has @Kind=attic" })
    );
    assert_eq!(told["looksWrong"], json!(["the light is off"]));
    assert!(output.is_file() && !folder.join("Lab.png").exists());

    let mut visits = Visits::default();
    visits.add((None, "Lab", 1), &[1, 21], shoot("Lab"));
    visits.add((None, "@Kind=attic", 2), &[1, 21], gone);
    let none = visits.told().unwrap_err().to_string();
    assert_eq!(
        none,
        "@Kind=attic: nothing has @Kind=attic\nLab: the game moved the player away"
    );

    // Each of seven states at two levels, on more than one sheet and each
    // picture in a file of its own.
    let mut visits = Visits::default();
    for state in ["off", "b", "c", "d", "e", "f", "g"] {
        visits.show(Some(state), &[1, 3], shoot("Lab"))?;
        visits.add((Some(state), "Hall", 1), &[1, 3], shoot("Hall"));
    }
    let mut told = visits.told()?;
    visits.write(2, &folder.join("states"), &mut told)?;
    assert_eq!(told["visited"].as_array().unwrap().len(), 1);
    assert_eq!(told["looksWrong"], json!(["off: the light is off"]));
    assert_eq!(told["more"].as_array().unwrap().len(), 2);
    for name in ["off 1", "off 1 3", "g 3", "all1", "all3"] {
        assert!(
            folder.join(format!("states/{name}.png")).is_file(),
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn a_state_has_a_name_and_luau() {
    let state = State::new("all off = lamps(false)").unwrap();
    assert_eq!(state.name, "all off");
    assert!(state.luau.contains("lamps(false)"));
    for wrong in ["lamps(false)", "a.b=1", "x == 2", "=1"] {
        let error = State::new(wrong).err().expect(wrong).to_string();
        assert!(error.contains("takes a name"), "{error}");
    }
}
