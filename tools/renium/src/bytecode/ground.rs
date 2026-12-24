//! `rbx bs --ground`: sets things down on what is below them. Studio measures
//! how far that is, since only there a mesh has its shape.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::automation::op;
use crate::bytecode::edit::collect_settings_subtree_preorder;
use crate::bytecode::fill_rows;
use crate::bytecode::target::Target;
use crate::daemon::daemon_control_request;
use crate::project::package_links::instance_link_cframe;
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::tree::settings_children_by_parent;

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

/// What Studio measured counts for the files only where every part of a thing
/// stands in the same place in both.
fn check_places(store: &Path, moved: &[Value]) -> Result<()> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let (mut document, mut rows) = SettingsBytecode::read_by_rows(store)?;
    let children = settings_children_by_parent(&document);
    let parts_of = |one: &Value| {
        let thing = Target::path(one["p"].as_str().unwrap_or_default()).find(&document, store)?;
        let mut parts = Vec::new();
        collect_settings_subtree_preorder(&children, thing, &mut parts);
        parts.retain(|part| {
            rbx_reflection_class_is_a(database, &document.instances[*part].class_name, "BasePart")
        });
        Ok(parts)
    };
    let parts = (moved.iter().map(parts_of))
        .collect::<Result<Vec<_>>>()
        .context("Studio has a thing that the files do not; `rbx pl` takes it over")?;
    fill_rows(&mut document, rows.as_mut(), &parts.concat())?;
    // Parts of one name have no order, so each axis is compared by itself.
    let by_axis = |places: Vec<[f64; 3]>| {
        [0, 1, 2].map(|axis| {
            let mut along = places.iter().map(|place| place[axis]).collect::<Vec<_>>();
            along.sort_by(f64::total_cmp);
            along
        })
    };
    for (one, parts) in moved.iter().zip(parts) {
        let saved = parts.into_iter().map(|part| {
            let place = instance_link_cframe(&document.instances[part])?;
            Ok(place.map_or([0.; 3], |place| place.position))
        });
        let saved = by_axis(saved.collect::<Result<_>>()?);
        let studio = by_axis(
            serde_json::from_value(one["parts"].clone())
                .context("Studio's answer to --ground has no parts")?,
        );
        let is_same = saved.iter().zip(&studio).all(|(saved, studio)| {
            let mut pairs = saved.iter().zip(studio);
            saved.len() == studio.len() && pairs.all(|(one, other)| (one - other).abs() < 0.05)
        });
        ensure!(
            is_same,
            "{} has parts that stand elsewhere in the files than in Studio; push or pull that first, then set it down",
            one["p"].as_str().unwrap_or_default()
        );
    }
    Ok(())
}
