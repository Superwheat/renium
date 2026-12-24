//! What the native operations on Studio's Windows program take and give. On
//! Linux it goes to and from the helper in Wine.
use std::collections::BTreeMap;

use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};

use crate::studio::input;

pub(crate) const CREATED_ROW: usize = 56;
#[cfg(windows)]
pub(super) const CAPTURE_ROW_SIZE: usize = 72;

#[derive(Clone, Copy)]
pub(crate) struct NativePropertyPath<'a> {
    pub(crate) segments: &'a [String],
    pub(crate) ordinals: &'a [usize],
}

pub(crate) struct NativeCaptureRoot<'a> {
    pub path: NativePropertyPath<'a>,
    pub descendants: bool,
    /// GetDebugId(32) from the caller's existing row; paths alone cannot detect
    /// a deleted instance replaced by an identically named sibling.
    pub expected_debug_id: &'a str,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub(crate) enum NativeCaptureRootResult {
    Captured {
        identity_row: usize,
        sibling_index: usize,
        /// Always true until a nonrecursive serializer ABI is discovered.
        subtree: bool,
        /// Same 72-byte identity record as capture.identities; parent=MAX.
        parent: Vec<u8>,
    },
    Missing,
    Moved,
}

pub(crate) struct NativeCapture {
    pub attempts: usize,
    pub bytes: Vec<u8>,
    /// Headerless 72-byte rows: native UniqueId[16], NUL/zero-padded debug ID[48],
    /// LE parent row u32, reserved zero u32. Selected roots come first in request
    /// order with parent=u32::MAX; remaining rows are breadth-first, in engine
    /// child order, and every parent precedes its children. These are identities,
    /// not creation/ownership receipts. Includes selected roots themselves, not Game.
    pub identities: Vec<u8>,
    #[allow(dead_code)]
    pub roots: Vec<NativeCaptureRootResult>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct NativeReadReceipt {
    pub status: u32,
    pub state: u32,
    pub error: String,
    pub created: Vec<u8>,
    pub engine_removed: Vec<u32>,
    pub engine_created: Vec<String>,
}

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
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct GamepadInitialState {
    pub(crate) player_name: String,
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
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct NativeInput {
    pub(crate) code: i32,
    pub(crate) at: Option<(i32, i32)>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct GamepadStateReport {
    pub(crate) slot: String,
    pub(crate) held_buttons: Vec<String>,
    pub(crate) sticks: BTreeMap<String, [f32; 2]>,
    pub(crate) triggers: BTreeMap<String, f32>,
}

/// A root of a capture on its way to the helper.
#[derive(Deserialize, Serialize)]
pub(super) struct PassedRoot {
    segments: Vec<String>,
    ordinals: Vec<usize>,
    descendants: bool,
    expected_debug_id: String,
}

#[cfg(windows)]
impl PassedRoot {
    pub(super) fn lend(&self) -> NativeCaptureRoot<'_> {
        NativeCaptureRoot {
            path: NativePropertyPath {
                segments: &self.segments,
                ordinals: &self.ordinals,
            },
            descendants: self.descendants,
            expected_debug_id: &self.expected_debug_id,
        }
    }
}

#[cfg(target_os = "linux")]
impl From<&NativeCaptureRoot<'_>> for PassedRoot {
    fn from(root: &NativeCaptureRoot<'_>) -> Self {
        Self {
            segments: root.path.segments.to_vec(),
            ordinals: root.path.ordinals.to_vec(),
            descendants: root.descendants,
            expected_debug_id: root.expected_debug_id.to_owned(),
        }
    }
}
