//! The line for the Studio of a project that several agents share. An agent asks
//! for some minutes under a name of its own. Once it is its turn, Studio works
//! for the commands that carry this name and for no other agent's, until the
//! agent gives it back or its time is over. A turn that works in its own copy of
//! the project goes beside the others in a Studio of its own while the memory
//! has room for one.
use std::collections::HashMap;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::automation::Failure;
use crate::automation::presence::WaitNote;
use crate::daemon::{emit_last_notice, is_process_alive, request_caller, shortage};
use crate::studio::automation::sessions::Playing;
use crate::studio::bridge::BridgeRequestLease;
use crate::studio::renium::Kind;
use crate::system::LockRecover;

/// A command that waits in line asks twice a second. One that has not asked
/// for this long is gone.
const HERE: Duration = Duration::from_secs(5);
/// How long a place in line outlives the command that waited there: an agent's
/// commands end by its own time limits, and it may only notice much later.
const KEPT: Duration = Duration::from_secs(2 * 3600);
/// A turn whose time is over goes on while its agent works. It ends for the
/// next one when nothing has run in it for this long.
const RESTED: Duration = Duration::from_secs(60);
/// A turn in which nothing ran at all goes to the next one after this long.
const UNUSED: Duration = Duration::from_secs(120);
const REMEMBERED: Duration = Duration::from_secs(3600);
const LOOK_EVERY: Duration = Duration::from_millis(20);

/// What a command carries that brings the kept files of a copy into Studio: a
/// Play that tries another copy there does not run them.
pub(crate) const KEEPS: &str = "#keep";

const GB: u64 = 1 << 30;
/// What a Studio takes with a Play, as long as none of the project was seen.
const A_WINDOW: u64 = 4 * GB;
const A_HEADLESS_STUDIO: u64 = 2 * GB;

type Answer<T> = std::result::Result<T, Failure>;

struct Place {
    name: String,
    agent: String,
    why: String,
    time: Duration,
    since: Instant,
    seen: Instant,
    /// The command that keeps the turn for as long as it runs.
    process: Option<u32>,
    /// The command that waits here.
    waiter: u32,
    copy: Option<Copied>,
}

/// The copy of the project that a turn works in.
#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Copied {
    root: String,
    /// Whether a Play in the Studio of the project can try all it changed.
    tries: bool,
    /// Whether a Studio of its own gets a window.
    window: bool,
}

/// The Studio that a turn opened beside the project's.
#[derive(Clone, Copy, Default)]
struct Beside {
    pid: Option<u32>,
    holds: u64,
}

struct Turn {
    of: Place,
    /// None in the Studio of the project.
    beside: Option<Beside>,
    began: Instant,
    /// Its commands that work in Studio now.
    runs: usize,
    used: Option<Instant>,
    /// How many it was told that wait.
    told: usize,
    warned: Option<Instant>,
}

#[derive(Default)]
struct Line {
    root: String,
    /// The Edit window of its Studio, once one was open.
    window: Option<String>,
    turn: Option<Turn>,
    /// The turns with a Studio of their own.
    beside: Vec<Turn>,
    /// What the Studio of the project holds, and the most that one of it held.
    holds: u64,
    most: u64,
    most_headless: u64,
    waiting: Vec<Place>,
    /// The commands outside a turn that work in Studio now.
    others: usize,
    /// The turn that measures now, and until when at the latest.
    measures: Option<(String, Instant)>,
    /// How the turns of these names ended.
    ended: HashMap<String, (Instant, String)>,
}

static LINES: Mutex<Vec<Line>> = Mutex::new(Vec::new());

/// How long a measurement waits for the commands of the other turns, and they
/// for it.
const QUIET_AFTER: Duration = Duration::from_secs(20);
const QUIET_FOR: Duration = Duration::from_secs(60);

/// What a command of a turn means for those that work beside it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Measures {
    Nothing,
    Begins(Duration),
    Ends,
}

/// Waits while another turn of the line `at` measures. A command that measures
/// itself waits until the commands of the others are through.
fn keep_quiet(
    at: usize,
    name: &str,
    measures: Measures,
    lease: Option<&BridgeRequestLease>,
) -> Answer<()> {
    let line = |act: &mut dyn FnMut(&mut Line) -> bool| act(&mut LINES.lock_recover()[at]);
    let wait = |limit: Duration, act: &mut dyn FnMut(&mut Line) -> bool| {
        let started = Instant::now();
        while line(act) && started.elapsed() < limit {
            ensure_active(lease)?;
            thread::sleep(LOOK_EVERY);
        }
        Ok(())
    };
    wait(QUIET_FOR, &mut |line| line.is_measured(name))?;
    let Measures::Begins(time) = measures else {
        if measures == Measures::Ends {
            line(&mut |line| line.measures.take_if(|(by, _)| by == name).is_some());
        }
        return Ok(());
    };
    let time = time.min(QUIET_FOR);
    let note = |time| {
        let until = Instant::now() + time;
        line(&mut |line| line.measures.replace((name.to_string(), until)).is_some())
    };
    note(QUIET_AFTER + time);
    let waited = wait(QUIET_AFTER, &mut |line| {
        let mut turns = line.turn.iter().chain(&line.beside);
        turns.any(|turn| turn.of.name != name && turn.runs > 0)
    });
    note(if waited.is_ok() { time } else { Duration::ZERO });
    waited
}

fn ensure_active(lease: Option<&BridgeRequestLease>) -> Answer<()> {
    let active = lease.map_or(Ok(()), BridgeRequestLease::ensure_active);
    active.map_err(|error| Failure::new("cancelled", error.to_string(), false, "retry"))
}

/// The Studio that a request is for.
pub(crate) struct Studio<'a> {
    /// The root of the project the request is made in.
    pub(crate) root: &'a str,
    /// The Edit window, while one is open.
    pub(crate) window: Option<&'a str>,
    pub(crate) is_open: &'a dyn Fn(&str) -> bool,
    pub(crate) playing: &'a dyn Fn() -> Option<Playing>,
    /// The copy of the project that the request is made in.
    pub(crate) copy: Option<&'a str>,
}

impl Studio<'_> {
    /// Where its line is. That of a Studio which closed goes on in the next one
    /// of its project.
    fn line(&self, lines: &mut Vec<Line>) -> usize {
        let is_own = |line: &Line| self.window.is_some() && line.window.as_deref() == self.window;
        let goes_on = |line: &Line| {
            let window = line.window.as_deref();
            line.root == self.root
                && (self.window.is_none() || !window.is_some_and(|window| (self.is_open)(window)))
        };
        let found = lines.iter().position(is_own);
        let at = found.or_else(|| lines.iter().position(goes_on));
        let at = at.unwrap_or_else(|| {
            lines.push(Line {
                root: self.root.to_string(),
                ..Line::default()
            });
            lines.len() - 1
        });
        if let Some(window) = self.window {
            lines[at].window = Some(window.to_string());
        }
        at
    }
}

/// What a command that works in Studio starts there.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Starts {
    Nothing,
    Play,
    /// The Play that runs, anew.
    PlayAgain,
}

#[derive(Deserialize)]
struct Asked {
    name: String,
    /// None to wait at a place that it has already.
    minutes: Option<f64>,
    #[serde(default)]
    why: String,
    /// For how many seconds: another daemon may have served it before.
    #[serde(default)]
    waited: f64,
    /// Whether the same command asked before.
    #[serde(default)]
    again: bool,
    process: Option<u32>,
    copy: Option<Copied>,
}

fn ago(passed: Duration) -> Instant {
    let now = Instant::now();
    now.checked_sub(passed).unwrap_or(now)
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1 << 30))
}

fn long(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..60 => format!("{seconds} s"),
        seconds => format!("{} min", seconds.div_ceil(60)),
    }
}

impl Place {
    /// Whether it is that of a single command which asked for its turn by `-w`.
    fn is_command(&self) -> bool {
        self.name.starts_with('#')
    }

    fn is_here(&self) -> bool {
        self.seen.elapsed() < HERE
    }

    /// The kind of Studio that it gets beside the project's.
    fn studio(&self) -> Kind {
        match &self.copy {
            Some(copy) if !copy.window => Kind::Headless,
            _ => Kind::Usual,
        }
    }

    /// Whether the Studio of the project will do, or one beside it.
    fn takes(&self, beside: bool) -> bool {
        (self.copy.as_ref()).map_or(!beside, |copy| beside || copy.tries)
    }

    fn told(&self) -> String {
        let Self { name, why, .. } = self;
        match self.is_command() {
            true => format!("`rbx {why}`"),
            false if why.is_empty() => format!("`{name}` ({})", long(self.time)),
            false => format!("`{name}` ({}: {why})", long(self.time)),
        }
    }

    /// A name is one agent's, as far as agents can be told apart.
    fn check(&self, agent: &str) -> Answer<()> {
        let differs = !agent.is_empty() && !self.agent.is_empty() && agent != self.agent;
        match differs {
            true => Err(Failure::new(
                "bad_req",
                format!(
                    "Another agent is `{}` in this line: take another name",
                    self.name
                ),
                false,
                "turn",
            )),
            false => Ok(()),
        }
    }
}

impl Turn {
    fn left(&self) -> Duration {
        self.of.time.saturating_sub(self.began.elapsed())
    }

    /// Ends the Studio that it opened for itself.
    fn close(&self) {
        if let Some(Beside { pid: Some(pid), .. }) = self.beside {
            close_studio(pid);
        }
    }

    fn is_over(&self) -> bool {
        self.runs == 0
            && match (self.of.process, self.used) {
                (Some(process), _) => !is_process_alive(process),
                (None, None) => self.began.elapsed() >= UNUSED,
                (None, Some(used)) => self.left().is_zero() && used.elapsed() >= RESTED,
            }
    }

    fn told(&self) -> String {
        if self.of.is_command() {
            return format!("{} has Studio until it ends", self.of.told());
        }
        let Place { name, why, .. } = &self.of;
        let has = match self.beside {
            Some(_) => "has a Studio of its own",
            None => "has Studio",
        };
        let time = match self.left() {
            Duration::ZERO => {
                let over = self.began.elapsed().saturating_sub(self.of.time);
                format!(", {} over its time", long(over))
            }
            left => format!(" for another {}", long(left)),
        };
        let why = match why.as_str() {
            "" => String::new(),
            why => format!(": {why}"),
        };
        format!("`{name}` {has}{time}{why}")
    }

    /// What its agent hears beside an answer when others wait.
    fn news(&mut self, waiting: usize) -> Option<String> {
        let over = self.left().is_zero();
        let warns = over && self.warned.is_none_or(|at| at.elapsed() >= RESTED);
        if self.of.is_command() || waiting == 0 || !(warns || waiting > self.told) {
            return None;
        }
        self.told = waiting;
        if warns {
            self.warned = Some(Instant::now());
        }
        let wait = if waiting == 1 { "waits" } else { "wait" };
        let ends = format!("`rbx turn {} -x`", self.of.name);
        Some(match over {
            true => format!(
                "Your {} are over and {waiting} {wait} for Studio: come to an end, then {ends}",
                long(self.of.time)
            ),
            false => format!(
                "{waiting} {wait} for Studio, which is yours for another {}: {ends} as soon as you are done",
                long(self.left())
            ),
        })
    }
}

impl Line {
    /// Whether another turn than `name` measures now.
    fn is_measured(&mut self, name: &str) -> bool {
        self.measures.take_if(|(_, until)| *until <= Instant::now());
        self.measures.as_ref().is_some_and(|(by, _)| by != name)
    }

    fn is_used(&self) -> bool {
        self.turn.is_some()
            || !self.beside.is_empty()
            || (self.waiting.iter()).any(|place| place.seen.elapsed() < KEPT)
    }

    fn grew(&mut self, pid: Option<u32>, holds: u64) {
        let most = match pid.map(Kind::of) {
            Some(Kind::Headless) => &mut self.most_headless,
            _ => &mut self.most,
        };
        *most = holds.max(*most);
    }

    fn here(&self) -> impl Iterator<Item = &Place> {
        self.waiting.iter().filter(|place| place.is_here())
    }

    fn place(&mut self, name: &str) -> Option<&mut Place> {
        self.waiting.iter_mut().find(|place| place.name == name)
    }

    fn remember(&mut self, name: String, how: String) {
        self.ended.retain(|_, (at, _)| at.elapsed() < REMEMBERED);
        self.ended.insert(name, (Instant::now(), how));
    }

    /// Ends the turns that are over, for whoever wants Studio now.
    fn end_what_is_over(&mut self) {
        let over = self.beside.extract_if(.., |turn| turn.is_over());
        let over = over.chain(self.turn.take_if(|turn| turn.is_over()));
        for turn in over.collect::<Vec<_>>() {
            self.end(turn);
        }
    }

    fn end(&mut self, turn: Turn) {
        turn.close();
        let place = turn.of;
        if place.is_command() {
            return;
        }
        let name = place.name.clone();
        let how = if place.process.is_some() {
            "the command that kept it is gone".to_string()
        } else if turn.used.is_none() {
            // The next one that asks goes before it.
            self.waiting.push(Place {
                seen: ago(HERE),
                ..place
            });
            format!(
                "nothing ran in it for {}. Its place in line is kept for {}: `rbx turn {name}` waits there",
                long(UNUSED),
                long(KEPT)
            )
        } else {
            format!(
                "its {} were over and nothing had run in it for {}",
                long(place.time),
                long(RESTED)
            )
        };
        self.remember(name, how);
    }

    /// Why a command that came at `asked` and is not of the turn does not work
    /// in Studio now, and for how long at the most.
    fn keeps_out(
        &self,
        starts: Starts,
        asked: Instant,
        playing: &dyn Fn() -> Option<Playing>,
    ) -> Option<(String, Duration)> {
        if let Some(turn) = &self.turn {
            let shuts = !turn.of.is_command() || starts != Starts::Nothing;
            return shuts.then(|| (turn.told(), turn.left()));
        }
        let first = self.here().next()?;
        let next = format!("{} is next in line for Studio", first.told());
        match starts {
            Starts::Nothing if first.is_command() || asked < first.since => None,
            // A Play that has to end first is worked in until then, and a start
            // beside it joins it.
            Starts::Nothing | Starts::Play if playing().is_some() => None,
            Starts::PlayAgain if playing().is_some() => Some((next, Duration::MAX)),
            _ => Some((next, Duration::ZERO)),
        }
    }

    fn turn_of(&mut self, name: &str) -> Option<&mut Turn> {
        let turns = self.turn.iter_mut().chain(&mut self.beside);
        turns.into_iter().find(|turn| turn.of.name == name)
    }

    /// The answer to a command that does not carry the name of the turn.
    fn refusal(&self, command: &str, told: &str, goes_on: bool) -> Failure {
        let ask = "`rbx turn NAME MINUTES WHY` gets in line and returns when it is your turn";
        let text = if goes_on {
            format!(
                "{told}, so this Play does not start again. It goes on as it is; `rbx play -x` ends it, and {ask}"
            )
        } else {
            let more = match self.here().count() {
                0 => String::new(),
                1 => ". One more waits".to_string(),
                more => format!(". {more} more wait"),
            };
            let turn = self.turn.as_ref().filter(|turn| !turn.of.is_command());
            let own = turn.map_or_else(String::new, |turn| {
                let name = &turn.of.name;
                format!(
                    ". If you are `{name}`, put `--turn {name}` in the command, or `turn {name}` first in the call"
                )
            });
            format!(
                "{told}{more}. `rbx {command}` did not run. {ask}, `-w 600` waits for this one command{own}"
            )
        };
        Failure::new("busy", text, true, "turn")
    }

    /// The answer to a command that carries a name whose turn it is not.
    fn no_turn(&self, name: &str) -> Failure {
        let ask = format!("`rbx turn {name} MINUTES WHY` asks for");
        let text = if let Some((at, how)) = self.ended.get(name) {
            let ended = long(at.elapsed());
            match self.waiting.iter().any(|place| place.name == name) {
                true => format!("The turn of `{name}` ended {ended} ago: {how}"),
                false => {
                    format!("The turn of `{name}` ended {ended} ago: {how}. {ask} another one")
                }
            }
        } else if self.waiting.iter().any(|place| place.name == name) {
            let now = self.turn.as_ref().map(Turn::told);
            let now = now.map_or_else(String::new, |now| format!(": {now}"));
            format!("It is not the turn of `{name}` yet{now}. `rbx turn {name}` waits for it")
        } else {
            format!("`{name}` has no turn in this Studio. {ask} one")
        };
        Failure::new("no_turn", text, false, "turn")
    }

    /// Takes in a command of the turn, made in `copy`, and says what to tell its
    /// agent.
    fn enter_turn(&mut self, name: &str, copy: Option<&str>) -> Answer<Option<String>> {
        let waiting = self.here().filter(|place| place.name != name).count();
        let root = self.root.clone();
        let Some(turn) = self.turn_of(name) else {
            return Err(self.no_turn(name));
        };
        let works_in = turn.of.copy.as_ref().map(|copy| copy.root.as_str());
        if works_in != copy {
            let text = format!(
                "This did not run: the turn of `{name}` works in {}. Run its commands there",
                works_in.unwrap_or(&root)
            );
            return Err(Failure::new("bad_req", text, false, "turn"));
        }
        turn.runs += 1;
        turn.used = Some(Instant::now());
        Ok(turn.news(waiting))
    }

    /// What its Studios will still take of the memory: one that has just opened
    /// grows until its Play runs.
    fn grows(&self) -> u64 {
        let beside = self.beside.iter().map(|turn| {
            let holds = turn.beside.map_or(0, |studio| studio.holds);
            self.studio_holds(turn.of.studio()).saturating_sub(holds)
        });
        let own = (self.turn.as_ref()).map_or(0, |_| self.most.saturating_sub(self.holds));
        beside.sum::<u64>() + own
    }

    /// What one more Studio of this project takes.
    fn studio_holds(&self, kind: Kind) -> u64 {
        match kind {
            Kind::Headless => self.most_headless.max(A_HEADLESS_STUDIO),
            _ if self.most == 0 => A_WINDOW,
            _ => self.most,
        }
    }

    fn ask(
        &mut self,
        asked: Asked,
        agent: String,
        playing: impl FnOnce() -> Option<Playing>,
        room: impl FnOnce(&Self, Kind) -> std::result::Result<(), String>,
    ) -> Answer<Value> {
        let Asked { name, why, .. } = asked;
        let waiter = request_caller().unwrap_or_default().process;
        let time = asked
            .minutes
            .map(|minutes| Duration::from_secs_f64(minutes.clamp(0.0, 600.0) * 60.0));
        let waiting = self.here().filter(|place| place.name != name).count();
        if let Some(turn) = self.turn_of(&name) {
            if let Some(time) = time {
                turn.of.check(&agent)?;
                if waiting == 0 {
                    turn.of.time = turn.began.elapsed() + time;
                    turn.of.why = why;
                }
            }
            return Ok(json!({
                "yours": true, "minutes": turn.left().as_secs().div_ceil(60), "waiting": waiting,
                "beside": turn.beside.is_some(), "has": true,
            }));
        }
        let now = Instant::now();
        match (self.place(&name), time) {
            (Some(place), Some(time)) if !asked.again => {
                place.check(&agent)?;
                (place.time, place.why) = (time, why);
                if place.is_here() && place.waiter != waiter && is_process_alive(place.waiter) {
                    return Ok(json!({
                        "yours": false,
                        "changed": place.told(),
                        "note": format!("The command that waits as `{name}` goes on waiting"),
                    }));
                }
                (place.process, place.copy) = (asked.process, asked.copy);
                (place.seen, place.waiter) = (now, waiter);
            }
            (Some(place), _) => place.seen = now,
            (None, Some(time)) => {
                self.ended.remove(&name);
                self.waiting.push(Place {
                    name: name.clone(),
                    agent,
                    why,
                    time,
                    since: ago(Duration::try_from_secs_f64(asked.waited).unwrap_or_default()),
                    seen: now,
                    process: asked.process,
                    waiter,
                    copy: asked.copy,
                });
            }
            (None, None) => return Err(self.no_turn(&name)),
        }
        self.end_what_is_over();
        self.waiting.retain(|place| place.seen.elapsed() < KEPT);
        self.waiting.sort_by_key(|place| place.since);
        let own = self.waiting.iter().find(|place| place.name == name);
        let takes = [false, true].map(|beside| own.is_some_and(|place| place.takes(beside)));
        let ahead = self.here().take_while(|place| place.name != name);
        let ahead = ahead.filter(|place| (0..2).any(|at| takes[at] && place.takes(at == 1)));
        let ahead = ahead.collect::<Vec<_>>();
        let is_first = |beside: bool| !ahead.iter().any(|place| place.takes(beside));
        let left = match (takes[0], &self.turn) {
            (true, None) => playing(),
            _ => None,
        };
        let plays = left.as_ref().filter(|play| !play.is_left());
        let is_free = self.turn.is_none() && self.others == 0 && plays.is_none();
        let project = takes[0] && is_first(false) && is_free;
        let room = (takes[1] && is_first(true))
            .then(|| room(self, own.map_or(Kind::Usual, Place::studio)));
        // One that can go beside leaves the project's Studio to one that cannot.
        let is_needed = (self.here()).any(|place| place.name != name && !place.takes(true));
        let beside = matches!(room, Some(Ok(()))) && (is_needed || !project);
        if project || beside {
            self.begin(&name, beside);
            return Ok(json!({
                "yours": true,
                "minutes": time.map(|time| time.as_secs().div_ceil(60)),
                "waiting": waiting,
                "beside": beside,
                "playLeft": !beside && left.is_some(),
            }));
        }
        let mut told = format!("Number {} in line for Studio", ahead.len() + 1);
        let holds = if let Some(turn) = self.turn.as_ref().filter(|_| takes[0]) {
            let wait = turn.left() + ahead.iter().map(|place| place.time).sum::<Duration>();
            let sooner = if takes[1] { "at the latest " } else { "" };
            told = format!(
                "{told}, {sooner}about {} from now. {}",
                long(wait),
                turn.told()
            );
            "turn"
        } else if !ahead.is_empty() {
            "turn"
        } else if !takes[0] {
            "memory"
        } else if self.others > 0 {
            told.push_str(". A command that works in Studio has to end first");
            "command"
        } else {
            let play = plays.map_or("A Play", |play| play.told.as_str());
            told = format!(
                "{told}. {play} has to end first; `rbx play -x` ends it, if it is yours or nobody needs it"
            );
            "play"
        };
        if !ahead.is_empty() {
            let names = ahead.iter().map(|place| place.told()).collect::<Vec<_>>();
            told.push_str(&format!(". Before you: {}", names.join(", ")));
        }
        if let Some(Err(short)) = room {
            told.push_str(&format!(". {short}"));
        }
        Ok(json!({ "yours": false, "before": ahead.len(), "for": holds, "told": told }))
    }

    fn begin(&mut self, name: &str, beside: bool) {
        self.ended.remove(name);
        let Some(at) = self.waiting.iter().position(|place| place.name == name) else {
            return;
        };
        let turn = Turn {
            of: self.waiting.remove(at),
            beside: beside.then(Beside::default),
            began: Instant::now(),
            runs: 0,
            used: None,
            told: 0,
            warned: None,
        };
        match beside {
            true => self.beside.push(turn),
            false => self.turn = Some(turn),
        }
    }

    /// Ends the turn of `name`, which `waits` where it goes on being the next.
    fn give_back(&mut self, name: &str, waits: bool) -> Answer<Value> {
        let own = self.turn.take_if(|turn| turn.of.name == name);
        let mut beside = self.beside.extract_if(.., |turn| turn.of.name == name);
        let own = own.or_else(|| beside.next());
        drop(beside);
        if let Some(turn) = own {
            turn.close();
            if waits {
                self.waiting.push(Place {
                    seen: ago(HERE),
                    ..turn.of
                });
            } else if !turn.of.is_command() {
                self.remember(
                    name.to_string(),
                    format!("`rbx turn {name} -x` gave it back"),
                );
            }
        } else if self.place(name).is_some() {
            self.waiting.retain(|place| place.name != name);
        } else if let Some((_, how)) = self.ended.get(name) {
            return Ok(json!({ "ended": true, "note": how }));
        } else {
            return Err(self.no_turn(name));
        }
        Ok(json!({ "ended": true }))
    }

    fn shown(&self, playing: Option<Playing>) -> Value {
        let mut shown = json!({});
        if let Some(turn) = &self.turn {
            shown["now"] = json!(turn.told());
            shown["name"] = json!(turn.of.name);
        }
        if let Some(play) = playing {
            shown["play"] = json!(play.told);
            shown["playOf"] = json!(play.turn);
        }
        // Whether somebody else's work may stand in the project's files.
        let of_project = |turn: &&Turn| turn.of.copy.is_none() && !turn.of.is_command();
        let turns = self.turn.iter().chain(&self.beside);
        shown["turns"] = turns.map(|turn| turn.of.name.as_str()).collect();
        shown["inProject"] = json!(self.turn.as_ref().filter(of_project).is_some());
        if !self.beside.is_empty() {
            shown["beside"] = self.beside.iter().map(Turn::told).collect();
        }
        let mut wait = self.turn.as_ref().map_or(Duration::ZERO, Turn::left);
        let next = self.here().map(|place| {
            let told = format!("{}, about {} from now", place.told(), long(wait));
            wait += place.time;
            told
        });
        let next = next.collect::<Vec<_>>();
        if !next.is_empty() {
            shown["next"] = json!(next);
        }
        if shown["now"].is_null() {
            shown["free"] = json!(shown["play"].is_null() && next.is_empty());
        }
        shown
    }
}

/// Serves `rbx turn`.
pub(crate) fn serve(studio: &Studio, parameters: &Value) -> Answer<Value> {
    let mut lines = LINES.lock_recover();
    let at = studio.line(&mut lines);
    let grows = lines.iter().map(Line::grows).sum::<u64>();
    let line = &mut lines[at];
    let name = parameters["name"].as_str().unwrap_or_default();
    match parameters["action"].as_str() {
        Some("ask") => {
            let asked = Asked::deserialize(parameters)
                .map_err(|error| Failure::new("bad_req", error.to_string(), false, "turn"))?;
            let agent = request_caller().unwrap_or_default().agent;
            line.ask(asked, agent, studio.playing, |line, kind| {
                has_room(line, kind, grows)
            })
        }
        Some("end") => line.give_back(name, parameters["waits"] == true),
        _ => {
            line.end_what_is_over();
            let mut shown = line.shown((studio.playing)());
            shown["isOpen"] = json!(studio.window.is_some());
            Ok(shown)
        }
    }
}

/// Whether the memory has room for one more Studio of this project, after what
/// those that are open will still take.
fn has_room(line: &Line, kind: Kind, grows: u64) -> std::result::Result<(), String> {
    let memory = crate::system::memory();
    let needs = line.studio_holds(kind) + shortage::kept_free(memory.total);
    let free = memory.free.saturating_sub(grows);
    if free >= needs {
        return Ok(());
    }
    Err(format!(
        "A Studio of its own beside the others needs {} of free memory, and {} are free{}",
        gigabytes(needs),
        gigabytes(memory.free),
        match grows {
            0 => String::new(),
            grows => format!(", of which the others will still take {}", gigabytes(grows)),
        }
    ))
}

/// Notes the Studio that a turn opened from its copy.
pub(crate) fn opened(copy: &str, pid: u32) {
    let mut lines = LINES.lock_recover();
    let turns = lines.iter_mut().flat_map(|line| &mut line.beside);
    let of_copy = |turn: &&mut Turn| turn.of.copy.as_ref().is_some_and(|own| own.root == copy);
    if let Some(turn) = { turns }.find(of_copy) {
        turn.beside = Some(Beside {
            pid: Some(pid),
            holds: 0,
        });
        turn.began = Instant::now();
        drop(lines);
        let noted = crate::project::copies::note_studio(copy.as_ref(), pid);
        if let Err(error) = noted {
            let text = format_args!("[renium] Studio {pid} is not noted: {error:#}");
            crate::app::output::log_global(1, text);
        }
    }
}

/// Closes the Studios of turns whose daemon ended before it could.
fn close_what_is_left() {
    static LOOKED: Mutex<Option<Instant>> = Mutex::new(None);
    let mut looked = LOOKED.lock_recover();
    if looked.is_some_and(|at| at.elapsed() < RESTED) {
        return;
    }
    *looked = Some(Instant::now());
    drop(looked);
    crate::project::copies::studios_left()
        .into_iter()
        .for_each(close_studio);
}

fn close_studio(pid: u32) {
    thread::spawn(move || {
        if let Err(error) = crate::studio::automation::end_studio(pid) {
            let text = format_args!("[renium] Studio {pid} did not close: {error:#}");
            crate::app::output::log_global(1, text);
        }
    });
}

/// Ends the turns beside the project's Studio that are over, since a Studio
/// nobody works in takes memory, and measures those that go on.
pub(crate) fn look_after(pid_of: impl Fn(&str) -> Option<u32>) {
    close_what_is_left();
    let studios = {
        let mut lines = LINES.lock_recover();
        for line in lines.iter_mut().filter(|line| !line.beside.is_empty()) {
            line.end_what_is_over();
        }
        let has_turn = |line: &&Line| line.turn.is_some() || !line.beside.is_empty();
        let used = lines.iter().filter(has_turn);
        let studios = used.flat_map(|line| {
            let own = line.window.as_deref().and_then(&pid_of);
            let beside = line.beside.iter().filter_map(|turn| turn.beside?.pid);
            own.into_iter().chain(beside)
        });
        studios.collect::<Vec<_>>()
    };
    let held = shortage::held_by(&studios);
    let mut lines = LINES.lock_recover();
    for line in lines.iter_mut() {
        let own = line.window.as_deref().and_then(&pid_of);
        if let Some(holds) = own.and_then(|pid| held.get(&pid)) {
            line.holds = *holds;
            line.grew(own, *holds);
        }
        for at in 0..line.beside.len() {
            let Some(Beside { pid: Some(pid), .. }) = line.beside[at].beside else {
                continue;
            };
            if let Some(holds) = held.get(&pid) {
                line.beside[at].beside = Some(Beside {
                    pid: Some(pid),
                    holds: *holds,
                });
                line.grew(Some(pid), *holds);
            }
        }
    }
}

/// Whose turn it is in a Studio, for its status.
pub(crate) fn told(studio: &Studio) -> Option<String> {
    let mut lines = LINES.lock_recover();
    let at = studio.line(&mut lines);
    let line = &lines[at];
    let told = line.turn.as_ref()?.told();
    Some(match line.here().count() {
        0 => told,
        waiting => format!("{told}. {waiting} in line, `rbx turn` lists them"),
    })
}

/// Whether anybody has a turn or waits for one.
pub(crate) fn is_used() -> bool {
    let lines = LINES.lock_recover();
    (lines.iter()).any(Line::is_used)
}

/// A command that works in a Studio.
pub(crate) struct Inside {
    line: usize,
    turn: String,
}

impl Drop for Inside {
    fn drop(&mut self) {
        let mut lines = LINES.lock_recover();
        let line = &mut lines[self.line];
        if self.turn.is_empty() {
            line.others = line.others.saturating_sub(1);
        } else if let Some(turn) = line.turn_of(&self.turn) {
            turn.runs = turn.runs.saturating_sub(1);
            turn.used = Some(Instant::now());
        }
    }
}

/// Lets `command` work in Studio for as long as the answer lives. An agent's
/// waits for up to `limit` while Studio is another's, and is refused at once
/// when that takes longer. The user and Renium itself wait for nobody.
pub(crate) fn enter(
    studio: &Studio,
    command: &dyn Fn() -> String,
    (starts, measures): (Starts, Measures),
    limit: Duration,
    lease: Option<&BridgeRequestLease>,
) -> Answer<Inside> {
    let caller = request_caller().unwrap_or_default();
    if !caller.turn.is_empty() {
        let at = studio.line(&mut LINES.lock_recover());
        keep_quiet(at, &caller.turn, measures, lease)?;
    }
    let asked = Instant::now();
    let deadline = asked + limit;
    let mut note = WaitNote::new();
    loop {
        ensure_active(lease)?;
        let mut lines = LINES.lock_recover();
        let at = studio.line(&mut lines);
        let line = &mut lines[at];
        if caller.turn == KEEPS {
            line.others += 1;
            return Ok(Inside {
                line: at,
                turn: String::new(),
            });
        }
        if !caller.turn.is_empty() {
            let news = line.enter_turn(&caller.turn, studio.copy)?;
            drop(lines);
            if let Some(news) = news {
                emit_last_notice(&news);
            }
            return Ok(Inside {
                line: at,
                turn: caller.turn,
            });
        }
        line.end_what_is_over();
        let out = line.keeps_out(starts, asked, studio.playing);
        let Some((told, longest)) = out.filter(|_| caller.is_agent) else {
            line.others += 1;
            return Ok(Inside {
                line: at,
                turn: String::new(),
            });
        };
        if longest > deadline.saturating_duration_since(Instant::now())
            || Instant::now() >= deadline
        {
            let goes_on = longest == Duration::MAX;
            return Err(line.refusal(&command(), &told, goes_on));
        }
        drop(lines);
        note.tell(|| format!("Waiting for Studio: {told}"));
        thread::sleep(LOOK_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Caller;

    fn in_studio<T>(
        root: &str,
        window: Option<&str>,
        playing: Option<&str>,
        act: impl FnOnce(&Studio) -> T,
    ) -> T {
        act(&Studio {
            root,
            window,
            is_open: &|window| !window.starts_with("closed"),
            playing: &|| {
                playing.map(|turn| Playing {
                    told: "The Play started 5 s ago by `rbx play -s`".to_string(),
                    turn: turn.to_string(),
                })
            },
            copy: None,
        })
    }

    type Told<T> = std::result::Result<T, String>;

    fn text<T>(answer: Answer<T>) -> Told<T> {
        answer.map_err(|failure| failure.0.m)
    }

    fn served(root: &str, parameters: &Value) -> Told<Value> {
        text(in_studio(root, None, None, |studio| {
            serve(studio, parameters)
        }))
    }

    fn asks(root: &str, name: &str, minutes: Option<u32>) -> Told<Value> {
        let why = format!("work of {name}");
        let asked = json!({ "action": "ask", "name": name, "minutes": minutes, "why": why });
        served(root, &asked)
    }

    fn ends(root: &str, name: &str) -> Told<Value> {
        served(root, &json!({ "action": "end", "name": name }))
    }

    fn change(root: &str, act: impl FnOnce(&mut Line)) {
        let mut lines = LINES.lock_recover();
        act(lines.iter_mut().find(|line| line.root == root).unwrap());
    }

    fn failure<T>(answer: Told<T>) -> String {
        answer.err().unwrap()
    }

    fn passes(root: &str, starts: Starts, plays: bool) -> Told<Inside> {
        let command = || "ps".to_string();
        text(in_studio(root, None, plays.then_some(""), |studio| {
            enter(
                studio,
                &command,
                (starts, Measures::Nothing),
                Duration::ZERO,
                None,
            )
        }))
    }

    /// What a command of an agent is told, and whether it works in Studio.
    fn enters(root: &str, turn: &str, starts: Starts, plays: bool) -> (Vec<String>, Told<()>) {
        let told = crate::daemon::fixture_request_notices(Caller {
            turn: turn.to_string(),
            is_agent: true,
            hears: true,
            ..Caller::default()
        });
        let entered = passes(root, starts, plays).map(drop);
        (told(), entered)
    }

    #[test]
    fn agents_have_studio_in_the_order_in_which_they_asked() {
        let root = "line-order";
        let has = |name: &str, minutes| asks(root, name, minutes).unwrap()["yours"] == true;
        assert!(has("lamps", Some(10)));
        let alone = served(root, &json!({ "action": "show" })).unwrap();
        assert!(
            alone["free"].is_null() && alone.get("next").is_none(),
            "{alone}"
        );
        let world = asks(root, "world", Some(8)).unwrap();
        assert_eq!(
            (&world["before"], &world["for"]),
            (&json!(0), &json!("turn"))
        );
        let doors = asks(root, "doors", Some(5)).unwrap();
        assert_eq!(doors["before"], 1);
        assert_eq!(
            doors["told"],
            "Number 2 in line for Studio, about 18 min from now. `lamps` has Studio for another 10 min: work of lamps. Before you: `world` (8 min: work of world)"
        );
        let shown = served(root, &json!({ "action": "show" })).unwrap();
        assert_eq!(shown["next"].as_array().unwrap().len(), 2);
        assert_eq!(
            shown["now"],
            "`lamps` has Studio for another 10 min: work of lamps"
        );
        let status = in_studio(root, None, None, told).unwrap();
        assert!(status.ends_with("2 in line, `rbx turn` lists them"));
        assert!(has("lamps", None), "its own turn goes on");
        let more = asks(root, "lamps", Some(30)).unwrap();
        assert_eq!(
            (&more["waiting"], &more["minutes"]),
            (&json!(2), &json!(10)),
            "a turn grows only while nobody waits"
        );

        let ends = |name: &str| ends(root, name);
        ends("lamps").unwrap();
        assert!(!has("doors", None) && has("world", None) && !has("doors", None));
        assert!(failure(asks(root, "lamps", None)).contains("`rbx turn lamps -x` gave it back"));
        assert!(!has("lamps", Some(3)));

        // Nobody waits behind one that has gone; it finds its place again.
        change(root, |line| line.place("doors").unwrap().seen = ago(HERE));
        ends("world").unwrap();
        assert!(has("lamps", None));
        assert_eq!(asks(root, "doors", None).unwrap()["before"], 0);
        ends("doors").unwrap();
        ends("lamps").unwrap();
        assert_eq!(served(root, &json!({})).unwrap()["free"], true);
        assert!(failure(ends("nobody")).contains("has no turn"));
    }

    #[test]
    fn a_turn_ends_for_another_agent_once_its_time_is_over_and_it_rests() {
        let root = "line-ends";
        let yours = |name: &str| asks(root, name, Some(1)).unwrap()["yours"] == true;
        let turn = |began: u64, used: Option<u64>, runs: usize| {
            change(root, |line| {
                let turn = line.turn.as_mut().unwrap();
                turn.began = ago(Duration::from_secs(began));
                turn.used = used.map(|used| ago(Duration::from_secs(used)));
                turn.runs = runs;
            });
        };
        assert!(yours("lamps"));
        for (began, used, runs) in [(30, Some(30), 0), (90, Some(20), 0), (130, Some(120), 1)] {
            turn(began, used, runs);
            assert!(!yours("world"), "{began} {used:?} {runs}");
        }
        turn(130, Some(61), 0);
        let own = enters(root, "lamps", Starts::Nothing, false);
        assert_eq!(
            own.0,
            [
                "Your 1 min are over and 1 waits for Studio: come to an end, then `rbx turn lamps -x`"
            ]
        );
        assert!(own.1.is_ok() && !yours("world"));
        turn(130, Some(61), 0);
        assert!(yours("world"));
        let late = failure(enters(root, "lamps", Starts::Nothing, false).1);
        assert_eq!(
            late,
            "The turn of `lamps` ended 0 s ago: its 1 min were over and nothing had run in it for 1 min. `rbx turn lamps MINUTES WHY` asks for another one"
        );

        // One that missed its turn is the next.
        assert!(!yours("doors"));
        turn(121, None, 0);
        assert!(!yours("lamps") && yours("doors"));
        let missed = failure(enters(root, "world", Starts::Nothing, false).1);
        assert!(missed.ends_with("`rbx turn world` waits there"), "{missed}");
        assert_eq!(asks(root, "world", None).unwrap()["before"], 0);
        assert_eq!(asks(root, "lamps", None).unwrap()["before"], 1);

        // The turn of a command lasts as long as it runs.
        turn(130, None, 0);
        change(root, |line| {
            line.turn.as_mut().unwrap().of.process = Some(std::process::id())
        });
        assert!(!yours("world"));
        change(root, |line| {
            line.turn.as_mut().unwrap().of.process = Some(0)
        });
        assert!(yours("world"));

        // One that gave its turn back to wait again hears of its place in line,
        // and not of the turn that it missed before.
        let waits = json!({ "action": "end", "name": "world", "waits": true });
        served(root, &waits).unwrap();
        let waits = failure(enters(root, "world", Starts::Nothing, false).1);
        assert!(waits.contains("not the turn of `world` yet"), "{waits}");

        // How a turn ended is told for an hour.
        let before = Instant::now().checked_sub(REMEMBERED);
        change(root, |line| {
            line.remember("doors".to_string(), "it did".to_string());
            if let Some(before) = before {
                line.ended.get_mut("doors").unwrap().0 = before;
            }
            line.remember("trees".to_string(), "it did".to_string());
            assert_eq!(line.ended.contains_key("doors"), before.is_none());
        });
    }

    #[test]
    fn the_commands_of_other_agents_stay_out_of_a_turn() {
        let root = "line-out";
        let other = |starts, plays| enters(root, "", starts, plays).1;
        assert!(other(Starts::Play, false).is_ok());
        assert!(failure(enters(root, "lamps", Starts::Nothing, false).1).contains("asks for one"));
        asks(root, "lamps", Some(10)).unwrap();
        asks(root, "world", Some(5)).unwrap();
        assert_eq!(
            failure(other(Starts::Nothing, false)),
            "`lamps` has Studio for another 10 min: work of lamps. One more waits. `rbx ps` did not run. `rbx turn NAME MINUTES WHY` gets in line and returns when it is your turn, `-w 600` waits for this one command. If you are `lamps`, put `--turn lamps` in the command, or `turn lamps` first in the call"
        );
        assert!(
            failure(enters(root, "world", Starts::Nothing, false).1)
                .contains("not the turn of `world` yet")
        );
        assert!(passes(root, Starts::Play, false).is_ok(), "the user");
        let own = enters(root, "lamps", Starts::Play, false);
        assert!(own.1.is_ok());
        assert_eq!(own.0.len(), 1);
        assert!(own.0[0].starts_with("1 waits for Studio, which is yours for another 10 min"));
        assert!(enters(root, "lamps", Starts::Play, false).0.is_empty());
        change(root, |line| {
            line.turn.as_mut().unwrap().of.time = Duration::ZERO
        });
        let over = enters(root, "lamps", Starts::Play, false).0.concat();
        assert!(over.contains("are over and 1 waits"), "{over}");

        // A command that asked for its turn by -w keeps out other Plays only.
        ends(root, "lamps").unwrap();
        ends(root, "world").unwrap();
        asks(root, "#7", Some(1)).unwrap();
        assert!(other(Starts::Nothing, false).is_ok());
        let refused = failure(other(Starts::Play, false));
        assert!(
            refused.contains("has Studio until it ends")
                && refused.ends_with("waits for this one command"),
            "{refused}"
        );
        ends(root, "#7").unwrap();
        assert!(other(Starts::Play, false).is_ok());
    }

    #[test]
    fn a_turn_waits_for_the_play_and_the_command_that_run() {
        let root = "line-play";
        let ask = |playing: Option<&str>| {
            let asked = json!({ "action": "ask", "name": "lamps", "minutes": 5 });
            text(in_studio(root, None, playing, |studio| {
                serve(studio, &asked)
            }))
            .unwrap()
        };
        let running = passes(root, Starts::Nothing, false).unwrap();
        let waits = ask(None);
        assert_eq!(waits["for"], "command");
        assert_eq!(
            waits["told"],
            "Number 1 in line for Studio. A command that works in Studio has to end first"
        );
        drop(running);
        for turn in ["", "#7"] {
            assert_eq!(ask(Some(turn))["for"], "play");
        }
        let other = |starts, plays| enters(root, "", starts, plays).1;
        assert!(other(Starts::Nothing, true).is_ok() && other(Starts::Play, true).is_ok());
        assert!(
            failure(other(Starts::PlayAgain, true)).contains("does not start again. It goes on")
        );
        for starts in [Starts::Nothing, Starts::Play] {
            let told = failure(other(starts, false));
            assert!(told.starts_with("`lamps` (5 min) is next in line"));
        }
        change(root, |line| {
            line.place("lamps").unwrap().since += Duration::from_secs(9);
        });
        assert!(other(Starts::Nothing, false).is_ok(), "it asked before");

        let left = ask(Some("world"));
        assert_eq!(
            (&left["yours"], &left["playLeft"]),
            (&json!(true), &json!(true))
        );
    }

    /// Asks for a turn in a copy, for which the memory has `room`.
    fn copies(root: &str, name: &str, tries: bool, room: bool) -> Value {
        let _ = served(root, &json!({}));
        let copy = json!({ "root": format!("copy-{name}"), "tries": tries, "window": true });
        let asked = json!({ "name": name, "minutes": 5, "why": "it", "copy": copy });
        let mut answer = Value::Null;
        change(root, |line| {
            let room = |_: &Line, _| match room {
                true => Ok(()),
                false => Err("No room".to_string()),
            };
            let asked = Asked::deserialize(&asked).unwrap();
            answer = text(line.ask(asked, String::new(), || None, room)).unwrap();
        });
        answer
    }

    fn has(answer: &Value) -> Option<bool> {
        (answer["yours"] == true).then(|| answer["beside"] == true)
    }

    #[test]
    fn turns_in_copies_go_beside_each_other_while_the_memory_has_room() {
        let root = "line-beside";
        assert_eq!(has(&copies(root, "lamps", true, true)), Some(false));
        assert_eq!(has(&copies(root, "doors", true, true)), Some(true));
        assert_eq!(has(&copies(root, "world", false, true)), Some(true));
        let waits = copies(root, "trees", false, false);
        assert_eq!(
            (&waits["for"], &waits["told"]),
            (
                &json!("memory"),
                &json!("Number 1 in line for Studio. No room")
            )
        );
        let either = copies(root, "sky", true, false);
        assert_eq!(
            (&either["before"], &either["for"]),
            (&json!(1), &json!("turn"))
        );

        // One that needs a Studio of its own does not hold up the project's.
        ends(root, "lamps").unwrap();
        assert_eq!(has(&copies(root, "sky", true, false)), Some(false));
        let plain = asks(root, "plain", Some(5)).unwrap();
        assert!(plain["yours"] == false && plain["before"] == 0);
        ends(root, "sky").unwrap();
        // It leaves the project's Studio to one that cannot go beside.
        assert_eq!(
            has(&copies(root, "hall", true, true)),
            None,
            "it came later"
        );
        ends(root, "trees").unwrap();
        assert_eq!(has(&copies(root, "hall", true, true)), Some(true));
        assert_eq!(asks(root, "plain", None).unwrap()["yours"], true);

        let shown = served(root, &json!({})).unwrap();
        assert_eq!(shown["beside"].as_array().unwrap().len(), 3);
        assert_eq!(shown["turns"], json!(["plain", "doors", "world", "hall"]));
        assert_eq!(shown["inProject"], true);
        for name in ["doors", "world", "hall", "plain"] {
            ends(root, name).unwrap();
        }
        assert_eq!(served(root, &json!({})).unwrap()["free"], true);
    }

    #[test]
    fn the_first_in_line_leaves_the_projects_studio_to_one_that_needs_it() {
        let root = "line-leaves";
        assert_eq!(has(&copies(root, "lamps", true, true)), Some(false));
        assert_eq!(has(&copies(root, "hall", true, false)), None);
        assert_eq!(asks(root, "plain", Some(5)).unwrap()["before"], 1);
        ends(root, "lamps").unwrap();
        assert_eq!(has(&copies(root, "hall", true, true)), Some(true));
        assert_eq!(asks(root, "plain", None).unwrap()["yours"], true);
        for name in ["hall", "plain"] {
            ends(root, name).unwrap();
        }
    }

    #[test]
    fn open_studios_take_more_memory_until_their_play_runs() {
        let root = "line-grows";
        copies(root, "lamps", true, true);
        copies(root, "doors", true, true);
        change(root, |line| {
            assert_eq!(line.grows(), A_WINDOW, "one that has yet to open");
            (line.most, line.holds) = (7, 4);
            line.beside[0].beside.as_mut().unwrap().holds = 2;
            assert_eq!(line.grows(), 3 + 5);
            line.turn = None;
            assert_eq!(line.grows(), 5);
            line.beside.clear();
            assert_eq!(line.grows(), 0);
        });
    }

    #[test]
    fn a_studio_beside_the_others_needs_what_the_open_ones_leave() {
        let mut line = Line::default();
        line.grew(None, 5);
        line.grew(None, 3);
        assert_eq!((line.most, line.studio_holds(Kind::Usual)), (5, 5));
        line.most = 1 << 50;
        let short = |grows| has_room(&line, Kind::Usual, grows).unwrap_err();
        let told = short(0);
        let needs = "A Studio of its own beside the others needs 1048";
        assert!(
            told.starts_with(needs) && told.ends_with(" GB are free"),
            "{told}"
        );
        let told = short(3 << 30);
        assert!(told.ends_with(" GB are free, of which the others will still take 3.0 GB"));
        line.most = 1;
        let all_is_taken = has_room(&line, Kind::Usual, u64::MAX);
        assert!(all_is_taken.is_err(), "whatever is free now");

        let root = "line-opened";
        copies(root, "opened-lamps", true, true);
        copies(root, "opened-doors", true, true);
        let pid = |line: &mut Line| line.beside[0].beside.unwrap().pid;
        opened("copy-nobody", 7);
        change(root, |line| assert_eq!(pid(line), None));
        opened("copy-opened-doors", 7);
        change(root, |line| {
            assert_eq!(pid(line), Some(7));
            // There is nothing to close at its end.
            line.beside[0].beside = Some(Beside::default());
            (line.turn, line.waiting) = (None, Vec::new());
            assert!(line.is_used(), "a Studio is open beside the first");
        });
    }

    #[test]
    fn a_line_is_used_while_somebody_has_a_turn_or_a_place() {
        let root = "line-used";
        asks(root, "lamps", Some(5)).unwrap();
        asks(root, "world", Some(5)).unwrap();
        let used = || {
            let mut used = false;
            change(root, |line| used = line.is_used());
            used
        };
        assert!(used() && is_used());
        change(root, |line| line.turn = None);
        assert!(used(), "one waits");
        // Where the system started later than that, the place goes instead.
        let before = Instant::now().checked_sub(KEPT);
        change(root, |line| match before {
            Some(before) => line.place("world").unwrap().seen = before,
            None => line.waiting.clear(),
        });
        assert!(!used());
    }

    #[test]
    fn a_command_of_a_turn_runs_where_the_turn_works() {
        let root = "line-copy";
        copies(root, "lamps", true, true);
        change(root, |line| {
            assert!(text(line.enter_turn("lamps", Some("copy-lamps"))).is_ok());
            let refused = failure(text(line.enter_turn("lamps", None)));
            assert_eq!(
                refused,
                "This did not run: the turn of `lamps` works in copy-lamps. Run its commands there"
            );
        });
    }

    #[test]
    fn a_measurement_has_the_computer_to_itself_for_its_seconds() {
        let root = "line-quiet";
        copies(root, "quiet-lamps", true, true);
        copies(root, "quiet-doors", true, true);
        let runs = |runs| {
            change(root, |line| {
                line.turn_of("quiet-doors").unwrap().runs = runs
            });
        };
        runs(1);
        let at = in_studio(root, None, None, |studio| {
            studio.line(&mut LINES.lock_recover())
        });
        let quiet = |name: &str, measures| keep_quiet(at, name, measures, None).is_ok();
        let measured = |name: &str| LINES.lock_recover()[at].is_measured(name);
        let begins = Measures::Begins(Duration::from_secs(9));
        thread::scope(|scope| {
            let measures = scope.spawn(|| quiet("quiet-lamps", begins));
            thread::sleep(LOOK_EVERY * 5);
            assert!(!measures.is_finished() && measured("quiet-doors"));
            runs(0);
            assert!(measures.join().unwrap());
        });
        assert!(measured("quiet-doors") && !measured("quiet-lamps"));
        thread::scope(|scope| {
            let waits = scope.spawn(|| quiet("quiet-doors", Measures::Nothing));
            thread::sleep(LOOK_EVERY * 5);
            assert!(!waits.is_finished());
            assert!(quiet("quiet-lamps", Measures::Ends));
            assert!(waits.join().unwrap());
        });
    }

    #[test]
    fn a_place_in_line_can_change_and_outlives_its_command() {
        let root = "line-kept";
        asks(root, "lamps", Some(5)).unwrap();
        asks(root, "world", Some(5)).unwrap();
        asks(root, "doors", Some(5)).unwrap();
        change(root, |line| {
            line.place("world").unwrap().waiter = std::process::id()
        });
        let changed = asks(root, "world", Some(9)).unwrap();
        assert_eq!(changed["changed"], "`world` (9 min: work of world)");
        change(root, |line| {
            let place = line.place("world").unwrap();
            place.seen = ago(KEPT.saturating_sub(Duration::from_secs(9)));
        });
        ends(root, "lamps").unwrap();
        assert_eq!(asks(root, "world", None).unwrap()["yours"], true);
    }

    #[test]
    fn a_command_that_asks_again_keeps_its_place() {
        let root = "line-again";
        let own = std::process::id();
        asks(root, "lamps", Some(5)).unwrap();
        let _told = crate::daemon::fixture_request_notices(Caller {
            process: own,
            ..Caller::default()
        });
        asks(root, "world", Some(5)).unwrap();
        // Another command takes the place of one that is gone.
        change(root, |line| {
            let place = line.place("world").unwrap();
            (place.seen, place.waiter) = (ago(HERE), 0);
        });
        asks(root, "world", Some(7)).unwrap();
        change(root, |line| {
            let place = line.place("world").unwrap();
            assert!(place.is_here() && place.waiter == own);
        });
        let again = asks(root, "world", Some(9)).unwrap();
        assert!(
            again["before"] == 0 && again["changed"].is_null(),
            "{again}"
        );
        for name in ["world", "lamps"] {
            ends(root, name).unwrap();
        }
    }

    #[test]
    fn each_studio_has_a_line_that_outlives_its_window() {
        let ask = |root: &str, window: Option<&str>, name: &str| {
            let asked = json!({ "action": "ask", "name": name, "minutes": 5 });
            text(in_studio(root, window, None, |studio| {
                serve(studio, &asked)
            }))
            .unwrap()["yours"]
                == true
        };
        let root = "line-studios";
        assert!(ask(root, None, "lamps"), "before its Studio is open");
        assert!(ask(root, Some("closed-1"), "lamps") && !ask(root, Some("closed-1"), "world"));
        assert!(!ask(root, Some("open-2"), "world"), "opened again");
        assert!(
            !ask("line-worktree", Some("open-2"), "doors"),
            "another project's command"
        );
        assert!(
            ask(root, Some("open-3"), "doors"),
            "a second Studio of the project"
        );
        assert!(!ask(root, Some("open-2"), "doors") && !ask(root, None, "doors"));
        for window in [None, Some("open-2")] {
            let shown = in_studio(root, window, None, |studio| serve(studio, &json!({})));
            assert_eq!(text(shown).unwrap()["isOpen"], window.is_some());
        }
    }
}
