use serde::{Deserialize, Serialize};

/// What a process of a test is asked about a weak player.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) enum Weaken {
    /// What it sends to `port` goes at `rate` bytes a second, and at any speed
    /// with 0. Port 0 stands for all that have no line of their own.
    Line { port: u16, rate: f64 },
    /// The port it sends from, or 0.
    OwnPort,
    /// The KB that went to `port`, or to all with 0, below the milliseconds
    /// since the first packet, and the lost packets below the milliseconds that
    /// one waits now.
    Told { port: u16 },
    /// The KB of eight seconds from `first` on, 16 bits each.
    Seconds { port: u16, first: u32 },
    /// It works so many times slower.
    Slower { times: f64 },
    /// The same from the next packet on that it sends.
    JoinsSlower { times: f64 },
}

#[cfg(not(target_os = "linux"))]
impl Weaken {
    pub(super) fn plain(self) -> (u32, u16, f64) {
        match self {
            Self::Line { port, rate } => (0, port, rate),
            Self::OwnPort => (1, 0, 0.0),
            Self::Told { port } => (2, port, 0.0),
            Self::Slower { times } => (3, 0, times),
            Self::JoinsSlower { times } => (3, 1, times),
            Self::Seconds { port, first } => (4, port, first.into()),
        }
    }
}
