use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::batch::Queued;
use super::{OwnedSteps, option_value};
use crate::project::config::try_resolve_project_path;
use crate::project::experience::resolve_experience_place;
use crate::system::LockRecover;
use crate::system::files::canonical_path;

/// No agent begins a call sooner than this after the answer it read.
pub(super) const FASTEST_AGENT_TURN: Duration = Duration::from_millis(300);

/// When the agent began to write a call that came in at `came`. In 72 games
/// agents wrote 300 to 400 characters in a second: this tells 97 of 100 calls
/// sent together from 93 of 100 sent after a look at the answer.
pub(super) fn begun(came: Instant, arguments: &Value) -> Instant {
    let written = arguments.to_string().len() as f64 / 300.0;
    came.checked_sub(Duration::from_secs_f64(written))
        .unwrap_or(came)
}

struct Place {
    folder: PathBuf,
    name: String,
}

impl Place {
    fn of(name: &str, cwd: &Path) -> Self {
        let cwd = canonical_path(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let project = try_resolve_project_path(None, Some(&cwd)).ok().flatten();
        Self {
            name: match resolve_experience_place(&cwd, Some(name)) {
                Ok(Some(place)) => place.root.to_string_lossy().into_owned(),
                _ => name.trim().to_lowercase(),
            },
            folder: project
                .and_then(|file| file.parent().map(Path::to_path_buf))
                .unwrap_or(cwd),
        }
    }

    fn is(&self, other: &Self) -> bool {
        if self.name.is_empty() || other.name.is_empty() {
            self.folder == other.folder
        } else {
            self.name == other.name
        }
    }
}

#[derive(Default)]
pub(super) struct Turn {
    places: Vec<Place>,
    settled: OnceLock<Instant>,
    pub(super) cancelled: AtomicBool,
    pub(super) owned: Mutex<OwnedSteps>,
}

impl Turn {
    pub(super) fn settle(&self) {
        let _ = self.settled.set(Instant::now());
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.settle();
    }

    pub(super) fn unread_at(&self, began: Instant) -> bool {
        self.settled
            .get()
            .is_none_or(|at| *at + FASTEST_AGENT_TURN > began)
    }

    fn shares_place_with(&self, other: &Self) -> bool {
        self.places.is_empty()
            || other.places.is_empty()
            || self
                .places
                .iter()
                .any(|place| other.places.iter().any(|other| place.is(other)))
    }
}

#[derive(Default)]
pub(super) struct Turns(Mutex<Vec<Arc<Turn>>>);

impl Turns {
    pub(super) fn arrive(&self, steps: &[Queued], began: Instant) -> (Arc<Turn>, Vec<Arc<Turn>>) {
        let mut named = steps
            .iter()
            .map(|step| (option_value(&step.args, &["--place"]), &step.cwd))
            .collect::<Vec<_>>();
        named.sort();
        named.dedup();
        let turn = Arc::new(Turn {
            places: named
                .iter()
                .map(|(name, cwd)| Place::of(name, cwd))
                .collect(),
            ..Turn::default()
        });
        let mut turns = self.0.lock_recover();
        turns.retain(|turn| Arc::strong_count(turn) > 1 || turn.unread_at(began));
        let mut sharing: Vec<&Arc<Turn>> = Vec::new();
        let mut latest = Vec::new();
        for earlier in turns.iter().rev() {
            if !earlier.shares_place_with(&turn) {
                continue;
            }
            if !sharing.iter().any(|later| later.shares_place_with(earlier)) {
                latest.push(Arc::clone(earlier));
            }
            sharing.push(earlier);
        }
        turns.push(Arc::clone(&turn));
        (turn, latest)
    }
}

#[test]
fn a_call_follows_the_latest_calls_for_its_own_places() {
    let root = crate::tests::support::temp_dir("mcp-turns");
    for folder in ["places/lobby", "places/arena", "plain/src"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join("plain/renium.project.jsonc"), "{}").unwrap();
    std::fs::write(
        root.join("renium.experience.json"),
        r#"{"gameId":1,"places":{
            "lobby":{"placeId":11,"root":"places/lobby"},
            "arena":{"placeId":12,"root":"places/arena"}
        }}"#,
    )
    .unwrap();
    let turns = Turns::default();
    let now = Instant::now();
    let mut arrived: Vec<Arc<Turn>> = Vec::new();
    for (asked, expected) in [
        (&[("lobby", "")][..], &[][..]),
        (&[("arena", "")], &[]),
        (&[("11", "")], &[0]),
        (&[("", "places/arena")], &[1]),
        (&[("Lobby", ""), ("arena", "")], &[3, 2]),
        (&[("", "places/lobby")], &[4]),
        (&[("Window", "plain")], &[]),
        (&[("Other", "plain")], &[]),
        (&[("", "plain/src")], &[7, 6]),
        (&[], &[8, 5]),
        (&[("lobby", "")], &[9]),
    ] {
        let steps = asked
            .iter()
            .map(|(place, folder)| Queued {
                number: 1,
                args: super::with_step_place(&["co".into()], Some(*place)),
                stdin: None,
                cwd: root.join(folder),
            })
            .collect::<Vec<_>>();
        let (turn, latest) = turns.arrive(&steps, now);
        let latest = latest
            .iter()
            .filter_map(|latest| arrived.iter().position(|turn| Arc::ptr_eq(turn, latest)))
            .collect::<Vec<_>>();
        assert_eq!(latest, expected, "{asked:?}");
        arrived.push(turn);
    }

    let turns = Turns::default();
    let later = now + Duration::from_secs(60);
    let (stopping, _) = turns.arrive(&[], now);
    stopping.cancel();
    assert!(stopping.unread_at(now) && !stopping.unread_at(later));
    let came = Instant::now() + Duration::from_secs(1);
    for (length, unread) in [(10, false), (600, true)] {
        let call = serde_json::json!({"run": "x".repeat(length)});
        assert_eq!(stopping.unread_at(begun(came, &call)), unread, "{length}");
    }
    let (next, latest) = turns.arrive(&[], later);
    assert!(Arc::ptr_eq(&latest[0], &stopping));
    next.settle();
    drop((stopping, next, latest));
    assert!(turns.arrive(&[], later).1.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}
