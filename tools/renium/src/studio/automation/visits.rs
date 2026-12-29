//! The pictures of several places, or of one at several graphics levels, side
//! by side in one file (`rbx sc --visit`, `--levels`).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use super::{compact_json, recording_review::Sheet};

struct Tile {
    pixels: Vec<u8>,
    size: (usize, usize),
    label: String,
}

/// What the pictures show and what is wrong there, and why a place has none.
#[derive(Default)]
pub(super) struct Visits {
    tiles: Vec<Tile>,
    visited: Vec<Value>,
    missing: Map<String, Value>,
    wrong: Vec<Value>,
}

/// Takes the pictures that `shoot` makes at each level, or one where there are
/// none, out of their files, and gives what the first of them says.
fn tiles(
    levels: &[u8],
    number: Option<usize>,
    shoot: impl Fn(Option<u8>) -> Result<Value>,
) -> Result<(Value, Vec<Tile>)> {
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
        let tile = Tile {
            pixels: pixels.copied().collect(),
            size,
            label: label.collect::<Vec<_>>().join(":"),
        };
        Ok((shot, tile))
    });
    let (mut shots, tiles): (Vec<_>, Vec<_>) =
        shots.collect::<Result<Vec<_>>>()?.into_iter().unzip();
    Ok((shots.swap_remove(0), tiles))
}

/// The view at each of the levels, written to `output`, and what it says.
pub(super) fn at_levels(
    levels: &[u8],
    output: &Path,
    shoot: impl Fn(Option<u8>) -> Result<Value>,
) -> Result<Value> {
    let (shot, tiles) = tiles(levels, None, shoot)?;
    write(&tiles, None, output)?;
    Ok(shot)
}

/// A path without the numbers of alike siblings, which change as a client gets
/// and loses what is near.
fn without_numbers(path: &Value) -> Option<String> {
    let numbers = regex::Regex::new(r"\[\d+\]").ok()?;
    Some(numbers.replace_all(path.as_str()?, "").into_owned())
}

fn write(tiles: &[Tile], columns: Option<usize>, output: &Path) -> Result<()> {
    let first = tiles.first().context("There is no picture")?;
    let mut sheet = Sheet::filled(first.size, tiles.len(), columns, 1.0);
    for (index, tile) in tiles.iter().enumerate() {
        sheet.add_sized(index, &tile.pixels, tile.size, &tile.label);
    }
    sheet.save(output)
}

impl Visits {
    pub(super) fn add(
        &mut self,
        place: &str,
        levels: &[u8],
        shoot: impl Fn(Option<u8>) -> Result<Value>,
    ) {
        let number = self.visited.len() + 1;
        let (mut shot, tiles) = match tiles(levels, Some(number), shoot) {
            Ok(shown) => shown,
            Err(error) => {
                let why = json!(format!("{error:#}"));
                self.missing.entry(place).or_insert(why);
                return;
            }
        };
        self.tiles.extend(tiles);
        let view = shot["view"].take();
        self.visited.push(compact_json(json!({
            "picture": number,
            "place": place,
            "is": without_numbers(&view["lookAt"]).filter(|path| path != place),
            "from": view["from"],
            "note": view["note"],
        })));
        for line in shot["looksWrong"].as_array().into_iter().flatten() {
            if !self.wrong.contains(line) {
                self.wrong.push(line.clone());
            }
        }
    }

    pub(super) fn told(self, levels: &[u8], output: &Path) -> Result<Value> {
        let lines = self.missing.iter();
        let lines = lines.map(|(place, why)| format!("{place}: {}", why.as_str().unwrap_or("")));
        ensure!(!self.tiles.is_empty(), lines.collect::<Vec<_>>().join("\n"));
        write(
            &self.tiles,
            (!levels.is_empty()).then_some(levels.len()),
            output,
        )?;
        Ok(json!({
            "visited": self.visited,
            "missing": Some(self.missing).filter(|missing| !missing.is_empty()),
            "looksWrong": Some(self.wrong).filter(|wrong| !wrong.is_empty()),
        }))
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
    visits.add("@Kind=attic", &[], gone);
    visits.add("@Kind=lab", &[], shoot("Lab"));
    visits.add("Hall", &[], shoot("Hall"));
    let told = visits.told(&[], &output)?;
    assert_eq!(told["visited"][1]["picture"], 2);
    assert_eq!(told["visited"][0]["is"], "Workspace.Lab");
    assert_eq!(
        told["missing"],
        json!({ "@Kind=attic": "nothing has @Kind=attic" })
    );
    assert_eq!(told["looksWrong"], json!(["the light is off"]));
    assert!(output.is_file() && !folder.join("Lab.png").exists());

    let mut visits = Visits::default();
    visits.add("Lab", &[1, 21], shoot("Lab"));
    visits.add("@Kind=attic", &[1, 21], gone);
    let none = visits.told(&[1, 21], &output).unwrap_err().to_string();
    assert_eq!(
        none,
        "@Kind=attic: nothing has @Kind=attic\nLab: the game moved the player away"
    );
    fs::remove_dir_all(&folder)?;
    Ok(())
}
