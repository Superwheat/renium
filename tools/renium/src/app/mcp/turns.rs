//! Which call goes when. The calls for one place run one after the other. One
//! that takes long answers before it is done, so that nobody is stuck behind
//! it: its client goes on waiting for it, or ends it with the next call.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::batch::{Queued, named};
use super::replies::Image;
use super::{
    Outlet, OwnedSteps, Reply, checks, is_play_start_step, option_value, shown, step_subcommand,
    text_content, tool_result,
};
use crate::cli::queue::{self, StepKind, step_kind};
use crate::daemon::questions;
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

/// A call answers when a command in it has run for this long, or when it has
/// taken `WHOLE_CALL` times as long in all.
pub(super) const PATIENCE: Duration = Duration::from_secs(60);
const WHOLE_CALL: u32 = 5;
/// How many times as long a command may run that ends by itself at a time limit.
const LIMITED: u32 = 3;
/// What a command takes beside its time limit, for its start and its answer.
const BESIDE_LIMIT: Duration = Duration::from_secs(10);
/// How many times as long one that is asked for more waits.
const ASKED_FOR_MORE: u32 = 2;
/// The time between two looks at the clock while a call waits for another.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// How many answers wait for a client that has not asked for them.
const MAX_UNREAD: usize = 8;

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

/// What a call has to tell and its client has not read.
#[derive(Default)]
pub(super) struct Said {
    pub(super) content: Vec<Value>,
    pub(super) images: Vec<Image>,
    pub(super) reasons: Vec<String>,
}

/// The request that waits for the answer of a call.
pub(super) struct Asked {
    pub(super) id: Value,
    pub(super) outlet: Outlet,
    since: Instant,
    for_more: bool,
}

#[derive(Default)]
struct State {
    asked: Option<Asked>,
    /// By this the client asks for the rest, once it was told of it.
    token: Option<String>,
    let_go: Option<Instant>,
    unread: Option<Reply>,
    /// The call this one waits for before its first step.
    behind: Option<Arc<Turn>>,
    step: Option<usize>,
    later: Vec<usize>,
    command: String,
    starts_play: bool,
    since: Option<Instant>,
    /// What its client has read of a window of Studio that waits for an answer.
    window: Option<String>,
    /// When the command that runs ends by itself.
    limit: Duration,
}

impl State {
    fn patience(&self, usual: Duration) -> Duration {
        (self.limit + BESIDE_LIMIT).clamp(usual, usual * LIMITED)
    }

    fn at(&self) -> String {
        match self.step {
            Some(step) => format!("step {step} `{}`", self.command),
            None => format!("`{}`", self.command),
        }
    }

    fn runs(&self) -> String {
        if let Some(earlier) = &self.behind {
            let runs = earlier.state.lock_recover().runs();
            return format!("this call has not begun: in an earlier one {runs}");
        }
        let time = self.since.map_or(0, |since| since.elapsed().as_secs());
        match self.command.as_str() {
            "" => format!("this call has got ready for {time} s"),
            _ => format!("{} has run for {time} s", self.at()),
        }
    }
}

/// What the last words of a command tell of a window in Studio that waits for
/// an answer.
fn window_in(said: &str) -> Option<&str> {
    let mut lines = said.lines().rev();
    lines.find_map(|line| line.strip_prefix(questions::MARK))
}

fn told(text: &str) -> Reply {
    Ok(tool_result(vec![text_content(text.to_string())], false))
}

#[derive(Default)]
pub(super) struct Turn {
    places: Vec<Place>,
    /// The turn in Studio it belongs to. Agents of one client share a server,
    /// and their calls run beside each other where each is in a turn.
    of: String,
    /// The turn of the step that runs.
    carried: Mutex<String>,
    /// Whether it only looks, beside a call that still runs.
    beside: bool,
    settled: OnceLock<Instant>,
    cancelled: AtomicBool,
    /// Whether a later call has taken its place.
    ended: AtomicBool,
    pub(super) said: Mutex<Said>,
    state: Mutex<State>,
    left: (Mutex<Option<OwnedSteps>>, Condvar),
}

/// What a call leaves to the ones behind it, however it ends.
pub(super) struct Leaving<'a> {
    turn: &'a Turn,
    pub(super) owned: OwnedSteps,
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.turn.settle();
        *self.turn.left.0.lock_recover() = Some(std::mem::take(&mut self.owned));
        self.turn.left.1.notify_all();
    }
}

/// What stops a command: the client that cancels its call, except where the
/// command cleans up after that, or a later call that takes the place.
#[derive(Clone, Copy)]
pub(super) struct Stop<'a> {
    pub(super) turn: &'a Turn,
    pub(super) cleans_up: bool,
}

impl Stop<'_> {
    pub(super) fn now(self) -> bool {
        self.turn.is_ended() || !self.cleans_up && self.turn.is_cancelled()
    }
}

impl Turn {
    /// That of a command which belongs to a turn in Studio.
    pub(super) fn carrying(name: String) -> Self {
        Self {
            carried: Mutex::new(name),
            ..Self::default()
        }
    }

    /// The turn in Studio that the next step belongs to.
    pub(super) fn carried(&self) -> String {
        self.carried.lock_recover().clone()
    }

    /// The step with the name of its turn, which a `turn` step gives those
    /// after it.
    pub(super) fn carry(&self, args: &[String]) -> Vec<String> {
        let mut carried = self.carried.lock_recover();
        let mut named = Vec::with_capacity(args.len() + 2);
        if !carried.is_empty() && option_value(args, &["--turn"]).is_empty() {
            named.extend(["--turn".to_string(), carried.clone()]);
        }
        named.extend(args.iter().cloned());
        if let Some(turn) = queue::turn_of(args) {
            match turn.name {
                _ if turn.end => carried.clear(),
                Some(name) => *carried = name,
                None => {}
            }
        }
        named
    }

    pub(super) fn leaving(&self) -> Leaving<'_> {
        Leaving {
            turn: self,
            owned: OwnedSteps::default(),
        }
    }

    /// What this call left, once it is done. Meanwhile `gives_up` is asked
    /// whether that still matters.
    pub(super) fn left(&self, mut gives_up: impl FnMut() -> bool) -> Option<OwnedSteps> {
        let (left, done) = &self.left;
        loop {
            let waiting =
                done.wait_timeout_while(left.lock_recover(), LOOK_EVERY, |left| left.is_none());
            let (left, _) = waiting.unwrap_or_else(std::sync::PoisonError::into_inner);
            if left.is_some() {
                return left.clone();
            }
            drop(left);
            if gives_up() {
                return None;
            }
        }
    }

    fn settle(&self) {
        let _ = self.settled.set(Instant::now());
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let mut state = self.state.lock_recover();
        // Its client hears no more of it, also not by its token.
        (state.asked, state.token) = (None, None);
        drop(state);
        self.settle();
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub(super) fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    /// Ends the call for one that takes its place, and tells where it was.
    fn end(&self) -> String {
        self.ended.store(true, Ordering::Relaxed);
        let state = self.state.lock_recover();
        if state.behind.is_some() || state.command.is_empty() {
            return "Ended your earlier call before its first step".to_string();
        }
        let mut told = format!("Ended your earlier call in {}", state.at());
        if !state.later.is_empty() {
            let later = named(state.later.iter().copied());
            told.push_str(&format!("; {later} did not run"));
        }
        if state.starts_play {
            told.push_str("; the Play it started may still run");
        }
        told
    }

    pub(super) fn waits_for(&self, earlier: Option<&Arc<Self>>) {
        self.state.lock_recover().behind = earlier.cloned();
    }

    pub(super) fn begins(&self, step: Option<usize>, later: Vec<usize>) {
        let mut state = self.state.lock_recover();
        (state.step, state.later) = (step, later);
    }

    pub(super) fn runs(&self, args: &[String]) {
        let mut state = self.state.lock_recover();
        state.command = shown(args);
        state.starts_play = is_play_start_step(args);
        state.limit = queue::time_limit(args).unwrap_or_default();
        state.since = Some(Instant::now());
    }

    /// Takes on a request that waits for the answer, or gives back what is
    /// there to be told already with that request.
    pub(super) fn ask(&self, id: Value, outlet: Outlet) -> Option<(Asked, Reply)> {
        let mut state = self.state.lock_recover();
        let now = Instant::now();
        let asked = Asked {
            id,
            outlet,
            since: now,
            for_more: state.token.is_some(),
        };
        state.since.get_or_insert(now);
        if let Some(answer) = state.unread.take() {
            state.token = None;
            return Some((asked, answer));
        }
        let before = state.asked.replace(asked)?;
        Some((
            before,
            told("A later request waits for the rest of this answer"),
        ))
    }

    /// The request whose client has waited long enough, or has to know now what
    /// Studio's window asks by the last words `said` of the command that runs.
    pub(super) fn due(&self, patience: Duration, said: &str) -> Option<Asked> {
        let mut state = self.state.lock_recover();
        let asked = state.asked.as_ref().filter(|_| !self.is_cancelled())?;
        let window = window_in(said).filter(|window| state.window.as_deref() != Some(*window));
        let passed = |since: Instant, time: Duration| since.elapsed() >= time;
        let step = state.patience(patience);
        let due = match asked.for_more {
            true => passed(asked.since, patience * ASKED_FOR_MORE),
            false => {
                passed(asked.since, patience * WHOLE_CALL)
                    || state.since.is_some_and(|at| passed(at, step))
            }
        };
        if !due && window.is_none() {
            return None;
        }
        if let Some(window) = window {
            state.window = Some(window.to_owned());
        }
        state.let_go = Some(Instant::now());
        state
            .token
            .get_or_insert_with(|| crate::app::output::automation_token("call"));
        state.asked.take()
    }

    /// What a client reads that the call lets go. `said` are the last words of
    /// the command that runs.
    pub(super) fn goes_on(&self, said: &str) -> String {
        let state = self.state.lock_recover();
        let mut told = state.runs();
        if state.behind.is_none() {
            told.push_str(" and goes on");
            if !state.later.is_empty() {
                told.push_str(&format!(", then {}", named(state.later.iter().copied())));
            }
        }
        let window = window_in(said);
        if let Some(window) = window {
            told.push_str(&format!(". {}", checks::cut(window, 1000)));
        } else if let Some(line) = said.lines().rfind(|line| !line.trim().is_empty()) {
            told.push_str(&format!(". It says: {}", checks::cut(line, 300)));
        }
        let other = match self.of.as_str() {
            "" => "any other call".to_string(),
            name => format!("any other call of `turn {name}`"),
        };
        let beside = match window {
            Some(_) => "`rbx sp` and calls that only look run beside it",
            None => "Calls that only look run beside it",
        };
        format!(
            "{told}. Continue with {} to wait for it. {beside}, {other} ends it first",
            json!({ "more": state.token })
        )
    }

    /// Gives the answer to the request that waits for it, or keeps it for the
    /// one to come.
    pub(super) fn finish(&self, answer: Reply) -> Option<(Asked, Reply)> {
        let mut state = self.state.lock_recover();
        let asked = state.asked.take();
        if self.is_cancelled() {
            return None;
        }
        if self.is_ended() {
            state.token = None;
            return Some((asked?, told("A later call ended this one")));
        }
        if asked.is_none() {
            state.unread = Some(answer);
            return None;
        }
        state.token = None;
        asked.zip(Some(answer))
    }

    fn is_done(&self) -> bool {
        self.left.0.lock_recover().is_some()
    }

    /// Whether its client knew that it still runs before it sent a call that
    /// `began`, and waits for it no longer.
    fn is_let_go(&self, began: Instant) -> bool {
        let state = self.state.lock_recover();
        let known = |at: Instant| at + FASTEST_AGENT_TURN <= began;
        state.asked.is_none() && state.let_go.is_some_and(known) && !self.is_done()
    }

    pub(super) fn unread_at(&self, began: Instant) -> bool {
        self.settled
            .get()
            .is_none_or(|at| *at + FASTEST_AGENT_TURN > began)
    }

    fn shares_place_with(&self, other: &Self) -> bool {
        self.of == other.of
            && (self.places.is_empty()
                || other.places.is_empty()
                || self
                    .places
                    .iter()
                    .any(|place| other.places.iter().any(|other| place.is(other))))
    }
}

/// A call and what comes before it.
pub(super) struct Arrival {
    pub(super) turn: Arc<Turn>,
    /// The latest calls for its places.
    pub(super) latest: Vec<Arc<Turn>>,
    /// The calls it has ended, and where each was.
    pub(super) ended: Vec<(Arc<Turn>, String)>,
}

/// Whether one of the steps does more than to look, or to answer a `window` of
/// Studio.
fn acts(steps: &[Queued], window: bool) -> bool {
    steps.iter().any(|step| {
        let kind = step_kind(&step.args);
        let answers = window && matches!(step_subcommand(&step.args), Some((_, "sp")));
        !kind.reads() && kind != StepKind::Look && !answers
    })
}

#[derive(Default)]
pub(super) struct Turns(Mutex<Vec<Arc<Turn>>>);

impl Turns {
    pub(super) fn cancel(&self) {
        for turn in self.0.lock_recover().iter() {
            turn.cancel();
        }
    }

    /// The call whose client was given this token.
    pub(super) fn known_as(&self, token: &str) -> Option<Arc<Turn>> {
        let turns = self.0.lock_recover();
        let known = |turn: &&Arc<Turn>| turn.state.lock_recover().token.as_deref() == Some(token);
        turns.iter().find(known).cloned()
    }

    /// `carried` is the turn in Studio that a batch which goes on was in.
    pub(super) fn arrive(&self, steps: &[Queued], carried: &str, began: Instant) -> Arrival {
        let names = steps.iter().flat_map(|step| {
            let given = option_value(&step.args, &["--turn"]);
            let asked = queue::turn_of(&step.args).and_then(|turn| turn.name);
            std::iter::once(given).chain(asked)
        });
        let mut names = std::iter::once(carried.to_string()).chain(names);
        let mut named = steps
            .iter()
            .map(|step| (option_value(&step.args, &["--place"]), &step.cwd))
            .collect::<Vec<_>>();
        named.sort();
        named.dedup();
        let mut turn = Turn {
            places: named
                .iter()
                .map(|(name, cwd)| Place::of(name, cwd))
                .collect(),
            of: names.find(|name| !name.is_empty()).unwrap_or_default(),
            ..Turn::carrying(carried.to_string())
        };
        let mut turns = self.0.lock_recover();
        let mut unread = 0;
        let mut index = turns.len();
        while index > 0 {
            index -= 1;
            let turn = &turns[index];
            let kept = turn.state.lock_recover().unread.is_some() && unread < MAX_UNREAD;
            unread += usize::from(kept);
            if !kept && Arc::strong_count(turn) == 1 && !turn.unread_at(began) {
                turns.remove(index);
            }
        }
        let mut sharing: Vec<&Arc<Turn>> = Vec::new();
        let (mut latest, mut ended) = (Vec::new(), Vec::new());
        for earlier in turns.iter().rev() {
            if !earlier.shares_place_with(&turn) {
                continue;
            }
            if earlier.is_let_go(began) {
                let window = earlier.state.lock_recover().window.is_some();
                match acts(steps, window) {
                    true => ended.push((Arc::clone(earlier), earlier.end())),
                    false => turn.beside = true,
                }
                continue;
            }
            if !sharing.iter().any(|later| later.shares_place_with(earlier)) {
                latest.push(Arc::clone(earlier));
            }
            if !earlier.beside {
                sharing.push(earlier);
            }
        }
        let turn = Arc::new(turn);
        turns.push(Arc::clone(&turn));
        Arrival {
            turn,
            latest,
            ended,
        }
    }
}

#[test]
fn a_window_of_studio_ends_the_wait_of_a_client_once() {
    let steps = |lines: &[&str]| {
        let steps = lines.iter().map(|line| Queued {
            number: 1,
            args: line.split(' ').map(str::to_owned).collect(),
            stdin: None,
            cwd: PathBuf::from("."),
        });
        steps.collect::<Vec<_>>()
    };
    let turns = Turns::default();
    let push = turns.arrive(&steps(&["ps"]), "", Instant::now()).turn;
    push.runs(&["ps".to_owned()]);
    let outlet = || Outlet::Single;
    assert!(push.ask(json!(1), outlet()).is_none());
    let window = "Pushing\n[window] Studio asks: Grant?\nWaiting";
    assert!(push.due(PATIENCE, "Pushing").is_none());
    assert!(push.due(PATIENCE, window).is_some());
    let told = push.goes_on(window);
    assert!(
        told.contains("goes on. Studio asks: Grant?. Continue with")
            && told.contains("`rbx sp` and calls that only look run beside it"),
        "{told}"
    );
    // It waits on by its token, and hears of the same window no second time.
    assert!(push.ask(json!(2), outlet()).is_none());
    assert!(push.due(PATIENCE, window).is_none());

    let later = Instant::now() + FASTEST_AGENT_TURN * 2;
    push.state.lock_recover().asked = None;
    let answers = turns.arrive(&steps(&["sp Grant", "status"]), "", later);
    assert!(answers.ended.is_empty() && answers.turn.beside);
    let pushes = turns.arrive(&steps(&["sp Grant", "ps"]), "", later);
    assert_eq!(pushes.ended.len(), 1);
}

#[test]
fn a_call_that_is_done_is_not_ended_and_soon_holds_nothing_back() {
    let steps = [Queued {
        number: 1,
        args: vec!["ps".into()],
        stdin: None,
        cwd: PathBuf::from("."),
    }];
    let turns = Turns::default();
    let now = Instant::now();
    let later = now + Duration::from_secs(60);
    let arrive = |began: Instant| turns.arrive(&steps, "", began);
    let first = arrive(now).turn;
    first.runs(&["ps".into()]);
    first.state.lock_recover().let_go = Some(now);
    drop(first.leaving());
    assert!(first.unread_at(now) && !first.unread_at(later));
    let second = arrive(later);
    assert!(second.ended.is_empty() && !first.is_ended());

    second.turn.runs(&["ps".into()]);
    second.turn.state.lock_recover().let_go = Some(now);
    assert!(second.turn.unread_at(later), "it still runs");
    let third = arrive(later);
    assert!(Arc::ptr_eq(&third.ended[0].0, &second.turn));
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
        let Arrival { turn, latest, .. } = turns.arrive(&steps, "", now);
        let latest = latest
            .iter()
            .filter_map(|latest| arrived.iter().position(|turn| Arc::ptr_eq(turn, latest)))
            .collect::<Vec<_>>();
        assert_eq!(latest, expected, "{asked:?}");
        arrived.push(turn);
    }

    let turns = Turns::default();
    let later = now + Duration::from_secs(60);
    let stopping = turns.arrive(&[], "", now).turn;
    stopping.cancel();
    assert!(stopping.unread_at(now) && !stopping.unread_at(later));
    let came = Instant::now() + Duration::from_secs(1);
    for (length, unread) in [(10, false), (600, true)] {
        let call = serde_json::json!({"run": "x".repeat(length)});
        assert_eq!(stopping.unread_at(begun(came, &call)), unread, "{length}");
    }
    let next = turns.arrive(&[], "", later);
    assert!(Arc::ptr_eq(&next.latest[0], &stopping));
    next.turn.settle();
    drop((stopping, next));
    assert!(turns.arrive(&[], "", later).latest.is_empty());
}

#[test]
fn a_command_with_a_time_limit_may_take_it_in_one_call() {
    for (line, seconds) in [
        ("ps", 60),
        ("play -s", 60),
        ("wait me.Won.Value", 70),
        ("wait me.Won.Value -t 110", 120),
        ("go Map.Goal", 180),
        ("go Map.Goal -t 20", 60),
        ("l --server print(1)", 60),
        ("l --server -t 100 print(1)", 110),
        ("test --until x -t 900", 180),
    ] {
        let turn = Turn::default();
        turn.runs(&line.split(' ').map(str::to_string).collect::<Vec<_>>());
        let patience = turn.state.lock_recover().patience(PATIENCE);
        assert_eq!(patience.as_secs(), seconds, "{line}");
    }
}

#[test]
fn the_calls_of_another_turn_neither_wait_for_a_call_nor_end_it() {
    let turns = Turns::default();
    let arrive = |lines: &[&str], carried: &str, began: Instant| {
        let steps = lines.iter().map(|line| Queued {
            number: 1,
            args: line.split(' ').map(str::to_string).collect(),
            stdin: None,
            cwd: PathBuf::new(),
        });
        turns.arrive(&steps.collect::<Vec<_>>(), carried, began)
    };
    let now = Instant::now();
    let lamps = arrive(&["sg Lamp", "turn lamps 5 measure", "play -s"], "", now).turn;
    let long_ago = now.checked_sub(PATIENCE).unwrap_or(now);
    lamps.state.lock_recover().let_go = Some(long_ago);
    for (lines, carried) in [
        (&["ps"][..], ""),
        (&["turn world 5", "ps"], ""),
        (&["ps"], "world"),
    ] {
        let other = arrive(lines, carried, now);
        assert!(other.ended.is_empty() && !lamps.is_ended(), "{lines:?}");
        assert!(!other.latest.iter().any(|turn| Arc::ptr_eq(turn, &lamps)));
    }
    let steps = [
        "sg Lamp",
        "turn lamps 5 measure",
        "play -s",
        "turn lamps -x",
        "ps",
    ];
    let run = steps.map(|line| {
        let args = line.split(' ').map(str::to_string).collect::<Vec<_>>();
        lamps.carry(&args).join(" ")
    });
    assert_eq!(
        run,
        [
            "sg Lamp",
            "turn lamps 5 measure",
            "--turn lamps play -s",
            "--turn lamps turn lamps -x",
            "ps"
        ]
    );
    for lines in ["--turn lamps ps", "turn lamps -x"] {
        assert_eq!(arrive(&[lines], "", now).turn.of, "lamps");
    }
    assert!(lamps.is_ended());
}
