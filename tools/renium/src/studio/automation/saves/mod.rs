mod copy;
mod http;
mod memory;
mod messages;

use std::collections::{BTreeSet, HashMap};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};

use super::*;
use crate::app::update::process_start_identity;
use crate::automation::authorization::random_id;
use crate::cli::Seed;
use crate::daemon::transport::{DAEMON_CONTROL_CONNECT_TIMEOUT, connect_here};
use crate::studio::native::serializer::{restore_saves, separate_saves, separate_saves_port};
use crate::system::LockRecover;
use copy::{NumberKey, Object, ObjectKey, Real, Reply, Stores, Version};
use http::{Answer, Request};

const REST: Duration = Duration::from_secs(2);
/// The longest wait for what Studio reads.
const READ_WAIT: Duration = Duration::from_secs(60);
/// The game had the time to use an answer this long after it.
const READ_TIME: Duration = Duration::from_millis(300);
/// The longest wait of a look at the saves for one that is under way.
const SAVE_TIME: Duration = Duration::from_secs(3);
const WATCH_INTERVAL: Duration = Duration::from_secs(1);
const SHOWN_REFUSALS: usize = 20;
const LOST_COPY: &str = "nothing: the copy ended with an earlier Renium daemon";
const NOT_SEPARATE: &str = "Play did not start, because its saves cannot be kept separate";
const FIND_USES: &str = include_str!("uses.luau");
const PROBE: &str = r#"
local DataStoreService = game:GetService("DataStoreService")
local function try(read)
    local ok, message = pcall(read)
    return if ok then "" else tostring(message)
end
return {
    try(function() DataStoreService:GetDataStore(NAME):GetAsync(NAME) end),
    try(function() DataStoreService:GetOrderedDataStore(NAME):GetAsync(NAME) end),
    try(function() game:GetService("MemoryStoreService"):GetHashMap(NAME):GetAsync(NAME) end),
}
"#;
const READ_OBJECT: &str = r#"
local http = game:GetService("HttpService")
local stores = game:GetService("DataStoreService")
local store = if NAME == "" then stores:GetGlobalDataStore() else stores:GetDataStore(NAME, SCOPE)
local options = Instance.new("DataStoreGetOptions")
options.UseCache = false
local value, info = store:GetAsync(KEY, options)
if value == nil or info == nil then return "" end
local users, attributes = info:GetUserIds(), info:GetMetadata()
return http:JSONEncode({
    body = http:JSONEncode(value),
    version = info.Version,
    created = info.CreatedTime,
    updated = info.UpdatedTime,
    users = if next(users) == nil then "" else http:JSONEncode(users),
    attributes = if next(attributes) == nil then "" else http:JSONEncode(attributes),
})
"#;
const READ_NUMBER: &str = r#"
local value = game:GetService("DataStoreService"):GetOrderedDataStore(NAME, SCOPE):GetAsync(KEY)
return if value == nil then "" else string.format("%d", value)
"#;

const READ_ADDRESS: &str = r#"
local value = game:GetService("DataStoreService"):GetOrderedDataStore(NAME):GetAsync(NAME)
return if value == nil then "" else game:GetService("HttpService"):JSONEncode(value)
"#;

static BRIDGE: OnceLock<Weak<BridgeServer>> = OnceLock::new();
static SESSIONS: LazyLock<Mutex<HashMap<u32, Arc<Session>>>> = LazyLock::new(Default::default);
static SWITCH: Mutex<()> = Mutex::new(());

struct Session {
    pid: u32,
    process: Option<String>,
    place: (String, Option<i64>),
    port: u16,
    token: String,
    copy: Stores,
    activity: Mutex<Activity>,
}

#[derive(Default)]
struct Activity {
    started_from: String,
    /// The changed keys of the copy that ended with the place's last Studio.
    dropped: usize,
    unreadable: Option<String>,
    uncovered: Option<String>,
    refused: BTreeSet<String>,
    probe: Option<(String, Vec<String>)>,
    reads: HashMap<String, String>,
    holds: usize,
    starts: usize,
    open_requests: usize,
    last_request: Option<Instant>,
    open_reads: usize,
    last_read: Option<Instant>,
    /// The user ids of the test's players.
    players: Vec<String>,
    last_play: Option<Instant>,
    /// The plugin in the test answers, so its end shows when the game has saved.
    followed: bool,
    watched: bool,
}

impl Activity {
    fn refuse(&mut self, what: String) {
        if self.refused.len() < SHOWN_REFUSALS {
            self.refused.insert(what);
        }
    }
}

pub(crate) fn connect(bridge: &Arc<BridgeServer>) {
    let _ = BRIDGE.set(Arc::downgrade(bridge));
}

fn connected_bridge() -> Result<Arc<BridgeServer>> {
    BRIDGE
        .get()
        .and_then(Weak::upgrade)
        .context("The Renium daemon is not running")
}

fn is_redirected(pid: u32) -> bool {
    separate_saves_port(pid).is_ok_and(|port| port.is_some())
}

pub(super) fn is_separate(bridge: &BridgeServer, edit_runtime: &str) -> bool {
    bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime)
        .is_ok_and(is_redirected)
}

pub(super) fn ensure_running(
    bridge: &BridgeServer,
    edit_runtime: &str,
    mode: SavesMode,
    seeds: &[Seed],
) -> Result<()> {
    if let Some(Seed { store, key, .. }) = seeds.first() {
        bail!(
            "Play is already running, so {store}/{key} was not put in place; the same command with play -r or test -r starts it again with that save"
        );
    }
    match mode {
        SavesMode::Copy if !is_separate(bridge, edit_runtime) => bail!(
            "Play is already running with the real saves; rbx play -r --saves copy starts it again with separate ones"
        ),
        SavesMode::Fresh => bail!(
            "Play is already running; rbx play -r --saves fresh starts it again from the real saves"
        ),
        SavesMode::Copy | SavesMode::Real => Ok(()),
    }
}

fn session_in_use(bridge: &BridgeServer) -> Option<Arc<Session>> {
    let edit = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)
        .ok()?;
    let pid = bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, &edit.runtime_id)
        .ok()?;
    let session = SESSIONS.lock_recover().get(&pid).cloned()?;
    let watched = session.activity.lock_recover().watched;
    watched.then_some(session)
}

/// The data store keys the game has read or written in a Play with separate
/// saves, as a JSON list of `[store, scope, key, is ordered]`, once a save that
/// is under way has arrived.
pub(super) fn used_keys(bridge: &BridgeServer) -> Option<String> {
    let session = session_in_use(bridge)?;
    session.await_saves();
    Some(json!(session.copy.used()).to_string())
}

/// Whether the game waits for an answer of its data stores or just got one.
pub(super) fn is_reading(bridge: &BridgeServer) -> bool {
    session_in_use(bridge).is_some_and(|session| session.is_reading())
}

pub(super) fn with_report(mut result: Value, bridge: &BridgeServer) -> Value {
    let Some(session) = session_in_use(bridge) else {
        return result;
    };
    let activity = session.activity.lock_recover();
    let mut report = json!({
        "startedFrom": activity.started_from,
        "changedKeys": session.copy.changed(),
    });
    if !activity.refused.is_empty() {
        report["refused"] = json!(activity.refused);
    }
    let badges = session.copy.badges();
    if !badges.is_empty() {
        report["badges"] = json!(badges);
    }
    let unread = session.copy.unread(&activity.players);
    if result["playersReady"] == true && !unread.is_empty() {
        report["notRead"] = json!(format!(
            "the game has asked for no key with the user id {} yet: unless it saves under another name, it has not loaded that player's data; --until 'CONDITION' waits for the game's own sign of it",
            unread.join(" or ")
        ));
    }
    result["saves"] = report;
    result
}

pub(super) struct Hold(Option<Arc<Session>>);

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(session) = &self.0 {
            session.activity.lock_recover().holds -= 1;
        }
    }
}

impl Hold {
    pub(super) fn confirm(&self) -> Result<()> {
        let Some(session) = &self.0 else {
            return Ok(());
        };
        let uncovered = {
            let mut activity = session.activity.lock_recover();
            activity.last_play = Some(Instant::now());
            activity.uncovered.take()
        };
        if let Some(reason) = uncovered {
            bail!(
                "A test process was not started, because its saves could not be kept separate: {reason}"
            );
        }
        let mut processes = running_test_processes(session.pid);
        processes.push(session.pid);
        for pid in processes {
            anyhow::ensure!(
                separate_saves_port(pid)? == Some(session.port),
                "Test process {pid} did not keep its saves separate"
            );
        }
        Ok(())
    }
}

pub(super) fn prepare(
    bridge: &BridgeServer,
    edit_runtime: &str,
    saves: Saves,
    seeds: &[Seed],
    test_players: Option<u32>,
    wait: PollWait<'_>,
) -> Result<Hold> {
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime);
    if saves.mode == SavesMode::Real {
        if let Ok(pid) = pid {
            wait_for_real_saves(pid, wait)?;
        }
        return Ok(Hold(None));
    }
    let pid = pid?;
    let info = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, edit_runtime)?;
    let found = run_in_edit(bridge, pid, FIND_USES, READ_WAIT)?;
    refuse_uses(&found, saves.block_http).context(NOT_SEPARATE)?;
    let experience = found[2].as_str().and_then(|id| id.parse::<i64>().ok());
    let hold = {
        let _switch = SWITCH.lock_recover();
        let session = session(
            pid,
            (info.place_name.clone(), experience),
            server_port()?,
            saves.mode == SavesMode::Fresh,
        )?;
        {
            let mut activity = session.activity.lock_recover();
            activity.holds += 1;
            activity.starts += 1;
            activity.followed = false;
            activity.players = match test_players {
                Some(count) => (1..=count).map(|number| format!("-{number}")).collect(),
                None => found[3].as_str().map(str::to_owned).into_iter().collect(),
            };
            activity.unreadable = experience
                .is_none()
                .then(|| "the place is not published".to_string());
        }
        let user = found[3].as_str().filter(|_| test_players.is_some());
        session.copy.play_as(user.map(str::to_owned));
        let hold = Hold(Some(Arc::clone(&session)));
        session.watch();
        session.separate(None).context(NOT_SEPARATE)?;
        hold
    };
    if let Some(session) = &hold.0 {
        session
            .prove(bridge, experience.is_some())
            .context(NOT_SEPARATE)?;
        for seed in seeds {
            let mut seed = seed.clone();
            seed.key = seed.key.replace("{id}", found[3].as_str().unwrap_or("0"));
            session
                .copy
                .seed(&experience.unwrap_or(0).to_string(), &seed);
        }
    }
    Ok(hold)
}

fn refuse_uses(found: &Value, block_http: bool) -> Result<()> {
    let [stores, web] = [0_usize, 1].map(|index| {
        found[index]
            .as_str()
            .unwrap_or("the scripts are not readable")
    });
    anyhow::ensure!(stores.is_empty(), "{stores}");
    anyhow::ensure!(
        web.is_empty() || block_http,
        "{web}. These can change data on other sites; add --block-http to start with such requests failing"
    );
    Ok(())
}

/// The downloads of a place just opened hold up a request of Studio to its
/// stores: in a big place by 1.5 s at 3 MB a second, and by 51 s at 0.5 MB.
fn run_in_edit(bridge: &BridgeServer, pid: u32, code: &str, wait: Duration) -> Result<Value> {
    let edit = bridge.runtime_id_for_studio_pid(BridgeTarget::Edit, pid)?;
    let mut request = luau_request(code, "ReniumSaves", BridgeTarget::Edit, wait.as_secs_f64())?;
    request["ownRead"] = json!(true);
    let result = bridge.call_for_runtime_with_timeout(
        "executeLuau",
        request,
        BridgeTarget::Edit,
        &edit,
        Some(wait + wait.min(Duration::from_secs(2))),
    )?;
    ensure_luau_api_ok(&result)?;
    result["results"]
        .get(0)
        .cloned()
        .context("Studio gave no result")
}

fn wait_for_real_saves(pid: u32, wait: PollWait<'_>) -> Result<()> {
    let deadline = Instant::now() + STOP_TIMEOUT + Duration::from_secs(20);
    while is_redirected(pid) {
        adopt(pid)?;
        anyhow::ensure!(
            Instant::now() < deadline,
            "Studio still keeps its saves separate; reopen it to play with real saves"
        );
        wait(Duration::from_millis(250));
    }
    Ok(())
}

pub(crate) fn adopt(pid: u32) -> Result<()> {
    let _switch = SWITCH.lock_recover();
    if SESSIONS.lock_recover().contains_key(&pid) {
        return Ok(());
    }
    let Ok(Some(port)) = separate_saves_port(pid) else {
        return Ok(());
    };
    let daemon = SocketAddr::from(([127, 0, 0, 1], port));
    if connect_here(&daemon, DAEMON_CONTROL_CONNECT_TIMEOUT).is_ok() {
        return Ok(());
    }
    let session = session(pid, Default::default(), port, true)?;
    {
        let mut activity = session.activity.lock_recover();
        activity.last_play = Some(Instant::now());
        activity.started_from = LOST_COPY.to_string();
    }
    session.watch();
    Ok(())
}

fn session(pid: u32, place: (String, Option<i64>), port: u16, fresh: bool) -> Result<Arc<Session>> {
    let mut sessions = SESSIONS.lock_recover();
    let dropped = (sessions.values())
        .filter(|session| !fresh && session.place == place && !session.is_alive())
        .map(|session| session.copy.changed())
        .sum();
    sessions.retain(|_, session| session.is_alive());
    let earlier = sessions.get(&pid).cloned();
    if let Some(session) = &earlier
        && !fresh
        && session.place == place
    {
        return Ok(Arc::clone(session));
    }
    let session = Arc::new(Session {
        pid,
        process: process_start_identity(pid),
        place,
        port,
        token: plain_id()?,
        copy: Stores::default(),
        activity: Mutex::new(Activity {
            last_play: earlier.and_then(|earlier| earlier.activity.lock_recover().last_play),
            dropped,
            ..Activity::default()
        }),
    });
    sessions.insert(pid, Arc::clone(&session));
    Ok(session)
}

impl Session {
    fn is_reading(&self) -> bool {
        let activity = self.activity.lock_recover();
        let just_read = |last: Instant| last.elapsed() < READ_TIME;
        activity.open_reads > 0 || activity.last_read.is_some_and(just_read)
    }

    fn await_saves(&self) {
        let asked = Instant::now();
        while self.is_reading() && asked.elapsed() < SAVE_TIME {
            thread::sleep(PLAY_POLL);
        }
    }

    fn is_alive(&self) -> bool {
        self.process.is_some() && process_start_identity(self.pid) == self.process
    }

    fn watch(self: &Arc<Self>) {
        if std::mem::replace(&mut self.activity.lock_recover().watched, true) {
            return;
        }
        let session = Arc::clone(self);
        thread::spawn(move || {
            while session.is_needed() {
                thread::sleep(WATCH_INTERVAL);
            }
        });
    }

    fn is_needed(&self) -> bool {
        let starts = self.activity.lock_recover().starts;
        let runs = self.is_alive() && self.play_runs();
        let _switch = SWITCH.lock_recover();
        let is_current = SESSIONS
            .lock_recover()
            .get(&self.pid)
            .is_some_and(|current| current.token == self.token);
        if !is_current || !self.is_alive() {
            return false;
        }
        let mut activity = self.activity.lock_recover();
        if runs {
            activity.last_play = Some(Instant::now());
        }
        let rests = |last: Option<Instant>, time| last.is_none_or(|last| last.elapsed() >= time);
        let closing_time = if activity.followed {
            REST
        } else {
            STOP_TIMEOUT
        };
        if activity.holds > 0
            || activity.starts != starts
            || activity.open_requests > 0
            || !rests(activity.last_play, closing_time)
            || !rests(activity.last_request, REST)
        {
            return true;
        }
        let ended = separate_saves_port(self.pid).and_then(|port| {
            if port != Some(self.port) {
                return Ok(());
            }
            restore_saves(self.pid)
        });
        if let Err(error) = ended {
            log_global(
                2,
                format_args!("[renium] Studio's saves stay separate for now: {error:#}"),
            );
            return true;
        }
        activity.watched = false;
        false
    }

    fn play_runs(&self) -> bool {
        let Ok(bridge) = connected_bridge() else {
            return true;
        };
        let Ok(edit) = bridge.runtime_id_for_studio_pid(BridgeTarget::Edit, self.pid) else {
            return true;
        };
        let Ok(state) = PlayState::read(&bridge, &edit, PLAY_POLL_LIMIT) else {
            return true;
        };
        let is_connected = !state.running.is_empty() || !state.closing.is_empty();
        if is_connected {
            self.activity.lock_recover().followed = true;
        }
        is_connected || !play_status_is_stopped(&state.status)
    }

    fn separate(&self, test: Option<u32>) -> Result<()> {
        let is_closed = self.activity.lock_recover().unreadable.is_some();
        let closed = is_closed.then(|| self.place.1.unwrap_or(0));
        separate_saves(self.pid, test, self.port, &self.token, closed)
    }

    fn prove(&self, bridge: &BridgeServer, published: bool) -> Result<()> {
        let name = format!("renium{}", plain_id()?);
        {
            let mut activity = self.activity.lock_recover();
            activity.uncovered = None;
            activity.probe = Some((name.clone(), Vec::new()));
        }
        let probe = with_names(PROBE, &[("NAME", &name)]);
        let answers = run_in_edit(bridge, self.pid, &probe, READ_WAIT);
        let mut activity = self.activity.lock_recover();
        let arrived = activity
            .probe
            .take()
            .map_or_else(Vec::new, |(_, arrived)| arrived);
        let answers = answers.map_err(|error| {
            if format!("{error:#}").contains("timed out") {
                anyhow!("Studio got no answer from its stores within a minute. Over a slow connection, the downloads of a place that still loads hold up these requests; start again when it has loaded")
            } else {
                error
            }
        })?;
        for (index, (kind, path)) in [
            ("Data store", "/v2/persistence/"),
            ("Ordered data store", "/v1/persistence/"),
            ("Memory store", "/ums-service/"),
        ]
        .into_iter()
        .enumerate()
        {
            let error = answers[index].as_str().unwrap_or("no answer");
            anyhow::ensure!(
                arrived.iter().any(|target| target.contains(path)),
                "{kind} requests do not go to the separate copy. {error}"
            );
            if index < 2 && published && error.contains("403") {
                activity.unreadable = Some("Studio may not read the real data stores".to_string());
            } else if !error.is_empty() {
                bail!("{kind} requests fail: {error}");
            }
        }
        activity.refused.clear();
        let changed = self.copy.changed();
        let dropped = std::mem::take(&mut activity.dropped);
        activity.started_from = started_from(changed, activity.unreadable.as_deref(), dropped);
        let closed_now = published && activity.unreadable.is_some();
        drop(activity);
        if closed_now {
            self.separate(None)?;
        }
        Ok(())
    }

    fn answer(&self, request: &Request) -> Answer {
        let read = {
            let activity = self.activity.lock_recover();
            let mut reads = activity.reads.iter();
            reads
                .find(|(name, _)| request.target.contains(name.as_str()))
                .map(|(_, url)| self.real_address(url))
        };
        if let Some(address) = read {
            return Answer::redirect(address);
        }
        let reads = usize::from(request.target.contains("/persistence/"));
        let readable = {
            let mut activity = self.activity.lock_recover();
            activity.open_requests += 1;
            activity.open_reads += reads;
            if let Some((name, arrived)) = &mut activity.probe
                && request.target.contains(name.as_str())
            {
                arrived.push(request.target.clone());
            }
            activity.unreadable.is_none()
        };
        let _open = crate::system::files::OnDrop::new(|| {
            let mut activity = self.activity.lock_recover();
            activity.open_requests -= 1;
            activity.last_request = Some(Instant::now());
            if reads > 0 {
                activity.open_reads -= 1;
                activity.last_read = activity.last_request;
            }
        });
        let web = request.target.strip_prefix("web/");
        let reply = match web {
            Some(_) if request.method == "GET" && request.header("upgrade").is_none() => {
                Ok(Reply::Real)
            }
            Some(_) => Ok(Reply::Refused),
            None => connected_bridge().and_then(|bridge| {
                let real = StudioReal {
                    bridge: &bridge,
                    session: self,
                };
                self.copy
                    .answer(request, readable.then_some(&real as &dyn Real))
            }),
        };
        let address = web.map_or_else(
            || format!("https://{}", self.copy.real_target(&request.target)),
            str::to_string,
        );
        let (status, reason) = match reply {
            Ok(Reply::Answer(answer)) => return answer,
            Ok(Reply::Real) => return Answer::redirect(self.real_address(&address)),
            Ok(Reply::Refused) => (
                400,
                "it cannot be kept separate, so it was not sent".to_string(),
            ),
            Err(error) => (500, format!("{error:#}")),
        };
        let called = address.split('?').next().unwrap_or_default();
        let refused = format!("{} {called}: {reason}", request.method);
        let answer = Answer::error(status, &refused);
        if web.is_none() || request.header("roblox-id").is_some() {
            self.activity.lock_recover().refuse(refused);
        }
        answer
    }

    fn real_address(&self, url: &str) -> String {
        let joint = if url.contains('?') { '&' } else { '?' };
        format!("{url}{joint}reniumreal={}", self.token)
    }

    fn cover(&self, child: &str) -> Answer {
        let covered = child
            .parse::<u32>()
            .map_err(anyhow::Error::from)
            .and_then(|test| self.separate(Some(test)));
        match covered {
            Ok(()) => Answer::json(200, &json!({})),
            Err(error) => {
                let error = format!("{error:#}");
                let answer = Answer::error(500, &error);
                let mut activity = self.activity.lock_recover();
                activity.refuse(format!("a test process was not started: {error}"));
                activity.uncovered = Some(error);
                answer
            }
        }
    }
}

struct StudioReal<'a> {
    bridge: &'a BridgeServer,
    session: &'a Session,
}

impl StudioReal<'_> {
    fn read(&self, code: &str, names: &[(&str, &str)], wait: Duration) -> Result<Value> {
        let code = with_names(code, names);
        let text = run_in_edit(self.bridge, self.session.pid, &code, wait)?;
        match text.as_str() {
            Some("") => Ok(Value::Null),
            Some(text) => Ok(serde_json::from_str(text)?),
            None => bail!("Studio answered {text}"),
        }
    }

    fn value(&self, code: &str, [store, scope, key]: [&str; 3], wait: Duration) -> Result<Value> {
        let names = [("NAME", store), ("SCOPE", scope), ("KEY", key)];
        self.read(code, &names, wait)
            .with_context(|| format!("the real value of {store}/{scope}/{key} cannot be read"))
    }
}

impl Real for StudioReal<'_> {
    fn object(&self, key: &ObjectKey, wait: Duration) -> Result<Object> {
        let (scope, name) = key.key.split_once('/').context("the key names no scope")?;
        let row = self.value(READ_OBJECT, [&key.store, scope, name], wait)?;
        if row.is_null() {
            return Ok(Object::default());
        }
        let text = |field: &str| row[field].as_str().unwrap_or_default().to_string();
        let time = |field: &str| row[field].as_f64().unwrap_or_default() as u64;
        Ok(Object {
            created: time("created"),
            versions: vec![Version {
                id: text("version"),
                time: time("updated"),
                body: Some(text("body").into_bytes()),
                users: text("users"),
                attributes: text("attributes"),
            }],
            ..Object::default()
        })
    }

    fn number(&self, key: &NumberKey) -> Result<Value> {
        self.value(READ_NUMBER, [&key.store, &key.scope, &key.key], READ_WAIT)
    }

    fn get(&self, url: &str) -> Result<Value> {
        let activity = &self.session.activity;
        let name = format!("renium{}", plain_id()?);
        activity
            .lock_recover()
            .reads
            .insert(name.clone(), url.to_string());
        let answer = self.read(READ_ADDRESS, &[("NAME", &name)], READ_WAIT);
        activity.lock_recover().reads.remove(&name);
        match answer {
            Err(error) if format!("{error:#}").contains("does not exist") => Ok(Value::Null),
            answer => answer.context("the real list cannot be read"),
        }
    }
}

fn started_from(changed: usize, unreadable: Option<&str>, dropped: usize) -> String {
    let keys = |count: usize| match count {
        1 => "1 changed key".to_string(),
        _ => format!("{count} changed keys"),
    };
    let from = match unreadable {
        _ if changed > 0 => {
            return format!("the copy of the earlier test, with {}", keys(changed));
        }
        Some(reason) => format!("empty stores: {reason}"),
        None => "the real data".to_string(),
    };
    match dropped {
        0 => from,
        _ => format!(
            "{from}; the copy of the earlier test, with {}, ended when Studio closed",
            keys(dropped)
        ),
    }
}

fn plain_id() -> Result<String> {
    Ok(random_id()?.replace(['-', '_'], "0"))
}

fn with_names(code: &str, names: &[(&str, &str)]) -> String {
    let (names, values): (Vec<_>, Vec<_>) = names
        .iter()
        .map(|(name, value)| (*name, luau_literal(&json!(value))))
        .unzip();
    format!("local {} = {}\n{code}", names.join(", "), values.join(", "))
}

fn server_port() -> Result<u16> {
    static PORT: Mutex<Option<u16>> = Mutex::new(None);
    let mut port = PORT.lock_recover();
    if let Some(port) = *port {
        return Ok(port);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .context("Failed to open a local port for separate saves")?;
    let bound = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            thread::spawn(move || {
                if let Err(error) = serve(stream) {
                    log_global(4, format_args!("[renium] saves request failed: {error:#}"));
                }
            });
        }
    });
    *port = Some(bound);
    Ok(bound)
}

fn serve(stream: TcpStream) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut request = Request::read(&stream)?;
    if let Some(key) = messages::key(&request) {
        return messages::serve(stream.into(), key);
    }
    let (token, target) = request
        .target
        .split_once('/')
        .map(|(token, target)| (token.to_string(), target.to_string()))
        .unwrap_or_default();
    let session = SESSIONS
        .lock_recover()
        .values()
        .find(|session| session.token == token)
        .cloned();
    let Some(session) = session else {
        return Answer::error(403, "this copy has ended").write(&stream);
    };
    request.target = target;
    match request.target.strip_prefix("child/") {
        Some(child) => session.cover(child),
        None => session.answer(&request),
    }
    .write(&stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn sent(method: &str, path: &str, header: &str) -> Result<String> {
        let mut stream = TcpStream::connect(("127.0.0.1", server_port()?))?;
        write!(
            stream,
            "{method} /{path} HTTP/1.1\r\nRoblox-Id: 5\r\n{header}\r\n"
        )?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer)
    }

    #[test]
    fn code_for_studio_is_valid_with_any_name() {
        let names = [("NAME", "a\"\\\n"), ("SCOPE", ""), ("KEY", "]]1")];
        for code in [FIND_USES, PROBE, READ_OBJECT, READ_NUMBER, READ_ADDRESS] {
            validate_luau_syntax(&with_names(code, &names)).unwrap();
        }
    }

    #[test]
    fn a_look_at_the_saves_waits_for_one_under_way() -> Result<()> {
        let session = session(u32::MAX - 7, ("Trade".into(), Some(5)), 1, false)?;
        let waits = || {
            let asked = Instant::now();
            session.await_saves();
            asked.elapsed()
        };
        assert!(waits() < READ_TIME);
        session.activity.lock_recover().open_reads = 1;
        let slow = Duration::from_millis(100);
        let waited = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(slow);
                let mut activity = session.activity.lock_recover();
                (activity.open_reads, activity.last_read) = (0, Some(Instant::now()));
            });
            waits()
        });
        assert!(
            waited >= slow + READ_TIME && waited < SAVE_TIME,
            "{waited:?}"
        );
        Ok(())
    }

    #[test]
    fn a_window_keeps_its_copy_until_a_fresh_start_or_another_place() -> Result<()> {
        let pid = std::process::id();
        let open = |place: &str, fresh| session(pid, (place.into(), Some(5)), 1, fresh);
        let first = open("Shop", false)?;
        assert!(Arc::ptr_eq(&first, &open("Shop", false)?));
        let fresh = open("Shop", true)?;
        assert_ne!(first.token, fresh.token);
        let other = open("Lobby", false)?;
        assert_ne!(fresh.token, other.token);

        for (changed, unreadable, dropped, from) in [
            (
                2,
                None,
                3,
                "the copy of the earlier test, with 2 changed keys",
            ),
            (
                1,
                None,
                0,
                "the copy of the earlier test, with 1 changed key",
            ),
            (0, None, 0, "the real data"),
            (
                0,
                Some("the place is not published"),
                3,
                "empty stores: the place is not published; the copy of the earlier test, with 3 changed keys, ended when Studio closed",
            ),
        ] {
            assert_eq!(started_from(changed, unreadable, dropped), from);
        }

        let marker = format!("reniumreal={}", other.token);
        assert!(
            marker
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '=')
        );
        assert_eq!(
            other.real_address("https://a/b"),
            format!("https://a/b?{marker}")
        );
        assert_eq!(
            other.real_address("https://a/b?c=d"),
            format!("https://a/b?c=d&{marker}")
        );

        let write = "gamepersistence.roblox.com/v2/persistence/5/datastores/objects/object?datastore=A&objectKey=global/1";
        let ended = sent("POST", &format!("{}/{write}", first.token), "")?;
        assert!(ended.starts_with("HTTP/1.1 403 "));
        let broken = sent("POST", &format!("{}/{write}", other.token), "")?;
        assert!(broken.starts_with("HTTP/1.1 500 "));
        let read_at = other.activity.lock_recover().last_read;
        assert!(read_at.is_some());

        let web = format!("{}/web/https://example.com/list?a=b", other.token);
        let read = sent("GET", &web, "")?;
        assert!(read.starts_with("HTTP/1.1 307 "));
        assert!(read.contains(&format!(
            "Location: https://example.com/list?a=b&{marker}\r\n"
        )));
        for (method, header) in [
            ("POST", ""),
            ("DELETE", ""),
            ("GET", "Upgrade: websocket\r\n"),
        ] {
            let answer = sent(method, &web, header)?;
            assert!(answer.starts_with("HTTP/1.1 400 "), "{method} {answer}");
        }
        let activity = other.activity.lock_recover();
        assert_eq!((activity.last_read, activity.open_reads), (read_at, 0));
        let refused = &activity.refused;
        assert_eq!(refused.len(), 4);
        assert!(refused.iter().any(|request| {
            request.starts_with("POST https://example.com/list: it cannot be kept separate")
        }));
        Ok(())
    }

    #[test]
    fn a_test_starts_only_once_its_requests_go_to_the_copy() {
        use crate::studio::bridge::routing_tests::{connect_from, edit_info, fixture};
        use tungstenite::{Message, WebSocket, protocol::Role};
        const PATHS: [&str; 3] = ["v2/persistence", "v1/persistence", "ums-service"];
        // What of Studio's three requests arrives here, and what it answers them.
        let proved = |arrives: &'static [&'static str], answers: [&'static str; 3], published| {
            let (bridge, pid) = (fixture(), u32::MAX - 9);
            let session = Arc::new(Session {
                pid,
                process: None,
                place: ("Trade".into(), None),
                port: 1,
                token: "own".into(),
                copy: Stores::default(),
                activity: Mutex::default(),
            });
            let peer = connect_from(pid, &bridge, 0, edit_info("edit", 1));
            let asked = Arc::clone(&session);
            let studio = thread::spawn(move || {
                let mut peer = WebSocket::from_raw_socket(peer, Role::Client, None);
                let Ok(Message::Text(text)) = peer.read() else {
                    return;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let code = request["params"]["code"].as_str().unwrap();
                let mut names = code.split('"').filter(|name| name.starts_with("renium"));
                let name = names.next().unwrap();
                for path in arrives {
                    asked.answer(&Request {
                        method: "GET".into(),
                        target: format!("apis.roblox.com/{path}/{name}"),
                        ..Request::default()
                    });
                }
                let result = json!({"ok": true, "results": [answers]});
                let answer = json!({"id": request["id"], "ok": true, "result": result});
                (peer.send(Message::Text(answer.to_string().into()))).unwrap();
            });
            let told = session.prove(&bridge, published);
            studio.join().unwrap();
            let activity = session.activity.lock_recover();
            (
                told.map_err(|error| error.to_string()),
                activity.started_from.clone(),
            )
        };
        assert_eq!(
            proved(&PATHS, [""; 3], true),
            (Ok(()), "the real data".into())
        );
        // Studio read its stores, and nothing of it came by here.
        for (arrives, kind) in [
            (&PATHS[..0], "Data store"),
            (&PATHS[..1], "Ordered data store"),
            (&PATHS[..2], "Memory store"),
        ] {
            let why = format!("{kind} requests do not go to the separate copy. ");
            assert_eq!(proved(arrives, [""; 3], true), (Err(why), String::new()));
        }
        let refused = ["403: Forbidden", "", ""];
        let why = "Data store requests fail: 403: Forbidden";
        assert_eq!(
            proved(&PATHS, refused, false),
            (Err(why.into()), String::new())
        );
        let from = "empty stores: Studio may not read the real data stores";
        assert_eq!(proved(&PATHS, refused, true).1, from);
    }

    #[test]
    fn a_play_that_runs_with_the_real_saves_is_not_taken_for_a_separate_one() {
        use crate::studio::bridge::routing_tests::{connect_from, edit_info, fixture};
        let bridge = fixture();
        let _studio = connect_from(u32::MAX - 9, &bridge, 0, edit_info("edit", 1));
        let told = |mode, seeds: &[Seed]| {
            let told = ensure_running(&bridge, "edit", mode, seeds);
            told.map_err(|error| error.to_string())
        };
        assert_eq!(told(SavesMode::Real, &[]), Ok(()));
        let why = told(SavesMode::Copy, &[]).unwrap_err();
        assert!(
            why.starts_with("Play is already running with the real saves"),
            "{why}"
        );
        let why = told(SavesMode::Fresh, &[]).unwrap_err();
        assert!(why.contains("rbx play -r --saves fresh"), "{why}");
        let seed = crate::cli::seed_argument("Coins/5=7").unwrap();
        let why = told(SavesMode::Real, &[seed]).unwrap_err();
        assert!(why.contains("Coins/5 was not put in place"), "{why}");
    }

    fn stand_alone(pid: u32) -> Session {
        Session {
            pid,
            process: None,
            place: ("Trade".into(), Some(5)),
            port: 1,
            token: "own".into(),
            copy: Stores::default(),
            activity: Mutex::default(),
        }
    }

    #[test]
    fn what_the_copy_does_not_have_is_read_from_the_real_stores() {
        use crate::studio::automation::play_state_tests::answering;
        use crate::studio::bridge::routing_tests::{edit_info, fixture};
        let (bridge, pid) = (fixture(), u32::MAX - 10);
        let answers = |_: &str, params: &Value| {
            let code = params["code"].as_str().unwrap_or_default();
            let has = |text: &str| code.contains(text);
            let coins = json!({
                "body": "{\"Coins\":3}", "version": "v1", "created": 1000, "updated": 2000,
                "users": "[7]", "attributes": "",
            });
            let said = if has("GetUserIds") && has("\"Coins\", \"global\", \"a/7\"") {
                json!(coins.to_string())
            } else if has("string.format") && has("\"Top\"") {
                json!("41")
            } else if has("JSONEncode(value)") && has("GetOrderedDataStore(NAME)") {
                return match has("\"renium") {
                    true => json!({ "ok": false, "error": "OrderedDataStore does not exist" }),
                    false => json!({ "ok": false, "error": "no name" }),
                };
            } else if has("\"broken\"") {
                return json!({ "ok": false, "error": "Studio is busy" });
            } else {
                json!("")
            };
            json!({ "ok": true, "results": [said] })
        };
        let _studio = answering(pid, &bridge, edit_info("edit", 1), answers);
        let session = stand_alone(pid);
        let real = StudioReal {
            bridge: &bridge,
            session: &session,
        };
        let object = |store: &str, key: &str| {
            let key = ObjectKey {
                universe: "5".into(),
                store: store.into(),
                key: key.into(),
            };
            real.object(&key, READ_WAIT)
        };
        let coins = object("Coins", "global/a/7").unwrap();
        let [version] = coins.versions.as_slice() else {
            panic!("one version");
        };
        assert_eq!((coins.created, version.time), (1000, 2000));
        assert_eq!((version.id.as_str(), version.users.as_str()), ("v1", "[7]"));
        assert_eq!(version.body.as_deref(), Some(&b"{\"Coins\":3}"[..]));
        assert!(object("Coins", "global/b").unwrap().versions.is_empty());
        let why = format!("{:#}", object("broken", "global/b").err().unwrap());
        assert!(
            why.starts_with("the real value of broken/global/b cannot be read")
                && why.contains("Studio is busy"),
            "{why}"
        );
        let number = |store: &str| {
            real.number(&NumberKey {
                universe: "5".into(),
                scope: "global".into(),
                store: store.into(),
                key: "7".into(),
            })
        };
        assert_eq!(number("Top").unwrap(), json!(41));
        assert_eq!(number("Other").unwrap(), Value::Null);
        assert_eq!(real.get("https://a/b").unwrap(), Value::Null);
        assert!(session.activity.lock_recover().reads.is_empty());
    }

    #[test]
    fn the_keys_a_test_used_are_told_while_it_has_its_copy() {
        use crate::studio::bridge::routing_tests::{connect_from, edit_info, fixture};
        let (bridge, pid) = (fixture(), u32::MAX - 12);
        let _studio = connect_from(pid, &bridge, 0, edit_info("edit", 1));
        assert_eq!(used_keys(&bridge), None);
        let session = session(pid, ("Trade".into(), Some(5)), 1, false).unwrap();
        session.activity.lock_recover().watched = true;
        let object = "gamepersistence.roblox.com/v2/persistence/5/datastores/objects/object";
        let write = Request {
            method: "POST".into(),
            target: format!("{object}?datastore=Coins&objectKey=global/7"),
            body: b"3".to_vec(),
            ..Request::default()
        };
        session.copy.answer(&write, None).unwrap();
        let used: Value = serde_json::from_str(&used_keys(&bridge).unwrap()).unwrap();
        assert_eq!(used, json!([["Coins", "global", "7", false]]));
        session.activity.lock_recover().watched = false;
        assert_eq!(used_keys(&bridge), None, "the test and its copy are over");
    }

    #[test]
    fn a_test_process_whose_saves_stay_real_ends_the_start() {
        let session = Arc::new(stand_alone(u32::MAX - 11));
        let hold = Hold(Some(Arc::clone(&session)));
        session.activity.lock_recover().holds = 1;
        assert_eq!(session.cover("no number").status, 500);
        let refused = session.activity.lock_recover().refused.clone();
        assert!(
            (refused.first().unwrap()).starts_with("a test process was not started: "),
            "{refused:?}"
        );
        let why = hold.confirm().unwrap_err().to_string();
        assert!(
            why.starts_with("A test process was not started, because its saves could not"),
            "{why}"
        );
        drop(hold);
        assert_eq!(session.activity.lock_recover().holds, 0);
    }

    #[test]
    fn a_game_without_real_topics_hears_its_own_messages() -> Result<()> {
        let stream = TcpStream::connect(("127.0.0.1", server_port()?))?;
        let hub = "ws://csm.roblox.com/v1/router/?id=&universeId=0";
        let (mut socket, _) = tungstenite::client(hub, stream)?;
        let mut told = |call: Value, answers: usize| -> Result<Vec<Value>> {
            socket.send(tungstenite::Message::text(format!("{call}\u{1e}")))?;
            let mut read = || {
                let text = socket.read()?.into_text()?;
                Ok(serde_json::from_str(text.trim_end_matches('\u{1e}'))?)
            };
            (0..answers).map(|_| read()).collect()
        };
        let hello = told(json!({"protocol": "json", "version": 1}), 1)?;
        assert_eq!(hello, [json!({})]);
        let call = |target: &str, arguments: Value| json!({"type": 1, "invocationId": "7", "target": target, "arguments": arguments});
        let done = || json!({"type": 3, "invocationId": "7", "result": {"status": "Ok"}});
        let sent = r#"{"Sent":1.5,"Data":"hi"}"#;
        let publish = || call("Publish", json!(["News", sent, 150]));
        assert_eq!(told(publish(), 1)?, [done()]);
        assert_eq!(told(call("Subscribe", json!(["News", 5])), 1)?, [done()]);
        let heard = json!({"type": 1, "target": "Message", "arguments": ["News", sent]});
        assert_eq!(told(publish(), 2)?, [done(), heard]);
        assert_eq!(told(call("Unsubscribe", json!(["News"])), 1)?, [done()]);
        assert_eq!(told(publish(), 1)?, [done()]);
        let unknown = told(call("Other", json!([])), 1)?;
        assert!(unknown[0]["error"].is_string() && unknown[0].get("result").is_none());
        Ok(())
    }

    #[test]
    fn a_game_that_uses_what_has_no_copy_is_refused() {
        let uses = |found: Value, block_http| {
            refuse_uses(&found, block_http).map_err(|error| format!("{error:#}"))
        };
        assert_eq!(uses(json!(["", ""]), false), Ok(()));
        for block_http in [false, true] {
            let counter = json!(["A:2 uses a distributed counter", ""]);
            assert!(uses(counter, block_http).unwrap_err().contains("A:2"));
            assert!(uses(Value::Null, block_http).is_err());
        }
        let web = json!(["", "A:3 uses PostAsync"]);
        assert!(
            uses(web.clone(), false)
                .unwrap_err()
                .contains("--block-http")
        );
        assert_eq!(uses(web, true), Ok(()));
    }
}
