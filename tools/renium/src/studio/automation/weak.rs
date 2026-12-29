//! One player of a test on a line that carries little, or on a slower
//! processor. Both need a process of its own for that player: an ordinary Play
//! has it in the one of its server and Edit window.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::test_processes::{studio_process_table, test_descendants};
use super::*;
use crate::app::update::process_start_identity;
use crate::studio::native::serializer::{Weaken, weaken};
use crate::system::LockRecover;
use anyhow::ensure;

/// Megabits a second to and from the player, 0 for as much as there is, and how
/// many times slower it works.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weak {
    pub(super) in_rate: f64,
    pub(super) out_rate: f64,
    pub(super) slower: f64,
}

impl Weak {
    pub(super) const NOT: Self = Self {
        in_rate: 0.0,
        out_rate: 0.0,
        slower: 1.0,
    };

    pub(super) fn is_limited(self) -> bool {
        self != Self::NOT
    }

    pub(super) fn has_line(self) -> bool {
        self.in_rate > 0.0 || self.out_rate > 0.0
    }

    pub(super) fn write(self, settings: &mut Value) {
        for (name, value, none) in [
            ("inRate", self.in_rate, 0.0),
            ("outRate", self.out_rate, 0.0),
            ("slower", self.slower, 1.0),
        ] {
            if value != none {
                settings[name] = json!(value);
            }
        }
    }
}

/// The weak players, by their process and when it started, each with the
/// process of its server and the port it has there.
type Players = HashMap<(u32, String), (Weak, u32, u16)>;
static PLAYERS: Mutex<Option<Players>> = Mutex::new(None);

fn key(pid: u32) -> Option<(u32, String)> {
    Some((pid, process_start_identity(pid)?))
}

fn known(pid: u32) -> Option<(Weak, u32, u16)> {
    let players = PLAYERS.lock_recover();
    let players = players.as_ref().filter(|players| !players.is_empty())?;
    players.get(&key(pid)?).copied()
}

pub(super) fn of(pid: u32) -> Weak {
    known(pid).map_or(Weak::NOT, |(weak, ..)| weak)
}

/// Whether an earlier process of Renium may have changed that player.
pub(super) fn was_there_before(pid: u32) -> bool {
    let started = crate::studio::diagnosis::studio_process_started_unix;
    started(pid).is_none_or(|player| started(std::process::id()).is_none_or(|own| player <= own))
}

/// What the numbers of a player's process are to be read with.
pub(super) fn note(pid: u32) -> Option<String> {
    let slower = of(pid).slower;
    (slower > 1.0).then(|| {
        format!(
            "this player works {slower} times slower than this computer (`rbx pf`): script and frame times, also ones the game takes itself, are those of the slow player"
        )
    })
}

fn rate(megabits: f64) -> f64 {
    megabits * 1e6 / 8.0
}

pub(super) const OWN_PROCESS: &str = "In an ordinary Play the player is in one process with its server and Edit window. A slow line or processor needs one with a window of its own: `rbx play -r -p 1 --mode play`";

/// Gives the player in the process `pid` what `wanted` says, beside the server
/// in `server`. With `anew` also what this process of Renium takes for done,
/// as an earlier one may have changed the player.
pub(super) fn set(pid: u32, server: u32, wanted: Weak, anew: bool) -> Result<()> {
    let (before, _, mut port) = known(pid).unwrap_or((Weak::NOT, server, 0));
    if wanted == before && !anew {
        return Ok(());
    }
    ensure!(pid != server, OWN_PROCESS);
    if anew || wanted.in_rate != before.in_rate || wanted.out_rate != before.out_rate {
        if port == 0 {
            port = weaken(pid, Weaken::OwnPort)?[0] as u16;
            ensure!(
                port != 0,
                "The player sends nothing to its server, so its line cannot be found"
            );
        }
        let line = |port, megabits| Weaken::Line {
            port,
            rate: rate(megabits),
        };
        weaken(server, line(port, wanted.in_rate))?;
        weaken(pid, line(0, wanted.out_rate))?;
    }
    if anew || wanted.slower != before.slower {
        let times = wanted.slower;
        weaken(pid, Weaken::Slower { times })?;
    }
    let mut players = PLAYERS.lock_recover();
    let players = players.get_or_insert_default();
    players.retain(|(pid, _), _| crate::daemon::is_process_alive(*pid));
    if let Some(key) = key(pid) {
        players.insert(key, (wanted, server, port));
    }
    Ok(())
}

/// What the line to a player did so far.
pub(super) fn line(pid: u32) -> Option<Value> {
    let (weak, server, port) = known(pid)?;
    if weak.in_rate <= 0.0 {
        return None;
    }
    let [carried, rest] = weaken(server, Weaken::Told { port }).ok()?;
    Some(json!({
        "carriedKB": carried as u32,
        "lostPackets": rest as u32,
        "waitsMs": rest >> 32,
    }))
}

/// More than a player gets that only stays connected.
pub(super) const IDLE_KB: u32 = 20;

/// The KB that a server sent to all its players over slow lines.
pub(super) fn carried(server: u32) -> u32 {
    weaken(server, Weaken::Told { port: 0 }).map_or(0, |[carried, _]| carried as u32)
}

const MOST_SECONDS: u32 = 900;

/// The KB that the line to a player carried in each second, and how many
/// seconds ago the first one of these began.
pub(super) fn seconds(pid: u32) -> Option<(Vec<u16>, f64)> {
    let (weak, server, port) = known(pid)?;
    if weak.in_rate <= 0.0 {
        return None;
    }
    let [told, _] = weaken(server, Weaken::Told { port }).ok()?;
    let age = (told >> 32) as f64 / 1000.0;
    let whole = age as u32;
    let mut first = whole.saturating_sub(MOST_SECONDS);
    let left_out = f64::from(first);
    let mut seconds = Vec::new();
    while first < whole {
        for eight in weaken(server, Weaken::Seconds { port, first }).ok()? {
            seconds.extend([0, 16, 32, 48].map(|at| (eight >> at) as u16));
        }
        first += 8;
    }
    seconds.truncate((whole - left_out as u32) as usize);
    Some((seconds, age - left_out))
}

/// While it lives, a server that starts from the Edit window `edit` sends to
/// everybody at `in_rate`, from the first packet of a join on.
pub(super) struct Joins {
    ended: Arc<AtomicBool>,
    limited: Arc<AtomicBool>,
}

impl Drop for Joins {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Relaxed);
    }
}

impl Joins {
    /// Why the players of a new test did not join over a slow line, if so.
    pub(super) fn problem(&self, connected: &Value) -> Option<String> {
        let mut players = connected.as_object().into_iter().flatten();
        let failed = players.find_map(|(_, told)| told.as_str()?.strip_prefix("error: "));
        match failed {
            Some(error) => Some(format!("the line is not slow, only its delay, jitter and loss are there: {error}")),
            None if self.limited.load(Ordering::Relaxed) => None,
            None => Some("the line is slow now, but the join went at full speed: Renium could not limit the server in time".into()),
        }
    }
}

pub(super) fn joins(edit: u32, in_rate: f64) -> Joins {
    let [ended, limited] = [false; 2].map(|no| Arc::new(AtomicBool::new(no)));
    let (over, done) = (Arc::clone(&ended), Arc::clone(&limited));
    let old = test_servers(edit);
    thread::spawn(move || {
        while !over.load(Ordering::Relaxed) {
            for server in test_servers(edit) {
                let line = Weaken::Line {
                    port: 0,
                    rate: rate(in_rate),
                };
                if !old.contains(&server) && weaken(server, line).is_ok() {
                    done.store(true, Ordering::Relaxed);
                    return;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    Joins { ended, limited }
}

fn test_servers(edit: u32) -> Vec<u32> {
    let table = studio_process_table();
    let of_edit = test_descendants(&table, edit);
    (table.iter())
        .filter(|process| process.test_role == Some(BRIDGE_ROLE_PLAY_SERVER))
        .map(|process| process.pid)
        .filter(|pid| of_edit.contains(pid))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_not_slow_is_told() {
        let joins = |limited| Joins {
            ended: Arc::default(),
            limited: Arc::new(AtomicBool::new(limited)),
        };
        let slow = json!({"Player1": "slow", "Player2": "slow"});
        assert_eq!(joins(true).problem(&slow), None);
        assert!(joins(false).problem(&slow).unwrap().contains("the join"));
        let failed = json!({"Player1": "slow", "Player2": "error: no helper"});
        let told = joins(true).problem(&failed).unwrap();
        assert!(told.contains("not slow") && told.ends_with("no helper"));
    }
}
