//! The line for a Studio that several agents share. An agent asks for some
//! minutes under a name of its own. Once it is its turn, Studio works for the
//! commands that carry this name and for no other agent's, until the agent
//! gives it back or its time is over.
use std::collections::HashMap;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::automation::Failure;
use crate::automation::presence::WaitNote;
use crate::daemon::{emit_last_notice, is_process_alive, request_caller};
use crate::studio::automation::sessions::Playing;
use crate::studio::bridge::BridgeRequestLease;
use crate::system::LockRecover;

/// A command that waits in line asks twice a second. One that has not asked
/// for this long is gone.
const HERE: Duration = Duration::from_secs(5);
/// How long a place in line outlives the command that waited there.
const KEPT: Duration = Duration::from_secs(300);
/// A turn whose time is over goes on while its agent works. It ends for the
/// next one when nothing has run in it for this long.
const RESTED: Duration = Duration::from_secs(60);
/// A turn in which nothing ran at all goes to the next one after this long.
const UNUSED: Duration = Duration::from_secs(120);
const REMEMBERED: Duration = Duration::from_secs(3600);
const LOOK_EVERY: Duration = Duration::from_millis(20);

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
}

struct Turn {
    of: Place,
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
    waiting: Vec<Place>,
    /// The commands outside a turn that work in Studio now.
    others: usize,
    /// How the turns of these names ended.
    ended: HashMap<String, (Instant, String)>,
}

static LINES: Mutex<Vec<Line>> = Mutex::new(Vec::new());

/// The Studio that a request is for.
pub(crate) struct Studio<'a> {
    /// The root of the project the request is made in.
    pub(crate) root: &'a str,
    /// The Edit window, while one is open.
    pub(crate) window: Option<&'a str>,
    pub(crate) is_open: &'a dyn Fn(&str) -> bool,
    pub(crate) playing: &'a dyn Fn() -> Option<Playing>,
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
    process: Option<u32>,
}

fn ago(passed: Duration) -> Instant {
    let now = Instant::now();
    now.checked_sub(passed).unwrap_or(now)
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
        format!("`{name}` has Studio{time}{why}")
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

    /// Ends a turn that is over, for whoever wants Studio now.
    fn end_what_is_over(&mut self) {
        let Some(turn) = self.turn.take_if(|turn| turn.is_over()) else {
            return;
        };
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

    /// Takes in a command of the turn and says what to tell its agent.
    fn enter_turn(&mut self, name: &str) -> Answer<Option<String>> {
        let waiting = self.here().filter(|place| place.name != name).count();
        match &mut self.turn {
            Some(turn) if turn.of.name == name => {
                turn.runs += 1;
                turn.used = Some(Instant::now());
                Ok(turn.news(waiting))
            }
            _ => Err(self.no_turn(name)),
        }
    }

    fn ask(
        &mut self,
        asked: Asked,
        agent: String,
        playing: impl FnOnce() -> Option<Playing>,
    ) -> Answer<Value> {
        let Asked { name, why, .. } = asked;
        let time = asked
            .minutes
            .map(|minutes| Duration::from_secs_f64(minutes.clamp(0.0, 600.0) * 60.0));
        let waiting = self.here().filter(|place| place.name != name).count();
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.of.name == name) {
            if let Some(time) = time {
                turn.of.check(&agent)?;
                if waiting == 0 {
                    turn.of.time = turn.began.elapsed() + time;
                    turn.of.why = why;
                }
            }
            return Ok(json!({
                "yours": true, "minutes": turn.left().as_secs().div_ceil(60), "waiting": waiting,
            }));
        }
        let now = Instant::now();
        match (self.place(&name), time) {
            (Some(place), Some(time)) => {
                place.check(&agent)?;
                (place.time, place.why, place.process) = (time, why, asked.process);
                place.seen = now;
            }
            (Some(place), None) => place.seen = now,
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
                });
            }
            (None, None) => return Err(self.no_turn(&name)),
        }
        self.end_what_is_over();
        self.waiting.retain(|place| place.seen.elapsed() < KEPT);
        self.waiting.sort_by_key(|place| place.since);
        let before = self.here().take_while(|place| place.name != name);
        let before = before.map(|place| (place.told(), place.time));
        let (before, times): (Vec<_>, Vec<_>) = before.unzip();
        let mut told = format!("Number {} in line for Studio", before.len() + 1);
        let holds = if let Some(turn) = &self.turn {
            let wait = turn.left() + times.iter().sum::<Duration>();
            told = format!("{told}, about {} from now. {}", long(wait), turn.told());
            "turn"
        } else if !before.is_empty() {
            "turn"
        } else if self.others > 0 {
            told.push_str(". A command that works in Studio has to end first");
            "command"
        } else {
            match playing() {
                Some(play) if !play.is_left() => {
                    told = format!(
                        "{told}. {} has to end first; `rbx play -x` ends it, if it is yours or nobody needs it",
                        play.told
                    );
                    "play"
                }
                left => {
                    self.begin(&name);
                    return Ok(json!({
                        "yours": true,
                        "minutes": time.map(|time| time.as_secs().div_ceil(60)),
                        "waiting": waiting,
                        "playLeft": left.is_some(),
                    }));
                }
            }
        };
        if !before.is_empty() {
            told.push_str(&format!(". Before you: {}", before.join(", ")));
        }
        Ok(json!({ "yours": false, "before": before.len(), "for": holds, "told": told }))
    }

    fn begin(&mut self, name: &str) {
        self.ended.remove(name);
        let at = self.waiting.iter().position(|place| place.name == name);
        self.turn = at.map(|at| Turn {
            of: self.waiting.remove(at),
            began: Instant::now(),
            runs: 0,
            used: None,
            told: 0,
            warned: None,
        });
    }

    fn give_back(&mut self, name: &str) -> Answer<Value> {
        if let Some(turn) = self.turn.take_if(|turn| turn.of.name == name) {
            if !turn.of.is_command() {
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
    let line = &mut lines[at];
    let name = parameters["name"].as_str().unwrap_or_default();
    match parameters["action"].as_str() {
        Some("ask") => {
            let asked = Asked::deserialize(parameters)
                .map_err(|error| Failure::new("bad_req", error.to_string(), false, "turn"))?;
            let agent = request_caller().unwrap_or_default().agent;
            line.ask(asked, agent, studio.playing)
        }
        Some("end") => line.give_back(name),
        _ => {
            line.end_what_is_over();
            Ok(line.shown((studio.playing)()))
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
    (lines.iter()).any(|line| line.turn.is_some() || line.here().next().is_some())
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
        } else if let Some(turn) = line.turn.as_mut().filter(|turn| turn.of.name == self.turn) {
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
    starts: Starts,
    limit: Duration,
    lease: Option<&BridgeRequestLease>,
) -> Answer<Inside> {
    let caller = request_caller().unwrap_or_default();
    let asked = Instant::now();
    let deadline = asked + limit;
    let mut note = WaitNote::new();
    loop {
        if let Some(lease) = lease {
            lease
                .ensure_active()
                .map_err(|error| Failure::new("cancelled", error.to_string(), false, "retry"))?;
        }
        let mut lines = LINES.lock_recover();
        let at = studio.line(&mut lines);
        let line = &mut lines[at];
        if !caller.turn.is_empty() {
            let news = line.enter_turn(&caller.turn)?;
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
            enter(studio, &command, starts, Duration::ZERO, None)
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
        let status = in_studio(root, None, None, told).unwrap();
        assert!(status.ends_with("2 in line, `rbx turn` lists them"));
        assert!(has("lamps", None), "its own turn goes on");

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
        for (began, used, runs) in [(30, Some(30), 0), (90, Some(20), 0), (900, Some(800), 1)] {
            turn(began, used, runs);
            assert!(!yours("world"), "{began} {used:?} {runs}");
        }
        turn(900, Some(61), 0);
        let own = enters(root, "lamps", Starts::Nothing, false);
        assert_eq!(
            own.0,
            [
                "Your 1 min are over and 1 waits for Studio: come to an end, then `rbx turn lamps -x`"
            ]
        );
        assert!(own.1.is_ok() && !yours("world"));
        turn(900, Some(61), 0);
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
        turn(900, None, 0);
        change(root, |line| {
            line.turn.as_mut().unwrap().of.process = Some(std::process::id())
        });
        assert!(!yours("world"));
        change(root, |line| {
            line.turn.as_mut().unwrap().of.process = Some(0)
        });
        assert!(yours("world"));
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

        // A command that asked for its turn by -w keeps out other Plays only.
        ends(root, "lamps").unwrap();
        ends(root, "world").unwrap();
        asks(root, "#7", Some(1)).unwrap();
        assert!(other(Starts::Nothing, false).is_ok());
        assert!(failure(other(Starts::Play, false)).contains("has Studio until it ends"));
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
        assert_eq!(ask(None)["for"], "command");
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
    }
}
