//! Studio hands Renium the pictures it draws, for as long as a `FilmHook` lives.
use super::*;
use crate::studio::film::{Clock, Kind};

const FILM_REQUEST: u32 = 8;
const PROBE: u32 = 1;
const LIMIT: u32 = 3;

pub(crate) struct FilmHook {
    pid: u32,
    memory: String,
}

impl FilmHook {
    /// `memory` is the name of what the pictures go to.
    pub(crate) fn start(pid: u32, memory: &str, fps: f64) -> Result<(Self, Clock)> {
        // Without it a film still takes what Studio draws.
        let _ = tell_limit(pid);
        Ok((Self::of(pid, memory, fps, Kind::Film)?, Clock::now()))
    }

    /// One picture with all its colors goes to `memory`, or none while the
    /// window keeps the one it shows.
    pub(crate) fn single(pid: u32, memory: &str, kind: Kind) -> Result<Self> {
        Self::of(pid, memory, 60.0, kind)
    }

    fn of(pid: u32, memory: &str, fps: f64, kind: Kind) -> Result<Self> {
        super::super::probes::run(pid, "", NativeOperation::Recording)?;
        let numbers = [fps.to_bits(), std::process::id().into()];
        ask_helper(
            pid,
            FILM_REQUEST,
            kind as u32 * 2,
            numbers,
            &[0; 16],
            memory.as_bytes(),
        )?;
        let memory = memory.to_string();
        Ok(Self { pid, memory })
    }
}

/// Where Studio keeps how many pictures it draws a second at most.
fn tell_limit(pid: u32) -> Result<()> {
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    let numbers = [0, build.frame_limit()? - build.image.base];
    ask_helper(pid, FILM_REQUEST, LIMIT, numbers, &build.image.uuid, &[]).map(drop)
}

impl Drop for FilmHook {
    fn drop(&mut self) {
        let memory = self.memory.as_bytes();
        let _ = ask_helper(self.pid, FILM_REQUEST, 0, [0; 2], &[0; 16], memory);
    }
}

pub(super) fn probe(pid: u32) -> Result<serde_json::Value> {
    ask_helper(pid, FILM_REQUEST, PROBE, [0; 2], &[0; 16], &[])?;
    Ok(serde_json::json!({"contract": "drawables of Metal; no engine offsets"}))
}

#[cfg(test)]
#[test]
fn a_window_keeps_its_picture_while_others_are_drawn_and_taken() {
    assert!(
        crate::tests::support::native_test("renium-film-test")
            .status()
            .expect("run macOS picture regression")
            .success()
    );
}
