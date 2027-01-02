//! What a Play client's gamepad, keys and mouse buttons are told to do.
use std::collections::BTreeMap;

use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};

use crate::studio::input;

// UserInputService maps deviceId -> UserInputType and assigns the first free
// Gamepad1..Gamepad8 slot; 12345 sits outside Windows XInput's 0..3 ids.
pub(crate) const VIRTUAL_DEVICE_ID: i32 = 12345;

/// What Roblox calls a gamepad's button, stick or trigger.
type Control = &'static str;

fn control<'de, D: Deserializer<'de>>(source: D) -> Result<Control, D::Error> {
    let name = String::deserialize(source)?;
    input::resolve_gamepad_button(&name)
        .or_else(|| input::resolve_gamepad_stick(&name).ok())
        .map(|spec| spec.name)
        .ok_or_else(|| D::Error::custom(format!("No gamepad has {name}")))
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) enum GamepadAction {
    Button {
        #[serde(deserialize_with = "control")]
        name: Control,
        key_code: i32,
        pressed: bool,
    },
    Stick {
        #[serde(deserialize_with = "control")]
        name: Control,
        key_code: i32,
        x: f32,
        y: f32,
    },
    Trigger {
        #[serde(deserialize_with = "control")]
        name: Control,
        key_code: i32,
        value: f32,
    },
    Wait {
        ms: u64,
    },
}

impl GamepadAction {
    pub(crate) fn control(&self) -> Option<Control> {
        match *self {
            Self::Button { name, .. } | Self::Stick { name, .. } | Self::Trigger { name, .. } => {
                Some(name)
            }
            Self::Wait { .. } => None,
        }
    }

    /// The same button, stick or trigger let go.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn let_go(self) -> Option<Self> {
        Some(match self {
            Self::Button { name, key_code, .. } => Self::Button {
                name,
                key_code,
                pressed: false,
            },
            Self::Stick { name, key_code, .. } => Self::Stick {
                name,
                key_code,
                x: 0.0,
                y: 0.0,
            },
            Self::Trigger { name, key_code, .. } => Self::Trigger {
                name,
                key_code,
                value: 0.0,
            },
            Self::Wait { .. } => return None,
        })
    }
}

/// The buttons, sticks and triggers that a gamepad holds.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub(super) struct HeldControls(Vec<GamepadAction>);

#[cfg(not(target_os = "linux"))]
impl HeldControls {
    pub(super) fn note(&mut self, action: GamepadAction) {
        let let_go = action.let_go();
        self.0.retain(|held| held.let_go() != let_go);
        if let_go.is_some_and(|let_go| let_go != action) {
            self.0.push(action);
        }
    }

    /// What lets go of all of them.
    pub(super) fn releases(&self) -> Vec<GamepadAction> {
        self.0.iter().filter_map(|held| held.let_go()).collect()
    }

    pub(super) fn report(&self, slot: Option<&str>) -> GamepadStateReport {
        let mut report = GamepadStateReport {
            slot: slot.unwrap_or_default().to_owned(),
            ..GamepadStateReport::default()
        };
        for held in &self.0 {
            match *held {
                GamepadAction::Button { name, .. } => report.held_buttons.push(name.to_owned()),
                GamepadAction::Stick { name, x, y, .. } => {
                    report.sticks.insert(name.to_owned(), [x, y]);
                }
                GamepadAction::Trigger { name, value, .. } => {
                    report.triggers.insert(name.to_owned(), value);
                }
                GamepadAction::Wait { .. } => {}
            }
        }
        report.held_buttons.sort();
        report
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct GamepadInitialState {
    pub(crate) player_name: String,
    /// What the client's own place is called.
    pub(crate) place_name: String,
    pub(crate) nonce: String,
    pub(crate) existing_slot: Option<String>,
    pub(crate) held: Vec<GamepadAction>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum GamepadSessionReady {
    Connected(String),
    NeedsSlotDetection,
}

/// A key code, or a mouse button at a point of the client's window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct NativeInput {
    pub(crate) code: i32,
    /// What Roblox calls it.
    pub(crate) name: String,
    pub(crate) at: Option<(i32, i32)>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct GamepadStateReport {
    pub(crate) slot: String,
    pub(crate) held_buttons: Vec<String>,
    pub(crate) sticks: BTreeMap<String, [f32; 2]>,
    pub(crate) triggers: BTreeMap<String, f32>,
}
