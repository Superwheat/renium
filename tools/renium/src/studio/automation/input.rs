use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
#[cfg(windows)]
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    MAX_KEY_HOLD_MS, VirtualInputFailure, add_screen, call_execute_luau, ensure_luau_ok_in_context,
    ensure_plugin_api_ok, frames, input_target, luau_request, merge_virtual_input_results,
    note_system_ui, pause, put_returned, read_screen, samples, send_virtual_input,
    virtual_wait_actions, wait_for_player_bridge, walk_target,
};
#[cfg(windows)]
use super::{client_viewport_size, input_delta, os_input_preferred, resolve_player_window};
use crate::cli::ScreenReadArgs;
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::studio::input as input_inject;
use crate::studio::native::serializer::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, NativeInput,
    VIRTUAL_DEVICE_ID, connect_gamepad_session, disconnect_gamepad_runtimes,
    execute_gamepad_actions, live_gamepad, open_native_input, prune_gamepad_sessions,
    release_gamepad_inputs, release_native_inputs, send_native_input, set_gamepad_connected,
    set_gamepad_slot,
};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InputRequest {
    player: Option<String>,
    actions: Vec<InputAction>,
    profile_seconds: Option<f64>,
    #[serde(default)]
    time_action: bool,
    #[serde(default)]
    no_settle: bool,
    #[serde(default)]
    read: Vec<String>,
    /// What is read every frame while the actions run.
    #[serde(default)]
    sample: Vec<String>,
    /// The Luau run that a list which ends in a hold makes before it lets go.
    result: Option<Value>,
    #[serde(rename = "bridgePorts")]
    _bridge_ports: Option<String>,
    #[serde(rename = "bridgeWaitSeconds")]
    _bridge_wait_seconds: Option<f64>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InputAction {
    action: InputActionKind,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    actionable: bool,
    #[serde(alias = "key_code")]
    key: Option<String>,
    #[serde(alias = "text_inputs")]
    text: Option<String>,
    #[serde(alias = "instance_path")]
    path: Option<String>,
    x: Option<i32>,
    y: Option<i32>,
    /// The width of the picture x and y were read off.
    of_width: Option<u32>,
    to_path: Option<String>,
    to_x: Option<i32>,
    to_y: Option<i32>,
    to_of_width: Option<u32>,
    #[serde(alias = "mouse_button")]
    button: Option<MouseButton>,
    #[serde(alias = "wait_time_ms", alias = "hold_ms")]
    ms: Option<u64>,
    stick: Option<String>,
    trigger: Option<String>,
    axis_x: Option<f32>,
    axis_y: Option<f32>,
    value: Option<f32>,
    finger: Option<u32>,
    /// How far from its target a finger goes, or from where it is.
    by_x: Option<i32>,
    by_y: Option<i32>,
}

impl InputAction {
    fn put_on_screen(&mut self, screen_width: f64) {
        for (width, point) in [
            (
                self.of_width.take(),
                vec![&mut self.x, &mut self.y, &mut self.by_x, &mut self.by_y],
            ),
            (
                self.to_of_width.take(),
                vec![&mut self.to_x, &mut self.to_y],
            ),
        ] {
            let Some(width) = width else { continue };
            let scale = screen_width / f64::from(width);
            for side in point.into_iter().flatten() {
                *side = (f64::from(*side) * scale).round() as i32;
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum InputActionKind {
    #[serde(alias = "keyDown")]
    KeyDown,
    #[serde(alias = "keyUp")]
    KeyUp,
    #[serde(alias = "keyPress")]
    KeyPress,
    #[serde(alias = "textInput")]
    Text,
    #[serde(alias = "moveTo")]
    Move,
    #[serde(alias = "mouseButtonDown")]
    MouseDown,
    #[serde(alias = "mouseButtonUp")]
    MouseUp,
    #[serde(alias = "mouseButtonClick")]
    Click,
    Drag,
    #[serde(alias = "scrollUp")]
    ScrollUp,
    #[serde(alias = "scrollDown")]
    ScrollDown,
    Wait,
    #[serde(alias = "waitFor")]
    WaitFor,
    Dismiss,
    Press,
    Stick,
    Trigger,
    Touch,
    TouchMove,
    TouchUp,
    Go,
    Look,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MouseButton {
    Left,
    Right,
}

/// The plugin command that answers or hides the Roblox prompt at a point
/// (the viewport center by default), or presses one Roblox button.
fn core_gui_command(action: &InputAction) -> Result<Value> {
    let press = matches!(action.action, InputActionKind::Press);
    let mut command = json!({ "type": if press { "press" } else { "dismiss" } });
    match (action.x, action.y) {
        (Some(x), Some(y)) => {
            command["x"] = json!(x);
            command["y"] = json!(y);
        }
        (None, None) if press && action.text.is_none() => {
            bail!("press needs a button label or x/y")
        }
        (None, None) => {}
        _ => bail!("x and y must be supplied together"),
    }
    if press && let Some(label) = action.text.as_deref() {
        command["label"] = json!(label);
    }
    Ok(command)
}

pub(super) fn is_world_path(path: &str) -> bool {
    path == "Workspace"
        || path == "game.Workspace"
        || path.starts_with("Workspace.")
        || path.starts_with("game.Workspace.")
}

/// The plugin's verified click on a path: when its turn in the batch comes,
/// the client resolves the path, refuses a target a player could not see or
/// reach, clicks it and checks that the click arrived.
pub(super) fn click_command(path: &str, right: bool, hold_ms: u64) -> Value {
    json!({
        "type": if right { "right-click" } else { "click" },
        "path": path,
        "button": if right { "right" } else { "left" },
        "holdMs": hold_ms.min(10_000),
    })
}

/// The verified click for a `click` on a path; one at coordinates stays pointer
/// input at a point.
fn verified_click_command(action: &InputAction) -> Option<Value> {
    let path = action.path.as_deref()?;
    let right = matches!(action.button, Some(MouseButton::Right));
    let verified =
        matches!(action.action, InputActionKind::Click) && action.x.is_none() && action.y.is_none();
    verified.then(|| {
        let mut command = click_command(path, right, action.ms.unwrap_or(30));
        if action.optional {
            command["optional"] = json!(true);
        }
        command
    })
}

fn key_commands(action: &InputAction) -> Result<Vec<Value>> {
    let key = input_inject::resolve_key(
        action
            .key
            .as_deref()
            .context("Keyboard actions require key")?,
    )?;
    let state = |down: bool| json!({ "type": "key", "key": key.name, "down": down });
    Ok(match action.action {
        InputActionKind::KeyDown => vec![state(true)],
        InputActionKind::KeyUp => vec![state(false)],
        _ => {
            let mut commands = vec![state(true)];
            commands.extend(virtual_wait_actions(action.ms.unwrap_or(60)));
            commands.push(state(false));
            commands
        }
    })
}

/// Where a pointer action goes, as the client reads it when the action's turn
/// comes: a path, a point or, with neither, where the pointer is.
fn pointer_target(path: Option<&str>, x: Option<i32>, y: Option<i32>) -> Result<Value> {
    Ok(match (path, x, y) {
        (Some(path), _, _) => json!({ "path": path }),
        (None, Some(x), Some(y)) => json!({ "x": x, "y": y }),
        (None, None, None) => json!({}),
        _ => bail!("x and y must be supplied together"),
    })
}

fn pointer_commands(action: &InputAction) -> Result<Vec<Value>> {
    let target = pointer_target(action.path.as_deref(), action.x, action.y)?;
    let right = matches!(action.button, Some(MouseButton::Right));
    let command = |kind: &str| {
        let mut command = target.clone();
        command["type"] = json!(kind);
        command
    };
    let mut moved = command("move");
    let pressed = |down: bool| {
        let mut command = command("button");
        command["button"] = json!(if right { "right" } else { "left" });
        command["down"] = json!(down);
        command
    };
    let scrolled = |delta: i32| {
        let mut command = command("scroll");
        command["delta"] = json!(delta);
        command
    };
    let wait = |ms: u64| json!({ "type": "wait", "ms": ms.min(10_000) });
    let presses = matches!(
        action.action,
        InputActionKind::MouseDown | InputActionKind::Click
    );
    if presses && !right {
        moved["hotbar"] = json!(true);
    }
    Ok(match action.action {
        InputActionKind::MouseDown if action.path.is_some() => vec![pressed(true)],
        InputActionKind::MouseDown => vec![moved, pressed(true)],
        InputActionKind::MouseUp => vec![moved, pressed(false)],
        InputActionKind::Click => vec![
            moved,
            wait(0),
            pressed(true),
            wait(action.ms.unwrap_or(30)),
            pressed(false),
            wait(0),
        ],
        InputActionKind::ScrollUp => vec![moved, scrolled(1)],
        InputActionKind::ScrollDown => vec![moved, scrolled(-1)],
        _ => vec![moved],
    })
}

const DEFAULT_DRAG_MS: u64 = 300;
const MAX_DRAG_MS: u64 = 10_000;

/// The plugin's drag: press at the start, a move every frame for `ms`, and
/// the release at the end.
fn drag_command(action: &InputAction) -> Result<Value> {
    let right = matches!(action.button, Some(MouseButton::Right));
    let ms = action.ms.unwrap_or(DEFAULT_DRAG_MS);
    if ms > MAX_DRAG_MS {
        bail!("drag takes up to 10 s; hold the button with down, wait and up for longer");
    }
    let mut command = pointer_target(action.path.as_deref(), action.x, action.y)?;
    let end = pointer_target(action.to_path.as_deref(), action.to_x, action.to_y)?;
    for (key, end_key) in [("path", "toPath"), ("x", "toX"), ("y", "toY")] {
        if let Some(value) = end.get(key) {
            command[end_key] = value.clone();
        }
    }
    command["type"] = json!("drag");
    command["ms"] = json!(ms);
    command["button"] = json!(if right { "right" } else { "left" });
    Ok(command)
}

/// A finger that goes down, starts on its way to a place or is lifted. The
/// actions after a move run while it is on its way.
fn touch_command(action: &InputAction) -> Result<Value> {
    let ms = action.ms.unwrap_or(DEFAULT_DRAG_MS);
    if ms > MAX_DRAG_MS {
        bail!("touch-move takes up to 10 s; write a second one for the rest of the way");
    }
    let mut command = pointer_target(action.path.as_deref(), action.x, action.y)?;
    if let (Some(x), Some(y)) = (action.by_x, action.by_y) {
        command["byX"] = json!(x);
        command["byY"] = json!(y);
    }
    command["finger"] = json!(action.finger.context("Touch actions require finger")?);
    if matches!(action.action, InputActionKind::TouchMove) {
        command["type"] = json!("touch-move");
        command["ms"] = json!(ms);
    } else {
        command["type"] = json!("touch");
        command["down"] = json!(matches!(action.action, InputActionKind::Touch));
    }
    Ok(command)
}

/// How long a walk may take that names no time of its own.
const DEFAULT_WALK_MS: u64 = 60_000;
const MAX_WALK_MS: u64 = 300_000;

/// The player's way to a target, or its view turned to one.
fn body_command(action: &InputAction) -> Result<Value> {
    let path = action.path.as_deref().filter(|path| !path.is_empty());
    let target = walk_target(path.context("go and look need a PATH or X,Y,Z")?);
    if matches!(action.action, InputActionKind::Look) {
        return Ok(match target.is_array() {
            true => json!({ "type": "look", "at": target }),
            false => json!({ "type": "look", "path": target }),
        });
    }
    let ms = action.ms.unwrap_or(DEFAULT_WALK_MS);
    if ms > MAX_WALK_MS {
        bail!("go takes up to 300 s here; `rbx go -t SECONDS` walks for longer");
    }
    let walk = json!({
        "targets": [target],
        "timeout": ms as f64 / 1000.,
        "speedMultiplier": 1,
    });
    Ok(json!({ "type": "go", "ms": ms, "walk": walk }))
}

/// The plugin commands of one action. A click on a path, and the click that
/// focuses a key or text action's path, is the plugin's verified click.
fn action_commands(action: &InputAction) -> Result<Vec<Value>> {
    if let Some(click) = verified_click_command(action) {
        return Ok(vec![click]);
    }
    Ok(match action.action {
        InputActionKind::KeyDown
        | InputActionKind::KeyUp
        | InputActionKind::KeyPress
        | InputActionKind::Text => {
            let mut commands = Vec::new();
            if let Some(path) = action.path.as_deref() {
                commands.push(click_command(path, false, 30));
            }
            if matches!(action.action, InputActionKind::Text) {
                commands.push(json!({
                    "type": "text",
                    "text": action.text.as_deref().context("text action requires text")?,
                }));
                commands.push(json!({ "type": "wait", "ms": 0 }));
            } else {
                commands.extend(key_commands(action)?);
            }
            commands
        }
        InputActionKind::Move
        | InputActionKind::MouseDown
        | InputActionKind::MouseUp
        | InputActionKind::Click
        | InputActionKind::ScrollUp
        | InputActionKind::ScrollDown => pointer_commands(action)?,
        InputActionKind::Drag => vec![drag_command(action)?],
        InputActionKind::Wait => match action.ms.unwrap_or(0) {
            0 => vec![json!({ "type": "wait", "ms": 0 })],
            ms => virtual_wait_actions(ms),
        },
        InputActionKind::WaitFor => {
            let path = action
                .path
                .as_deref()
                .filter(|path| !path.is_empty())
                .context("wait-for action requires a GUI path")?;
            vec![json!({
                "type": "wait-for",
                "path": path,
                "actionable": action.actionable,
                "ms": action.ms.unwrap_or(5_000).min(60_000),
            })]
        }
        InputActionKind::Dismiss | InputActionKind::Press => vec![core_gui_command(action)?],
        InputActionKind::Touch | InputActionKind::TouchMove | InputActionKind::TouchUp => {
            vec![touch_command(action)?]
        }
        InputActionKind::Go | InputActionKind::Look => vec![body_command(action)?],
        InputActionKind::Stick | InputActionKind::Trigger => {
            bail!("Gamepad axis actions must run on the virtual gamepad path");
        }
    })
}

/// The plugin commands for a request, in the order of its actions. Each
/// carries its action's `step`, counted from one, which a failure names.
fn virtual_input_commands(
    actions: &[InputAction],
    step_offset: usize,
    allow_strict: bool,
) -> Result<Vec<Value>> {
    let mut commands = Vec::new();
    for (index, action) in actions.iter().enumerate() {
        for mut command in action_commands(action)? {
            command["step"] = json!(step_offset + index + 1);
            commands.push(command);
        }
    }
    // Clicks and waits alone keep the strict check of each button's events.
    // Beside other actions a button that answers its press another way (a
    // prompt, a panel that replaces it) is counted as unconfirmed instead.
    let strict = allow_strict
        && actions.iter().all(|action| {
            matches!(
                action.action,
                InputActionKind::Click | InputActionKind::Wait | InputActionKind::WaitFor
            )
        });
    if !strict {
        for command in &mut commands {
            if command["type"] == "click" {
                command["lenient"] = json!(true);
            }
        }
    }
    Ok(commands)
}

/// The commands for a plugin's panel, whose `width` is asked for where a point
/// was read off a picture of it.
pub(super) fn panel_commands(
    actions: &[Value],
    width: impl FnOnce() -> Result<f64>,
) -> Result<Vec<Value>> {
    const TAKEN: [&str; 10] = [
        "click",
        "right-click",
        "move",
        "button",
        "scroll",
        "drag",
        "key",
        "text",
        "wait",
        "wait-for",
    ];
    let mut actions: Vec<InputAction> = serde_json::from_value(json!(actions))?;
    let off_a_picture = |action: &InputAction| action.of_width.or(action.to_of_width).is_some();
    if actions.iter().any(off_a_picture) {
        let width = width()?;
        actions
            .iter_mut()
            .for_each(|action| action.put_on_screen(width));
    }
    let commands = virtual_input_commands(&actions, 0, false)?;
    for command in &commands {
        let kind = command["type"].as_str().unwrap_or_default();
        anyhow::ensure!(
            TAKEN.contains(&kind),
            "The panels of plugins take mouse and keyboard, not `{kind}`"
        );
    }
    Ok(commands)
}

fn action_label(action: &InputAction) -> String {
    let name = match action.action {
        InputActionKind::Click => "click",
        InputActionKind::Drag => "drag",
        InputActionKind::Move => "move",
        InputActionKind::MouseDown => "down",
        InputActionKind::MouseUp => "up",
        InputActionKind::Text => "text",
        InputActionKind::KeyDown => "kd",
        InputActionKind::KeyUp => "ku",
        InputActionKind::Wait => "wait",
        InputActionKind::WaitFor => "wait-for",
        InputActionKind::Stick => "stick",
        InputActionKind::Trigger => "trigger",
        InputActionKind::Dismiss => "dismiss",
        InputActionKind::Press => "press",
        InputActionKind::Touch => "touch",
        InputActionKind::TouchMove => "touch-move",
        InputActionKind::TouchUp => "touch-up",
        InputActionKind::Go => "go",
        InputActionKind::Look => "look",
        _ => "key",
    };
    let target = action
        .path
        .as_deref()
        .or(action.key.as_deref())
        .or(action.stick.as_deref())
        .or(action.trigger.as_deref())
        .unwrap_or_default();
    let label = if target.is_empty() {
        name.to_string()
    } else {
        format!("{name} {target}")
    };
    match action.to_path.as_deref() {
        Some(end) => format!("{label} to {end}"),
        None => label,
    }
}

fn action_range(first: usize, last: usize) -> String {
    if first == last {
        format!("action {first}")
    } else {
        format!("actions {first}-{last}")
    }
}

/// A refused click's message for a request of several actions: which action
/// stopped the list, which ones ran before it and which did not run.
fn stopped_chain_message(message: &str, step: usize, actions: &[InputAction]) -> String {
    let total = actions.len();
    let progress = match step {
        1 => "nothing ran".to_string(),
        _ if step == total => format!("{} ran", action_range(1, step - 1)),
        _ => format!(
            "{} ran, {} did not",
            action_range(1, step - 1),
            action_range(step + 1, total)
        ),
    };
    format!(
        "Action {step} of {total} ({}) failed; {progress}: {message}",
        action_label(&actions[step - 1])
    )
}

/// Names the action a client refused in a list of several; any other error,
/// and the refusal of a single action, passes through unchanged.
fn stopped_chain_error(error: anyhow::Error, actions: &[InputAction]) -> anyhow::Error {
    if let Some(failure) = error.downcast_ref::<VirtualInputFailure>()
        && let Some(step) = failure.step
        && actions.len() > 1
        && (1..=actions.len()).contains(&step)
    {
        return anyhow!(stopped_chain_message(&failure.message, step, actions));
    }
    error
}

#[cfg(windows)]
fn action_position(
    action: &InputAction,
    bridge: &BridgeServer,
    player: Option<&str>,
    previous: Option<(i32, i32)>,
) -> Result<(i32, i32)> {
    if let Some(path) = action.path.as_deref() {
        let result = input_target(bridge, player, json!({ "path": path, "scroll": true }))?;
        if result["onScreen"] == false {
            let refusal = result["refusal"].as_str();
            bail!(
                "{}",
                refusal.unwrap_or("The input target is outside the client's viewport")
            );
        }
        let x = result
            .get("x")
            .and_then(Value::as_f64)
            .context("Input target returned no x coordinate")?;
        let y = result
            .get("y")
            .and_then(Value::as_f64)
            .context("Input target returned no y coordinate")?;
        return Ok((x.round() as i32, y.round() as i32));
    }
    match (action.x, action.y) {
        (Some(x), Some(y)) => Ok((x, y)),
        (None, None) => {
            previous.context("This input action needs x/y, path, or an earlier position")
        }
        _ => bail!("x and y must be supplied together"),
    }
}

fn is_gamepad_action(action: &InputAction) -> bool {
    match action.action {
        InputActionKind::Stick | InputActionKind::Trigger => true,
        InputActionKind::KeyDown | InputActionKind::KeyUp | InputActionKind::KeyPress => action
            .key
            .as_deref()
            .and_then(input_inject::resolve_gamepad_button)
            .is_some(),
        _ => false,
    }
}

fn resolve_gamepad_action(action: &InputAction) -> Result<input_inject::GamepadButtonSpec> {
    match action.action {
        InputActionKind::KeyDown | InputActionKind::KeyUp | InputActionKind::KeyPress => action
            .key
            .as_deref()
            .and_then(input_inject::resolve_gamepad_button)
            .context("Gamepad action requires a gamepad button key"),
        InputActionKind::Stick => {
            let stick = input_inject::resolve_gamepad_stick(
                action
                    .stick
                    .as_deref()
                    .context("stick action requires stick (L or R)")?,
            )?;
            let x = action.axis_x.context("stick action requires axisX")?;
            let y = action.axis_y.context("stick action requires axisY")?;
            if !x.is_finite()
                || !y.is_finite()
                || !(-1.0..=1.0).contains(&x)
                || !(-1.0..=1.0).contains(&y)
            {
                bail!("stick coordinates must be finite numbers in -1..=1");
            }
            Ok(stick)
        }
        InputActionKind::Trigger => {
            let trigger = input_inject::resolve_gamepad_trigger(
                action
                    .trigger
                    .as_deref()
                    .context("trigger action requires trigger (L2 or R2)")?,
            )?;
            let value = action.value.context("trigger action requires value")?;
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                bail!("trigger value must be a finite number in 0..=1");
            }
            Ok(trigger)
        }
        _ => bail!("Not a gamepad action"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParsedGamepadStep {
    ButtonDown(&'static str, i32),
    ButtonUp(&'static str, i32),
    ButtonPress(&'static str, i32, u64),
    Stick(&'static str, i32, f32, f32),
    Trigger(&'static str, i32, f32),
}

fn parse_gamepad_step(action: &InputAction) -> Result<ParsedGamepadStep> {
    let spec = resolve_gamepad_action(action)?;
    match action.action {
        InputActionKind::KeyDown => Ok(ParsedGamepadStep::ButtonDown(spec.name, spec.key_code)),
        InputActionKind::KeyUp => Ok(ParsedGamepadStep::ButtonUp(spec.name, spec.key_code)),
        InputActionKind::KeyPress => Ok(ParsedGamepadStep::ButtonPress(
            spec.name,
            spec.key_code,
            action.ms.unwrap_or(PRESS_MS).min(MAX_KEY_HOLD_MS),
        )),
        InputActionKind::Stick => Ok(ParsedGamepadStep::Stick(
            spec.name,
            spec.key_code,
            action.axis_x.context("stick action requires axisX")?,
            action.axis_y.context("stick action requires axisY")?,
        )),
        InputActionKind::Trigger => Ok(ParsedGamepadStep::Trigger(
            spec.name,
            spec.key_code,
            action.value.context("trigger action requires value")?,
        )),
        _ => bail!("Not a gamepad action"),
    }
}

static GAMEPAD_NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);
static GAMEPAD_CONNECT: Mutex<()> = Mutex::new(());

fn next_gamepad_nonce() -> String {
    let seq = GAMEPAD_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("__ReniumGamepadNonce_{}_{seq}", std::process::id())
}

fn gamepad_slot_attribute() -> String {
    format!("__ReniumGamepadSlot_{VIRTUAL_DEVICE_ID}")
}

fn gamepad_init_luau(nonce: &str, slot_attr: &str) -> String {
    format!(
        "local vim = game:GetService('VirtualInputManager') \
         local p = game:GetService('Players').LocalPlayer \
         if not p and not game:GetService('RunService'):IsEdit() then return nil end \
         local old = vim:FindFirstChild('{nonce}') if old then old:Destroy() end \
         local marker = Instance.new('Folder') marker.Name = '{nonce}' marker.Archivable = false marker.Parent = vim \
         local uis = game:GetService('UserInputService') \
         local before = {{}} local beforeSet = {{}} \
         for _, pad in ipairs(uis:GetConnectedGamepads()) do \
           table.insert(before, pad.Name) beforeSet[pad.Name] = true \
         end \
         local saved = vim:GetAttribute('{slot_attr}') \
         local slot = if type(saved) == 'string' and beforeSet[saved] then saved else nil \
         local buttons, sticks, triggers = {{}}, {{}}, {{}} \
         if slot then \
           local pad = Enum.UserInputType[slot] \
           if pad then \
             for _, obj in ipairs(uis:GetGamepadState(pad)) do \
               local n = obj.KeyCode.Name \
               if n == 'Thumbstick1' or n == 'Thumbstick2' then \
                 if obj.Position.X ~= 0 or obj.Position.Y ~= 0 then \
                   sticks[n] = {{ obj.Position.X, obj.Position.Y }} \
                 end \
               elseif (n == 'ButtonL2' or n == 'ButtonR2') and obj.Position.Z ~= 0 then \
                 triggers[n] = obj.Position.Z \
               elseif uis:IsGamepadButtonDown(pad, obj.KeyCode) then \
                 table.insert(buttons, n) \
               end \
             end \
           end \
         end \
         return {{ player = p and p.Name or '', place = game.Name, connectedBefore = before, savedSlot = slot, buttons = buttons, sticks = sticks, triggers = triggers }}"
    )
}

struct GamepadInitSnapshot {
    initial: GamepadInitialState,
    connected_before: Vec<String>,
}

fn parse_gamepad_initial_state(value: &Value, nonce: String) -> Result<GamepadInitSnapshot> {
    let player_name = value["player"]
        .as_str()
        .context("Play client has no LocalPlayer yet; retry once the client has loaded")?
        .to_string();
    let place_name = value["place"].as_str().unwrap_or_default().to_owned();
    let connected_before = value
        .get("connectedBefore")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let existing_slot = value
        .get("savedSlot")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let held = existing_slot
        .as_ref()
        .map(|_| parse_saved_gamepad_controls(value))
        .unwrap_or_default();
    Ok(GamepadInitSnapshot {
        initial: GamepadInitialState {
            player_name,
            place_name,
            nonce,
            existing_slot,
            held,
        },
        connected_before,
    })
}

fn parse_saved_gamepad_controls(value: &Value) -> Vec<GamepadAction> {
    let mut held = Vec::new();
    if let Some(buttons) = value.get("buttons").and_then(Value::as_array) {
        for item in buttons {
            if let Some(spec) = item.as_str().and_then(input_inject::resolve_gamepad_button) {
                held.push(GamepadAction::Button {
                    name: spec.name,
                    key_code: spec.key_code,
                    pressed: true,
                });
            }
        }
    }
    if let Some(map) = value.get("sticks").and_then(Value::as_object) {
        for (name, coords) in map {
            if let Ok(spec) = input_inject::resolve_gamepad_stick(name)
                && let Some(values) = coords.as_array()
                && values.len() >= 2
                && let (Some(x), Some(y)) = (values[0].as_f64(), values[1].as_f64())
            {
                held.push(GamepadAction::Stick {
                    name: spec.name,
                    key_code: spec.key_code,
                    x: x as f32,
                    y: y as f32,
                });
            }
        }
    }
    if let Some(map) = value.get("triggers").and_then(Value::as_object) {
        for (name, amount) in map {
            if let Ok(spec) = input_inject::resolve_gamepad_trigger(name)
                && let Some(val) = amount.as_f64()
            {
                held.push(GamepadAction::Trigger {
                    name: spec.name,
                    key_code: spec.key_code,
                    value: val as f32,
                });
            }
        }
    }
    held
}

/// A game whose gamepad is asked for: a Play client's, or that of an Edit window.
#[derive(Clone, Copy)]
struct GamepadGame<'a> {
    bridge: &'a BridgeServer,
    target: BridgeTarget,
    player: Option<&'a str>,
    pid: u32,
    runtime_id: &'a str,
}

impl GamepadGame<'_> {
    fn run(&self, code: &str, name: &str) -> Result<Value> {
        let request = luau_request(code, name, self.target, 10.0)?;
        let answer = self.bridge.call_for_runtime_with_timeout(
            "executeLuau",
            request,
            self.target,
            self.runtime_id,
            Some(Duration::from_secs(15)),
        )?;
        ensure_luau_ok_in_context(&answer, self.player, None)?;
        Ok(answer["results"][0].clone())
    }

    fn mark(&self, nonce: &str) -> Result<GamepadInitSnapshot> {
        let code = gamepad_init_luau(nonce, &gamepad_slot_attribute());
        let found = self.run(&code, "ReniumGamepadInit")?;
        parse_gamepad_initial_state(&found, nonce.to_string())
    }

    fn unmark(&self, nonce: &str) {
        let code = format!(
            "local m = game:GetService('VirtualInputManager'):FindFirstChild('{nonce}') \
             if m then m:Destroy() end"
        );
        let _ = self.run(&code, "ReniumGamepadNonceCleanup");
    }

    /// What the Edit window of this test connected for its console.
    fn of_console(&self) -> Option<String> {
        let info = self
            .bridge
            .cached_bridge_info_for_runtime(self.target, self.runtime_id);
        console_gamepad(self.bridge, &info.ok()?.launch_edit_runtime_id)
    }
}

const GAMEPAD_SLOT_WAIT_SECONDS: f64 = 1.0;

fn detect_connected_gamepad_slot(
    game: &GamepadGame<'_>,
    nonce: &str,
    connected_before: &[String],
) -> Result<Option<String>> {
    let slot_attr = gamepad_slot_attribute();
    let before_entries: String = connected_before
        .iter()
        .filter(|name| name.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .map(|name| format!("['{name}']=true"))
        .collect::<Vec<_>>()
        .join(",");
    let code = format!(
        "local vim = game:GetService('VirtualInputManager') \
         local m = vim:FindFirstChild('{nonce}') if m then m:Destroy() end \
         local uis = game:GetService('UserInputService') \
         local rs = game:GetService('RunService') \
         local before = {{ {before_entries} }} \
         local deadline = os.clock() + {GAMEPAD_SLOT_WAIT_SECONDS} \
         local found = nil \
         repeat \
           for _, pad in ipairs(uis:GetConnectedGamepads()) do \
             if not before[pad.Name] then found = pad.Name break end \
           end \
           if found then break end \
           rs.Heartbeat:Wait() \
         until os.clock() >= deadline \
         if found then vim:SetAttribute('{slot_attr}', found) end \
         return found"
    );
    let found = game.run(&code, "ReniumGamepadSlot")?;
    Ok(found.as_str().map(str::to_string))
}

fn wait_connected_gamepads_after_disconnect(
    game: &GamepadGame<'_>,
    before: &[String],
) -> Result<Vec<String>> {
    let expected_count = before.len();
    let code = format!(
        "local uis = game:GetService('UserInputService') \
         local rs = game:GetService('RunService') \
         local deadline = os.clock() + {GAMEPAD_SLOT_WAIT_SECONDS} \
         local list = {{}} \
         repeat \
           list = {{}} \
           for _, pad in ipairs(uis:GetConnectedGamepads()) do \
             table.insert(list, pad.Name) \
           end \
           if #list < {expected_count} then break end \
           rs.Heartbeat:Wait() \
         until os.clock() >= deadline \
         return list"
    );
    let connected = game.run(&code, "ReniumGamepadDisconnectWait")?;
    Ok(connected
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect())
}

fn ensure_gamepad_ready(game: &GamepadGame<'_>) -> Result<String> {
    let _connecting = GAMEPAD_CONNECT
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (pid, runtime_id) = (game.pid, game.runtime_id);
    if let Some(slot) = live_gamepad(pid, runtime_id)? {
        return Ok(slot);
    }
    let nonce = next_gamepad_nonce();
    let mut snapshot = game.mark(&nonce)?;
    let before = &snapshot.connected_before;
    if snapshot.initial.existing_slot.is_none() && !before.is_empty() {
        snapshot.initial.existing_slot = game.of_console().filter(|slot| before.contains(slot));
    }
    match connect_gamepad_session(pid, runtime_id, &snapshot.initial) {
        Ok(GamepadSessionReady::Connected(slot)) => {
            game.unmark(&nonce);
            Ok(slot)
        }
        Ok(GamepadSessionReady::NeedsSlotDetection) => {
            let slot = match detect_connected_gamepad_slot(game, &nonce, before)? {
                Some(slot) => slot,
                None if !before.is_empty() => {
                    // Device id was already connected from a prior Play session that stopped
                    // outside `rbx play -x`; cycle it once so the slot is uniquely identified.
                    set_gamepad_connected(pid, runtime_id, false)?;
                    let after_disconnect = wait_connected_gamepads_after_disconnect(game, before)?;
                    set_gamepad_connected(pid, runtime_id, true)?;
                    detect_connected_gamepad_slot(game, &nonce, &after_disconnect)?.context(
                        "Virtual gamepad reconnected but no free gamepad slot appeared on the Play client",
                    )?
                }
                None => bail!(
                    "Virtual gamepad connected but no free gamepad slot appeared on the Play client"
                ),
            };
            set_gamepad_slot(pid, runtime_id, &slot)?;
            Ok(slot)
        }
        Err(error) => {
            game.unmark(&nonce);
            Err(error)
        }
    }
}

/// Studio keeps its gamepads for all its games: what the Edit window connects
/// is there from the first line of a test.
pub(super) fn connect_gamepad(
    bridge: &BridgeServer,
    target: BridgeTarget,
    runtime_id: &str,
) -> Result<()> {
    let game = GamepadGame {
        bridge,
        target,
        player: None,
        pid: bridge.studio_pid_for_runtime(target, runtime_id)?,
        runtime_id,
    };
    ensure_gamepad_ready(&game).map(drop)
}

/// The gamepad that the Edit window connected for its console.
pub(super) fn console_gamepad(bridge: &BridgeServer, edit: &str) -> Option<String> {
    let pid = bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, edit)
        .ok()?;
    live_gamepad(pid, edit).ok()?
}

/// Takes the gamepads of a test's clients away as it ends, but for that of a
/// console which the Edit window goes on simulating.
pub(super) fn end_gamepads(bridge: &BridgeServer, edit: &str, clients: &[String]) {
    if clients.is_empty() || console_gamepad(bridge, edit).is_none() {
        return disconnect_gamepad_runtimes(clients);
    }
    for client in clients {
        if let Ok(pid) = bridge.studio_pid_for_runtime(BridgeTarget::Client, client) {
            let _ = release_gamepad_inputs(pid, client);
        }
    }
}

fn play_client(bridge: &BridgeServer, player: Option<&str>) -> Result<(u32, String)> {
    let active_runtimes: Vec<String> = bridge
        .list_bridge_clients()
        .into_iter()
        .filter_map(|client| {
            client
                .get("runtimeId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    prune_gamepad_sessions(&active_runtimes);
    let pin = bridge.runtime_pin_for_selector(BridgeTarget::Client, player)?;
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Client, player)?;
    Ok((pid, pin.runtime_id))
}

/// Plays the key or mouse button that the client's plugin cannot send. The
/// first one of a client opens its session, which takes a while: `only_open`
/// stops there and returns false.
pub(super) fn play_natively(
    bridge: &BridgeServer,
    player: Option<&str>,
    native: &Value,
    only_open: bool,
) -> Result<bool> {
    let number = |key: &str| native[key].as_f64().map(|value| value as i32);
    let input = NativeInput {
        code: number("code").context("the Play client named no key or button")?,
        name: native["name"].as_str().unwrap_or_default().to_owned(),
        at: number("x").zip(number("y")),
    };
    let down = native["down"] == true;
    let (pid, runtime_id) = play_client(bridge, player)?;
    if send_native_input(pid, &runtime_id, &input, down)? {
        return Ok(true);
    }
    let _connecting = GAMEPAD_CONNECT
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let game = GamepadGame {
        bridge,
        target: BridgeTarget::Client,
        player,
        pid,
        runtime_id: &runtime_id,
    };
    let nonce = next_gamepad_nonce();
    let opened = (game.mark(&nonce))
        .and_then(|snapshot| open_native_input(pid, &runtime_id, &snapshot.initial));
    game.unmark(&nonce);
    opened?;
    if only_open {
        return Ok(false);
    }
    anyhow::ensure!(
        send_native_input(pid, &runtime_id, &input, down)?,
        "the Play client closed"
    );
    Ok(true)
}

/// Lets go of what `play_natively` holds in the client. It makes no bridge
/// call, so it works for a request that was cancelled too.
pub(super) fn release_natively(bridge: &BridgeServer, player: Option<&str>) {
    if let Ok(pin) = bridge.runtime_pin_for_selector(BridgeTarget::Client, player) {
        release_native_inputs(&pin.runtime_id);
    }
}

#[derive(Clone, Copy)]
enum ExpectedGamepadInput {
    Button(bool),
    Stick(f32, f32),
    Trigger(f32),
}

fn build_gamepad_observe_luau(slot: &str, batch: &[(usize, GamepadAction)]) -> Option<String> {
    let mut expected: BTreeMap<&'static str, ExpectedGamepadInput> = BTreeMap::new();
    for &(_, action) in batch {
        match action {
            GamepadAction::Button { name, pressed, .. } => {
                expected.insert(name, ExpectedGamepadInput::Button(pressed));
            }
            GamepadAction::Stick { name, x, y, .. } => {
                expected.insert(name, ExpectedGamepadInput::Stick(x, y));
            }
            GamepadAction::Trigger { name, value, .. } => {
                expected.insert(name, ExpectedGamepadInput::Trigger(value));
            }
            GamepadAction::Wait { .. } => {}
        }
    }
    if expected.is_empty() {
        return None;
    }
    let mut checks = Vec::with_capacity(expected.len());
    for (name, target) in expected {
        let entry = match target {
            ExpectedGamepadInput::Button(pressed) => {
                format!("{{ k = '{name}', t = 'b', v = {pressed} }}")
            }
            ExpectedGamepadInput::Stick(x, y) => {
                format!("{{ k = '{name}', t = 's', x = {x:?}, y = {y:?} }}")
            }
            ExpectedGamepadInput::Trigger(value) => {
                format!("{{ k = '{name}', t = 't', z = {value:?} }}")
            }
        };
        checks.push(entry);
    }
    Some(format!(
        "local uis = game:GetService('UserInputService') \
         local rs = game:GetService('RunService') \
         local pad = Enum.UserInputType['{slot}'] \
         local checks = {{ {} }} \
         local deadline = os.clock() + 0.5 \
         local observed = {{}} \
         repeat \
           rs.Heartbeat:Wait() \
           local stateMap = {{}} \
           for _, obj in ipairs(uis:GetGamepadState(pad)) do stateMap[obj.KeyCode.Name] = obj.Position end \
           local allOk = true \
           for _, c in ipairs(checks) do \
             local ok = false \
             if c.t == 'b' then \
               ok = uis:IsGamepadButtonDown(pad, Enum.KeyCode[c.k]) == c.v and uis:GetLastInputType() == pad \
             elseif c.t == 's' then \
               local p = stateMap[c.k] \
               ok = p ~= nil and math.abs(p.X - c.x) <= 0.002 and math.abs(p.Y - c.y) <= 0.002 \
             else \
               local p = stateMap[c.k] \
               ok = p ~= nil and math.abs(p.Z - c.z) <= 0.002 \
             end \
             observed[c.k] = ok \
             if not ok then allOk = false end \
           end \
           if allOk then break end \
         until os.clock() >= deadline \
         return observed",
        checks.join(", ")
    ))
}

fn observe_gamepad_batch(
    bridge: &BridgeServer,
    player: Option<&str>,
    slot: &str,
    batch: &[(usize, GamepadAction)],
    observed: &mut serde_json::Map<String, Value>,
) -> Result<()> {
    let Some(code) = build_gamepad_observe_luau(slot, batch) else {
        return Ok(());
    };
    let response = call_execute_luau(
        bridge,
        BridgeTarget::Client,
        player,
        &code,
        "ReniumGamepadObserve",
        10.0,
        5.0,
    )?;
    ensure_luau_ok_in_context(&response, player, None)?;
    if let Some(map) = response
        .get("results")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_object)
    {
        for (key, value) in map {
            observed.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn merge_segment_result(previous: Option<Value>, next: Value) -> Value {
    let Some(prev) = previous else {
        return next;
    };
    let prev_window = prev.get("window").cloned();
    let prev_held_keys = prev.get("heldKeys").cloned();
    let prev_held_buttons = prev.get("heldButtons").cloned();
    let mut merged = merge_virtual_input_results(prev, next);
    if merged.get("window").is_none_or(Value::is_null)
        && let Some(window) = prev_window.filter(|value| !value.is_null())
    {
        merged["window"] = window;
    }
    if merged.get("heldKeys").is_none_or(Value::is_null)
        && let Some(keys) = prev_held_keys.filter(|value| !value.is_null())
    {
        merged["heldKeys"] = keys;
    }
    if merged.get("heldButtons").is_none_or(Value::is_null)
        && let Some(buttons) = prev_held_buttons.filter(|value| !value.is_null())
    {
        merged["heldButtons"] = buttons;
    }
    merged
}

fn apply_gamepad_state(
    result: &mut Value,
    slot: &str,
    state: &GamepadStateReport,
    observed: &serde_json::Map<String, Value>,
) {
    let reported_slot = if state.slot.is_empty() {
        slot
    } else {
        state.slot.as_str()
    };
    if !reported_slot.is_empty() {
        result["gamepad"] = json!(reported_slot);
    }
    if !observed.is_empty() {
        result["gamepadObserved"] = Value::Object(observed.clone());
    }
    if !state.held_buttons.is_empty() {
        result["heldGamepadButtons"] = json!(state.held_buttons);
    }
    if !state.sticks.is_empty() {
        let sticks: BTreeMap<_, _> = state
            .sticks
            .iter()
            .map(|(name, &[x, y])| (name, [reported_axis(x), reported_axis(y)]))
            .collect();
        result["gamepadSticks"] = json!(sticks);
    }
    if !state.triggers.is_empty() {
        let triggers: BTreeMap<_, _> = state
            .triggers
            .iter()
            .map(|(name, &value)| (name, reported_axis(value)))
            .collect();
        result["gamepadTriggers"] = json!(triggers);
    }
}

fn reported_axis(value: f32) -> f64 {
    (f64::from(value) * 1000.0).round() / 1000.0
}

fn client_has_held_virtual_gamepad(bridge: &BridgeServer, player: Option<&str>) -> bool {
    let slot_attr = gamepad_slot_attribute();
    let code = format!(
        "local vim = game:GetService('VirtualInputManager') \
         local slot = vim:GetAttribute('{slot_attr}') \
         if type(slot) ~= 'string' then return false end \
         local pad = Enum.UserInputType[slot] \
         if not pad then return false end \
         local uis = game:GetService('UserInputService') \
         if not uis:GetGamepadConnected(pad) then return false end \
         for _, obj in ipairs(uis:GetGamepadState(pad)) do \
           local n = obj.KeyCode.Name \
           if n == 'Thumbstick1' or n == 'Thumbstick2' then \
             if obj.Position.X ~= 0 or obj.Position.Y ~= 0 then return true end \
           elseif (n == 'ButtonL2' or n == 'ButtonR2') and obj.Position.Z ~= 0 then \
             return true \
           elseif uis:IsGamepadButtonDown(pad, obj.KeyCode) then \
             return true \
           end \
         end \
         return false"
    );
    let Ok(response) = call_execute_luau(
        bridge,
        BridgeTarget::Client,
        player,
        &code,
        "ReniumGamepadHeldCheck",
        5.0,
        2.0,
    ) else {
        return false;
    };
    response
        .get("results")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_bool)
        == Some(true)
}

fn release_all_held_on_failure(bridge: &BridgeServer, player: Option<&str>, release_virtual: bool) {
    if release_virtual {
        let _ = send_virtual_input(bridge, player, vec![json!({ "type": "release" })]);
    }
    let Ok(pin) = bridge.runtime_pin_for_selector(BridgeTarget::Client, player) else {
        return;
    };
    let Ok(pid) = bridge.studio_pid_for_selector(BridgeTarget::Client, player) else {
        return;
    };
    if release_gamepad_inputs(pid, &pin.runtime_id).unwrap_or(false) {
        return;
    }
    let game = GamepadGame {
        bridge,
        target: BridgeTarget::Client,
        player,
        pid,
        runtime_id: &pin.runtime_id,
    };
    if client_has_held_virtual_gamepad(bridge, player) && ensure_gamepad_ready(&game).is_ok() {
        let _ = release_gamepad_inputs(pid, &pin.runtime_id);
    }
}

fn flush_non_gamepad_actions(
    actions: Vec<InputAction>,
    step_offset: usize,
    ctx: &GamepadRunContext<'_>,
    measure: bool,
    sent: &mut bool,
) -> Result<Value> {
    let bridge = ctx.bridge;
    let sub = InputRequest {
        player: ctx.player.map(str::to_string),
        actions,
        profile_seconds: ctx.request.profile_seconds.filter(|_| measure),
        time_action: measure && ctx.request.time_action,
        no_settle: true,
        sample: Vec::new(),
        read: Vec::new(),
        result: None,
        _bridge_ports: None,
        _bridge_wait_seconds: None,
    };
    #[cfg(windows)]
    if prefers_window(&sub) {
        return os_input_result_at(&sub, bridge, step_offset, sent);
    }
    virtual_input_result_at(&sub, bridge, step_offset, false, sent)
}

fn gamepad_step_error(error: anyhow::Error, step_index: usize) -> anyhow::Error {
    anyhow::Error::from(VirtualInputFailure {
        message: format!("{error:#}"),
        step: Some(step_index + 1),
    })
}

fn combined_input_method(used_virtual: bool, used_os: bool) -> &'static str {
    match (used_virtual, used_os) {
        (false, false) => "gamepad",
        (true, false) => "gamepad+virtual",
        (false, true) => "gamepad+os",
        (true, true) => "gamepad+mixed",
    }
}

fn record_other_method(result: &Value, used_virtual: &mut bool, used_os: &mut bool) {
    match result.get("inputMethod").and_then(Value::as_str) {
        Some("os") => *used_os = true,
        Some("mixed") => {
            *used_virtual = true;
            *used_os = true;
        }
        _ => *used_virtual = true,
    }
}

struct GamepadRunContext<'a> {
    request: &'a InputRequest,
    pid: u32,
    runtime_id: &'a str,
    player: Option<&'a str>,
    bridge: &'a BridgeServer,
}

impl GamepadRunContext<'_> {
    fn profile(&self, id: &str, seconds: Option<f64>) -> Result<Value> {
        let mut params = json!({"gamepadProfile": id});
        if let Some(duration) = seconds {
            params["seconds"] = json!(duration);
        }
        let result = self.bridge.call_for_selector_runtime_with_timeout(
            "sendVirtualInput",
            params,
            BridgeTarget::Client,
            self.player,
            Some(self.runtime_id),
            Some(Duration::from_secs(30)),
        )?;
        ensure_plugin_api_ok(&result)?;
        Ok(result)
    }
}

#[derive(Default)]
struct GamepadSequenceState {
    measured: bool,
    profile: Option<String>,
    action_ms: Option<u128>,
    slot: Option<String>,
    pending_other: Vec<InputAction>,
    other_start: Option<usize>,
    pending_gamepad: Vec<(usize, GamepadAction)>,
    used_virtual: bool,
    used_os: bool,
    observed: serde_json::Map<String, Value>,
    last_gamepad_state: Option<GamepadStateReport>,
}

impl GamepadSequenceState {
    fn flush_gamepad(&mut self, ctx: &GamepadRunContext<'_>, sent: &mut bool) -> Result<()> {
        if self.pending_gamepad.is_empty() {
            return Ok(());
        }
        let slot = match &self.slot {
            Some(slot) => slot.clone(),
            None => {
                let slot = ensure_gamepad_ready(&GamepadGame {
                    bridge: ctx.bridge,
                    target: BridgeTarget::Client,
                    player: ctx.player,
                    pid: ctx.pid,
                    runtime_id: ctx.runtime_id,
                })?;
                self.slot = Some(slot.clone());
                slot
            }
        };
        let batch = std::mem::take(&mut self.pending_gamepad);
        if !self.measured {
            if let Some(seconds) = ctx.request.profile_seconds {
                let id = crate::app::output::automation_token("gamepad-profile");
                ctx.profile(&id, Some(seconds))?;
                self.profile = Some(id);
            }
            if ctx.request.time_action {
                self.action_ms = Some(crate::app::timing::current_millis());
            }
            self.measured = true;
        }
        *sent = true;
        let state = execute_gamepad_actions(ctx.pid, ctx.runtime_id, &batch)
            .map_err(|(step_index, error)| gamepad_step_error(error, step_index))?;
        observe_gamepad_batch(ctx.bridge, ctx.player, &slot, &batch, &mut self.observed)?;
        self.last_gamepad_state = Some(state);
        Ok(())
    }

    fn flush_other(
        &mut self,
        ctx: &GamepadRunContext<'_>,
        merged_other: &mut Option<Value>,
        sent: &mut bool,
    ) -> Result<()> {
        if self.pending_other.is_empty() {
            return Ok(());
        }
        let offset = self.other_start.take().unwrap_or(0);
        let result = flush_non_gamepad_actions(
            std::mem::take(&mut self.pending_other),
            offset,
            ctx,
            !self.measured,
            sent,
        )?;
        self.measured |= result["actionUnixMs"].is_number() || result["profile"].is_object();
        record_other_method(&result, &mut self.used_virtual, &mut self.used_os);
        *merged_other = Some(merge_segment_result(merged_other.take(), result));
        Ok(())
    }
}

fn gamepad_input_result(request: &InputRequest, bridge: &BridgeServer) -> Result<Value> {
    let mut parsed = Vec::with_capacity(request.actions.len());
    for action in &request.actions {
        if is_gamepad_action(action) {
            parsed.push(Some(parse_gamepad_step(action)?));
        } else {
            parsed.push(None);
        }
    }
    let player = request.player.as_deref();
    let (pid, runtime_id) = play_client(bridge, player)?;

    let ctx = GamepadRunContext {
        request,
        pid,
        runtime_id: &runtime_id,
        player,
        bridge,
    };
    let mut merged_other: Option<Value> = None;
    let mut sent = false;
    match run_gamepad_sequence(
        &request.actions,
        &parsed,
        &ctx,
        &mut merged_other,
        &mut sent,
    ) {
        Ok(result) => Ok(result),
        Err(error) => {
            if sent {
                release_all_held_on_failure(bridge, player, true);
            }
            Err(error)
        }
    }
}

fn run_gamepad_sequence(
    actions: &[InputAction],
    parsed: &[Option<ParsedGamepadStep>],
    ctx: &GamepadRunContext<'_>,
    merged_other: &mut Option<Value>,
    sent: &mut bool,
) -> Result<Value> {
    let mut state = GamepadSequenceState::default();

    for (index, (action, step)) in actions.iter().zip(parsed.iter().copied()).enumerate() {
        if let Some(step) = step {
            state.flush_other(ctx, merged_other, sent)?;
            queue_gamepad_step(&mut state, index, step);
            continue;
        }
        if matches!(action.action, InputActionKind::Wait) && state.pending_other.is_empty() {
            state.flush_gamepad(ctx, sent)?;
            let ms = action.ms.unwrap_or(0).min(MAX_KEY_HOLD_MS);
            if ms > 0 {
                pause(ctx.bridge, Duration::from_millis(ms));
            }
            continue;
        }
        state.flush_gamepad(ctx, sent)?;
        state.other_start.get_or_insert(index);
        state.pending_other.push(action.clone());
    }

    state.flush_gamepad(ctx, sent)?;
    state.flush_other(ctx, merged_other, sent)?;

    let mut result = merged_other
        .take()
        .unwrap_or_else(|| json!({ "ok": true, "action": "input" }));
    result["ok"] = json!(true);
    result["action"] = json!("input");
    result["actions"] = json!(actions.len());
    result["inputMethod"] = json!(combined_input_method(state.used_virtual, state.used_os));
    if let Some(ms) = state.action_ms {
        result["actionUnixMs"] = json!(ms);
    }
    if let Some(id) = state.profile {
        result["profile"] = ctx.profile(&id, None)?["profile"].take();
    }
    if let Some(report) = state.last_gamepad_state.as_ref() {
        apply_gamepad_state(
            &mut result,
            state.slot.as_deref().unwrap_or(""),
            report,
            &state.observed,
        );
    }
    Ok(result)
}

/// How long a button is down, and the time before another one. What two of them
/// do in one frame reaches the game in an order of its own.
const PRESS_MS: u64 = 60;

fn queue_gamepad_step(state: &mut GamepadSequenceState, index: usize, step: ParsedGamepadStep) {
    let wait = |ms| GamepadAction::Wait { ms };
    let button = |name, key_code, pressed| GamepadAction::Button {
        name,
        key_code,
        pressed,
    };
    let actions = match step {
        ParsedGamepadStep::ButtonDown(name, key_code) => vec![button(name, key_code, true)],
        ParsedGamepadStep::ButtonUp(name, key_code) => vec![button(name, key_code, false)],
        ParsedGamepadStep::ButtonPress(name, key_code, ms) => vec![
            button(name, key_code, true),
            wait(ms),
            button(name, key_code, false),
        ],
        ParsedGamepadStep::Stick(name, key_code, x, y) => vec![GamepadAction::Stick {
            name,
            key_code,
            x,
            y,
        }],
        ParsedGamepadStep::Trigger(name, key_code, value) => vec![GamepadAction::Trigger {
            name,
            key_code,
            value,
        }],
    };
    let queue = &mut state.pending_gamepad;
    if (queue.last()).is_some_and(|(_, last)| last.control() != actions[0].control()) {
        queue.push((index, wait(PRESS_MS)));
    }
    queue.extend(actions.into_iter().map(|action| (index, action)));
}

pub(super) fn names_key(name: &str) -> bool {
    input_inject::resolve_key(name).is_ok() || input_inject::resolve_gamepad_button(name).is_some()
}

/// `down W` and `up W` mean the key where the client shows nothing of that name.
fn take_keys(actions: &mut [InputAction], bridge: &BridgeServer, player: Option<&str>) {
    for action in actions {
        let kind = match action.action {
            InputActionKind::MouseDown => InputActionKind::KeyDown,
            InputActionKind::MouseUp => InputActionKind::KeyUp,
            _ => continue,
        };
        let named = action.path.as_deref().filter(|name| names_key(name));
        let Some(name) = named.filter(|_| action.button.is_none()) else {
            continue;
        };
        let directly = format!("PlayerGui.{name}");
        let found = input_target(bridge, player, json!({ "path": directly }));
        if found.is_err_and(|error| error.to_string().contains(" matched nothing under ")) {
            action.key = action.path.take();
            action.action = kind;
        }
    }
}

/// Where a list begins to let go of the keys it held, when it ends that way as
/// `hold W 900` does.
fn closing_release(actions: &[InputAction]) -> Option<usize> {
    let is_release = |action: &InputAction| matches!(action.action, InputActionKind::KeyUp);
    let at = actions.iter().rposition(|action| !is_release(action))? + 1;
    let (before, releases) = actions.split_at(at);
    let pressed = |release: &InputAction| {
        before.iter().any(|action| {
            matches!(action.action, InputActionKind::KeyDown) && action.key == release.key
        })
    };
    let waited = matches!(before[at - 1].action, InputActionKind::Wait);
    (waited && !releases.is_empty() && releases.iter().all(pressed)).then_some(at)
}

/// Sends a list whose last actions, from `at` on, let go of keys, and makes the
/// readings asked for while these are still down.
fn read_while_held(
    request: &mut InputRequest,
    at: usize,
    bridge: &BridgeServer,
    run: &dyn Fn(&Value) -> Result<Value>,
) -> Result<Value> {
    let mut release = request.clone();
    release.actions = request.actions.split_off(at);
    release.profile_seconds = None;
    release.time_action = false;
    let read = std::mem::take(&mut request.read);
    let sent = sent_input_result(request, bridge)?;
    let screen = (!read.is_empty()).then(|| {
        let request = json!({ "settle": false, "read": read });
        read_screen(bridge, release.player.as_deref(), request)
    });
    let observed = request.result.as_ref().map(run);
    let mut result = merge_virtual_input_results(sent, sent_input_result(&release, bridge)?);
    if let Some(screen) = screen {
        let no_settle = true;
        add_screen(&mut result, screen, &ScreenReadArgs { read, no_settle });
    }
    if let Some(observed) = observed {
        let observed = observed
            .context("Input completed. Retry just the observation with lc on the same player")?;
        put_returned(&mut result, "result", &observed);
    }
    let keys = release.actions.iter().rev();
    let keys = keys.filter_map(|action| action.key.as_deref());
    result["readWhile"] = json!(format!("{} held", keys.collect::<Vec<_>>().join("+")));
    Ok(result)
}

/// `run` evaluates the request's `result` on its client.
pub(crate) fn input_result(
    parameters: &Value,
    bridge: &BridgeServer,
    run: &dyn Fn(&Value) -> Result<Value>,
) -> Result<Value> {
    let mut request: InputRequest = serde_json::from_value(parameters.clone())?;
    if request.actions.is_empty() || request.actions.len() > 256 {
        bail!("input requires 1 through 256 actions");
    }
    if let Some(seconds) = request.profile_seconds {
        anyhow::ensure!(
            (0.25..=10.).contains(&seconds),
            "Use `rbx inp --profile 1 click PATH` with 0.25 through 10 seconds"
        );
    }
    let player = request.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, 8.0)?;
    }
    let off_a_picture = |action: &InputAction| action.of_width.or(action.to_of_width).is_some();
    if request.actions.iter().any(off_a_picture) {
        let client = BridgeTarget::Client;
        let screen = bridge.call_for_selector("getMouseLocation", json!({}), client, player)?;
        let width = screen["screenWidth"]
            .as_f64()
            .context("The client did not say how wide its screen is, so X,Y@WIDTH has no place on it. Click the GUI path instead")?;
        for action in &mut request.actions {
            action.put_on_screen(width);
        }
    }
    take_keys(&mut request.actions, bridge, request.player.as_deref());
    let settles = !request.no_settle && !request.time_action && request.profile_seconds.is_none();
    let acts = settles
        && request.actions.iter().any(|action| {
            !matches!(
                action.action,
                InputActionKind::Wait | InputActionKind::WaitFor
            )
        });
    let mut watched = false;
    if acts {
        let paths = request
            .actions
            .iter()
            .filter_map(|action| action.path.as_deref())
            .filter(|path| is_world_path(path))
            .collect::<Vec<_>>();
        watched = read_screen(bridge, player, json!({ "watch": paths })).is_ok();
    }
    let _lift = request
        .profile_seconds
        .and_then(|_| frames::lift(bridge, BridgeTarget::Client, player));
    let actions = request.actions.clone();
    let asks = request.result.is_some() || !request.read.is_empty();
    let sampled = !request.sample.is_empty();
    if sampled {
        samples::start(run, player, &request.sample)?;
    }
    let sent = match closing_release(&actions).filter(|_| asks) {
        Some(at) => read_while_held(&mut request, at, bridge, run),
        None => sent_input_result(&request, bridge),
    };
    let player = request.player.as_deref();
    let samples = sampled.then(|| {
        let call = json!([player, parameters["actions"], request.sample]);
        samples::finish(run, bridge, player, &call)
    });
    let mut result = sent.map_err(|error| stopped_chain_error(error, &actions))?;
    match samples {
        Some(Ok(lines)) => result["samples"] = json!(lines),
        Some(Err(error)) => result["samples"] = json!(format!("could not be read: {error:#}")),
        None => {}
    }
    if let Some(profile) = result.get_mut("profile") {
        frames::say_held(profile, player);
        frames::say_undrawn(profile, bridge, BridgeTarget::Client, player);
    }
    if watched || !request.read.is_empty() {
        let screen = read_screen(
            bridge,
            player,
            json!({ "settle": settles, "changed": watched, "read": request.read }),
        );
        match &screen {
            Ok(screen) if !screen["changed"].is_null() => {
                result["changed"] = screen["changed"].clone();
                if result["changed"].is_array() {
                    drop_answered_notes(&mut result);
                }
            }
            Err(error) if watched => {
                result["changed"] = json!(format!("unknown: {error:#}"));
            }
            _ => {}
        }
        let asked = ScreenReadArgs {
            read: request.read,
            no_settle: request.no_settle,
        };
        add_screen(&mut result, screen, &asked);
    }
    Ok(result)
}

/// A click on a part without a ClickDetector or on an element without a button
/// that changed something was read by the game in another way, so nothing is
/// missing there.
fn drop_answered_notes(result: &mut Value) {
    let hits = result.get_mut("hits").and_then(Value::as_array_mut);
    for hit in hits.into_iter().flatten().filter_map(Value::as_object_mut) {
        if hit
            .get("note")
            .is_some_and(|note| note == "no ClickDetector" || note == "no button there")
        {
            hit.remove("note");
        }
    }
}

fn sent_input_result(request: &InputRequest, bridge: &BridgeServer) -> Result<Value> {
    if request.actions.iter().any(is_gamepad_action) {
        return gamepad_input_result(request, bridge);
    }
    let mut sent = false;
    #[cfg(windows)]
    let use_os =
        prefers_window(request) && !request.actions.iter().any(|a| a.optional || a.actionable);
    #[cfg(not(windows))]
    let use_os = false;
    let outcome = match use_os {
        #[cfg(windows)]
        true => os_input_result_at(request, bridge, 0, &mut sent),
        _ => virtual_input_result_at(request, bridge, 0, true, &mut sent),
    };
    if outcome.is_err() && sent {
        release_all_held_on_failure(bridge, request.player.as_deref(), use_os);
    }
    outcome
}

#[cfg(windows)]
fn prefers_window(request: &InputRequest) -> bool {
    os_input_preferred()
        && !request.time_action
        && request.profile_seconds.is_none()
        && request.actions.iter().any(needs_window)
}

/// Verified clicks and waits run in the client and need no Studio window.
#[cfg(windows)]
fn needs_window(action: &InputAction) -> bool {
    !matches!(
        action.action,
        InputActionKind::Wait
            | InputActionKind::WaitFor
            | InputActionKind::Go
            | InputActionKind::Look
    ) && verified_click_command(action).is_none()
}

#[cfg(windows)]
fn os_input_result_at(
    request: &InputRequest,
    bridge: &BridgeServer,
    step_offset: usize,
    sent: &mut bool,
) -> Result<Value> {
    let player = request.player.as_deref();
    let (window, offset_x, offset_y) =
        resolve_player_window(bridge, player, client_viewport_size(bridge, player))?;
    let _shield = input_inject::input_shield(&window)?;
    let mut position = None;
    let mut calibration = None;
    let mut used_os = false;
    let mut used_virtual = false;
    let mut core_gui = None;

    for (index, action) in request.actions.iter().enumerate() {
        match action.action {
            InputActionKind::KeyDown | InputActionKind::KeyUp | InputActionKind::KeyPress => {
                used_os = true;
                if action.path.is_some() {
                    let (x, y) = action_position(action, bridge, player, position)?;
                    let (dx, dy) = *calibration
                        .get_or_insert_with(|| input_delta(bridge, player, &window, x, y));
                    *sent = true;
                    input_inject::post_mouse_click(
                        &window,
                        x + offset_x + dx,
                        y + offset_y + dy,
                        false,
                        30,
                    )?;
                    position = Some((x, y));
                }
                let key = input_inject::resolve_key(
                    action
                        .key
                        .as_deref()
                        .context("Keyboard actions require key")?,
                )?;
                *sent = true;
                match action.action {
                    InputActionKind::KeyDown => input_inject::post_key_state(&window, &key, true)?,
                    InputActionKind::KeyUp => input_inject::post_key_state(&window, &key, false)?,
                    InputActionKind::KeyPress => {
                        input_inject::post_key(&window, &key, action.ms.unwrap_or(60))?
                    }
                    _ => unreachable!(),
                }
            }
            InputActionKind::Text => {
                used_os = true;
                if action.path.is_some() {
                    let (x, y) = action_position(action, bridge, player, position)?;
                    let (dx, dy) = *calibration
                        .get_or_insert_with(|| input_delta(bridge, player, &window, x, y));
                    *sent = true;
                    input_inject::post_mouse_click(
                        &window,
                        x + offset_x + dx,
                        y + offset_y + dy,
                        false,
                        30,
                    )?;
                    position = Some((x, y));
                }
                let text = action
                    .text
                    .as_deref()
                    .context("text action requires text")?;
                *sent = true;
                input_inject::post_text(&window, text)?;
            }
            InputActionKind::Move
            | InputActionKind::MouseDown
            | InputActionKind::MouseUp
            | InputActionKind::Click
            | InputActionKind::ScrollUp
            | InputActionKind::ScrollDown => {
                if let Some(mut click) = verified_click_command(action) {
                    click["step"] = json!(step_offset + index + 1);
                    let (x, y) = action_position(action, bridge, player, position)?;
                    *sent = true;
                    send_virtual_input(bridge, player, vec![click])?;
                    used_virtual = true;
                    position = Some((x, y));
                    continue;
                }
                used_os = true;
                let (x, y) = action_position(action, bridge, player, position)?;
                let (dx, dy) =
                    *calibration.get_or_insert_with(|| input_delta(bridge, player, &window, x, y));
                let window_x = x + offset_x + dx;
                let window_y = y + offset_y + dy;
                let right = matches!(action.button, Some(MouseButton::Right));
                *sent = true;
                match action.action {
                    InputActionKind::Move => {
                        input_inject::post_mouse_move(&window, window_x, window_y)?
                    }
                    InputActionKind::MouseDown => {
                        input_inject::post_mouse_button(&window, window_x, window_y, right, true)?
                    }
                    InputActionKind::MouseUp => {
                        input_inject::post_mouse_button(&window, window_x, window_y, right, false)?
                    }
                    InputActionKind::Click => input_inject::post_mouse_click(
                        &window,
                        window_x,
                        window_y,
                        right,
                        action.ms.unwrap_or(30),
                    )?,
                    InputActionKind::ScrollUp => {
                        input_inject::post_mouse_scroll(&window, window_x, window_y, 1)?
                    }
                    InputActionKind::ScrollDown => {
                        input_inject::post_mouse_scroll(&window, window_x, window_y, -1)?
                    }
                    _ => unreachable!(),
                }
                position = Some((x, y));
            }
            InputActionKind::Drag => {
                used_os = true;
                let (from_x, from_y) = action_position(action, bridge, player, position)?;
                let end = InputAction {
                    path: action.to_path.clone(),
                    x: action.to_x,
                    y: action.to_y,
                    ..action.clone()
                };
                let (to_x, to_y) = action_position(&end, bridge, player, None)?;
                let (dx, dy) = *calibration
                    .get_or_insert_with(|| input_delta(bridge, player, &window, from_x, from_y));
                let right = matches!(action.button, Some(MouseButton::Right));
                let at = |x: i32, y: i32| (x + offset_x + dx, y + offset_y + dy);
                let (x, y) = at(from_x, from_y);
                *sent = true;
                input_inject::post_mouse_move(&window, x, y)?;
                input_inject::post_mouse_button(&window, x, y, right, true)?;
                let ms = action.ms.unwrap_or(DEFAULT_DRAG_MS).min(MAX_DRAG_MS);
                let moves = (ms / 16).max(4) as i32;
                let moved = (1..=moves).try_for_each(|index| {
                    thread::sleep(Duration::from_millis(16));
                    let (x, y) = at(
                        from_x + (to_x - from_x) * index / moves,
                        from_y + (to_y - from_y) * index / moves,
                    );
                    input_inject::post_mouse_move(&window, x, y)
                });
                thread::sleep(Duration::from_millis(16));
                let (x, y) = at(to_x, to_y);
                input_inject::post_mouse_button(&window, x, y, right, false)?;
                moved?;
                position = Some((to_x, to_y));
            }
            InputActionKind::Wait => {
                let ms = action.ms.unwrap_or(0).min(10_000);
                pause(bridge, Duration::from_millis(ms));
            }
            InputActionKind::WaitFor => {
                let path = action
                    .path
                    .as_deref()
                    .filter(|path| !path.is_empty())
                    .context("wait-for action requires a GUI path")?;
                let command = json!({
                    "type": "wait-for",
                    "path": path,
                    "actionable": action.actionable,
                    "ms": action.ms.unwrap_or(5_000).min(60_000),
                    "step": step_offset + index + 1,
                });
                *sent = true;
                send_virtual_input(bridge, player, vec![command])?;
                used_virtual = true;
            }
            InputActionKind::Dismiss
            | InputActionKind::Press
            | InputActionKind::Touch
            | InputActionKind::TouchMove
            | InputActionKind::TouchUp
            | InputActionKind::Go
            | InputActionKind::Look => {
                *sent = true;
                let response = send_virtual_input(bridge, player, action_commands(action)?)?;
                core_gui = response.get("coreGui").cloned().or(core_gui);
                used_virtual = true;
            }
            InputActionKind::Stick | InputActionKind::Trigger => {
                bail!("Gamepad axis actions must run on the virtual gamepad path");
            }
        }
    }
    let input_method = match (used_os, used_virtual) {
        (true, true) => "mixed",
        (false, true) => "virtual",
        _ => "os",
    };
    let mut result = json!({
        "ok": true,
        "action": "input",
        "actions": request.actions.len(),
        "inputMethod": input_method,
        "window": window.label,
    });
    if let Some(report) = core_gui {
        result["coreGui"] = report;
    }
    Ok(result)
}

fn virtual_input_result_at(
    request: &InputRequest,
    bridge: &BridgeServer,
    step_offset: usize,
    allow_strict: bool,
    sent: &mut bool,
) -> Result<Value> {
    let player = request.player.as_deref();
    let mut commands = virtual_input_commands(&request.actions, step_offset, allow_strict)?;
    if request.time_action
        && let Some(first) = commands.first_mut()
    {
        first["timed"] = json!(true);
    }
    if let Some(seconds) = request.profile_seconds
        && let Some(first) = commands.first_mut()
    {
        first["profileSeconds"] = json!(seconds);
    }
    *sent = true;
    let response = send_virtual_input(bridge, player, commands)?;
    let mut result = json!({
        "ok": true,
        "action": "input",
        "actions": request.actions.len(),
        "inputMethod": "virtual",
    });
    note_system_ui(&mut result, &response);
    for key in [
        "heldKeys",
        "heldButtons",
        "heldTouches",
        "keysObserved",
        "keyboardIn",
        "verifiedClicks",
        "unconfirmedClicks",
        "matches",
        "skipped",
        "hits",
        "walks",
        "looks",
        "profile",
        "actionUnixMs",
        "coreGui",
    ] {
        if let Some(value) = response.get(key).filter(|value| !value.is_null()) {
            result[key] = value.clone();
        }
    }
    if response.get("textObserved") == Some(&Value::Bool(false)) {
        result["textObserved"] = json!(false);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(value: Value) -> InputAction {
        serde_json::from_value(value).unwrap()
    }

    /// What the code for gamepads uses of Roblox, over the state `S`.
    const ROBLOX: &str = r#"
        local now, beats = 0, 0
        os = { clock = function() now += 0.05 return now end }
        local function items()
            return setmetatable({}, { __index = function(all, name)
                local item = { Name = name }
                rawset(all, name, item)
                return item
            end })
        end
        Enum = { UserInputType = items(), KeyCode = items() }
        local manager = { slot = S.saved }
        local function marker(name)
            return { Name = name, Destroy = function() S.marked = "" end }
        end
        function manager:FindFirstChild(name) return if S.marked == name then marker(name) else nil end
        function manager:GetAttribute() return self.slot end
        function manager:SetAttribute(_, slot) S.saved = slot end
        Instance = { new = function()
            return setmetatable({}, { __newindex = function(made, key, value)
                rawset(made, key, value)
                if key == "Parent" then S.marked = made.Name end
            end })
        end }
        local function connected()
            local pads = {}
            for _, pad in S.pads do
                if beats >= (pad.from or 0) and beats < (pad.to or 1000) then table.insert(pads, pad) end
            end
            return pads
        end
        local function pad(of)
            for _, pad in connected() do if Enum.UserInputType[pad.name] == of then return pad end end
            return {}
        end
        local input = {}
        function input:GetConnectedGamepads()
            local types = {}
            for _, pad in connected() do table.insert(types, Enum.UserInputType[pad.name]) end
            return types
        end
        function input:GetGamepadConnected(of) return pad(of).name ~= nil end
        function input:GetLastInputType() return Enum.UserInputType[S.last] end
        function input:IsGamepadButtonDown(of, key) return table.find(pad(of).buttons or {}, key.Name) ~= nil end
        function input:GetGamepadState(of)
            local objects, pad = {}, pad(of)
            for _, name in { "ButtonA", "ButtonB", "ButtonR2", "Thumbstick1", "Thumbstick2" } do
                local at = (pad.at or {})[name] or { 0, 0, 0 }
                table.insert(objects, { KeyCode = Enum.KeyCode[name], Position = { X = at[1], Y = at[2], Z = at[3] } })
            end
            return objects
        end
        local services = {
            VirtualInputManager = manager,
            UserInputService = input,
            Players = { LocalPlayer = S.player and { Name = S.player } },
            RunService = {
                IsEdit = function() return S.edit == true end,
                Heartbeat = { Wait = function() beats += 1 end },
            },
        }
        game = { Name = "Park", GetService = function(_, name) return services[name] end }
    "#;

    /// A Studio with one client, whose gamepads are in the state given.
    fn with_gamepads(state: Value) -> (BridgeServer, std::sync::Arc<Mutex<Value>>) {
        use crate::studio::automation::play_state_tests::data_model;
        use crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT;
        use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
        use mlua::LuaSerdeExt;
        let bridge = fixture();
        let state = std::sync::Arc::new(Mutex::new(state));
        let of_client = state.clone();
        data_model(&bridge, edit_info("edit", 20), |_| json!({ "ok": true }));
        let client = play_info("ann", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
        data_model(&bridge, client, move |asked| {
            let Some(code) = asked["code"].as_str() else {
                return json!({ "ok": true });
            };
            let mut state = of_client.lock().unwrap();
            let lua = mlua::Lua::new();
            let shared = lua.to_value(&*state).unwrap();
            lua.globals().set("S", shared.clone()).unwrap();
            lua.load(ROBLOX).exec().unwrap();
            let result = lua.load(code).eval::<mlua::Value>().unwrap();
            *state = lua.from_value(shared).unwrap();
            json!({ "ok": true, "results": [lua.from_value::<Value>(result).unwrap()] })
        });
        (bridge, state)
    }

    fn of_client(bridge: &BridgeServer) -> GamepadGame<'_> {
        GamepadGame {
            bridge,
            target: BridgeTarget::Client,
            player: Some("1"),
            pid: std::process::id(),
            runtime_id: "ann",
        }
    }

    fn own_gamepad() -> Value {
        json!({
            "name": "Gamepad2",
            "buttons": ["ButtonA"],
            "at": { "Thumbstick1": [0.5, -1.0, 0], "ButtonR2": [0, 0, 0.75] },
        })
    }

    #[test]
    fn a_gamepad_goes_on_with_what_it_held_and_leaves_a_real_one_alone() {
        let real = json!({ "name": "Gamepad1", "buttons": ["ButtonB"] });
        let (bridge, state) = with_gamepads(json!({
            "player": "Ann", "saved": "Gamepad2", "pads": [real, own_gamepad()],
        }));
        let game = of_client(&bridge);
        let found = game.mark("nonce").unwrap();
        assert_eq!(found.connected_before, ["Gamepad1", "Gamepad2"]);
        let initial = found.initial;
        assert_eq!(
            (initial.player_name.as_str(), initial.place_name.as_str()),
            ("Ann", "Park")
        );
        assert_eq!(initial.existing_slot.as_deref(), Some("Gamepad2"));
        let held = serde_json::to_string(&initial.held).unwrap();
        assert_eq!(initial.held.len(), 3, "{held}");
        for name in ["ButtonA", "Thumbstick1", "ButtonR2"] {
            assert!(held.contains(name), "{held}");
        }
        assert_eq!(state.lock().unwrap()["marked"], "nonce");
        game.unmark("nonce");
        assert_eq!(state.lock().unwrap()["marked"], "");
        assert!(client_has_held_virtual_gamepad(&bridge, Some("1")));

        state.lock().unwrap()["pads"][1] = json!({ "name": "Gamepad2" });
        assert!(!client_has_held_virtual_gamepad(&bridge, Some("1")));
        state.lock().unwrap()["saved"] = json!("Gamepad5");
        let fresh = game.mark("nonce").unwrap().initial;
        assert!(fresh.existing_slot.is_none() && fresh.held.is_empty());
        assert!(!client_has_held_virtual_gamepad(&bridge, Some("1")));

        *state.lock().unwrap() = json!({ "pads": [] });
        let early = game.mark("nonce").err().unwrap().to_string();
        assert!(early.contains("no LocalPlayer yet"), "{early}");
        *state.lock().unwrap() = json!({ "pads": [], "edit": true });
        assert_eq!(game.mark("nonce").unwrap().initial.player_name, "");
    }

    #[test]
    fn a_new_gamepad_is_the_one_that_was_not_there_before() {
        let (bridge, state) = with_gamepads(json!({
            "player": "Ann",
            "pads": [{ "name": "Gamepad1" }, { "name": "Gamepad2", "from": 3 }],
        }));
        let game = of_client(&bridge);
        let detect = |before: &[&str]| {
            let before = before.iter().map(ToString::to_string).collect::<Vec<_>>();
            detect_connected_gamepad_slot(&game, "nonce", &before).unwrap()
        };
        assert_eq!(detect(&["Gamepad1"]).as_deref(), Some("Gamepad2"));
        assert_eq!(state.lock().unwrap()["saved"], "Gamepad2");
        assert_eq!(detect(&["Gamepad1", "Gamepad2"]), None);

        let after = || {
            let before = ["Gamepad1", "Gamepad2"].map(str::to_string);
            wait_connected_gamepads_after_disconnect(&game, &before).unwrap()
        };
        state.lock().unwrap()["pads"] =
            json!([{ "name": "Gamepad1" }, { "name": "Gamepad2", "to": 3 }]);
        assert_eq!(after(), ["Gamepad1"]);
        state.lock().unwrap()["pads"] = json!([{ "name": "Gamepad1" }, { "name": "Gamepad2" }]);
        assert_eq!(after(), ["Gamepad1", "Gamepad2"]);
    }

    #[test]
    fn a_gamepad_tells_which_of_its_last_inputs_the_game_has() {
        let (bridge, state) = with_gamepads(json!({
            "player": "Ann", "last": "Gamepad2", "pads": [own_gamepad()],
        }));
        let button = |name, pressed| GamepadAction::Button {
            name,
            key_code: 1,
            pressed,
        };
        let observe = |batch: &[GamepadAction]| {
            let batch = batch.iter().map(|action| (0, *action)).collect::<Vec<_>>();
            let mut observed = serde_json::Map::new();
            observe_gamepad_batch(&bridge, Some("1"), "Gamepad2", &batch, &mut observed).unwrap();
            Value::Object(observed)
        };
        let all = [
            button("ButtonA", false),
            button("ButtonA", true),
            button("ButtonB", false),
            GamepadAction::Stick {
                name: "Thumbstick1",
                key_code: 2,
                x: 0.5,
                y: -1.0,
            },
            GamepadAction::Trigger {
                name: "ButtonR2",
                key_code: 3,
                value: 0.5,
            },
        ];
        let seen =
            json!({ "ButtonA": true, "ButtonB": true, "Thumbstick1": true, "ButtonR2": false });
        assert_eq!(observe(&all), seen);
        assert_eq!(observe(&[GamepadAction::Wait { ms: 5 }]), json!({}));
        state.lock().unwrap()["last"] = json!("Keyboard");
        assert_eq!(observe(&all[1..2]), json!({ "ButtonA": false }));
    }

    #[test]
    fn a_click_that_changed_something_is_not_told_to_have_missed() {
        let mut result = json!({ "hits": [
            { "path": "Workspace.Crate", "note": "no ClickDetector" },
            { "path": "Shop", "note": "no button there" },
            { "path": "Shop.Buy", "note": "covered" },
        ] });
        drop_answered_notes(&mut result);
        let notes = result["hits"].as_array().unwrap().iter();
        let notes = notes.map(|hit| hit["note"].as_str()).collect::<Vec<_>>();
        assert_eq!(notes, [None, None, Some("covered")]);

        for (method, wanted) in [
            ("os", "gamepad+os"),
            ("virtual", "gamepad+virtual"),
            ("mixed", "gamepad+mixed"),
        ] {
            let (mut by_client, mut by_window) = (false, false);
            let sent = json!({ "inputMethod": method });
            record_other_method(&sent, &mut by_client, &mut by_window);
            assert_eq!(combined_input_method(by_client, by_window), wanted);
        }
    }

    /// On a Mac a shield needs the window of the client.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn an_input_answers_with_what_the_client_saw_of_it() {
        use crate::studio::automation::play_state_tests::data_model;
        use crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT;
        use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
        let bridge = fixture();
        data_model(&bridge, edit_info("edit", 20), |_| json!({ "ok": true }));
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        let client = play_info("ann", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
        data_model(&bridge, client, move |params| {
            if let Some(actions) = params["actions"].as_array() {
                heard.lock().unwrap().extend(actions.iter().cloned());
            }
            json!({
                "ok": true, "heldKeys": ["W"], "hits": null, "textObserved": false,
                "actionUnixMs": 7, "throughSystemUi": ["Prompt"], "internal": 1,
            })
        });
        let request = json!({
            "player": "1", "timeAction": true, "profileSeconds": 0.5,
            "actions": [{ "action": "key-down", "key": "W" }, { "action": "text", "text": "hi" }],
        });
        let request = serde_json::from_value(request).unwrap();
        let mut sent = false;
        let result = virtual_input_result_at(&request, &bridge, 0, true, &mut sent).unwrap();
        assert!(sent);
        assert_eq!(
            result,
            json!({
                "ok": true, "action": "input", "actions": 2, "inputMethod": "virtual",
                "heldKeys": ["W"], "textObserved": false, "actionUnixMs": 7,
                "throughSystemUi": ["Prompt"],
            })
        );
        let asked = asked.lock().unwrap();
        let kinds = asked.iter().map(|action| action["type"].as_str().unwrap());
        assert_eq!(kinds.collect::<Vec<_>>(), ["key", "text", "wait"]);
        assert!(asked[0]["timed"] == true && asked[0]["profileSeconds"] == 0.5);
        assert!(asked[1]["timed"].is_null());
    }

    #[test]
    fn gamepad_hold_uses_sixty_second_cap_and_merges_mixed_fields() {
        let long_press = action(json!({ "action": "key-press", "key": "ButtonA", "ms": 30_000 }));
        assert_eq!(
            parse_gamepad_step(&long_press).unwrap(),
            ParsedGamepadStep::ButtonPress("ButtonA", 1002, 30_000)
        );
        let capped = action(json!({ "action": "key-press", "key": "ButtonA", "ms": 90_000 }));
        assert_eq!(
            parse_gamepad_step(&capped).unwrap(),
            ParsedGamepadStep::ButtonPress("ButtonA", 1002, MAX_KEY_HOLD_MS)
        );

        let merged = merge_segment_result(
            Some(json!({
                "actions": 1,
                "heldKeys": ["W"],
                "actionUnixMs": 3000,
                "profile": {"action":{"samples":12}},
                "keysObserved": { "W": true },
                "verifiedClicks": 1,
                "window": "Client"
            })),
            json!({
                "actions": 1,
                "verifiedClicks": 2,
                "unconfirmedClicks": 1,
                "coreGui": { "dismissed": true },
                "throughSystemUi": ["Prompt"]
            }),
        );
        assert_eq!(merged["heldKeys"], json!(["W"]));
        assert_eq!(merged["actionUnixMs"], 3000);
        assert_eq!(merged["profile"]["action"]["samples"], 12);
        assert_eq!(merged["keysObserved"], json!({ "W": true }));
        assert_eq!(merged["verifiedClicks"], json!(3));
        assert_eq!(merged["unconfirmedClicks"], json!(1));
        assert_eq!(merged["window"], json!("Client"));
        assert_eq!(merged["coreGui"], json!({ "dismissed": true }));
        assert_eq!(merged["throughSystemUi"], json!(["Prompt"]));

        let mut reported = merged;
        let mut state = GamepadStateReport {
            slot: "Gamepad2".to_string(),
            ..Default::default()
        };
        state.held_buttons.push("ButtonA".into());
        state.sticks.insert("Thumbstick1".into(), [0.0, 1.0]);
        state.triggers.insert("ButtonR2".into(), 0.7);
        let mut observed = serde_json::Map::new();
        observed.insert("ButtonA".to_string(), json!(true));
        apply_gamepad_state(&mut reported, "Gamepad2", &state, &observed);
        assert_eq!(reported["gamepad"], json!("Gamepad2"));
        assert_eq!(reported["gamepadObserved"], json!({ "ButtonA": true }));
        assert_eq!(reported["heldGamepadButtons"], json!(["ButtonA"]));
        assert_eq!(
            reported["gamepadSticks"],
            json!({ "Thumbstick1": [0.0, 1.0] })
        );
        assert_eq!(reported["gamepadTriggers"], json!({ "ButtonR2": 0.7 }));
    }

    #[test]
    fn gamepad_init_slot_recovery_and_error_chain() {
        // Fresh connect (no savedSlot) never seeds real-controller state.
        let fresh = parse_gamepad_initial_state(
            &json!({
                "player": "Player1",
                "connectedBefore": ["Gamepad1"],
                "savedSlot": null,
                "buttons": ["ButtonA"],
                "sticks": { "Thumbstick1": [0.2, -0.3] },
                "triggers": { "ButtonR2": 0.5 }
            }),
            "nonce-1".to_string(),
        )
        .unwrap();
        assert_eq!(fresh.connected_before, vec!["Gamepad1"]);
        assert!(fresh.initial.existing_slot.is_none());
        assert!(fresh.initial.held.is_empty());

        // Daemon restart recovery (savedSlot present) seeds only Renium's own slot.
        let recovered = parse_gamepad_initial_state(
            &json!({
                "player": "Player1",
                "connectedBefore": ["Gamepad1", "Gamepad2"],
                "savedSlot": "Gamepad2",
                "buttons": ["ButtonA", "ButtonL2"],
                "sticks": { "Thumbstick1": [0.5, -1.0] },
                "triggers": { "ButtonR2": 0.75 }
            }),
            "nonce-2".to_string(),
        )
        .unwrap();
        assert_eq!(recovered.initial.player_name, "Player1");
        assert_eq!(recovered.initial.existing_slot.as_deref(), Some("Gamepad2"));
        let button = |name, key_code| GamepadAction::Button {
            name,
            key_code,
            pressed: true,
        };
        assert_eq!(
            recovered.initial.held,
            [
                button("ButtonA", 1002),
                button("ButtonL2", 1007),
                GamepadAction::Stick {
                    name: "Thumbstick1",
                    key_code: 1016,
                    x: 0.5,
                    y: -1.0
                },
                GamepadAction::Trigger {
                    name: "ButtonR2",
                    key_code: 1006,
                    value: 0.75
                },
            ]
        );

        let chained = anyhow::anyhow!("inner cause").context("outer failure");
        let step_err = gamepad_step_error(chained, 2);
        let failure = step_err.downcast_ref::<VirtualInputFailure>().unwrap();
        assert_eq!(failure.step, Some(3));
        assert!(failure.message.contains("outer failure"));
        assert!(failure.message.contains("inner cause"));
        assert_eq!(combined_input_method(false, false), "gamepad");
        assert_eq!(combined_input_method(true, false), "gamepad+virtual");
        assert_eq!(combined_input_method(false, true), "gamepad+os");
        assert_eq!(combined_input_method(true, true), "gamepad+mixed");

        let mut tap = GamepadSequenceState::default();
        let press = ParsedGamepadStep::ButtonPress("DPadDown", 1018, 60);
        queue_gamepad_step(&mut tap, 0, press);
        queue_gamepad_step(&mut tap, 1, press);
        queue_gamepad_step(&mut tap, 2, ParsedGamepadStep::ButtonUp("ButtonR1", 1005));
        assert!(matches!(
            tap.pending_gamepad[..],
            [
                (0, GamepadAction::Button { pressed: true, .. }),
                (0, GamepadAction::Wait { ms: 60 }),
                (0, GamepadAction::Button { pressed: false, .. }),
                (1, GamepadAction::Button { pressed: true, .. }),
                (1, GamepadAction::Wait { ms: 60 }),
                (1, GamepadAction::Button { pressed: false, .. }),
                (2, GamepadAction::Wait { ms: 60 }),
                (2, GamepadAction::Button { pressed: false, .. }),
            ]
        ));
    }

    #[test]
    fn a_list_that_ends_in_a_hold_is_read_before_the_keys_go_up() {
        let (down, up) = ("key-down", "key-up");
        for (list, at) in [
            (&[(down, "W"), ("wait", ""), (up, "W")][..], Some(2)),
            (
                &[
                    (down, "LeftShift"),
                    (down, "W"),
                    ("wait", ""),
                    (up, "W"),
                    (up, "LeftShift"),
                ],
                Some(3),
            ),
            (&[(down, "W"), ("wait", ""), (up, "W"), ("wait", "")], None),
            (&[(down, "W"), ("wait", "")], None),
            (&[("wait", ""), (up, "W")], None),
            (&[(down, "W"), ("click", ""), (up, "W")], None),
            (&[(up, "W")], None),
        ] {
            let actions = list
                .iter()
                .map(|(action, key)| json!({ "action": action, "key": key }))
                .collect::<Value>();
            let actions: Vec<InputAction> = serde_json::from_value(actions).unwrap();
            assert_eq!(closing_release(&actions), at, "{list:?}");
        }
    }

    #[test]
    fn a_point_read_off_a_picture_lands_on_the_screen_it_shows() {
        let mut actions: Vec<InputAction> = serde_json::from_value(json!([
            { "action": "click", "x": 640, "y": 280, "ofWidth": 1391 },
            { "action": "drag", "x": 10, "y": 20, "toX": 100, "toY": 50, "toOfWidth": 1391 },
        ]))
        .unwrap();
        for action in &mut actions {
            action.put_on_screen(1759.0);
        }
        assert_eq!((actions[0].x, actions[0].y), (Some(809), Some(354)));
        assert_eq!((actions[1].x, actions[1].y), (Some(10), Some(20)));
        assert_eq!((actions[1].to_x, actions[1].to_y), (Some(126), Some(63)));
    }

    #[test]
    fn only_a_left_press_at_a_point_takes_a_hotbar_slot() {
        let actions: Vec<InputAction> = serde_json::from_value(json!([
            { "action": "click", "x": 640, "y": 668 },
            { "action": "mouse-down", "x": 640, "y": 668 },
            { "action": "click", "x": 640, "y": 668, "button": "right" },
            { "action": "move", "x": 640, "y": 668 },
            { "action": "mouse-up", "x": 640, "y": 668 },
        ]))
        .unwrap();
        let marked: Vec<bool> = virtual_input_commands(&actions, 0, true)
            .unwrap()
            .iter()
            .filter(|command| command["type"] == "move")
            .map(|command| command["hotbar"] == true)
            .collect();
        assert_eq!(marked, [true, true, false, false, false]);
    }

    #[test]
    fn what_cannot_be_pressed_is_refused_before_anything_is() {
        let told = |given: Value| {
            let action = serde_json::from_value(given).unwrap();
            core_gui_command(&action).map_err(|error| error.to_string())
        };
        let label = json!({"action": "press", "text": "Leave"});
        assert_eq!(told(label), Ok(json!({"type": "press", "label": "Leave"})));
        let point = json!({"action": "dismiss", "x": 4, "y": 5});
        assert_eq!(told(point), Ok(json!({"type": "dismiss", "x": 4, "y": 5})));
        let anywhere = json!({"action": "dismiss"});
        assert_eq!(told(anywhere), Ok(json!({"type": "dismiss"})));
        let why = "press needs a button label or x/y";
        assert_eq!(told(json!({"action": "press"})), Err(why.into()));
        let why = "x and y must be supplied together";
        assert_eq!(told(json!({"action": "press", "x": 4})), Err(why.into()));

        let panel = |given: &[Value]| panel_commands(given, || Ok(1000.0));
        let click = json!({"action": "click", "x": 100, "y": 50, "ofWidth": 500});
        let clicked = panel(&[click]).unwrap();
        assert_eq!([&clicked[0]["x"], &clicked[0]["y"]], [200, 100]);
        for given in [
            json!({"action": "press", "text": "Leave"}),
            json!({"action": "touch", "finger": 1, "x": 4, "y": 5}),
        ] {
            let told = panel(&[json!({"action": "wait", "ms": 1}), given]).unwrap_err();
            assert!(
                (told.to_string()).starts_with("The panels of plugins take mouse and keyboard"),
                "{told}"
            );
        }

        let bridge = crate::studio::bridge::routing_tests::fixture();
        let wait = json!({"action": "wait", "ms": 1});
        for (given, why) in [
            (
                json!({"actions": []}),
                "input requires 1 through 256 actions",
            ),
            (
                json!({"actions": vec![wait.clone(); 257]}),
                "input requires 1 through 256 actions",
            ),
            (
                json!({"actions": [wait], "profileSeconds": 11}),
                "with 0.25 through 10 seconds",
            ),
        ] {
            let told = input_result(&given, &bridge, &|_| unreachable!()).unwrap_err();
            assert!(told.to_string().ends_with(why), "{told}");
        }
    }

    #[test]
    fn a_list_that_stops_tells_what_ran_and_what_did_not() {
        let actions: Vec<InputAction> = serde_json::from_value(json!([
            { "action": "click", "path": "Shop.Buy" },
            { "action": "drag", "path": "Shop.Item", "toPath": "Bag.1" },
            { "action": "key-press", "key": "E" },
            { "action": "wait", "ms": 5 },
        ]))
        .unwrap();
        let told = |step, actions: &[InputAction]| {
            let message = "it is hidden".to_owned();
            stopped_chain_error(VirtualInputFailure { message, step }.into(), actions).to_string()
        };
        for (step, before) in [
            (1, "Action 1 of 4 (click Shop.Buy) failed; nothing ran"),
            (
                2,
                "Action 2 of 4 (drag Shop.Item to Bag.1) failed; action 1 ran, actions 3-4 did not",
            ),
            (
                3,
                "Action 3 of 4 (key E) failed; actions 1-2 ran, action 4 did not",
            ),
            (4, "Action 4 of 4 (wait) failed; actions 1-3 ran"),
        ] {
            assert_eq!(
                told(Some(step), &actions),
                format!("{before}: it is hidden")
            );
        }
        for (step, count) in [(None, 4), (Some(5), 4), (Some(1), 1)] {
            assert_eq!(told(step, &actions[..count]), "it is hidden");
        }
    }

    #[test]
    fn the_client_aims_at_a_path_when_its_turn_comes() {
        let actions: Vec<InputAction> = serde_json::from_value(json!([
            { "action": "click", "path": "Workspace.Crate", "ms": 80 },
            { "action": "click", "path": "Workspace.Crate", "button": "right" },
            { "action": "mouse-down", "path": "Workspace.Crate" },
            { "action": "mouse-up", "path": "Workspace.Crate" },
            { "action": "drag", "path": "Shop.Item", "toPath": "Workspace.Crate" },
            { "action": "key-down", "key": "E", "path": "Workspace.Crate" },
            { "action": "click", "path": "Shop.Buy" },
            { "action": "click", "path": "Shop.Buy", "button": "right" },
            { "action": "mouse-down", "path": "#0_42" },
            { "action": "mouse-up" },
            { "action": "touch", "finger": 2, "path": "Hud.Fire" },
            { "action": "touch-move", "finger": 2, "byX": 0, "byY": -80, "ms": 500 },
            { "action": "touch-up", "finger": 2 },
        ]))
        .unwrap();
        let commands = virtual_input_commands(&actions, 2, true).unwrap();
        let shape: Vec<_> = commands
            .iter()
            .map(|command| {
                (
                    command["type"].as_str().unwrap(),
                    command["path"].as_str().unwrap_or_default(),
                    command["button"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("click", "Workspace.Crate", "left"),
                ("right-click", "Workspace.Crate", "right"),
                ("button", "Workspace.Crate", "left"),
                ("move", "Workspace.Crate", ""),
                ("button", "Workspace.Crate", "left"),
                ("drag", "Shop.Item", "left"),
                ("click", "Workspace.Crate", "left"),
                ("key", "", ""),
                ("click", "Shop.Buy", "left"),
                ("right-click", "Shop.Buy", "right"),
                ("button", "#0_42", "left"),
                ("move", "", ""),
                ("button", "", "left"),
                ("touch", "Hud.Fire", ""),
                ("touch-move", "", ""),
                ("touch", "", ""),
            ]
        );
        let moved = json!({ "type": "touch-move", "finger": 2, "byX": 0, "byY": -80, "ms": 500, "step": 14 });
        assert_eq!(commands[14], moved);
        assert_eq!(
            (&commands[13]["down"], &commands[15]["down"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(
            commands[12],
            json!({ "type": "button", "button": "left", "down": false, "step": 12 })
        );
        assert_eq!(commands[0]["holdMs"], 80);
        assert_eq!(commands[5]["toPath"], "Workspace.Crate");
    }

    #[test]
    fn a_walk_and_a_look_take_a_path_or_a_point() {
        let read = |action: Value| {
            virtual_input_commands(&[serde_json::from_value(action).unwrap()], 2, true)
        };
        let walk = |targets: Value, ms: u64| {
            json!([{
                "type": "go",
                "ms": ms,
                "walk": { "targets": targets, "timeout": ms as f64 / 1000., "speedMultiplier": 1 },
                "step": 3,
            }])
        };
        for (action, wanted) in [
            (
                json!({ "action": "go", "path": "Workspace.Counter" }),
                walk(json!(["Workspace.Counter"]), 60_000),
            ),
            (
                json!({ "action": "go", "path": "10,2,-5", "ms": 90_000 }),
                walk(json!([[10., 2., -5.]]), 90_000),
            ),
            (
                json!({ "action": "look", "path": "Workspace.Sign" }),
                json!([{ "type": "look", "path": "Workspace.Sign", "step": 3 }]),
            ),
            (
                json!({ "action": "look", "path": "1,2,3" }),
                json!([{ "type": "look", "at": [1., 2., 3.], "step": 3 }]),
            ),
        ] {
            assert_eq!(json!(read(action).unwrap()), wanted);
        }
        let refusal = read(json!({ "action": "go", "path": "Workspace.Gate", "ms": 400_000 }));
        assert!(refusal.unwrap_err().to_string().contains("rbx go -t"));
        assert!(read(json!({ "action": "look" })).is_err());
    }

    #[test]
    fn resolve_gamepad_action_validates_axis_ranges() {
        let stick = |x: f32, y: f32| InputAction {
            action: InputActionKind::Stick,
            key: None,
            text: None,
            path: None,
            x: None,
            y: None,
            to_path: None,
            to_x: None,
            to_y: None,
            of_width: None,
            to_of_width: None,
            button: None,
            ms: None,
            stick: Some("L".to_string()),
            trigger: None,
            optional: false,
            actionable: false,
            axis_x: Some(x),
            axis_y: Some(y),
            value: None,
            finger: None,
            by_x: None,
            by_y: None,
        };
        let trigger = |value: f32| InputAction {
            action: InputActionKind::Trigger,
            stick: None,
            trigger: Some("R2".to_string()),
            value: Some(value),
            ..stick(0.0, 0.0)
        };

        assert_eq!(
            resolve_gamepad_action(&stick(-1.0, 1.0)).unwrap().name,
            "Thumbstick1"
        );
        assert_eq!(
            resolve_gamepad_action(&trigger(0.0)).unwrap().name,
            "ButtonR2"
        );
        assert_eq!(
            resolve_gamepad_action(&trigger(1.0)).unwrap().name,
            "ButtonR2"
        );

        for bad in [
            stick(1.5, 0.0),
            stick(0.0, -1.1),
            stick(f32::NAN, 0.0),
            stick(0.0, f32::INFINITY),
            trigger(-0.1),
            trigger(1.1),
            trigger(f32::NAN),
        ] {
            assert!(resolve_gamepad_action(&bad).is_err());
        }
    }
}
