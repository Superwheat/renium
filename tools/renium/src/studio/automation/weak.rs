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
        crate::system::cores::stay(pid, times > 1.0);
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
/// everybody at the rate of `every`, from the first packet of a join on, and
/// each player that starts works slower from its own first packet on.
pub(super) struct Joins {
    ended: Arc<AtomicBool>,
    /// The line of the server, and the processors of all the players.
    late: [Arc<AtomicBool>; 2],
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
        let [line, processor] = self
            .late
            .each_ref()
            .map(|late| late.load(Ordering::Relaxed));
        match failed {
            Some(error) => Some(format!("nothing is slow there, and only delay, jitter and loss of `--net` are as asked: {error}")),
            None if line => Some("the line is slow now, but the join went at full speed: Renium could not limit the server in time".into()),
            None if processor => Some("the player is slow now, but it joined at full speed: Renium did not see its join in time".into()),
            None => None,
        }
    }
}

/// For `players` that join a test of the Edit window `edit`, a new one or the
/// one that runs.
pub(super) fn joins(edit: u32, players: u32, every: network::Every) -> Joins {
    let in_rate = every.rates().map(|(rate, _)| rate);
    let late = [in_rate.is_some(), every.slower.is_some()];
    let late = late.map(|awaited| Arc::new(AtomicBool::new(awaited)));
    let ended = Arc::<AtomicBool>::default();
    let (over, [server_late, player_late]) = (Arc::clone(&ended), late.clone());
    let mut old = test_windows(edit).map(|pid| pid.0).collect::<Vec<_>>();
    thread::spawn(move || {
        let mut left = players;
        let awaited = || server_late.load(Ordering::Relaxed) || player_late.load(Ordering::Relaxed);
        while awaited() && !over.load(Ordering::Relaxed) {
            for (pid, role) in test_windows(edit) {
                if old.contains(&pid) {
                    continue;
                }
                if role == BRIDGE_ROLE_PLAY_SERVER {
                    let line = in_rate.map(|in_rate| Weaken::Line {
                        port: 0,
                        rate: rate(in_rate),
                    });
                    if line.is_some_and(|line| weaken(pid, line).is_ok()) {
                        server_late.store(false, Ordering::Relaxed);
                        old.push(pid);
                    }
                } else if let Some(times) = every.slower
                    && weaken(pid, Weaken::JoinsSlower { times }).is_ok()
                {
                    old.push(pid);
                    left = left.saturating_sub(1);
                    player_late.store(left > 0, Ordering::Relaxed);
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    Joins { ended, late }
}

fn test_windows(edit: u32) -> impl Iterator<Item = (u32, &'static str)> {
    let table = studio_process_table();
    let of_edit = test_descendants(&table, edit);
    (table.into_iter())
        .filter_map(|process| Some((process.pid, process.test_role?)))
        .filter(move |(pid, _)| of_edit.contains(pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_player_is_known_by_its_process_and_told_with_its_numbers() {
        let own = std::process::id();
        assert_eq!((of(own), note(own)), (Weak::NOT, None));
        let slow = Weak {
            slower: 4.0,
            ..Weak::NOT
        };
        let told = set(own, own, slow, false).unwrap_err();
        assert_eq!(told.to_string(), OWN_PROCESS);
        assert_eq!(of(own), Weak::NOT, "what failed is not taken for done");

        let mut players = PLAYERS.lock_recover();
        let known = players.get_or_insert_default();
        known.insert(key(own).unwrap(), (slow, 1, 0));
        drop(players);
        assert_eq!(of(own), slow);
        assert!(
            note(own)
                .unwrap()
                .contains("works 4 times slower than this computer")
        );
        assert!(line(own).is_none() && seconds(own).is_none());
        set(own, own, slow, false).expect("it is so slow already");
        *PLAYERS.lock_recover() = None;

        let mut settings = json!({});
        slow.write(&mut settings);
        assert_eq!(settings, json!({"slower": 4.0}));
        let line = Weak {
            in_rate: 2.0,
            ..slow
        };
        line.write(&mut settings);
        assert_eq!(settings, json!({"slower": 4.0, "inRate": 2.0}));
        assert_eq!(
            [Weak::NOT, slow, line].map(|weak| (weak.is_limited(), weak.has_line())),
            [(false, false), (true, false), (true, true)]
        );
        assert_eq!(rate(8.0), 1e6, "bytes a second");
    }

    #[test]
    fn a_line_that_is_not_slow_is_told() {
        let joins = |line, processor| Joins {
            ended: Arc::default(),
            late: [line, processor].map(|late| Arc::new(AtomicBool::new(late))),
        };
        let slow = json!({"Player1": "slow", "Player2": "slow"});
        assert_eq!(joins(false, false).problem(&slow), None);
        assert!(
            joins(true, false)
                .problem(&slow)
                .unwrap()
                .contains("the join")
        );
        let fast = joins(false, true).problem(&slow).unwrap();
        assert!(fast.contains("joined at full speed"));
        let failed = json!({"Player1": "slow", "Player2": "error: no helper"});
        let told = joins(false, false).problem(&failed).unwrap();
        assert!(told.contains("nothing is slow") && told.ends_with("no helper"));
    }
}
