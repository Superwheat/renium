//! The gamepad, keys and mouse buttons of a Play client. Rodium plays
//! them itself, and in a Studio with a window its VirtualInputManager does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::super::functions::{self, Played};
use super::super::gamepad::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, HeldControls,
    NativeInput,
};
use super::properties::input::InputManager;
use crate::studio::headless::{self, View};
use crate::system::LockRecover;

const LIMIT: Duration = Duration::from_secs(3);
const RELEASE_LIMIT: Duration = Duration::from_secs(1);
const CLEANUP_LIMIT: Duration = Duration::from_millis(400);

#[derive(Clone)]
enum Player {
    View(View),
    Manager(Arc<Mutex<InputManager>>),
}

struct Client {
    player: Player,
    /// Whether this process connected a gamepad to a `Manager`.
    connected: bool,
    slot: Option<String>,
    held: HeldControls,
    native_held: Vec<NativeInput>,
}

/// The clients that got input, by the id of their runtime.
static CLIENTS: Mutex<BTreeMap<String, Client>> = Mutex::new(BTreeMap::new());

fn with<T>(runtime: &str, act: impl FnOnce(&mut Client) -> T) -> Option<T> {
    CLIENTS.lock_recover().get_mut(runtime).map(act)
}

fn player_of(runtime: &str) -> Result<Player> {
    with(runtime, |client| client.player.clone()).context("The Play client has no gamepad yet")
}

fn play(manager: &Mutex<InputManager>, played: Played, limit: Duration) -> Result<()> {
    manager.lock_recover().play(played, limit)
}

impl Player {
    fn connect(&self, connect: bool, limit: Duration) -> Result<()> {
        match self {
            // It connects with its first event.
            Self::View(view) if connect => view.play(&[json!({ "key": "Thumbstick1" })]),
            Self::View(_) => bail!("Rodium's gamepad stays connected until the test ends"),
            Self::Manager(manager) => play(manager, functions::gamepad_connection(connect), limit),
        }
    }

    /// An error comes with the number of its action.
    fn act(
        &self,
        actions: &[(usize, GamepadAction)],
        limit: Duration,
    ) -> std::result::Result<(), (usize, anyhow::Error)> {
        let manager = match self {
            Self::Manager(manager) => manager,
            Self::View(view) => {
                let first = actions.first().map_or(0, |(step, _)| *step);
                let events = actions.iter().map(|(_, action)| event(*action));
                let played = view.play(&events.collect::<Vec<_>>());
                return played.map_err(|error| (first, error));
            }
        };
        for (step, action) in actions {
            if let GamepadAction::Wait { ms } = action {
                std::thread::sleep(Duration::from_millis(*ms));
            }
            if let Some(played) = functions::gamepad_action(*action) {
                play(manager, played, limit).map_err(|error| (*step, error))?;
            }
        }
        Ok(())
    }

    fn press(&self, inputs: &[NativeInput], down: bool, limit: Duration) -> Result<()> {
        match self {
            Self::View(view) => {
                let events = inputs.iter().map(|input| native_event(input, down));
                view.play(&events.collect::<Vec<_>>())
            }
            Self::Manager(manager) => inputs
                .iter()
                .try_for_each(|input| play(manager, functions::native_input(input, down), limit)),
        }
    }
}

pub(crate) fn live_gamepad(_: u32, runtime: &str) -> Result<Option<String>> {
    Ok(with(runtime, |client| client.slot.clone()).flatten())
}

pub(crate) fn open_native_input(pid: u32, runtime: &str, init: &GamepadInitialState) -> Result<()> {
    let manager = InputManager::of(pid, &init.place_name, &init.nonce);
    let player = match (manager, headless::of(pid)) {
        (Ok(manager), _) => Player::Manager(Arc::new(Mutex::new(manager))),
        // An older Studio without a window takes a player's input only from
        // the program that runs it.
        (Err(_), Some(session)) if !init.player_name.is_empty() => {
            Player::View(session.view(pid, true)?)
        }
        (Err(error), _) => return Err(error),
    };
    let client = Client {
        player,
        connected: false,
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
    if player_of(runtime).is_err() {
        open_native_input(pid, runtime, init)?;
    }
    if let Some(slot) = live_gamepad(pid, runtime)? {
        return Ok(GamepadSessionReady::Connected(slot));
    }
    if let Some(slot) = &init.existing_slot {
        with(runtime, |client| {
            client.connected = true;
            client.slot = Some(slot.clone());
            init.held.iter().for_each(|held| client.held.note(*held));
        });
        return Ok(GamepadSessionReady::Connected(slot.clone()));
    }
    set_gamepad_connected(pid, runtime, true)?;
    Ok(GamepadSessionReady::NeedsSlotDetection)
}

pub(crate) fn set_gamepad_slot(_: u32, runtime: &str, slot: &str) -> Result<()> {
    with(runtime, |client| client.slot = Some(slot.to_owned()));
    Ok(())
}

pub(crate) fn set_gamepad_connected(_: u32, runtime: &str, connected: bool) -> Result<()> {
    player_of(runtime)?.connect(connected, LIMIT)?;
    with(runtime, |client| {
        client.connected = connected;
        client.slot = None;
        client.held = HeldControls::default();
    });
    Ok(())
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
    let player = player_of(runtime).map_err(|error| (first, error))?;
    let played = player.act(actions, LIMIT);
    let failed = played.as_ref().err().map(|(step, _)| *step);
    let report = with(runtime, |client| {
        for (step, action) in actions {
            if failed.is_none_or(|failed| *step < failed) {
                client.held.note(*action);
            }
        }
        client.held.report(client.slot.as_deref())
    });
    played.map(|()| report.unwrap_or_default())
}

pub(crate) fn release_gamepad_inputs(_: u32, runtime: &str) -> Result<bool> {
    let held = with(runtime, |client| {
        let releases = std::mem::take(&mut client.held).releases();
        (client.slot.is_some()).then(|| (client.player.clone(), releases))
    });
    let Some((player, releases)) = held.flatten() else {
        return Ok(false);
    };
    if !releases.is_empty() {
        let releases = releases.into_iter().map(|action| (0, action));
        (player.act(&releases.collect::<Vec<_>>(), RELEASE_LIMIT)).map_err(|(_, error)| error)?;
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
    let Ok(player) = player_of(runtime) else {
        return Ok(false);
    };
    with(runtime, |client| {
        client.native_held.retain(|held| held.name != input.name);
        if down {
            client.native_held.push(input.clone());
        }
    });
    player.press(std::slice::from_ref(input), down, LIMIT)?;
    Ok(true)
}

pub(crate) fn release_native_inputs(runtime: &str) {
    let held = with(runtime, |client| {
        (
            client.player.clone(),
            std::mem::take(&mut client.native_held),
        )
    });
    if let Some((player, held)) = held.filter(|(_, held)| !held.is_empty()) {
        let _ = player.press(&held, false, RELEASE_LIMIT);
    }
}

pub(crate) fn prune_gamepad_sessions(active: &[String]) {
    (CLIENTS.lock_recover()).retain(|runtime, _| active.contains(runtime));
}

/// Rodium's gamepad goes with its test. A Studio with a window keeps
/// it for the next one unless it is taken away.
pub(crate) fn disconnect_gamepad_runtimes(runtimes: &[String]) {
    let mut clients = CLIENTS.lock_recover();
    let ended = runtimes
        .iter()
        .filter_map(|runtime| clients.remove(runtime));
    let ended = ended.collect::<Vec<_>>();
    drop(clients);
    for client in ended {
        if client.connected && matches!(client.player, Player::Manager(_)) {
            let _ = client.player.connect(false, CLEANUP_LIMIT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// Rodium with one client in it, which keeps what was played.
    fn rodium() -> (View, Arc<Mutex<Vec<Value>>>) {
        let pid = std::process::id();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let played = Arc::new(Mutex::new(Vec::new()));
        let keeps = Arc::clone(&played);
        std::thread::spawn(move || {
            for client in server.incoming() {
                let client = client.unwrap();
                let mut lines = BufReader::new(&client).lines();
                let token = lines.next().unwrap().unwrap();
                let asked = lines.next().unwrap().unwrap();
                let asked = serde_json::from_str::<Value>(&asked).unwrap();
                assert_eq!(token, "the-token");
                let result = match asked["method"].as_str() {
                    Some("status") => json!({ "processes": [{ "name": "client", "pid": pid }] }),
                    _ => {
                        assert_eq!(asked["params"]["on"], "client");
                        let events = asked["params"]["events"].as_array().unwrap();
                        keeps.lock_recover().extend(events.iter().cloned());
                        json!({})
                    }
                };
                writeln!(&client, "{}", json!({ "id": 1, "result": result })).unwrap();
            }
        });
        let file = crate::tests::support::temp_dir("mac-gamepad").join("rodium.json");
        let ready = json!({ "port": port, "token": "the-token", "pid": pid });
        std::fs::write(&file, ready.to_string()).unwrap();
        (headless::Session(file).view(pid, true).unwrap(), played)
    }

    #[test]
    fn what_a_player_holds_in_rodium_is_let_go_of() {
        const CLIENT: &str = "a client in Rodium";
        let (view, played) = rodium();
        let events = || std::mem::take(&mut *played.lock_recover());
        let client = Client {
            player: Player::View(view),
            connected: false,
            slot: Some("Gamepad1".into()),
            held: HeldControls::default(),
            native_held: Vec::new(),
        };
        assert!(!release_gamepad_inputs(0, CLIENT).unwrap());
        CLIENTS.lock_recover().insert(CLIENT.into(), client);

        let (name, key_code) = ("ButtonA", 1000);
        let button = |pressed| GamepadAction::Button {
            name,
            key_code,
            pressed,
        };
        let stick = GamepadAction::Stick {
            name: "Thumbstick1",
            key_code: 1015,
            x: 0.5,
            y: -1.0,
        };
        let trigger = GamepadAction::Trigger {
            name: "ButtonR2",
            key_code: 1005,
            value: 0.25,
        };
        let actions = [button(true), GamepadAction::Wait { ms: 20 }, stick, trigger];
        let steps = actions.into_iter().enumerate().collect::<Vec<_>>();
        let Ok(held) = execute_gamepad_actions(0, CLIENT, &steps) else {
            panic!("it was not played")
        };
        assert_eq!(held.slot, "Gamepad1");
        assert_eq!(held.held_buttons, ["ButtonA"]);
        assert_eq!(
            events(),
            [
                json!({ "key": "ButtonA", "state": "down" }),
                json!({ "wait": 0.02 }),
                json!({ "key": "Thumbstick1", "at": [0.5, -1.0] }),
                json!({ "key": "ButtonR2", "at": [0.25] }),
            ]
        );
        assert!(release_gamepad_inputs(0, CLIENT).unwrap());
        assert_eq!(
            events(),
            [
                json!({ "key": "ButtonA", "state": "up" }),
                json!({ "key": "Thumbstick1", "at": [0.0, 0.0] }),
                json!({ "key": "ButtonR2", "at": [0.0] }),
            ]
        );
        assert!(release_gamepad_inputs(0, CLIENT).unwrap());
        assert!(events().is_empty(), "it let go of the same twice");

        let input = |name: &str, at| NativeInput {
            code: 1,
            name: name.into(),
            at,
        };
        let pressed = [
            input("W", None),
            input("MouseButton2", Some((3, 4))),
            input("MouseButton1", Some((5, 6))),
        ];
        for input in &pressed {
            assert!(send_native_input(0, CLIENT, input, true).unwrap());
        }
        assert!(send_native_input(0, CLIENT, &pressed[2], false).unwrap());
        let held = [
            json!({ "key": "W", "state": "down" }),
            json!({ "mouse": "right", "state": "down", "at": [3, 4] }),
        ];
        let left = |state| json!({ "mouse": "left", "state": state, "at": [5, 6] });
        let all = [&held[..], &[left("down"), left("up")]].concat();
        assert_eq!(events(), all);
        release_native_inputs(CLIENT);
        let let_go = held.map(|mut event| {
            event["state"] = "up".into();
            event
        });
        assert_eq!(events(), let_go);
        release_native_inputs(CLIENT);
        assert!(events().is_empty());
        CLIENTS.lock_recover().remove(CLIENT);
    }
}
