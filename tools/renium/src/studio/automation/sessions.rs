//! What the daemon keeps of the Play session it started in each Edit window:
//! how to start it again, the scripts that changed since, and the agents that
//! work in it.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use super::{PlayLaunchPlan, Saves, SavesMode};
use crate::daemon::{Caller, request_caller};
use crate::system::LockRecover;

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
        format!(
            "{} s ago by `rbx {}`",
            self.at.elapsed().as_secs(),
            self.by.command
        )
    }
}

struct Session {
    plan: PlayLaunchPlan,
    saves: Saves,
    began: Event,
    ended: Option<(&'static str, Event)>,
    outdated: bool,
    changed: Vec<String>,
    /// The agents in it, each with how many of `changed` it was told of.
    agents: HashMap<String, usize>,
    /// The agents of the session before this one that were not told yet.
    lost: HashSet<String>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Default::default);

pub(super) fn began(edit_runtime_id: &str, plan: PlayLaunchPlan, mut saves: Saves) {
    if saves.mode == SavesMode::Fresh {
        saves.mode = SavesMode::Copy;
    }
    let began = Event::now();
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
            plan,
            saves,
            agents: HashMap::from([(began.by.agent.clone(), 0)]),
            began,
            ended: None,
            outdated: false,
            changed: Vec::new(),
            lost,
        },
    );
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
        let how = if restarts { "restarted" } else { "stopped" };
        session.ended = Some((how, event));
    }
}

/// When and by which command the last session of a window ended.
pub(crate) fn how_it_ended(edit_runtime_id: &str) -> Option<String> {
    let sessions = SESSIONS.lock_recover();
    let (how, event) = sessions.get(edit_runtime_id)?.ended.as_ref()?;
    Some(format!("Play was {how} {}", event.told()))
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

pub(super) fn launched_as(edit_runtime_id: &str) -> Option<(PlayLaunchPlan, Saves)> {
    let sessions = SESSIONS.lock_recover();
    let session = sessions.get(edit_runtime_id)?;
    Some((session.plan, session.saves))
}

/// What the agent of this request does not know yet of the session it works
/// in: that it replaced the one the agent used, and that it runs old code. A
/// `test` of old code is told so each time.
pub(crate) fn news(edit_runtime_id: &str, tests: bool) -> Vec<String> {
    let caller = request_caller().unwrap_or_default();
    let mut sessions = SESSIONS.lock_recover();
    let Some(session) = sessions.get_mut(edit_runtime_id) else {
        return Vec::new();
    };
    let mut news = Vec::new();
    if caller.process != session.began.by.process && session.lost.remove(&caller.agent) {
        news.push(format!(
            "This is a new Play, started {}; what was set up in the last one is gone",
            session.began.told()
        ));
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
    use super::*;

    fn by<T>(agent: &str, process: u32, command: &str, act: impl FnOnce() -> T) -> T {
        let done = crate::daemon::fixture_request_notices(Caller {
            agent: agent.to_string(),
            process,
            command: command.to_string(),
        });
        let result = act();
        done();
        result
    }

    #[test]
    fn an_agent_is_told_once_what_happened_to_the_session_it_works_in() {
        let window = "news-window";
        let begin = || {
            let saves = Saves {
                mode: SavesMode::Real,
                block_http: false,
            };
            began(window, PlayLaunchPlan::Play, saves);
        };
        let hears = |agent: &str, process: u32| by(agent, process, "l", || news(window, false));
        let nothing = Vec::<String>::new();
        let restart = "This is a new Play, started 0 s ago by `rbx play -r`; what was set up in the last one is gone";
        let old_code = "This Play runs the code from before Shop.luau, Pets/init.luau changed; `rbx play -r` runs the new code";

        by("ann", 1, "play -s", begin);
        assert_eq!(hears("bob", 2), nothing);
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
        assert_eq!(how_it_ended(window).as_deref(), Some(ended_by_ann));
        by("bob", 9, "play -r", begin);
        assert_eq!(hears("ann", 10), nothing);

        // Agents that nothing tells apart are told by any command but the start's own.
        assert_eq!(hears("", 11), nothing);
        by("", 12, "play -r", begin);
        assert_eq!(hears("", 12), nothing);
        assert_eq!(hears("", 13), [restart]);
    }
}
