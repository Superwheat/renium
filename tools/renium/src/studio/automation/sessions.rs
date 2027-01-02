//! What the daemon keeps of the Play session it started in each Edit window:
//! how to start it again, the scripts that changed since, and the agents that
//! work in it.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::network::Every;
use super::result_text::compact_value;
use super::{PlayLaunchPlan, Saves, SavesMode};
use crate::daemon::{Caller, is_process_alive, request_caller};
use crate::studio::bridge::{BridgeServer, BridgeTarget, request_edit_runtime};
use crate::studio::diagnosis::a_kick_ended_the_test;
use crate::studio::headless;
use crate::system::LockRecover;

/// What a session that ended with its Studio is said to have done.
pub(crate) const STUDIO_CLOSED: &str = "ended when its Studio closed";

struct Event {
    at: Instant,
    by: Caller,
}

impl Event {
    fn now() -> Self {
        Self {
            at: Instant::now(),
            by: request_caller().unwrap_or_default(),
        }
    }

    fn told(&self) -> String {
        let seconds = self.at.elapsed().as_secs();
        format!("{seconds} s ago by `rbx {}`", self.by.command)
    }
}

/// What was told, as if no time had gone by: a busy machine takes some.
#[cfg(test)]
pub(super) fn at_once(told: &str) -> String {
    let seconds = regex::Regex::new(r"\d+ s ago").unwrap();
    seconds.replace_all(told, "0 s ago").into_owned()
}

enum End {
    Command(&'static str, Event),
    StudioClosed,
    NeverReady,
}

struct Session {
    project: Option<PathBuf>,
    studio: u32,
    plan: PlayLaunchPlan,
    saves: Saves,
    began: Event,
    /// The play servers it was seen to run in.
    servers: Vec<String>,
    /// The command that is ending it now.
    stopping: Option<(&'static str, Event)>,
    ended: Option<End>,
    /// What every player of the session was started with.
    every: Every,
    /// The connection `rbx net set` gave each player, by name.
    network: BTreeMap<String, Value>,
    outdated: bool,
    changed: Vec<String>,
    /// The scripts it tries in place of the project's.
    trial: Option<(String, String)>,
    /// The other agents that were told of them, and when they last were.
    told_trial: HashMap<String, Instant>,
    /// Whether every command in it fails once the game raised an error.
    fails_on_errors: bool,
    /// Whether its one player has a server of its own for these alone.
    lent: bool,
    /// The agents in it, each with how many of `changed` it was told of.
    agents: HashMap<String, usize>,
    /// The agents that were not told yet that the session they worked in, the
    /// one before this or this one with its Studio, is gone.
    lost: HashSet<String>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Default::default);

/// An ordinary Play of a window, as a test needs one.
#[cfg(test)]
pub(crate) fn plain_play_began(window: &str) {
    let saves = Saves {
        mode: SavesMode::Real,
        block_http: false,
    };
    let plan = PlayLaunchPlan::Play;
    began(Instant::now(), 7, window, plan, saves, Every::default());
}

/// Notes a session that was asked for at `at`; it may have ended before it was
/// seen to run.
pub(super) fn began(
    at: Instant,
    studio: u32,
    edit_runtime_id: &str,
    plan: PlayLaunchPlan,
    mut saves: Saves,
    every: Every,
) {
    if saves.mode == SavesMode::Fresh {
        saves.mode = SavesMode::Copy;
    }
    let began = Event { at, ..Event::now() };
    let mut sessions = SESSIONS.lock_recover();
    let mut lost = sessions
        .remove(edit_runtime_id)
        .map(|last| last.agents.into_keys().chain(last.lost).collect())
        .unwrap_or_else(HashSet::new);
    if !began.by.agent.is_empty() {
        lost.remove(&began.by.agent);
    }
    sessions.insert(
        edit_runtime_id.to_string(),
        Session {
            project: crate::app::context::project_override(),
            studio,
            plan,
            saves,
            agents: HashMap::from([(began.by.agent.clone(), 0)]),
            began,
            servers: Vec::new(),
            stopping: None,
            ended: None,
            every,
            network: BTreeMap::new(),
            outdated: false,
            changed: Vec::new(),
            trial: None,
            told_trial: HashMap::new(),
            fails_on_errors: false,
            lent: false,
            lost,
        },
    );
}

/// Notes what the session that began last tries: what was `asked` for and the
/// scripts it is. An ordinary Play that needs a server of its own for them is
/// `lent` one.
pub(super) fn tries(edit_runtime_id: &str, asked: &str, said: &str, lent: bool) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.trial = Some((asked.to_string(), said.to_string()));
        session.lent = lent;
    }
}

/// Has every command in the session that began last fail once an error of the
/// game came.
pub(super) fn fail_on_errors(edit_runtime_id: &str) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.fails_on_errors = true;
    }
}

/// Whether the last session was started so, and a restart does the same.
pub(super) fn failed_on_errors(edit_runtime_id: &str) -> bool {
    let sessions = SESSIONS.lock_recover();
    (sessions.get(edit_runtime_id)).is_some_and(|session| session.fails_on_errors)
}

/// The servers of a running session whose commands fail once an error came.
pub(crate) fn failing_on_errors(edit_runtime_id: &str) -> Option<Vec<String>> {
    let sessions = SESSIONS.lock_recover();
    let session = sessions.get(edit_runtime_id)?;
    (session.fails_on_errors && session.ended.is_none()).then(|| session.servers.clone())
}

/// What a start says of the session that is in its way.
pub(super) fn in_the_way(edit_runtime_id: &str) -> String {
    let agent = request_caller().unwrap_or_default().agent;
    let sessions = SESSIONS.lock_recover();
    let of_another = sessions
        .get(edit_runtime_id)
        .filter(|session| session.ended.is_none() && session.began.by.agent != agent);
    match of_another {
        Some(session) => format!(
            "a session of another agent is running, started {} (`-w 300` waits for its end)",
            session.began.told()
        ),
        None => "a session is running".to_string(),
    }
}

/// What the last session was asked to try.
pub(super) fn tried(edit_runtime_id: &str) -> Option<String> {
    let sessions = SESSIONS.lock_recover();
    let (asked, _) = sessions.get(edit_runtime_id)?.trial.as_ref()?;
    Some(asked.clone())
}

pub(super) fn was_lent_a_server(edit_runtime_id: &str) -> bool {
    let sessions = SESSIONS.lock_recover();
    (sessions.get(edit_runtime_id)).is_some_and(|session| session.lent)
}

/// Notes the play servers of the session that began last.
pub(super) fn runs_in(edit_runtime_id: &str, servers: Vec<String>) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.servers = servers;
    }
}

/// Whether the agent of this request started the Play that `server` runs. The
/// user may have started it in Studio since, or another agent.
pub(super) fn is_own(edit_runtime_id: &str, server: &str) -> bool {
    let agent = request_caller().unwrap_or_default().agent;
    let sessions = SESSIONS.lock_recover();
    sessions.get(edit_runtime_id).is_some_and(|session| {
        session.began.by.agent == agent && session.servers.iter().any(|own| own == server)
    })
}

/// A Play that runs.
pub(crate) struct Playing {
    pub(crate) told: String,
    /// The name of the turn it was started in.
    pub(crate) turn: String,
}

impl Playing {
    /// Whether the turn it was started in is over, when nobody has one now.
    pub(crate) fn is_left(&self) -> bool {
        !self.turn.is_empty() && !self.turn.starts_with('#')
    }
}

pub(crate) fn playing(bridge: &BridgeServer, edit_runtime_id: &str) -> Option<Playing> {
    let runs = |target| bridge.play_runtimes(target, Some(edit_runtime_id));
    let servers = runs(BridgeTarget::Server);
    if servers.is_empty() && runs(BridgeTarget::Client).is_empty() {
        return None;
    }
    let sessions = SESSIONS.lock_recover();
    let own = sessions.get(edit_runtime_id).filter(|session| {
        let mut servers = servers.iter();
        servers.any(|server| session.servers.contains(&server.id))
    });
    Some(match own {
        Some(session) => Playing {
            told: format!("The Play started {}", session.began.told()),
            turn: session.began.by.turn.clone(),
        },
        None => Playing {
            told: "A Play that is starting or was started in Studio".to_string(),
            turn: String::new(),
        },
    })
}

/// While it lives, a session that is gone was ended by this command: Studio
/// takes seconds to answer a stop, and others miss their test at once.
pub(super) struct Stopping(String);

impl Drop for Stopping {
    fn drop(&mut self) {
        if let Some(session) = SESSIONS.lock_recover().get_mut(&self.0) {
            session.stopping = None;
        }
    }
}

pub(super) fn stopping(edit_runtime_id: &str, restarts: bool) -> Stopping {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.stopping = Some((stop_word(restarts), Event::now()));
    }
    Stopping(edit_runtime_id.to_string())
}

fn stop_word(restarts: bool) -> &'static str {
    if restarts { "restarted" } else { "stopped" }
}

/// Notes a stop, `restarts` when a start follows it. Who ends a session for
/// good needs no word of it later.
pub(super) fn ended(edit_runtime_id: &str, restarts: bool) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        let event = Event::now();
        if !restarts {
            session.agents.remove(&event.by.agent);
            session.lost.remove(&event.by.agent);
        }
        session.ended = Some(End::Command(stop_word(restarts), event));
    }
}

/// Notes that the session that began last was given up while it started.
pub(super) fn failed(edit_runtime_id: &str) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.ended = Some(End::NeverReady);
    }
}

/// Notes that a window is closed on request, which stops the Play in it.
pub(crate) fn closed(edit_runtime_id: &str) {
    let runs = |session: &Session| session.ended.is_none();
    let plays = (SESSIONS.lock_recover().get(edit_runtime_id)).is_some_and(runs);
    if plays {
        ended(edit_runtime_id, false);
    }
}

impl Session {
    fn how_it_ended(&self) -> Option<String> {
        Some(match self.ended.as_ref()? {
            End::Command(how, event) => format!("Play was {how} {}", event.told()),
            End::StudioClosed => format!("The Play started {} {STUDIO_CLOSED}", self.began.told()),
            End::NeverReady => format!("The Play started {} never got ready", self.began.told()),
        })
    }

    /// How it ended by the `status` of its Edit window, which came after any
    /// earlier look: a command may have noted its stop meanwhile.
    fn how_it_ended_by(&self, status: &Value) -> String {
        if let Some(told) = self.how_it_ended() {
            return told;
        }
        if let Some((how, event)) = &self.stopping {
            return format!("Play was {how} {}", event.told());
        }
        let began = self.began.told();
        let engine = headless::of(self.studio);
        if let Some(why) = engine.and_then(|engine| engine.why_test_ended()) {
            return format!("The Play started {began} is over: {why}");
        }
        if a_kick_ended_the_test(self.studio, SystemTime::now() - self.began.at.elapsed()) {
            return format!(
                "Studio itself ended the Play started {began} when its player was kicked: its dialog about an earlier kick is still open, and until Studio is closed and opened again every kick ends the Play"
            );
        }
        if let Some(error) = status["lastError"].as_str() {
            return format!("The Play started {began} ended with an error: {error}");
        }
        match end_test_value(status) {
            Some(value) => format!(
                "The Play started {began} ended by itself: `EndTest` was called with {value}"
            ),
            None => format!("The Play started {began} was ended in Studio, not by `EndTest`"),
        }
    }
}

/// What the last test of an Edit window gave `EndTest`, by the window's `status`.
pub(super) fn end_test_value(status: &Value) -> Option<Value> {
    Some(compact_value(&status["lastResult"])).filter(|value| !value.is_null())
}

/// How the last session of a window ended: by which command and when, or by
/// Studio or the game. None while it runs.
pub(crate) fn how_it_ended(bridge: &BridgeServer, edit_runtime_id: &str) -> Option<String> {
    let session = || SESSIONS.lock_recover();
    let told = session().get(edit_runtime_id)?.how_it_ended();
    told.or_else(|| {
        let status = super::ended_play_status(bridge, edit_runtime_id)?;
        let sessions = session();
        Some(sessions.get(edit_runtime_id)?.how_it_ended_by(&status))
    })
}

pub(super) fn has_server(bridge: &BridgeServer, edit_runtime_id: &str) -> bool {
    let server = BridgeTarget::Server;
    !bridge
        .play_runtimes(server, Some(edit_runtime_id))
        .is_empty()
}

/// How the session of a window ended whose server is gone, or goes: a headless
/// engine knows at once that its test is over.
pub(super) fn over(bridge: &BridgeServer, edit_runtime_id: &str) -> Option<String> {
    let asked = Instant::now();
    while has_server(bridge, edit_runtime_id) {
        let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id);
        let engine = edit.ok().and_then(headless::of);
        let ends = engine.is_some_and(|engine| engine.in_test() == Some(false));
        if !ends || asked.elapsed() >= super::TEST_END {
            return None;
        }
        thread::sleep(super::PLAY_POLL);
    }
    let status = super::ended_play_status(bridge, edit_runtime_id)?;
    let sessions = SESSIONS.lock_recover();
    let Some(session) = sessions.get(edit_runtime_id) else {
        return Some("The Play that was started in Studio has ended".to_string());
    };
    Some(session.how_it_ended_by(&status))
}

/// The answer to a request for a client of a window that has no Play.
pub(crate) fn no_play(bridge: &BridgeServer) -> String {
    let window = request_edit_runtime();
    let ended = window.and_then(|window| how_it_ended(bridge, &window));
    let why = ended.unwrap_or_else(|| "No Play session is running".to_string());
    format!("{why}. `rbx play -s` starts one")
}

/// The window a project works in takes over the session of the project's
/// Studio that closed, so a restart starts it as it was. An agent that worked
/// in it while it ran is told once that it is gone.
pub(crate) fn lost_with_studio(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    project: &Path,
) -> Option<String> {
    let runs = |window: &str, studio: u32| bridge.is_connected(window) || is_process_alive(studio);
    take_over_closed(edit_runtime_id, project, runs)
}

fn take_over_closed(
    edit_runtime_id: &str,
    project: &Path,
    runs: impl Fn(&str, u32) -> bool,
) -> Option<String> {
    let mut sessions = SESSIONS.lock_recover();
    let closed = sessions.iter().find(|(window, session)| {
        *window != edit_runtime_id
            && session.project.as_deref() == Some(project)
            && !runs(window, session.studio)
    });
    if let Some(window) = closed.map(|(window, _)| window.clone()) {
        let mut session = sessions.remove(&window)?;
        if session.ended.is_none() {
            session.ended = Some(End::StudioClosed);
            session
                .lost
                .extend(session.agents.drain().map(|(agent, _)| agent));
        }
        sessions
            .entry(edit_runtime_id.to_string())
            .or_insert(session);
    }
    let session = sessions.get_mut(edit_runtime_id)?;
    let agent = request_caller().unwrap_or_default().agent;
    (matches!(session.ended, Some(End::StudioClosed)) && session.lost.remove(&agent))
        .then(|| session.how_it_ended())
        .flatten()
}

/// The place changed, so a session of this window plays what it was before.
/// `scripts` are the ones that changed.
pub(crate) fn outdate(edit_runtime_id: &str, scripts: impl IntoIterator<Item = String>) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        session.outdated = true;
        for script in scripts {
            if !session.changed.contains(&script) {
                session.changed.push(script);
            }
        }
    }
}

/// The names of the scripts among `paths`; one that stands for its folder is
/// named with it.
pub(crate) fn scripts<P: AsRef<Path>>(paths: impl IntoIterator<Item = P>) -> Vec<String> {
    let name = |path: &Path| {
        let file = path.file_name()?.to_str()?;
        let folder = path.parent()?.file_name()?.to_str()?;
        (file.ends_with(".luau") || file.ends_with(".lua")).then(|| {
            if file.starts_with("init.") {
                format!("{folder}/{file}")
            } else {
                file.to_string()
            }
        })
    };
    let paths = paths.into_iter();
    paths.filter_map(|path| name(path.as_ref())).collect()
}

pub(super) fn is_outdated(edit_runtime_id: &str) -> bool {
    let sessions = SESSIONS.lock_recover();
    sessions
        .get(edit_runtime_id)
        .is_none_or(|session| session.outdated)
}

/// Whether the session of a window is a Run, which no client ever joins.
pub(crate) fn has_no_clients(edit_runtime_id: &str) -> bool {
    let sessions = SESSIONS.lock_recover();
    sessions
        .get(edit_runtime_id)
        .is_some_and(|session| session.plan == PlayLaunchPlan::Run && session.ended.is_none())
}

/// Notes the connection a player has from now on, None for the real one.
pub(super) fn connects(edit_runtime_id: &str, player: String, settings: Option<Value>) {
    if let Some(session) = SESSIONS.lock_recover().get_mut(edit_runtime_id) {
        match settings {
            Some(settings) => session.network.insert(player, settings),
            None => session.network.remove(&player),
        };
    }
}

pub(super) fn connections(edit_runtime_id: &str) -> BTreeMap<String, Value> {
    let sessions = SESSIONS.lock_recover();
    let session = sessions.get(edit_runtime_id);
    session.map_or_else(BTreeMap::new, |session| session.network.clone())
}

pub(super) fn every(edit_runtime_id: &str) -> Every {
    let sessions = SESSIONS.lock_recover();
    let session = sessions.get(edit_runtime_id);
    session.map_or_else(Every::default, |session| session.every)
}

pub(super) fn launched_as(edit_runtime_id: &str) -> Option<(PlayLaunchPlan, Saves)> {
    let sessions = SESSIONS.lock_recover();
    let session = sessions.get(edit_runtime_id)?;
    Some((session.plan, session.saves))
}

/// What the agent of this request does not know yet of the session it works
/// in: that it replaced the one the agent used, and that it runs old code. A
/// `test` of old code is told so each time. Nothing counts as told that a
/// command threw away.
pub(crate) fn news(edit_runtime_id: &str, tests: bool) -> Vec<String> {
    const AGAIN: Duration = Duration::from_secs(10);
    let caller = request_caller().unwrap_or_default();
    let mut sessions = SESSIONS.lock_recover();
    let Some(session) = sessions.get_mut(edit_runtime_id) else {
        return Vec::new();
    };
    let mut news = Vec::new();
    if !tests && !caller.hears {
        session.agents.entry(caller.agent).or_default();
        return news;
    }
    if caller.process != session.began.by.process && session.lost.remove(&caller.agent) {
        news.push(format!(
            "This is a new Play, started {}; what was set up in the last one is gone",
            session.began.told()
        ));
    }
    let is_own = session.began.by.agent == caller.agent;
    if let Some((asked, said)) = session.trial.as_ref().filter(|_| tests || !is_own) {
        let began = session.began.told();
        let known = session.told_trial.get(&caller.agent);
        let again = known.is_none_or(|at| at.elapsed() >= AGAIN);
        if known.is_none() || tests {
            news.push(format!(
                "This Play, started {began}, does not run the project's scripts but tries others, with {asked}: {said}. `rbx play -r` starts the project's"
            ));
        } else if again {
            news.push(format!(
                "Still the Play of another agent that tries scripts with {asked}, started {began}"
            ));
        }
        if again {
            (session.told_trial).insert(caller.agent.clone(), Instant::now());
        }
    }
    let told = session.agents.entry(caller.agent).or_default();
    if *told < session.changed.len() || tests && *told > 0 {
        *told = session.changed.len();
        news.push(format!(
            "This Play runs the code from before {} changed; `rbx play -r` runs the new code",
            session.changed.join(", ")
        ));
    }
    news
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::studio::bridge::routing_tests::fixture;

    fn by<T>(agent: &str, process: u32, command: &str, act: impl FnOnce() -> T) -> T {
        let done = crate::daemon::fixture_request_notices(Caller {
            agent: agent.to_string(),
            process,
            command: command.to_string(),
            hears: true,
            ..Caller::default()
        });
        let result = act();
        done();
        result
    }

    #[test]
    fn an_agent_is_told_once_what_happened_to_the_session_it_works_in() {
        let window = "news-window";
        let begin = || plain_play_began(window);
        let hears = |agent: &str, process: u32| {
            let news = by(agent, process, "l", || news(window, false));
            news.iter().map(|news| at_once(news)).collect::<Vec<_>>()
        };
        let nothing = Vec::<String>::new();
        let restart = "This is a new Play, started 0 s ago by `rbx play -r`; what was set up in the last one is gone";
        let old_code = "This Play runs the code from before Shop.luau, Pets/init.luau changed; `rbx play -r` runs the new code";

        by("ann", 1, "play -s", begin);
        assert_eq!(hears("bob", 2), nothing);
        runs_in(window, vec!["server-1".to_string()]);
        let owns = |agent: &str, server: &str| by(agent, 2, "bs", || is_own(window, server));
        assert!(owns("ann", "server-1") && !owns("bob", "server-1"));
        assert!(!owns("ann", "server-of-the-user"));
        let files = ["src/Shop.luau", "src/Pets/init.luau", "src/Map.renium"];
        outdate(window, scripts(files));
        assert_eq!(hears("ann", 3), [old_code]);
        assert_eq!(hears("ann", 4), nothing);
        assert_eq!(by("ann", 4, "test", || news(window, true)), [old_code]);

        by("bob", 5, "play -r", || ended(window, true));
        by("bob", 5, "play -r", begin);
        assert_eq!(hears("bob", 6), nothing);
        assert_eq!(hears("ann", 7), [restart]);
        assert_eq!(hears("ann", 7), nothing);

        by("ann", 8, "play -x", || ended(window, false));
        let ended_by_ann = "Play was stopped 0 s ago by `rbx play -x`";
        let told = how_it_ended(&fixture(), window).unwrap();
        assert_eq!(at_once(&told), ended_by_ann);
        by("bob", 9, "play -r", begin);
        assert_eq!(hears("ann", 10), nothing);

        // Agents that nothing tells apart are told by any command but the start's own.
        assert_eq!(hears("", 11), nothing);
        by("", 12, "play -r", begin);
        assert_eq!(hears("", 12), nothing);
        assert_eq!(hears("", 13), [restart]);
    }

    #[test]
    fn whoever_works_in_a_trial_of_another_agent_keeps_hearing_of_it() {
        let window = "trial-window";
        by("ann", 1, "play -s --with ../new", || {
            let saves = Saves {
                mode: SavesMode::Real,
                block_http: false,
            };
            began(
                Instant::now(),
                7,
                window,
                PlayLaunchPlan::Play,
                saves,
                Every::default(),
            );
            tries(window, "--with ../new", "Shop.luau is another", false);
        });
        let hears = |agent: &str| {
            let news = by(agent, 2, "lc", || news(window, false));
            news.iter().map(|news| at_once(news)).collect::<Vec<_>>()
        };
        let unread = crate::daemon::fixture_request_notices(Caller {
            agent: "bob".to_string(),
            ..Caller::default()
        });
        assert!(news(window, false).is_empty());
        unread();
        assert!(hears("ann").is_empty());
        assert_eq!(
            hears("bob"),
            [
                "This Play, started 0 s ago by `rbx play -s --with ../new`, does not run the project's scripts but tries others, with --with ../new: Shop.luau is another. `rbx play -r` starts the project's"
            ]
        );
        assert!(hears("bob").is_empty());
        let earlier = Instant::now() - Duration::from_secs(11);
        let mut sessions = SESSIONS.lock_recover();
        let session = sessions.get_mut(window).unwrap();
        session.told_trial.insert("bob".to_string(), earlier);
        drop(sessions);
        assert_eq!(
            hears("bob"),
            [
                "Still the Play of another agent that tries scripts with --with ../new, started 0 s ago by `rbx play -s --with ../new`"
            ]
        );
        let in_way = by("bob", 3, "play -s", || in_the_way(window));
        assert_eq!(
            at_once(&in_way),
            "a session of another agent is running, started 0 s ago by `rbx play -s --with ../new` (`-w 300` waits for its end)"
        );
        let own = by("ann", 3, "play -s", || in_the_way(window));
        assert_eq!(own, "a session is running");
    }

    #[test]
    fn the_next_window_of_a_project_takes_over_the_session_of_a_closed_studio() {
        let start = |agent: &str, window: &str, project: &str| {
            let _selection =
                crate::app::context::select_automation_for_thread(None, project.into(), None);
            let saves = Saves {
                mode: SavesMode::Copy,
                block_http: false,
            };
            by(agent, 1, "play -s", || {
                began(
                    Instant::now(),
                    7,
                    window,
                    PlayLaunchPlan::Multi(2),
                    saves,
                    Every::default(),
                )
            });
        };
        let hears = |agent: &str, window: &str, project: &str, runs: bool| {
            let told = by(agent, 2, "sc", || {
                take_over_closed(window, Path::new(project), |_, _| runs)
            });
            told.map(|told| at_once(&told))
        };
        let gone = Some("The Play started 0 s ago by `rbx play -s` ended when its Studio closed");

        start("ann", "closed-1", "game");
        for (player, settings) in [
            ("Player1", None),
            ("Player2", Some(json!({"inDelay": 100}))),
        ] {
            connects("closed-1", player.into(), Some(json!({"inDelay": 50})));
            connects("closed-1", player.into(), settings);
        }
        by("bob", 1, "l", || news("closed-1", false));
        assert_eq!(hears("ann", "closed-2", "game", true), None);
        assert_eq!(hears("ann", "closed-2", "other", false), None);
        assert_eq!(hears("eve", "closed-2", "game", false), None);
        assert_eq!(hears("ann", "closed-2", "game", false).as_deref(), gone);
        assert_eq!(hears("ann", "closed-2", "game", false), None);
        let told = how_it_ended(&fixture(), "closed-2").unwrap();
        assert_eq!(Some(at_once(&told).as_str()), gone);
        let (plan, saves) = launched_as("closed-2").unwrap();
        assert_eq!(
            (plan, saves.mode),
            (PlayLaunchPlan::Multi(2), SavesMode::Copy)
        );
        let slow = BTreeMap::from([("Player2".to_string(), json!({"inDelay": 100}))]);
        assert_eq!(connections("closed-2"), slow);

        // A new start tells the others that theirs is gone, and a stopped
        // session only leaves how it was started.
        start("ann", "closed-2", "game");
        assert!(connections("closed-2").is_empty());
        assert_eq!(by("bob", 3, "l", || news("closed-2", false)).len(), 1);
        by("ann", 4, "play -x", || ended("closed-2", false));
        assert_eq!(hears("bob", "closed-3", "game", false), None);
        assert!(launched_as("closed-3").is_some());

        start("ann", "closed-4", "other");
        by("ann", 5, "sx --terminate", || closed("closed-4"));
        assert_eq!(hears("ann", "closed-5", "other", false), None);
    }

    #[test]
    fn a_session_is_told_with_the_seconds_since_it_began() {
        let window = "told-later";
        let before = Instant::now() - Duration::from_secs(90);
        let saves = Saves {
            mode: SavesMode::Real,
            block_http: false,
        };
        by("ann", 1, "play -s", || {
            began(
                before,
                7,
                window,
                PlayLaunchPlan::Play,
                saves,
                Every::default(),
            );
        });
        let told = by("bob", 2, "play -s", || in_the_way(window));
        let (_, seconds) = told.split_once("started ").unwrap();
        let (seconds, _) = seconds.split_once(" s ago").unwrap();
        let since = before.elapsed().as_secs();
        assert!((90..=since).contains(&seconds.parse().unwrap()), "{told}");
    }
}
