//! `rbx bs --ground`: sets things down on what is below them. Studio measures
//! how far that is, since only there a mesh has its shape.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::automation::op;
use crate::bytecode::fill_rows;
use crate::bytecode::target::Target;
use crate::daemon::daemon_control_request;
use crate::project::package_links::instance_link_cframe;
use crate::settings::bytecode::SettingsBytecode;

const LISTED: usize = 30;

/// What goes down, or up out of the ground, by its path and with its studs.
pub(super) fn moves(
    store: &Path,
    paths: &[String],
    found: bool,
    answer: &mut Value,
) -> Result<Vec<(String, f64)>> {
    let measured = daemon_control_request(
        op::GROUND_MOVES,
        None,
        json!({ "paths": paths, "found": found, "bridgeWaitSeconds": 8.0, "bridgePorts": "8781,8782" }),
        false,
    )?;
    let list = |key: &str| measured[key].as_array().map_or(&[][..], Vec::as_slice);
    let moved = list("moves");
    let text = |one: &Value, key: &str| one[key].as_str().unwrap_or_default().to_string();
    let moves = (moved.iter())
        .map(|one| Some((text(one, "p"), one["by"].as_f64()?)))
        .collect::<Option<Vec<_>>>()
        .context("Studio's answer to --ground has no studs")?;
    check_places(store, moved)?;
    let mut told = (moved.iter().zip(&moves).take(LISTED))
        .map(|(one, (path, by))| format!("{path} {by:+.1} onto {}", text(one, "on")))
        .collect::<Vec<_>>();
    if moved.len() > LISTED {
        told.push(format!("and {} more", moved.len() - LISTED));
    }
    if !told.is_empty() {
        answer["moved"] = json!(told);
    }
    if measured["stands"] != 0 {
        answer["standAlready"] = measured["stands"].clone();
    }
    if !list("left").is_empty() {
        answer["left"] = measured["left"].clone();
    }
    Ok(moves)
}

/// What Studio measured counts for the files only where a thing stands at the
/// same height in both.
fn check_places(store: &Path, moved: &[Value]) -> Result<()> {
    let (mut document, mut rows) = SettingsBytecode::read_by_rows(store)?;
    let parts = (moved.iter())
        .map(|one| Target::path(one["part"].as_str().unwrap_or_default()).find(&document, store))
        .collect::<Result<Vec<_>>>()
        .context("Studio has a thing that the files do not; `rbx pl` takes it over")?;
    fill_rows(&mut document, rows.as_mut(), &parts)?;
    for (one, row) in moved.iter().zip(parts) {
        let saved = instance_link_cframe(&document.instances[row])?;
        let saved = saved.map_or(0., |place| place.position[1]);
        let studio = one["y"].as_f64().unwrap_or(saved);
        ensure!(
            (saved - studio).abs() < 0.05,
            "{} is at Y {saved:.1} in the files and at Y {studio:.1} in Studio; push or pull that first, then set it down",
            one["p"].as_str().unwrap_or_default()
        );
    }
    Ok(())
}
