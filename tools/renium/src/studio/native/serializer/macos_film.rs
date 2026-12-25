//! Studio hands over no pictures here: a recording copies what its window shows.
use super::*;
use crate::studio::film::Clock;

pub(crate) enum FilmHook {}

impl FilmHook {
    pub(crate) fn start(_: u32, _: &str, _: f64) -> Result<(Self, Clock)> {
        bail!("a recording copies the window on macOS")
    }
}
