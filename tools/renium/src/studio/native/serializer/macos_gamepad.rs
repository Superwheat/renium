//! The gamepad, keys and mouse buttons of a Play client of headless Studio,
//! which plays them itself.

use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::super::gamepad::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, HeldControls,
    NativeInput,
};
use crate::studio::headless::{self, View};
use crate::system::LockRecover;

struct Client {
    view: View,
    slot: Option<String>,
    held: HeldControls,
    native_held: Vec<NativeInput>,
}

/// The clients that got input, by the id of their runtime.
static CLIENTS: Mutex<BTreeMap<String, Client>> = Mutex::new(BTreeMap::new());

fn with<T>(runtime: &str, act: impl FnOnce(&mut Client) -> T) -> Option<T> {
    CLIENTS.lock_recover().get_mut(runtime).map(act)
}

fn view_of(runtime: &str) -> Result<View> {
    with(runtime, |client| client.view.clone()).context("The Play client has no gamepad yet")
}

pub(crate) fn live_gamepad(_: u32, runtime: &str) -> Result<Option<String>> {
    Ok(with(runtime, |client| client.slot.clone()).flatten())
}

pub(crate) fn open_native_input(pid: u32, runtime: &str, _: &GamepadInitialState) -> Result<()> {
    let session = headless::of(pid).context("This Studio is not headless")?;
    let client = Client {
        view: session.view(pid, true)?,
        slot: None,
        held: HeldControls::default(),
        native_held: Vec::new(),
    };
    (CLIENTS.lock_recover())
        .entry(runtime.to_owned())
        .or_insert(client);
    Ok(())
}

pub(crate) fn connect_gamepad_session(
    pid: u32,
    runtime: &str,
    init: &GamepadInitialState,
) -> Result<GamepadSessionReady> {
    open_native_input(pid, runtime, init)?;
    if let Some(slot) = &init.existing_slot {
        with(runtime, |client| {
            client.slot = Some(slot.clone());
            init.held.iter().for_each(|held| client.held.note(*held));
        });
        return Ok(GamepadSessionReady::Connected(slot.clone()));
    }
    // It connects with its first event.
    view_of(runtime)?.play(&[json!({ "key": "Thumbstick1" })])?;
    Ok(GamepadSessionReady::NeedsSlotDetection)
}

pub(crate) fn set_gamepad_slot(_: u32, runtime: &str, slot: &str) -> Result<()> {
    with(runtime, |client| client.slot = Some(slot.to_owned()));
    Ok(())
}

pub(crate) fn set_gamepad_connected(_: u32, _: &str, _: bool) -> Result<()> {
    bail!("Headless Studio's gamepad stays connected until the test ends")
}

fn event(action: GamepadAction) -> Value {
    match action {
        GamepadAction::Button { name, pressed, .. } => {
            json!({ "key": name, "state": if pressed { "down" } else { "up" } })
        }
        GamepadAction::Stick { name, x, y, .. } => json!({ "key": name, "at": [x, y] }),
        GamepadAction::Trigger { name, value, .. } => json!({ "key": name, "at": [value] }),
        GamepadAction::Wait { ms } => json!({ "wait": ms as f64 / 1000.0 }),
    }
}

pub(crate) fn execute_gamepad_actions(
    _: u32,
    runtime: &str,
    actions: &[(usize, GamepadAction)],
) -> std::result::Result<GamepadStateReport, (usize, anyhow::Error)> {
    let first = actions.first().map_or(0, |(step, _)| *step);
    let events: Vec<Value> = actions.iter().map(|(_, action)| event(*action)).collect();
    let played = view_of(runtime).and_then(|view| view.play(&events));
    played.map_err(|error| (first, error))?;
    let report = with(runtime, |client| {
        for (_, action) in actions {
            client.held.note(*action);
        }
        client.held.report(client.slot.as_deref())
    });
    Ok(report.unwrap_or_default())
}

pub(crate) fn release_gamepad_inputs(_: u32, runtime: &str) -> Result<bool> {
    let held = with(runtime, |client| {
        let releases = std::mem::take(&mut client.held).releases();
        client
            .slot
            .as_ref()
            .map(|_| (client.view.clone(), releases))
    });
    let Some((view, releases)) = held.flatten() else {
        return Ok(false);
    };
    if !releases.is_empty() {
        view.play(&releases.into_iter().map(event).collect::<Vec<_>>())?;
    }
    Ok(true)
}

fn native_event(input: &NativeInput, down: bool) -> Value {
    let state = if down { "down" } else { "up" };
    match input.at {
        None => json!({ "key": input.name, "state": state }),
        Some((x, y)) => {
            let button = if input.name == "MouseButton2" {
                "right"
            } else {
                "left"
            };
            json!({ "mouse": button, "state": state, "at": [x, y] })
        }
    }
}

pub(crate) fn send_native_input(
    _: u32,
    runtime: &str,
    input: &NativeInput,
    down: bool,
) -> Result<bool> {
    let Ok(view) = view_of(runtime) else {
        return Ok(false);
    };
    let event = native_event(input, down);
    with(runtime, |client| {
        client.native_held.retain(|held| held.name != input.name);
        if down {
            client.native_held.push(input.clone());
        }
    });
    view.play(&[event])?;
    Ok(true)
}

pub(crate) fn release_native_inputs(runtime: &str) {
    let held = with(runtime, |client| {
        (client.view.clone(), std::mem::take(&mut client.native_held))
    });
    if let Some((view, held)) = held.filter(|(_, held)| !held.is_empty()) {
        let ups = held.iter().map(|input| native_event(input, false));
        let _ = view.play(&ups.collect::<Vec<_>>());
    }
}

pub(crate) fn prune_gamepad_sessions(active: &[String]) {
    (CLIENTS.lock_recover()).retain(|runtime, _| active.contains(runtime));
}

/// The gamepad goes with its test.
pub(crate) fn disconnect_gamepad_runtimes(runtimes: &[String]) {
    (CLIENTS.lock_recover()).retain(|runtime, _| !runtimes.contains(runtime));
}
