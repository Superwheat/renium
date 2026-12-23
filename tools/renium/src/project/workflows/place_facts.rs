//! The line of the project map that says what place it is and where its
//! ground and spawns are.
use std::fs;
use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use crate::bytecode::value_text::{Place, value_text};
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::bytecode::blocks::RowReader;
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
    document: &mut SettingsBytecode,
    rows: Option<&mut RowReader>,
    workspace: usize,
) -> Result<Option<String>> {
    let is_spawn = |index: &usize| document.instances[*index].class_name == "SpawnLocation";
    let (mut spawns, baseplates): (Vec<_>, Vec<_>) = (0..document.instances.len())
        .filter(|index| {
            let instance = &document.instances[*index];
            is_spawn(index)
                || instance.name == "Baseplate" && instance.parent_index == Some(workspace)
        })
        .partition(is_spawn);
    let left_out = spawns.len().saturating_sub(SPAWNS_NAMED);
    spawns.truncate(SPAWNS_NAMED);
    let mut read = [baseplates.as_slice(), spawns.as_slice()].concat();
    read.sort_unstable();
    crate::bytecode::fill_rows(document, rows, &read)?;
    let database = rbx_reflection_database::get()?;
    let measured = |index: usize| {
        let instance = &document.instances[index];
        let text = |property: &str| {
            let value = instance.properties.get(property).cloned().or_else(|| {
                reflection_default_settings_value(database, &instance.class_name, property)
            })?;
            let text = value_text(&value, Place::Row);
            Some(text.split(';').next().unwrap_or_default().to_string())
        };
        Some(format!("{} at {}", text("Size")?, text("CFrame")?))
    };
    let mut facts = Vec::new();
    for index in baseplates {
        facts.extend(measured(index).map(|measured| format!("baseplate {measured}")));
    }
    for index in spawns {
        let path = path_below(document, index, workspace);
        facts.extend(measured(index).map(|measured| format!("spawn {path} {measured}")));
    }
    if left_out > 0 {
        facts.push(format!("+{left_out} spawns"));
    }
    Ok((!facts.is_empty()).then(|| facts.join("; ")))
}

fn path_below(document: &SettingsBytecode, index: usize, root: usize) -> String {
    let mut names = Vec::new();
    let mut here = Some(index);
    while let Some(index) = here.filter(|index| *index != root) {
        names.push(document.instances[index].name.as_str());
        here = document.instances[index].parent_index;
    }
    names.reverse();
    names.join(".")
}
