//! What the native operations on Studio's Windows program take and give. On
//! Linux it goes to and from the helper in Wine.
use serde::{Deserialize, Serialize};

pub(crate) const CREATED_ROW: usize = 56;
#[cfg(windows)]
pub(super) const CAPTURE_ROW_SIZE: usize = 72;

pub(crate) struct NativeCapture {
    pub attempts: usize,
    pub bytes: Vec<u8>,
    /// Headerless 72-byte rows: native UniqueId[16], NUL/zero-padded debug ID[48],
    /// LE parent row u32, reserved zero u32. Selected roots come first in request
    /// order with parent=u32::MAX; remaining rows are breadth-first, in engine
    /// child order, and every parent precedes its children. These are identities,
    /// not creation/ownership receipts. Includes selected roots themselves, not Game.
    pub identities: Vec<u8>,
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
