pub(crate) mod command;
pub(crate) mod document;
pub(crate) mod merge;
pub(crate) mod mirror;
pub(crate) mod relay;
pub(crate) mod room;
pub(crate) mod tunnel;
mod versions;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use yrs::sync::Awareness;

use crate::app::output::log_global;
use crate::system::LockRecover;
use crate::system::files::{atomic_write_file, atomic_write_note};
use mirror::{Mirror, MirrorStats};
use room::{Link, Room, UpstreamStatus};
use tunnel::Tunnel;

const STATE_FILE: &str = "collab.json";
const STATE_VERSION: u32 = 1;
const SYNC_WAIT: Duration = Duration::from_secs(20);
const AWARENESS_RENEWAL: Duration = Duration::from_secs(15);
const AWARENESS_STALE_MS: u64 = 45_000;
const TUNNEL_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 45 });
const TUNNEL_LOOK: Duration = Duration::from_secs(2);
/// How long joining waits for the room to answer.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
const WORK_AGAIN: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Host,
    Guest,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PersistedSession {
    version: u32,
    role: Role,
    invite: String,
    name: String,
    tunnel: bool,
}

pub(crate) struct Session {
    root: PathBuf,
    role: Role,
    name: String,
    invite: Mutex<String>,
    token: String,
    local_port: u16,
    room: Arc<Room>,
    upstream: Option<Arc<UpstreamStatus>>,
    /// Whether guests come through a tunnel, and the present one.
    is_exposed: bool,
    tunnel: Mutex<Option<Arc<Tunnel>>>,
    tunnel_error: Mutex<Option<String>>,
    /// It goes on after an end of this Renium, so files deleted meanwhile were
    /// deleted for everybody.
    is_resumed: bool,
    stats: Arc<MirrorStats>,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
    started: Instant,
    error: Mutex<Option<String>>,
    ready: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Manager {
    sessions: Mutex<HashMap<PathBuf, Arc<Session>>>,
    /// The folders whose session is being started.
    starting: Mutex<BTreeSet<PathBuf>>,
}

/// A folder no other request starts a session in meanwhile.
struct Starting<'a>(&'a Manager, PathBuf);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.starting.lock_recover().remove(&self.1);
    }
}

struct Launch {
    root: PathBuf,
    role: Role,
    name: String,
    upstream: Option<String>,
    expose: bool,
    is_resumed: bool,
}

pub(crate) struct StartOptions {
    pub(crate) name: Option<String>,
    pub(crate) relay: Option<String>,
    pub(crate) tunnel: bool,
}

fn canonical_root(root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("Could not create {}", root.display()))?;
    Ok(crate::system::files::strip_extended_prefix(
        std::fs::canonicalize(root)?,
    ))
}

pub(super) fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|error| anyhow::anyhow!("OS random source failed: {error}"))?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn default_name() -> String {
    std::env::var("RENIUM_COLLAB_NAME")
        .ok()
        .or_else(|| std::env::var("USERNAME").ok())
        .or_else(|| std::env::var("USER").ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Collaborator".to_string())
}

fn color_for(name: &str) -> String {
    let palette = [
        "#4f8ff7", "#56c27e", "#e2b340", "#e06060", "#b07cf0", "#3fbfbf", "#f08c4a", "#d95fa6",
    ];
    let hash = crate::system::files::fnv1a(name.as_bytes());
    palette[(hash % palette.len() as u64) as usize].to_string()
}

fn websocket_url(invite: &str) -> Result<String> {
    let trimmed = invite.trim();
    let url = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else {
        bail!("Invites are wss:// or https:// links; got {trimmed}");
    };
    if !url.contains("token=") {
        bail!("The invite has no token");
    }
    Ok(url)
}

fn state_path(root: &Path) -> PathBuf {
    root.join(".renium").join(STATE_FILE)
}

fn persist(root: &Path, session: &PersistedSession) -> Result<()> {
    crate::project::version_control::ensure_renium_local_state_ignored(root)?;
    let bytes = serde_json::to_vec_pretty(session)?;
    atomic_write_file(&state_path(root), &bytes)
}

fn forget(root: &Path) {
    let _ = std::fs::remove_file(state_path(root));
    list_folder(root, false);
}

/// The folders whose sessions this background process goes on with when it
/// starts again.
fn listed_path() -> Option<PathBuf> {
    let name = std::env::var("RENIUM_DAEMON_NAME").unwrap_or_default();
    let name = name.replace(|letter: char| !letter.is_ascii_alphanumeric(), "-");
    let folder = crate::app::update::lifecycle_state_dir().ok()?;
    Some(folder.join(format!("collab-sessions-{name}.json")))
}

fn listed_folders() -> BTreeSet<PathBuf> {
    let bytes = listed_path().and_then(|path| std::fs::read(path).ok());
    bytes
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn list_folder(root: &Path, runs: bool) {
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock_recover();
    let mut folders = listed_folders();
    let changed = match runs {
        true => folders.insert(root.to_path_buf()),
        false => folders.remove(root),
    };
    if let (true, Some(path), Ok(bytes)) =
        (changed, listed_path(), serde_json::to_vec_pretty(&folders))
    {
        let _ = atomic_write_note(&path, &bytes);
    }
}

fn persisted(root: &Path) -> Option<PersistedSession> {
    let bytes = std::fs::read(state_path(root)).ok()?;
    let session: PersistedSession = serde_json::from_slice(&bytes).ok()?;
    (session.version == STATE_VERSION).then_some(session)
}

impl Manager {
    pub(crate) fn is_idle(&self) -> bool {
        self.sessions.lock_recover().is_empty()
    }

    /// Goes on with every session that was running when this background
    /// process, or the computer, ended.
    pub(crate) fn resume_all(&self) {
        for root in listed_folders() {
            if persisted(&root).is_none() {
                list_folder(&root, false);
            } else if let Err(error) = self.restore(&root) {
                log_global(
                    1,
                    format_args!(
                        "[renium] the collaboration in {} could not go on: {error:#}",
                        root.display()
                    ),
                );
            }
        }
    }

    fn begin(&self, root: &Path) -> Option<Starting<'_>> {
        let mut starting = self.starting.lock_recover();
        let is_free =
            !self.sessions.lock_recover().contains_key(root) && starting.insert(root.to_path_buf());
        is_free.then(|| Starting(self, root.to_path_buf()))
    }

    pub(crate) fn start(&self, root: &Path, options: StartOptions) -> Result<Value> {
        let root = canonical_root(root)?;
        let _starting = self.begin(&root).with_context(|| {
            format!(
                "A collaboration session is already running for {}. `rbx collab invite` prints its invite, `rbx collab stop` ends it",
                root.display()
            )
        })?;
        if !root.join("renium.project.jsonc").is_file() {
            bail!(
                "{} has no renium.project.jsonc; start from a project or join an invite",
                root.display()
            );
        }
        let name = options.name.unwrap_or_else(default_name);
        let relay = match options.relay {
            Some(relay) if relay.trim().is_empty() => Some(relay::default_relay().context(
                "No relay is configured yet; run `rbx collab relay deploy` once, or pass --relay URL",
            )?),
            other => other,
        };
        let upstream = match relay {
            Some(relay) => {
                let relay = relay.trim().trim_end_matches('/').to_string();
                let base = websocket_url(&format!("{relay}/?token=x"))?;
                let base = base.trim_end_matches("/?token=x").to_string();
                Some(format!(
                    "{base}/rooms/{}?token={}",
                    random_hex(12)?,
                    random_hex(16)?
                ))
            }
            None => None,
        };
        let session = self.launch(Launch {
            root,
            role: Role::Host,
            name,
            expose: upstream.is_none() && options.tunnel,
            upstream,
            is_resumed: false,
        })?;
        self.wait_for_answer(&session)
    }

    pub(crate) fn join(&self, root: &Path, invite: &str, name: Option<String>) -> Result<Value> {
        let root = canonical_root(root)?;
        let invite = websocket_url(invite)?;
        // With the invite of a host that started again, the session that
        // waits for the old one gives way.
        let old = self.sessions.lock_recover().get(&root).cloned();
        if old.is_some_and(|old| old.is_cut_off() && old.invite() != invite) {
            self.stop(&root)?;
        }
        let _starting = self.begin(&root).with_context(|| {
            format!(
                "A collaboration session is already running for {}. `rbx collab stop` ends it",
                root.display()
            )
        })?;
        let session = self.launch(Launch {
            root,
            role: Role::Guest,
            name: name.unwrap_or_else(default_name),
            upstream: Some(invite),
            expose: false,
            is_resumed: false,
        })?;
        self.wait_for_answer(&session)
    }

    /// Waits until the room lets a new session in. One it refuses, or that
    /// reaches nobody, ends again, and nothing was changed.
    fn wait_for_answer(&self, session: &Arc<Session>) -> Result<Value> {
        let Some(upstream) = &session.upstream else {
            return Ok(session.status());
        };
        let started = Instant::now();
        while !session.room.synced_upstream() {
            let is_refused = upstream.refused.load(Ordering::Acquire);
            let is_late = started.elapsed() >= ANSWER_WAIT;
            if is_refused || is_late && !upstream.connected.load(Ordering::Acquire) {
                let error = upstream.error.lock_recover().clone();
                self.stop(&session.root)?;
                bail!(error.unwrap_or_else(|| "The room does not answer".to_string()));
            }
            if is_late {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(session.status())
    }

    fn launch(&self, launch: Launch) -> Result<Arc<Session>> {
        let Launch {
            root,
            role,
            name,
            upstream,
            expose,
            is_resumed,
        } = launch;
        let awareness = Arc::new(Mutex::new(Awareness::new(document::new_doc())));
        {
            let mut guard = awareness.lock_recover();
            guard.set_local_state(json!({ "user": name, "color": color_for(&name), "renium": env!("CARGO_PKG_VERSION") }))?;
        }
        let room = Room::new(awareness)?;
        let token = random_hex(16)?;
        let listener = room::listen(room.clone(), token.clone())?;
        let upstream_status = upstream
            .as_ref()
            .map(|_| Arc::new(UpstreamStatus::default()));
        if let (Some(url), Some(status)) = (&upstream, &upstream_status) {
            room::connect_upstream(room.clone(), url.clone(), status.clone())?;
        }
        // A session that goes on has no one who waits for the invite.
        let tunnel = if expose && !is_resumed {
            let tunnel = tunnel::open(listener.port, TUNNEL_WAIT).inspect_err(|_| room.stop())?;
            Some(tunnel)
        } else {
            None
        };
        let invite = match (&upstream, &tunnel) {
            (Some(url), _) => url.clone(),
            (None, Some(tunnel)) => tunnel_invite(tunnel, &token),
            (None, None) => format!("ws://127.0.0.1:{}/?token={token}", listener.port),
        };
        let session = Arc::new(Session {
            root: root.clone(),
            role,
            name: name.clone(),
            invite: Mutex::new(invite),
            token,
            local_port: listener.port,
            room: room.clone(),
            upstream: upstream_status.clone(),
            is_exposed: expose,
            tunnel: Mutex::new(tunnel),
            tunnel_error: Mutex::new(None),
            is_resumed,
            stats: Arc::new(MirrorStats::default()),
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
            started: Instant::now(),
            error: Mutex::new(None),
            ready: AtomicBool::new(false),
        });
        let heartbeat_room = room.clone();
        thread::Builder::new()
            .name("renium-collab-heartbeat".to_string())
            .spawn(move || {
                while !heartbeat_room.stopping() {
                    thread::sleep(AWARENESS_RENEWAL);
                    if heartbeat_room.stopping() {
                        break;
                    }
                    let mut awareness = heartbeat_room.awareness().lock_recover();
                    if let Some(state) = awareness.local_state::<Value>() {
                        let _ = awareness.set_local_state(state);
                    }
                }
            })
            .context("Could not start the collaboration heartbeat")?;
        let worker_session = session.clone();
        let handle = thread::Builder::new()
            .name(format!("renium-collab-{}", listener.port))
            .spawn(move || worker_session.run())
            .context("Could not start the collaboration worker")?;
        *session.worker.lock_recover() = Some(handle);
        if expose {
            let session = session.clone();
            thread::Builder::new()
                .name("renium-collab-tunnel".to_string())
                .spawn(move || session.keep_tunnel())
                .context("Could not watch the tunnel")?;
        }
        session.persist()?;
        list_folder(&root, true);
        self.sessions.lock_recover().insert(root, session.clone());
        Ok(session)
    }

    pub(crate) fn stop(&self, root: &Path) -> Result<Value> {
        let root = canonical_root(root)?;
        let session = self.sessions.lock_recover().remove(&root);
        let was_kept = persisted(&root).is_some();
        forget(&root);
        match session {
            Some(session) => {
                session.shutdown();
                Ok(json!({ "stopped": true, "role": session.role }))
            }
            None => Ok(json!({ "stopped": was_kept })),
        }
    }

    pub(crate) fn restore(&self, root: &Path) -> Result<Option<Value>> {
        let root = canonical_root(root)?;
        let Some(_starting) = self.begin(&root) else {
            return Ok(None);
        };
        let Some(saved) = persisted(&root) else {
            return Ok(None);
        };
        let is_own_room = saved.role == Role::Host && !saved.invite.contains("/rooms/");
        let session = self.launch(Launch {
            root,
            role: saved.role,
            name: saved.name,
            upstream: (!is_own_room).then_some(saved.invite),
            expose: is_own_room && saved.tunnel,
            is_resumed: true,
        })?;
        Ok(Some(session.status()))
    }

    pub(crate) fn status(&self, root: &Path) -> Result<Value> {
        let root = canonical_root(root)?;
        let session = self.sessions.lock_recover().get(&root).cloned();
        let mut status = match session {
            Some(session) => session.status(),
            None if self.starting.lock_recover().contains(&root) => {
                json!({ "running": false, "starting": true })
            }
            None => json!({ "running": false }),
        };
        if let Some(relay) = relay::default_relay() {
            status["defaultRelay"] = json!(relay);
        }
        Ok(status)
    }

    pub(crate) fn set_awareness(&self, root: &Path, fields: &Map<String, Value>) -> Result<Value> {
        let root = canonical_root(root)?;
        let session = self
            .sessions
            .lock_recover()
            .get(&root)
            .cloned()
            .context("No collaboration session is running for this project")?;
        session.set_awareness(fields)?;
        Ok(json!({ "ok": true }))
    }
}

fn tunnel_invite(tunnel: &Tunnel, token: &str) -> String {
    let url = tunnel.url.replacen("https://", "wss://", 1);
    format!("{url}/?token={token}")
}

impl Session {
    fn invite(&self) -> String {
        self.invite.lock_recover().clone()
    }

    fn persist(&self) -> Result<()> {
        let session = PersistedSession {
            version: STATE_VERSION,
            role: self.role,
            invite: self.invite(),
            name: self.name.clone(),
            tunnel: self.is_exposed,
        };
        persist(&self.root, &session)
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Whether the room is out of reach or ended.
    fn is_cut_off(&self) -> bool {
        (self.upstream.as_ref()).is_some_and(|upstream| !upstream.connected.load(Ordering::Acquire))
    }

    /// Opens another tunnel when the present one is over.
    fn keep_tunnel(&self) {
        let mut wait = TUNNEL_LOOK;
        while !self.stopping() {
            let is_over =
                (self.tunnel.lock_recover().as_ref()).is_none_or(|tunnel| tunnel.is_over());
            if is_over {
                *self.tunnel.lock_recover() = None;
                (self.tunnel_error.lock_recover()).get_or_insert_with(|| {
                    "The tunnel is being opened; it has a new invite then".into()
                });
                match tunnel::open(self.local_port, TUNNEL_WAIT) {
                    Ok(tunnel) => {
                        *self.invite.lock_recover() = tunnel_invite(&tunnel, &self.token);
                        let mut held = self.tunnel.lock_recover();
                        if self.stopping() {
                            return;
                        }
                        *held = Some(tunnel);
                        *self.tunnel_error.lock_recover() = None;
                        wait = TUNNEL_LOOK;
                        let _ = self.persist();
                    }
                    Err(error) => {
                        *self.tunnel_error.lock_recover() = Some(format!(
                            "Nobody can join at the moment, and Renium keeps trying: {error:#}"
                        ));
                        wait = (wait * 2).min(Duration::from_secs(60));
                    }
                }
            }
            let waited = Instant::now();
            while waited.elapsed() < wait && !self.stopping() {
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn run(self: Arc<Self>) {
        while !self.stopping() {
            let Err(error) = self.work() else {
                continue;
            };
            *self.error.lock_recover() = Some(format!("{error:#}"));
            let failed = Instant::now();
            while failed.elapsed() < WORK_AGAIN && !self.stopping() {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// Waits until `is_there`; false when the session was stopped before.
    fn wait_until(&self, is_there: impl Fn() -> bool, missing: impl Fn() -> String) -> bool {
        let started = Instant::now();
        while !is_there() {
            if self.stopping() {
                return false;
            }
            if started.elapsed() >= SYNC_WAIT {
                *self.error.lock_recover() = Some(missing());
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn work(&self) -> Result<()> {
        let awareness = self.room.awareness();
        let is_empty = || room::document_is_empty(awareness);
        if let Some(status) = &self.upstream {
            let reached = self.wait_until(
                || self.room.synced_upstream(),
                || {
                    (status.error.lock_recover().clone())
                        .unwrap_or_else(|| "The project is on its way".to_string())
                },
            );
            let is_filled = self.role == Role::Host || is_empty();
            if !reached
                || !is_filled
                    && !self.wait_until(
                        || document::is_complete(awareness),
                        || "The host has not sent the whole project yet".to_string(),
                    )
            {
                return Ok(());
            }
        }
        let invite = self.invite();
        let project_access = crate::system::project_access::acquire(&self.root, || {
            anyhow::ensure!(!self.stopping(), "Collaboration stopped");
            Ok(())
        })?;
        let mut mirror = Mirror::open(
            &self.root,
            &self.name,
            awareness.clone(),
            self.stats.clone(),
        )?;
        let was_ready = self.ready.load(Ordering::Acquire);
        if is_empty() {
            if !self.root.join("renium.project.jsonc").is_file() {
                bail!(
                    "The room is empty and {} has no project to share",
                    self.root.display()
                );
            }
            mirror.seed_from_disk(&invite)?;
        } else {
            // What a host that was cut off while sharing has here is what
            // the room still lacks.
            let is_half = !document::is_complete(awareness);
            let belongs = was_ready || is_half || mirror.was_in(&invite);
            mirror.materialize(belongs, was_ready || self.is_resumed, &invite)?;
            if is_half {
                mirror.complete();
            }
            mirror.follow_inputs();
        }
        *self.error.lock_recover() = None;
        self.ready.store(true, Ordering::Release);
        drop(project_access);
        mirror.run(&self.stop)
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.lock_recover().take() {
            let _ = handle.join();
        }
        self.room.awareness().lock_recover().clean_local_state();
        if self.upstream.is_none() {
            self.room.say_ended();
        }
        self.room.stop();
        if let Some(tunnel) = self.tunnel.lock_recover().take() {
            tunnel.stop();
        }
    }

    fn set_awareness(&self, fields: &Map<String, Value>) -> Result<()> {
        let mut awareness = self.room.awareness().lock_recover();
        let mut state = awareness
            .local_state::<Value>()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        for (key, value) in fields {
            if value.is_null() {
                state.remove(key);
            } else {
                state.insert(key.clone(), value.clone());
            }
        }
        state
            .entry("user".to_string())
            .or_insert_with(|| json!(self.name));
        state
            .entry("color".to_string())
            .or_insert_with(|| json!(color_for(&self.name)));
        awareness.set_local_state(Value::Object(state))?;
        Ok(())
    }

    fn participants(&self) -> Vec<Value> {
        let awareness = self.room.awareness().lock_recover();
        let own = awareness.client_id();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis() as u64)
            .unwrap_or(0);
        let mut participants = awareness
            .iter()
            .filter_map(|(client, state)| {
                let data = state.data.as_ref()?;
                if client != own && now.saturating_sub(state.last_updated) > AWARENESS_STALE_MS {
                    return None;
                }
                let mut value: Map<String, Value> = serde_json::from_str(data).ok()?;
                value.insert("clientId".to_string(), json!(client));
                value.insert("self".to_string(), json!(client == own));
                Some(Value::Object(value))
            })
            .collect::<Vec<_>>();
        participants.sort_by(|left, right| {
            right["self"]
                .as_bool()
                .cmp(&left["self"].as_bool())
                .then_with(|| left["user"].as_str().cmp(&right["user"].as_str()))
        });
        participants
    }

    fn error(&self, connected: bool) -> Option<String> {
        let upstream = (self.upstream.as_ref()).filter(|_| !connected);
        upstream
            .and_then(|status| status.error.lock_recover().clone())
            .or_else(|| self.error.lock_recover().clone())
            .or_else(|| self.stats.trouble())
            .or_else(|| self.tunnel_error.lock_recover().clone())
    }

    fn status(&self) -> Value {
        let is = |flag: fn(&UpstreamStatus) -> &AtomicBool| {
            (self.upstream.as_ref()).is_some_and(|status| flag(status).load(Ordering::Acquire))
        };
        let connected = self.upstream.is_none() || is(|status| &status.connected);
        let participants = self.participants();
        let mut value = json!({
            "running": true,
            "role": self.role,
            "name": self.name,
            "localUrl": format!("ws://127.0.0.1:{}/?token={}", self.local_port, self.token),
            "connected": connected,
            "ready": self.ready.load(Ordering::Acquire),
            "tunnel": self.is_exposed,
            "peers": self.room.peer_count(Link::Local),
            "participants": participants,
            "files": self.stats.files.load(Ordering::Acquire),
            "localChanges": self.stats.local_changes.load(Ordering::Acquire),
            "remoteChanges": self.stats.remote_changes.load(Ordering::Acquire),
            "uptimeSeconds": self.started.elapsed().as_secs(),
            "root": self.root.display().to_string(),
        });
        // Until its tunnel is open nobody can come in from elsewhere.
        if !self.is_exposed || self.tunnel.lock_recover().is_some() {
            value["invite"] = json!(self.invite());
        }
        if let Some(error) = self.error(connected) {
            value["error"] = json!(error);
        }
        if is(|status| &status.ended) {
            value["ended"] = json!(true);
        }
        let conflicts = self.stats.conflicts.lock_recover();
        if !conflicts.is_empty() {
            value["conflicts"] = json!(*conflicts);
        }
        let overruled = self.stats.overruled.lock_recover();
        if !overruled.is_empty() {
            value["overruled"] = json!(*overruled);
        }
        // Those before 0.8.0 do not say what they run.
        let old = (value["participants"].as_array().into_iter().flatten())
            .filter(|participant| participant["renium"].is_null())
            .filter_map(|participant| participant["user"].as_str())
            .collect::<Vec<_>>();
        if !old.is_empty() {
            value["note"] = json!(format!(
                "{} uses a Renium before 0.8.0, which can lose changes two people make at once. `rbx update` there ends that",
                old.join(", ")
            ));
        }
        if self.role == Role::Host && is(|status| &status.old_relay) {
            value["note"] = json!(
                "This relay is from an earlier Renium and can lose a room above 2 MB. `rbx collab relay deploy` brings it up to date, and the invite stays"
            );
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const SCRIPT: &str = "src/ServerScriptService/Main.server.luau";
    const OTHER: &str = "src/ReplicatedStorage/Shared.luau";
    const LINES: &str = "one\ntwo\nthree\nfour\nfive\n";

    #[track_caller]
    fn soon(what: &str, is_so: impl Fn() -> bool) {
        let started = Instant::now();
        while !is_so() {
            assert!(started.elapsed() < Duration::from_secs(40), "{what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// As when the program ends, which tells the room nothing.
    fn end(manager: Manager) {
        for session in manager.sessions.lock_recover().values() {
            session.stop.store(true, Ordering::Release);
            if let Some(worker) = session.worker.lock_recover().take() {
                worker.join().unwrap();
            }
            session.room.stop();
        }
    }

    fn local() -> StartOptions {
        StartOptions {
            name: Some("host".to_string()),
            relay: None,
            tunnel: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tunnel_that_ended_is_opened_again_with_another_invite() {
        use std::os::unix::fs::PermissionsExt;

        let test = "collab::tests::a_tunnel_that_ended_is_opened_again_with_another_invite";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let home = crate::tests::support::program_dir("tunnel-again");
        let (tools, loaded) = (home.join("tools-on-path"), home.join("loaded"));
        fs::create_dir(&tools).unwrap();
        fs::create_dir(&loaded).unwrap();
        let path = format!("{}:/usr/bin:/bin", tools.display());
        for name in ["HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "PATH"] {
            let value = if name == "PATH" {
                path.as_ref()
            } else {
                home.as_os_str()
            };
            // SAFETY: this test is alone in its process.
            unsafe { std::env::set_var(name, value) };
        }
        // Nobody has cloudflared at first: it comes from its releases.
        let get = format!(
            "#!/bin/sh
            for word; do
                case $was in -o) to=$word;; esac; was=$word
                case $word in https:*) from=$word;; esac
            done
            echo \"$from\" >> '{0}/asked'
            case $from in
                *.tgz) tar -czf \"$to\" -C '{0}/loaded' cloudflared;;
                *) cp '{0}/loaded/cloudflared' \"$to\";;
            esac",
            home.display()
        );
        let script = format!(
            "#!/bin/sh\ncd '{}'
            [ -e cut ] && {{ echo 'ERR no network' >&2; exit 1; }}
            echo \"https://t$$.trycloudflare.com Registered tunnel connection\" >&2
            while [ -e \"$0\" ] && [ ! -e cut ]; do sleep 0.05; done; echo 'ERR Tunnel not found' >&2; sleep 60",
            home.display()
        );
        for (program, text) in [
            (tools.join("curl"), get),
            (loaded.join("cloudflared"), script),
        ] {
            fs::write(&program, text).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let root = home.join("game");
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            "{\"schemaVersion\": 1}\n",
        )
        .unwrap();

        let manager = Manager::default();
        let options = StartOptions {
            tunnel: true,
            ..local()
        };
        let started = manager.start(&root, options).unwrap();
        let invite = |status: &Value| {
            let invite = status["invite"].as_str()?.to_string();
            let is_right =
                invite.starts_with("wss://t") && invite.contains(".trycloudflare.com/?token=");
            assert!(is_right, "{invite}");
            Some(invite)
        };
        let first = invite(&started).unwrap();
        let asked = fs::read_to_string(home.join("asked")).unwrap();
        let releases = "https://github.com/cloudflare/cloudflared/releases/latest/download/";
        assert!(
            asked.starts_with(&format!("{releases}cloudflared-")),
            "{asked}"
        );
        fs::write(home.join("cut"), "").unwrap();
        soon("nobody can come in", || {
            let status = manager.status(&root).unwrap();
            let error = status["error"].as_str().unwrap_or_default();
            error.contains("Renium keeps trying") && invite(&status).is_none()
        });
        fs::remove_file(home.join("cut")).unwrap();
        soon("there is another way in", || {
            let status = manager.status(&root).unwrap();
            status["error"].is_null() && invite(&status).is_some_and(|invite| invite != first)
        });
        manager.stop(&root).unwrap();
        let asked_again = fs::read_to_string(home.join("asked")).unwrap();
        assert_eq!(asked, asked_again, "it was loaded more than once");
    }

    #[test]
    fn a_guest_of_an_empty_room_is_told_so_and_ends_it_for_nobody() {
        use tungstenite::Message as WsMessage;
        use yrs::sync::{Message, SyncMessage};
        use yrs::{ReadTxn, Transact};

        let test = "collab::tests::a_guest_of_an_empty_room_is_told_so_and_ends_it_for_nobody";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let home = crate::tests::support::temp_dir("collab-empty");
        for name in ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            // SAFETY: this test is alone in its process.
            unsafe { std::env::set_var(name, home.join("user")) };
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let invite = format!("ws://{}/?token=t", listener.local_addr().unwrap());
        let room = thread::spawn(move || {
            let mut guest = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            let nothing = document::new_doc();
            let nothing = (nothing.transact()).encode_state_as_update_v1(&Default::default());
            let message = Message::Sync(SyncMessage::SyncStep2(nothing));
            let message = WsMessage::Binary(room::encode(&message).into());
            guest.send(message).unwrap();
            let end = room::encode(&Message::Auth(Some(String::new())))[0];
            let mut is_ended = false;
            while let Ok(message) = guest.read() {
                is_ended |= matches!(message, WsMessage::Binary(it) if it.first() == Some(&end));
            }
            is_ended
        });
        let (manager, guest) = (Manager::default(), home.join("guest"));
        manager.join(&guest, &invite, None).unwrap();
        soon("the guest is told that nothing is there", || {
            let status = manager.status(&guest).unwrap();
            let error = status["error"].as_str().unwrap_or_default();
            error.contains("The room is empty")
        });
        manager.stop(&guest).unwrap();
        assert!(!room.join().unwrap(), "only a host ends the room");
    }

    /// Two people share a project, both their programs start again, and the
    /// host ends it.
    #[test]
    fn a_shared_project_outlives_a_restart_and_ends_with_its_host() {
        let test = "collab::tests::a_shared_project_outlives_a_restart_and_ends_with_its_host";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let temporary = std::env::temp_dir();
        let home = crate::system::files::create_unique_directory(&temporary, "collab").unwrap();
        for name in ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            // SAFETY: this test is alone in its process.
            unsafe { std::env::set_var(name, home.join("user")) };
        }
        let (host, guest) = (home.join("host"), home.join("guest"));
        let write = |root: &Path, file: &str, text: &str| {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let has = |root: &Path, file: &str, text: &str| {
            fs::read_to_string(root.join(file)).is_ok_and(|held| held == text)
        };
        write(&host, "renium.project.jsonc", "{\"schemaVersion\": 1}\n");
        write(&host, SCRIPT, LINES);
        write(&host, OTHER, LINES);
        // Above what one message of a connection holds by itself.
        let large = (0..1_500_000).map(|line| format!("-- {line:09}\n"));
        let large = large.collect::<String>();
        assert!(large.len() > 16 << 20);
        write(&host, "src/ReplicatedStorage/Large.luau", &large);

        let manager = Manager::default();
        let invite = |manager: &Manager, root: &Path| {
            let status = manager.status(root).unwrap();
            status["invite"].as_str().unwrap().to_string()
        };
        let is_ready = |manager: &Manager, root: &Path| {
            let status = manager.status(root).unwrap();
            status["ready"] == true && status["error"].is_null()
        };
        let started = manager.start(&host, local()).unwrap();
        assert_eq!(
            (&started["role"], &started["name"]),
            (&json!("host"), &json!("host"))
        );
        soon("the host is ready", || is_ready(&manager, &host));
        let again = manager.start(&host, local()).unwrap_err().to_string();
        assert!(again.contains("already running") && again.contains("rbx collab stop"));
        let nothing = manager.start(&home.join("empty"), local()).unwrap_err();
        assert!(nothing.to_string().contains("no renium.project.jsonc"));

        let first = invite(&manager, &host);
        let wrong = format!("{first}0");
        let asked = Instant::now();
        let refused = manager.join(&guest, &wrong, None).unwrap_err().to_string();
        assert!(asked.elapsed() < ANSWER_WAIT, "{:?}", asked.elapsed());
        assert!(refused.contains("does not take this invite"), "{refused}");
        assert_eq!(manager.status(&guest).unwrap()["running"], false);
        assert!(!guest.join("renium.project.jsonc").exists());
        manager.join(&guest, &first, Some("guest".into())).unwrap();
        soon("the guest is ready", || is_ready(&manager, &guest));
        assert!(has(&guest, SCRIPT, LINES));
        assert!(has(&guest, "src/ReplicatedStorage/Large.luau", &large));
        let people = |root: &Path| {
            let status = manager.status(root).unwrap();
            let people = status["participants"].as_array().unwrap().iter();
            people
                .map(|one| one["user"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        soon("each sees the other", || {
            people(&host) == ["host", "guest"] && people(&guest) == ["guest", "host"]
        });
        let looks = |at: Value| {
            let state = json!({ "file": at, "busy": null });
            let root = &guest;
            (manager.set_awareness(root, state.as_object().unwrap())).unwrap();
        };
        let seen = || manager.status(&host).unwrap()["participants"][1].clone();
        looks(json!(SCRIPT));
        soon("where the guest is", || seen()["file"] == SCRIPT);
        assert!(seen()["color"].is_string() && seen().get("busy").is_none());
        looks(Value::Null);
        soon("the guest is nowhere", || seen().get("file").is_none());
        assert_eq!(seen()["user"], "guest");
        write(&host, SCRIPT, &LINES.replace("one", "host one"));
        soon("the host's edit", || {
            has(&guest, SCRIPT, &LINES.replace("one", "host one"))
        });
        write(&guest, SCRIPT, LINES);
        soon("the guest's edit", || has(&host, SCRIPT, LINES));

        end(manager);
        assert_eq!(listed_folders().len(), 2);
        write(&host, SCRIPT, &LINES.replace("one", "host one"));
        write(&guest, SCRIPT, &LINES.replace("five", "guest five"));
        write(&host, OTHER, &LINES.replace("three", "host three"));
        write(&guest, OTHER, &LINES.replace("three", "guest three"));
        let manager = Manager::default();
        manager.resume_all();
        soon("the host goes on", || is_ready(&manager, &host));
        let second = invite(&manager, &host);
        assert_ne!(first, second);
        soon("the guest tells what is missing", || {
            let status = manager.status(&guest).unwrap();
            let error = status["error"].as_str().unwrap_or_default();
            status["connected"] == false && error.contains("join again with the invite")
        });
        manager.join(&guest, &second, Some("guest".into())).unwrap();
        let both = LINES
            .replace("one", "host one")
            .replace("five", "guest five");
        soon("both edits are on both sides", || {
            has(&host, SCRIPT, &both) && has(&guest, SCRIPT, &both)
        });
        soon("both versions of a line stay, and that is told", || {
            let told = |root| manager.status(root).unwrap()["conflicts"].to_string();
            let kept = |root: &Path| {
                let text = fs::read_to_string(root.join(OTHER)).unwrap_or_default();
                ["<<<<<<< ", "host three", "guest three", ">>>>>>> "]
                    .iter()
                    .all(|part| text.contains(part))
            };
            kept(&host) && kept(&guest) && told(&guest).contains("Shared.luau")
        });

        assert_eq!(
            manager.stop(&host).unwrap(),
            json!({"stopped": true, "role": "host"})
        );
        soon("the guest is told of the end", || {
            let status = manager.status(&guest).unwrap();
            let error = status["error"].as_str().unwrap_or_default();
            status["ended"] == true && error.contains("The host ended this session")
        });
        manager.stop(&guest).unwrap();
        assert!(listed_folders().is_empty() && manager.is_idle());
        assert_eq!(manager.stop(&guest).unwrap(), json!({"stopped": false}));
        assert!(has(&guest, SCRIPT, &both), "the files stay");
        let _ = fs::remove_dir_all(&home);
    }
}
