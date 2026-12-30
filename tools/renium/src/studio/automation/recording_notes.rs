//! What Renium knows of a film beyond its pictures, kept at the end of the
//! file itself, where every player skips it.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::recording_jumps::Jump;

/// A box of a kind of its own, which is this name.
const NAME: &[u8; 24] = b"uuidrenium-notes-of-film";
const LARGEST: u64 = 1 << 24;

#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Notes {
    /// What `workspace:GetServerTimeNow()` said when the film began, 0 where no
    /// game ran.
    pub(super) server_time: f64,
    /// The graphics level it was drawn at, 0 where Studio chose.
    pub(super) level: Option<u8>,
    pub(super) jumps: Vec<Jump>,
}

/// A graphics level as an answer tells it.
pub(super) fn level_said(level: u8) -> Value {
    match level {
        0 => json!("automatic"),
        level => json!(level),
    }
}

impl Notes {
    /// From when to when it runs by the clock of its game.
    pub(super) fn game_time(&self, duration_ms: u64) -> Option<[f64; 2]> {
        let ends = self.server_time + duration_ms as f64 / 1000.0;
        let thousandths = |time: f64| (time * 1000.0).round() / 1000.0;
        (self.server_time > 0.0).then(|| [self.server_time, ends].map(thousandths))
    }

    pub(super) fn add_to(&self, film: &Path) -> Result<()> {
        let notes = serde_json::to_vec(self)?;
        let size = u32::try_from(4 + NAME.len() + notes.len())?;
        let mut film = File::options().append(true).open(film)?;
        film.write_all(&[&size.to_be_bytes(), &NAME[..], &notes].concat())?;
        Ok(film.sync_all()?)
    }

    /// Those of a film that has some.
    pub(super) fn of(film: &Path) -> Option<Self> {
        let mut film = File::open(film).ok()?;
        let (mut at, end) = (0, film.metadata().ok()?.len());
        while at + 8 <= end {
            let mut head = Vec::new();
            film.seek(SeekFrom::Start(at)).ok()?;
            (&film).take(28).read_to_end(&mut head).ok()?;
            let size = match u32::from_be_bytes(head[..4].try_into().ok()?) {
                1 => u64::from_be_bytes(head.get(8..16)?.try_into().ok()?),
                size => size.into(),
            };
            if head[4..] == NAME[..] {
                let mut notes = Vec::new();
                film.take(size.min(LARGEST)).read_to_end(&mut notes).ok()?;
                return serde_json::from_slice(&notes).ok();
            }
            at += size.max(8);
        }
        None
    }
}
