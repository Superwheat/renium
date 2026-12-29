use serde::{Deserialize, Serialize};

/// What a process of a test is asked about a weak player.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) enum Weaken {
    /// What it sends to `port` goes at `rate` bytes a second, and at any speed
    /// with 0. Port 0 stands for all that have no line of their own.
    Line { port: u16, rate: f64 },
    /// The port it sends from, or 0.
    OwnPort,
    /// The bytes that went to `port`, or to all with 0, and below the
    /// milliseconds that a packet waits now the number of lost ones.
    Told { port: u16 },
    /// It works so many times slower.
    Slower { times: f64 },
}

#[cfg(not(target_os = "linux"))]
impl Weaken {
    pub(super) fn plain(self) -> (u32, u16, f64) {
        match self {
            Self::Line { port, rate } => (0, port, rate),
            Self::OwnPort => (1, 0, 0.0),
            Self::Told { port } => (2, port, 0.0),
            Self::Slower { times } => (3, 0, times),
        }
    }
}
