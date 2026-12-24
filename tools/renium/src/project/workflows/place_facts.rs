//! The line of the project map that says what place it is and where its
//! ground and spawns are.
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::bytecode::value_text::{Place, value_text};
use crate::settings::bytecode::outline::Outline;
use crate::settings::equivalence::reflection_default_settings_value;
use crate::system::files::write_bytes_if_changed;

const PLACE_FACTS_FILE: &str = "place-facts.json";
const SPAWNS_NAMED: usize = 4;

/// Keeps what a connected Edit window says about its place beside the
/// project, for the map.
pub(crate) fn keep_place_facts(root: &Path, client: &Value) -> Result<()> {
    if !client["placeFacts"].is_string() {
        return Ok(());
    }
    let directory = root.join(".renium");
    if !directory.is_dir() {
        return Ok(());
    }
    let facts = json!({
        "name": client["placeName"],
        "placeId": client["placeId"],
        "gameId": client["gameId"],
        "settings": client["placeFacts"],
    });
    write_bytes_if_changed(
        &directory.join(PLACE_FACTS_FILE),
        &serde_json::to_vec(&facts)?,
    )
}

fn kept_place_facts(root: &Path) -> Option<Value> {
    let bytes = fs::read(root.join(".renium").join(PLACE_FACTS_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// What Studio called the project's place when it was last connected.
pub(crate) fn last_place_name(root: &Path) -> Option<String> {
    kept_place_facts(root)?["name"].as_str().map(str::to_string)
}

/// `Start.rbxl, a local file with place 20 of universe 10; streaming on; max
/// players 8`, from the last Edit window the project had connected.
pub(super) fn known_place(root: &Path) -> Option<String> {
    let facts = kept_place_facts(root)?;
    let name = facts["name"].as_str()?;
    let local = [".rbxl", ".rbxlx"]
        .iter()
        .any(|extension| name.to_ascii_lowercase().ends_with(extension));
    let place = facts["placeId"].as_i64().filter(|place| *place > 0);
    let kind = match (local, place) {
        (true, Some(place)) => format!(
            "a local file with place {place} of universe {}",
            facts["gameId"]
        ),
        (false, Some(place)) => format!("published, place {place} of universe {}", facts["gameId"]),
        (_, None) => "a local file, not published".to_string(),
    };
    Some(format!("{name}, {kind}; {}", facts["settings"].as_str()?))
}

/// `baseplate 512,20,512 at 0,-10,0; spawn Lobby.Spawn 12,1,12 at 0,.5,0`,
/// from the Workspace store.
pub(super) fn ground(
    outline: &Outline,
    rows: &GroundRows,
    values: &HashMap<usize, Map<String, Value>>,
    workspace: usize,
) -> Option<String> {
    let measured = |row: usize| {
        let text = |property: &str| {
            let held = values.get(&row).and_then(|values| values.get(property));
            let value = held.cloned().or_else(|| {
                let database = rbx_reflection_database::get().ok()?;
                reflection_default_settings_value(database, outline.class(row), property)
            })?;
            let text = value_text(&value, Place::Row);
            Some(text.split(';').next().unwrap_or_default().to_string())
        };
        Some(format!("{} at {}", text("Size")?, text("CFrame")?))
    };
    let mut facts = Vec::new();
    for row in &rows.baseplates {
        facts.extend(measured(*row).map(|measured| format!("baseplate {measured}")));
    }
    for row in &rows.spawns {
        let path = path_below(outline, *row, workspace);
        facts.extend(measured(*row).map(|measured| format!("spawn {path} {measured}")));
    }
    if rows.left_out > 0 {
        facts.push(format!("+{} spawns", rows.left_out));
    }
    (!facts.is_empty()).then(|| facts.join("; "))
}

/// The baseplates and the first spawns of a place, and how many more spawns
/// it has.
#[derive(Default)]
pub(super) struct GroundRows {
    baseplates: Vec<usize>,
    spawns: Vec<usize>,
    left_out: usize,
}

impl GroundRows {
    pub(super) fn named(&self) -> Vec<usize> {
        [self.baseplates.as_slice(), &self.spawns].concat()
    }
}

pub(super) fn ground_rows(outline: &Outline, workspace: usize) -> GroundRows {
    let is_spawn = |outline: &Outline, row: usize| outline.class(row) == "SpawnLocation";
    let mut spawns = outline.rows_of("SpawnLocation", is_spawn);
    let left_out = spawns.len().saturating_sub(SPAWNS_NAMED);
    spawns.truncate(SPAWNS_NAMED);
    let baseplates = outline.rows_of("Baseplate", |outline, row| {
        outline.name(row) == "Baseplate"
            && outline.parent(row) == Some(workspace)
            && !is_spawn(outline, row)
    });
    GroundRows {
        baseplates,
        spawns,
        left_out,
    }
}

fn path_below(outline: &Outline, row: usize, root: usize) -> String {
    let above = std::iter::successors(Some(row), |row| outline.parent(*row));
    let mut names = (above.take(outline.len()).take_while(|row| *row != root))
        .map(|row| outline.name(row))
        .collect::<Vec<_>>();
    names.reverse();
    names.join(".")
}
