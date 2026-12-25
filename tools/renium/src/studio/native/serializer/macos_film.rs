//! Studio hands Renium the pictures it draws, for as long as a `FilmHook` lives.
use super::*;
use crate::studio::film::Clock;

const FILM_REQUEST: u32 = 8;
const PROBE: u32 = 1;

pub(crate) struct FilmHook(u32);

impl FilmHook {
    /// `memory` is the name of what the pictures go to.
    pub(crate) fn start(pid: u32, memory: &str, fps: f64) -> Result<(Self, Clock)> {
        super::super::probes::run(pid, "", NativeOperation::Recording)?;
        let numbers = [fps.to_bits(), std::process::id().into()];
        ask_helper(pid, FILM_REQUEST, 0, numbers, &[0; 16], memory.as_bytes())?;
        Ok((Self(pid), Clock::now()))
    }
}

impl Drop for FilmHook {
    fn drop(&mut self) {
        let _ = ask_helper(self.0, FILM_REQUEST, 0, [0; 2], &[0; 16], &[]);
    }
}

pub(super) fn probe(pid: u32) -> Result<serde_json::Value> {
    ask_helper(pid, FILM_REQUEST, PROBE, [0; 2], &[0; 16], &[])?;
    Ok(serde_json::json!({"contract": "drawables of Metal; no engine offsets"}))
}
