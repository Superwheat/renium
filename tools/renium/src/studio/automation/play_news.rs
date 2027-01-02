//! What the runtimes of a Play tell on their own, errors and what befalls the
//! player, and which agent has heard of it.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::console::{self, REPORTED_NAMES};
use super::looks::REMEMBERED;
use super::own_lines;
use crate::automation::Failure;
use crate::daemon::{emit_last_notice, request_caller};
use crate::studio::bridge::{
    BRIDGE_ROLE_PLAY_SERVER, BridgeInfoPayload, BridgeServer, BridgeTarget,
};
use crate::system::LockRecover;

/// How many different new errors a reply tells whole.
const TOLD_WHOLE: usize = 6;
/// How many of the errors told before a stop names again.
const TOLD_AGAIN: usize = 3;
const SHORT: usize = 160;
/// How many sounds with the same fault a line names.
const SOUNDS_NAMED: usize = 2;
const RUNTIMES: usize = 24;
/// The number of the first error found in a log. A runtime counts from 1.
const MISSED_IDS: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Error,
    Player,
    /// A chunk that had left something running was removed.
    Ended,
    /// What a player hears as wrong.
    Sound,
    /// Assets that did not load because Roblox could not be reached.
    Unreached,
}

struct Item {
    id: u64,
    kind: Kind,
    message: String,
    stack: Option<String>,
    count: u64,
    /// The agent whose chunk it comes from.
    by: String,
    /// How often it had come when an agent last heard of it.
    told: HashMap<String, u64>,
}

impl Item {
    fn told(&self, agent: &str) -> u64 {
        self.told.get(agent).copied().unwrap_or_default()
    }

    /// Whether an agent hears of it: what comes with every frame only again
    /// when it has come ten times as often.
    fn is_due(&self, agent: &str) -> bool {
        let told = self.told(agent);
        self.count > told && (self.count < 10 || self.count >= told * 10)
    }

    fn entry(&self) -> Value {
        json!({
            "type": "MessageError",
            "message": self.message,
            "where": self.stack,
            "repeat": self.count,
        })
    }

    fn first_line(&self) -> &str {
        self.message.lines().next().unwrap_or_default().trim_end()
    }

    fn short(&self) -> String {
        let line = own_lines::console_line(self.first_line());
        let cut = line.char_indices().nth(SHORT).map(|(cut, _)| cut);
        let line = cut.map_or(line.clone(), |cut| format!("{}...", &line[..cut]));
        match self.count {
            1 => line,
            count => format!("{line} (x{count})"),
        }
    }

    /// The chunk that raised it or called what did, as `agent` knows it.
    fn sender(&self, agent: &str) -> Option<String> {
        let whose = |file: Option<String>| match (self.by == agent, file) {
            (true, Some(file)) => format!("your {file}"),
            (true, None) => "your chunk".to_string(),
            (false, Some(file)) => format!("{file} of another agent"),
            (false, None) => "a chunk of another agent".to_string(),
        };
        let raised = own_lines::chunk_file(&self.message).map(whose);
        raised.or_else(|| {
            let called = own_lines::chunk_file(self.stack.as_deref()?).map(whose)?;
            Some(format!("called by {called}"))
        })
    }
}

struct Runtime {
    id: String,
    window: String,
    /// Which Play of the window it belongs to, empty for one started by hand.
    launch: String,
    server: bool,
    player: String,
    items: Vec<Item>,
    /// The process and the moment it began to listen in, for one that had
    /// logged more by then than Studio keeps for it.
    missed: Option<(u32, SystemTime)>,
    /// The agents that worked in it.
    agents: HashSet<String>,
    noted: Instant,
}

impl Runtime {
    /// Adds errors of the log it shares with the other side of a test. One that
    /// names no script of either side counts for both.
    fn add_missed(&mut self, errors: Vec<Value>) {
        let others: &[&str] = if self.server {
            &[".PlayerScripts.", ".PlayerGui.", "ReplicatedFirst."]
        } else {
            &["ServerScriptService.", "ServerStorage."]
        };
        for error in errors {
            let text = |field: &str| error[field].as_str().unwrap_or_default().to_string();
            let (message, stack) = (text("message"), text("where"));
            let names = |script: &&str| message.contains(*script) || stack.contains(*script);
            if others.iter().any(names) {
                continue;
            }
            match self.items.iter_mut().find(|item| item.message == message) {
                Some(item) if item.id >= MISSED_IDS => item.count += 1,
                Some(_) => {}
                None => self.items.push(Item {
                    id: MISSED_IDS + self.items.len() as u64,
                    kind: Kind::Error,
                    message,
                    stack: Some(stack).filter(|stack| !stack.is_empty()),
                    count: 1,
                    by: String::new(),
                    told: HashMap::new(),
                }),
            }
        }
    }
}

static HEARD: Mutex<Vec<Runtime>> = Mutex::new(Vec::new());

/// Notes what a runtime of the Edit window `window` told, one in Studio `pid`.
pub(crate) fn note(window: &str, info: &BridgeInfoPayload, pid: Option<u32>, news: &Value) {
    note_in(&mut HEARD.lock_recover(), window, info, pid, news);
}

fn note_in(
    runtimes: &mut Vec<Runtime>,
    window: &str,
    info: &BridgeInfoPayload,
    pid: Option<u32>,
    news: &Value,
) {
    let known = runtimes
        .iter()
        .position(|runtime| runtime.id == info.runtime_id);
    let index = known.unwrap_or_else(|| {
        if runtimes.len() >= RUNTIMES {
            let silent = (0..runtimes.len()).min_by_key(|index| runtimes[*index].noted);
            runtimes.remove(silent.unwrap_or_default());
        }
        runtimes.push(Runtime {
            id: info.runtime_id.clone(),
            window: window.to_string(),
            launch: info.launch_nonce.clone(),
            server: info.bridge_role == BRIDGE_ROLE_PLAY_SERVER,
            player: String::new(),
            items: Vec::new(),
            missed: None,
            agents: HashSet::new(),
            noted: Instant::now(),
        });
        runtimes.len() - 1
    });
    let runtime = &mut runtimes[index];
    runtime.noted = Instant::now();
    runtime.player.clone_from(&info.player_name);
    for told in news.as_array().into_iter().flatten() {
        let text = |field: &str| told[field].as_str().map(str::to_string);
        let (Some(id), Some(message)) = (told["id"].as_u64(), text("message")) else {
            continue;
        };
        if told["kind"] == "missed" {
            let at = message.parse().map(Duration::from_millis);
            runtime.missed = pid.zip(at.ok().map(|at| SystemTime::UNIX_EPOCH + at));
            continue;
        }
        let count = told["count"].as_u64().unwrap_or(1);
        if let Some(item) = runtime.items.iter_mut().find(|item| item.id == id) {
            item.message = message;
            item.stack = text("where");
            item.count = count;
            continue;
        }
        runtime.items.push(Item {
            id,
            kind: match told["kind"].as_str() {
                Some("player") => Kind::Player,
                Some("ended") => Kind::Ended,
                Some("sound") => Kind::Sound,
                Some("unreached") => Kind::Unreached,
                _ => Kind::Error,
            },
            message,
            stack: text("where"),
            count,
            by: text("by").unwrap_or_default(),
            told: HashMap::new(),
        });
    }
}

/// Notes the errors that the runtimes of `window` could not hear, from what
/// `logged` finds for the process of one.
fn note_missed(window: &str, logged: impl Fn(u32, SystemTime) -> Vec<Value>) {
    let mut heard = HEARD.lock_recover();
    let of_window = heard.iter_mut().filter(|runtime| runtime.window == window);
    let missed = of_window
        .filter_map(|runtime| Some((runtime.id.clone(), runtime.missed.take()?)))
        .collect::<Vec<_>>();
    drop(heard);
    for (id, (pid, until)) in missed {
        let errors = logged(pid, until);
        let mut heard = HEARD.lock_recover();
        if let Some(runtime) = heard.iter_mut().find(|runtime| runtime.id == id) {
            runtime.add_missed(errors);
        }
    }
}

/// Whether a text of `answer` holds `text`.
fn says(answer: &Value, text: &str) -> bool {
    match answer {
        Value::String(told) => told.contains(text),
        Value::Array(items) => items.iter().any(|item| says(item, text)),
        Value::Object(fields) => fields.values().any(|item| says(item, text)),
        _ => false,
    }
}

pub(super) fn without_numbers(line: &str) -> String {
    line.replace(|letter: char| letter.is_ascii_digit() || letter == '.', "")
}

/// Whether a text of `answer` holds `line`, which is without its numbers.
fn says_alike(answer: &Value, line: &str) -> bool {
    match answer {
        Value::String(told) => without_numbers(told).contains(line),
        Value::Array(items) => items.iter().any(|item| says_alike(item, line)),
        Value::Object(fields) => fields.values().any(|item| says_alike(item, line)),
        _ => false,
    }
}

/// Whether an agent was told `line`, which is without its numbers, in the last
/// minutes, of whichever Play and player.
fn told_lately(agent: &str, line: String) -> bool {
    static TOLD: Mutex<Vec<(Instant, String, String)>> = Mutex::new(Vec::new());
    let mut told = TOLD.lock_recover();
    told.retain(|(at, _, _)| at.elapsed() < REMEMBERED);
    let known = told
        .iter()
        .any(|(_, by, known)| by == agent && *known == line);
    if !known {
        told.push((Instant::now(), agent.to_string(), line));
    }
    known
}

/// Tells the agent of this request, after its answer, what it has not heard of
/// the Plays of `window`. One that did not work in them, as `plays` says, hears
/// nothing.
pub(crate) fn tell(
    bridge: &BridgeServer,
    window: &str,
    plays: bool,
    project: Option<&Path>,
    answer: &std::result::Result<Value, Failure>,
) {
    let Some(caller) = request_caller().filter(|caller| caller.hears) else {
        return;
    };
    // Takes what the runtimes have sent.
    bridge.play_runtimes(BridgeTarget::Server, Some(window));
    note_missed(window, crate::studio::diagnosis::errors_before);
    let runs = |id: &str| bridge.is_connected(id);
    for line in untold(window, plays, project, answer, &caller.agent, runs) {
        emit_last_notice(&line);
    }
}

/// Errors that are not the game's: what a client says that `rbx play --leave`
/// takes out, and Studio that could not ask for the user's plugins.
const NOT_OF_THE_GAME: [&str; 2] = [
    "Server Kick Message: rbx play --leave",
    "Failed to load installed plugins from cloud",
];

/// Why a command in the Play of `servers`, whose commands are to fail once the
/// game raised an error, fails.
pub(crate) fn why_it_fails(
    bridge: &BridgeServer,
    window: &str,
    servers: &[String],
) -> Option<String> {
    bridge.play_runtimes(BridgeTarget::Server, Some(window));
    note_missed(window, crate::studio::diagnosis::errors_before);
    errors_in(window, servers)
}

fn errors_in(window: &str, servers: &[String]) -> Option<String> {
    let heard = HEARD.lock_recover();
    let server = (heard.iter()).find(|runtime| servers.contains(&runtime.id))?;
    let play = (heard.iter())
        .filter(|runtime| runtime.window == window && runtime.launch == server.launch);
    let mut errors = play.flat_map(|runtime| &runtime.items).filter(|item| {
        let says = |text: &&str| item.message.contains(*text);
        item.kind == Kind::Error
            && item.sender("").is_none()
            && !NOT_OF_THE_GAME.iter().any(says)
            && !console::is_of_roblox(&item.message)
    });
    let first = errors.next()?.short();
    // Studio logs what one side raised on the other too.
    let more = errors.any(|other| other.short() != first);
    Some(format!(
        "The game raised errors in this Play, which was started with --fail-on-errors, so this command fails: {first}{}",
        if more { ", and others" } else { "" }
    ))
}

fn untold(
    window: &str,
    plays: bool,
    project: Option<&Path>,
    answer: &std::result::Result<Value, Failure>,
    agent: &str,
    runs: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut heard = HEARD.lock_recover();
    let mut fresh = Vec::<(String, Value)>::new();
    // Where each fault is heard.
    let mut sounds = Vec::<(Vec<String>, String)>::new();
    let mut lines = Vec::new();
    let failure;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            failure = json!([error.0.m, error.0.d]);
            &failure
        }
    };
    let of_window = heard.iter_mut().filter(|runtime| runtime.window == window);
    let mut runtimes = of_window
        .map(|runtime| (runs(&runtime.id), runtime))
        .collect::<Vec<_>>();
    runtimes.sort_by_key(|(_, runtime)| !runtime.server);
    let clients = runtimes.iter().filter(|(live, side)| *live && !side.server);
    let clients = clients.count();
    // Studio logs what one side raised in the console of the other as well.
    let mut seen = HashSet::new();
    let mut earlier = HashSet::new();
    for (live, runtime) in &runtimes {
        for item in runtime.items.iter().filter(|item| item.told(agent) > 0) {
            earlier.insert((*live, runtime.launch.clone(), item.message.clone()));
        }
    }
    for (live, runtime) in runtimes {
        if live && plays {
            runtime.agents.insert(agent.to_string());
        } else if !runtime.agents.contains(agent) {
            continue;
        }
        let side = match (runtime.server, clients) {
            (true, _) => "server".to_string(),
            (false, 0 | 1) => "client".to_string(),
            (false, _) => format!("client {}", runtime.player),
        };
        let side = if live {
            side
        } else {
            format!("{side} of the Play that ended")
        };
        for item in &mut runtime.items {
            if !item.is_due(agent) {
                continue;
            }
            let told = item.told(agent);
            item.told.insert(agent.to_string(), item.count);
            match item.kind {
                Kind::Player if live => lines.push(format!("[player] {}", item.short())),
                Kind::Ended if live && item.by == agent => lines.push(format!(
                    "[ended] What {} connected or scheduled ended: a chunk is kept for 120 s, with `--detach NAME` for longer",
                    item.message
                )),
                Kind::Sound if live && told == 0 => {
                    let line = without_numbers(item.first_line());
                    if says_alike(answer, &line) || told_lately(agent, line) {
                        continue;
                    }
                    let line = item.first_line();
                    let (place, fault) = line.split_once(": ").unwrap_or((line, ""));
                    let same = |known: &str| without_numbers(known) == without_numbers(fault);
                    match sounds.iter_mut().find(|(_, known)| same(known)) {
                        Some((places, _)) => places.push(place.to_string()),
                        None => sounds.push((vec![place.to_string()], fault.to_string())),
                    }
                }
                Kind::Unreached if live => lines.push(format!(
                    "[assets] This computer could not reach Roblox ({}): {} meshes, pictures or sounds are missing on the {side} so far, so pictures and frame times of this Play are not those of the game. `rbx play -r` once the internet is back",
                    item.message, item.count
                )),
                Kind::Player | Kind::Ended | Kind::Sound | Kind::Unreached => {}
                Kind::Error if NOT_OF_THE_GAME.iter().any(|it| item.message.contains(it)) => {}
                Kind::Error => {
                    let raw = item.first_line();
                    let shown = own_lines::console_line(raw);
                    let own = own_lines::own_lines(raw);
                    let play = (live, runtime.launch.clone(), item.message.clone());
                    let known = told == 0 && earlier.contains(&play);
                    if !seen.insert(play)
                        || known
                        || [raw, &shown, &own].iter().any(|text| says(answer, text)) {
                        continue;
                    }
                    let sender = item.sender(agent);
                    let foreign = item.by != agent && sender.is_some();
                    let from = match sender {
                        Some(sender) => format!("{side}, {sender}"),
                        None => side.clone(),
                    };
                    if told > 0 {
                        lines.push(format!("[error] {from}, again: {}", item.short()));
                    } else if foreign {
                        lines.push(format!("[error] {from}: {}", item.short()));
                    } else {
                        fresh.push((from, item.entry()));
                    }
                }
            }
        }
    }
    heard.retain(|runtime| {
        let unheard = |item: &Item| {
            let mut agents = runtime.agents.iter();
            item.kind == Kind::Error && agents.any(|agent| item.told(agent) == 0)
        };
        runtime.window != window || runs(&runtime.id) || runtime.items.iter().any(unheard)
    });
    drop(heard);
    lines.extend(sounds.iter().map(|(places, fault)| {
        let named = places[..places.len().min(SOUNDS_NAMED)].join(", ");
        match places.len().saturating_sub(SOUNDS_NAMED) {
            0 => format!("[sound] {named}: {fault}"),
            more => format!("[sound] {named} and {more} more: {fault}"),
        }
    }));
    if !fresh.is_empty() {
        lines.splice(0..0, whole(fresh, project));
    }
    lines
}

/// New errors with their stacks and lines of source, those of a chunk of the
/// agent first.
fn whole(fresh: Vec<(String, Value)>, project: Option<&Path>) -> Vec<String> {
    let mut sides = Vec::<(String, Vec<Value>)>::new();
    for (side, entry) in fresh {
        match sides.iter_mut().find(|(known, _)| *known == side) {
            Some((_, entries)) => entries.push(entry),
            None => sides.push((side, vec![entry])),
        }
    }
    sides.sort_by_key(|(side, _)| !side.contains("your "));
    let mut lines = Vec::new();
    for (side, entries) in sides {
        let told = console::lines_with_source(&entries, project, REPORTED_NAMES).text;
        lines.extend(told.into_iter().map(|line| {
            let line = line.strip_prefix("[error] ").unwrap_or(&line);
            format!("[error] {side}: {line}")
        }));
    }
    if lines.len() > TOLD_WHOLE {
        let more = lines.len() - TOLD_WHOLE;
        lines.truncate(TOLD_WHOLE);
        lines.push(format!(
            "[error] and {more} more kinds of errors: `rbx co --all --level error -n 1000`"
        ));
    }
    lines
}

/// The errors the agent of this request has heard of in the runtimes that
/// `belongs` picks.
fn told_errors(heard: &[Runtime], belongs: impl Fn(&Runtime) -> bool) -> Vec<&Item> {
    let agent = request_caller().unwrap_or_default().agent;
    let of_play = heard.iter().filter(|runtime| belongs(runtime));
    let items = of_play.flat_map(|runtime| &runtime.items);
    items
        .filter(|item| item.kind == Kind::Error && item.told(&agent) > 0)
        .collect()
}

/// The errors of the game itself since the Play that runs in `window` began, the
/// most frequent of them by name.
pub(super) fn errors(window: &str, runs: impl Fn(&str) -> bool) -> Option<String> {
    let heard = HEARD.lock_recover();
    let play = heard
        .iter()
        .filter(|runtime| runtime.window == window && runs(&runtime.id));
    let of_game = |item: &&Item| item.kind == Kind::Error && item.sender("").is_none();
    let mut errors = Vec::from_iter(play.flat_map(|runtime| {
        let side = if runtime.server { "server" } else { "client" };
        runtime
            .items
            .iter()
            .filter(of_game)
            .map(move |item| (side, item))
    }));
    errors.sort_by_key(|(_, item)| std::cmp::Reverse(item.count));
    let names = errors.iter().take(TOLD_AGAIN);
    let names = Vec::from_iter(names.map(|(side, item)| format!("{side}: {}", item.short())));
    (!errors.is_empty()).then(|| {
        let kinds = errors.len();
        format!(
            "{kinds} different since this Play began: {}",
            names.join("; ")
        )
    })
}

/// Takes the errors in `told` out of the entries of a console.
fn take_told(told: &[&Item], entries: &mut Vec<Value>) {
    let known = told
        .iter()
        .map(|item| console::digit_pattern(item.first_line()))
        .collect::<HashSet<_>>();
    entries.retain(|entry| {
        let message = entry["message"].as_str().unwrap_or_default();
        let line = message.lines().next().unwrap_or_default().trim_end();
        console::console_level(entry) != "error" || !known.contains(&console::digit_pattern(line))
    });
}

/// Leaves of the errors a Play raised while it closed those that the agent of
/// this request has not heard of.
pub(super) fn drop_told(window: &str, launch: &str, errors: &mut Vec<Value>) {
    let heard = HEARD.lock_recover();
    let told = told_errors(&heard, |runtime| {
        runtime.window == window && runtime.launch == launch
    });
    take_told(&told, errors);
}

/// Takes the errors the agent of this request has heard of out of the consoles
/// of the Play that runs in `window`, and gives the most frequent of them in
/// one line each.
pub(super) fn split_told(
    window: &str,
    consoles: &mut Value,
    runs: impl Fn(&str) -> bool,
) -> Vec<String> {
    let heard = HEARD.lock_recover();
    let mut told = told_errors(&heard, |runtime| {
        runtime.window == window && runs(&runtime.id)
    });
    let take = |side: &mut Value| {
        let Some(entries) = side["entries"].as_array_mut() else {
            return;
        };
        take_told(&told, entries);
        let count = entries.len();
        side["count"] = json!(count);
        // What the limit left out is told on its own.
        side["leftOut"].take();
    };
    take(&mut consoles["server"]);
    if let Some(clients) = consoles["clients"].as_array_mut() {
        clients.iter_mut().for_each(take);
    }
    told.sort_by_key(|item| std::cmp::Reverse(item.count));
    let mut named = HashSet::new();
    told.retain(|item| named.insert(&item.message));
    let more = told.len().saturating_sub(TOLD_AGAIN);
    let mut lines = told
        .iter()
        .take(TOLD_AGAIN)
        .map(|item| item.short())
        .collect::<Vec<_>>();
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// They share what was heard, and one that ends its runtimes takes those of
    /// another that nobody has heard of yet.
    static TURN: Mutex<()> = Mutex::new(());

    fn told_by(window: &str, id: &str, role: &str, news: Value) {
        let info = BridgeInfoPayload {
            runtime_id: id.to_string(),
            bridge_role: role.to_string(),
            ..BridgeInfoPayload::default()
        };
        note(window, &info, Some(7), &news);
    }

    fn server(window: &str, news: Value) {
        told_by(
            window,
            &format!("{window}-server"),
            BRIDGE_ROLE_PLAY_SERVER,
            news,
        );
    }

    fn hears(window: &str, agent: &str) -> Vec<String> {
        untold(window, true, None, &Ok(Value::Null), agent, |_| true)
    }

    fn error(id: u64, message: &str, count: u64) -> Value {
        json!({ "id": id, "kind": "error", "message": message, "count": count })
    }

    #[test]
    fn each_agent_that_works_in_a_play_hears_once() {
        let _turn = TURN.lock_recover();
        let window = "news-once";
        server(
            window,
            json!([error(1, "ServerScriptService.Main:3: broken", 1)]),
        );
        let line = "[error] server: ServerScriptService.Main:3: broken";
        assert_eq!(hears(window, "a"), [line]);
        assert!(hears(window, "a").is_empty());
        assert_eq!(hears(window, "b"), [line]);
        let elsewhere = untold(window, false, None, &Ok(Value::Null), "c", |_| true);
        assert!(elsewhere.is_empty(), "One that only edits is left alone");
        told_by(
            window,
            "news-once-client",
            "play-client",
            json!([error(1, "ServerScriptService.Main:3: broken", 1)]),
        );
        assert!(hears(window, "a").is_empty(), "The other side logs it too");
    }

    #[test]
    fn only_an_error_of_the_game_fails_the_commands_of_a_play() {
        let _turn = TURN.lock_recover();
        let window = "news-fails";
        let servers = [format!("{window}-server")];
        let fails = || errors_in(window, &servers);
        assert_eq!(fails(), None);
        let chunk = json!({ "id": 4, "kind": "error", "message": "[string \"Renium try.luau\"]:1: mine", "by": "a" });
        assert!(own_lines::chunk_file("[string \"Renium try.luau\"]:1: mine").is_some());
        server(
            window,
            json!([
                { "id": 1, "kind": "player", "message": "Player1 died" },
                error(2, "Server Kick Message: rbx play --leave", 1),
                error(3, "SetCore: CoreGuiChatConnections has not been registered by the CoreScripts", 1),
                chunk,
            ]),
        );
        assert_eq!(fails(), None);
        server(window, json!([error(5, "Main:3: broken", 2)]));
        let why = "The game raised errors in this Play, which was started with --fail-on-errors, so this command fails: Main:3: broken (x2)";
        assert_eq!(fails().as_deref(), Some(why));
        server(window, json!([error(6, "Shop:9: gone", 1)]));
        assert_eq!(fails(), Some(format!("{why}, and others")));
        assert_eq!(errors_in(window, &["another Play".to_string()]), None);
    }

    #[test]
    fn what_a_runtime_came_too_late_for_is_told_from_the_log() {
        let _turn = TURN.lock_recover();
        let window = "news-missed";
        let missed = json!({ "id": 1, "kind": "missed", "message": "1500", "count": 1 });
        let known = "ServerScriptService.Late:9: known";
        server(window, json!([missed, error(2, known, 1)]));
        told_by(window, "news-missed-client", "play-client", json!([missed]));
        let logged = |pid, until| {
            assert_eq!(pid, 7);
            assert_eq!(until, SystemTime::UNIX_EPOCH + Duration::from_millis(1500));
            let error = |message: &str| json!({ "message": message, "where": "" });
            vec![
                error("ServerScriptService.Main:3: broken"),
                error("ServerScriptService.Main:3: broken"),
                error("Players.Somebody.PlayerScripts.Main:4: broken"),
                error("ReplicatedStorage.Shared:5: broken"),
                error(known),
            ]
        };
        note_missed(window, logged);
        let told = [
            "server: ServerScriptService.Late:9: known",
            "server: ServerScriptService.Main:3: broken (x2)",
            "server: ReplicatedStorage.Shared:5: broken",
            "client: Players.Somebody.PlayerScripts.Main:4: broken",
        ];
        assert_eq!(
            hears(window, "a"),
            told.map(|line| format!("[error] {line}"))
        );
        note_missed(window, |_, _| panic!("read once"));
        assert!(hears(window, "a").is_empty());
    }

    #[test]
    fn a_play_that_still_tells_something_is_not_forgotten() {
        let mut runtimes = Vec::new();
        for other in 0..RUNTIMES * 2 {
            for runtime_id in ["long".to_string(), format!("other-{other}")] {
                let info = BridgeInfoPayload {
                    runtime_id,
                    ..BridgeInfoPayload::default()
                };
                note_in(&mut runtimes, "window", &info, None, &json!([]));
            }
        }
        assert_eq!(runtimes.len(), RUNTIMES);
        assert_eq!(runtimes[0].id, "long");
    }

    #[test]
    fn a_look_at_another_window_forgets_nothing_of_a_play() {
        let _turn = TURN.lock_recover();
        let (first, second) = ("news-first", "news-second");
        let broken = || json!([error(1, "Main:3: broken", 1)]);
        server(first, broken());
        assert_eq!(hears(first, "a").len(), 1);
        server(second, json!([error(1, "Shop:8: broken", 1)]));
        let own = |id: &str| id.starts_with(second);
        let told = untold(second, true, None, &Ok(Value::Null), "a", own);
        assert_eq!(told.len(), 1, "{told:?}");
        server(first, broken());
        assert!(hears(first, "a").is_empty(), "It was told before");
    }

    #[test]
    fn what_comes_every_frame_is_told_again_at_ten_times() {
        let _turn = TURN.lock_recover();
        let window = "news-often";
        let mut told = Vec::new();
        for count in [1, 5, 9, 12, 40, 90, 91, 899, 900] {
            server(window, json!([error(1, "Main:3: broken", count)]));
            told.push(hears(window, "a").len());
        }
        assert_eq!(told, [1, 1, 1, 0, 0, 1, 0, 0, 1]);
    }

    #[test]
    fn the_errors_of_a_play_are_counted_and_the_most_frequent_named() {
        let _turn = TURN.lock_recover();
        let window = "news-most";
        let of_a_chunk = "ServerScriptService.__ReniumServerRunner_7 cost.luau:85: broken";
        let game = [(1, 2), (2, 9), (3, 1), (4, 5)];
        let game = game.map(|(id, count)| error(id, &format!("Main:{id}: broken"), count));
        server(
            window,
            json!([&game[..], &[error(5, of_a_chunk, 50)]].concat()),
        );
        let most = "4 different since this Play began: server: Main:2: broken (x9); server: Main:4: broken (x5); server: Main:1: broken (x2)";
        assert_eq!(errors(window, |_| true).as_deref(), Some(most));
        assert_eq!(errors(window, |_| false), None, "a runtime that ended");
        assert_eq!(errors("news-none", |_| true), None);
    }

    #[test]
    fn an_answer_that_holds_the_error_is_enough() {
        let _turn = TURN.lock_recover();
        let window = "news-answer";
        let raw = "ServerScriptService.__ReniumServerRunner_7 cost.luau:85: broken";
        server(window, json!([error(1, raw, 1)]));
        let failed = Err(Failure::new("x", "cost.luau:85: broken", false, ""));
        assert!(untold(window, true, None, &failed, "a", |_| true).is_empty());
        assert!(hears(window, "a").is_empty());
        assert_eq!(
            hears(window, "b"),
            ["[error] server, cost.luau of another agent: cost.luau:85: broken"]
        );
    }

    #[test]
    fn an_agent_knows_its_own_chunk() {
        let _turn = TURN.lock_recover();
        let window = "news-own";
        let mut mine = error(
            1,
            "ServerScriptService.__ReniumServerRunner_7 cost.luau:85: broken",
            3,
        );
        mine["by"] = json!("a");
        let game = error(2, "ServerScriptService.Main:3: broken", 1);
        server(window, json!([game, mine]));
        let told = hears(window, "a");
        assert!(
            told[0].starts_with("[error] server, your cost.luau: cost.luau:85: broken"),
            "{told:?}"
        );
        assert_eq!(
            told[1],
            "[error] server: ServerScriptService.Main:3: broken"
        );
    }

    #[test]
    fn the_last_errors_of_a_play_are_told_after_it() {
        let _turn = TURN.lock_recover();
        let window = "news-ended";
        let gone = |_: &str| false;
        server(window, json!([error(1, "Main:3: broken", 1)]));
        hears(window, "a");
        server(
            window,
            json!([
                error(2, "Main:9: late", 1),
                { "id": 3, "kind": "player", "message": "Ann died" },
                error(4, &format!("{}; Metadata:", NOT_OF_THE_GAME[0]), 1),
                error(5, &format!("{}: Request timed out", NOT_OF_THE_GAME[1]), 1),
            ]),
        );
        let after = |agent: &str| untold(window, true, None, &Ok(Value::Null), agent, gone);
        assert!(
            after("b").is_empty(),
            "One that never worked in it is left alone"
        );
        assert_eq!(
            after("a"),
            ["[error] server of the Play that ended: Main:9: late"]
        );
        assert!(after("a").is_empty());
        let heard = HEARD.lock_recover();
        assert!(heard.iter().all(|runtime| runtime.window != window));
    }

    #[test]
    fn a_stop_names_the_errors_told_before_in_short() {
        let _turn = TURN.lock_recover();
        let window = "news-stop";
        let named = |id: u64| error(id, &format!("Main:{id}: broken"), id);
        server(window, json!((1..=5).map(named).collect::<Vec<_>>()));
        assert_eq!(hears(window, "").len(), 5);
        let entry = |message: &str| json!({ "type": "MessageError", "message": message });
        let mut consoles = json!({
            "server": { "entries": [entry("Main:2: broken"), entry("Main:9: new")] },
        });
        assert_eq!(
            split_told(window, &mut consoles, |_| true),
            [
                "Main:5: broken (x5)",
                "Main:4: broken (x4)",
                "Main:3: broken (x3)",
                "and 2 more"
            ]
        );
        assert_eq!(consoles["server"]["entries"], json!([entry("Main:9: new")]));
        assert_eq!(consoles["server"]["count"], 1);
        let mut closing = vec![entry("Main:3: broken"), entry("Main:9: new")];
        drop_told(window, "another", &mut closing);
        assert_eq!(closing.len(), 2);
        drop_told(window, "", &mut closing);
        assert_eq!(closing, [entry("Main:9: new")]);
    }

    #[test]
    fn assets_that_did_not_load_without_the_internet_are_counted() {
        let _turn = TURN.lock_recover();
        let missing = |count: u64| {
            let news =
                json!([{ "id": 1, "kind": "unreached", "message": "DnsResolve", "count": count }]);
            told_by("news-offline", "news-offline", "play-client", news);
            hears("news-offline", "offline")
        };
        let told = missing(3);
        assert!(told[0].contains("(DnsResolve): 3 meshes"), "{told:?}");
        assert!(missing(12).is_empty());
        assert!(missing(30)[0].contains(": 30 meshes"));
    }

    #[test]
    fn what_is_wrong_with_a_sound_is_told_once_for_all_plays() {
        let _turn = TURN.lock_recover();
        let play = |window: &str, volume: &str| {
            let text = format!("Workspace.Horn: cut off at volume {volume}; fade it out first");
            told_by(
                window,
                window,
                "play-client",
                json!([{ "id": 1, "kind": "sound", "message": text }]),
            );
            text
        };
        let first = play("news-horn", "0.4");
        assert_eq!(hears("news-horn", "horn"), [format!("[sound] {first}")]);
        play("news-horn2", "0.31");
        assert!(hears("news-horn2", "horn").is_empty(), "the next Play");
        let answer = Ok(json!({ "soundsWrong": [first] }));
        let told = untold("news-horn2", true, None, &answer, "horn2", |_| true);
        assert!(told.is_empty(), "the recording says it");
        play("news-horn3", "0.2");
        assert_eq!(hears("news-horn3", "horn2").len(), 1);
        let cars = (1..5).map(|id| {
            let text = format!(
                "Workspace.Car{}.Engine: cut off at volume 0.{id}",
                ["A", "B", "C", "D"][id - 1]
            );
            json!({ "id": id, "kind": "sound", "message": text })
        });
        told_by("news-cars", "news-cars", "play-client", cars.collect());
        assert_eq!(
            hears("news-cars", "horn"),
            [
                "[sound] Workspace.CarA.Engine, Workspace.CarB.Engine and 2 more: cut off at volume 0.1"
            ]
        );
    }

    #[test]
    fn an_error_that_comes_back_in_the_next_play_is_told_again() {
        let _turn = TURN.lock_recover();
        let window = "news-again";
        let play = |launch: &str| {
            let info = BridgeInfoPayload {
                runtime_id: format!("{window}-{launch}"),
                launch_nonce: launch.to_string(),
                bridge_role: BRIDGE_ROLE_PLAY_SERVER.to_string(),
                ..BridgeInfoPayload::default()
            };
            note(window, &info, None, &json!([error(1, "Main:3: broken", 1)]));
        };
        let line = "[error] server: Main:3: broken";
        play("one");
        assert_eq!(hears(window, "a"), [line]);
        // Somebody else worked in it and has not heard of its end.
        HEARD.lock_recover().iter_mut().for_each(|runtime| {
            if runtime.window == window {
                runtime.agents.insert("b".to_string());
            }
        });
        play("two");
        let second = |id: &str| !id.ends_with("-one");
        let after = untold(window, true, None, &Ok(Value::Null), "a", second);
        assert_eq!(after, [line]);
        let mut consoles = json!({ "server": { "entries": [] } });
        assert!(split_told(window, &mut consoles, second).is_empty());
    }
}
