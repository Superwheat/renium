use std::cell::{Cell, LazyCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket, accept_hdr_with_config};

use crate::app::output::without_plugin_line;
use crate::app::timing::elapsed_ms;
use crate::app::update;
use crate::automation::presence::WaitNote;
use crate::daemon::transport::connect_here;
#[cfg(not(target_os = "linux"))]
use crate::daemon::transport::local_tcp_ports_owned_by_pid;
use crate::daemon::transport::normalize_loopback_host;
use crate::daemon::transport::pid_for_tcp_connection;
use crate::snapshot::export::{parse_bridge_chunk, validate_bridge_chunk, validate_bridge_info};
use crate::studio::automation::test_processes::{studio_process_table, test_descendants};
use crate::studio::target::{place_filter, place_matches};
use crate::system::net::SharedTcpStream;

use crate::studio::input as input_inject;
use crate::system::LockRecover;
use crate::system::files::{OnDrop, canonical_path};

pub(crate) const DEFAULT_EXPORT_CHUNK_SIZE: usize = 4 * 1024 * 1024;
pub(crate) const MAX_BRIDGE_CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// The longest text Luau can make.
pub(crate) const MAX_BRIDGE_REASSEMBLY_BYTES: usize = 1 << 30;
pub(crate) const BRIDGE_DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const BRIDGE_ROLE_EDIT: &str = "edit";
pub(crate) const BRIDGE_ROLE_PLAY_SERVER: &str = "play-server";
pub(crate) const BRIDGE_ROLE_PLAY_CLIENT: &str = "play-client";
const BRIDGE_ROLE_UNKNOWN: &str = "unknown";
const BRIDGE_DUPLICATE_ROLE_KEY_SEPARATOR: char = '#';
/// The bridge ports this daemon listens on, where the Studios it opens have to
/// come; unset in a CLI process.
static DAEMON_BRIDGE_PORTS: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();

type DaemonChannels = Mutex<Vec<Arc<BridgeChannel>>>;
/// The channels of this daemon; unset in a CLI process.
static DAEMON_CHANNELS: std::sync::OnceLock<std::sync::Weak<DaemonChannels>> =
    std::sync::OnceLock::new();

/// The connections of Studio `pid` to this daemon.
fn studio_connections(pid: u32) -> Vec<BridgeConnection> {
    let channels = DAEMON_CHANNELS.get().and_then(std::sync::Weak::upgrade);
    let channels = channels.map(|channels| channels.lock_recover().clone());
    let mut connections = Vec::new();
    for channel in channels.unwrap_or_default() {
        let sockets = channel.sockets.lock_recover();
        let of_it = sockets.values().filter(|c| c.studio_pid == Some(pid));
        connections.extend(of_it.cloned());
    }
    connections
}

#[cfg(windows)]
pub(crate) fn package_notice_connected(pid: u32) -> bool {
    (studio_connections(pid).iter()).any(|c| c.role == BRIDGE_ROLE_EDIT && c.is_open())
}

pub(crate) fn daemon_bridge_ports() -> Option<Vec<u16>> {
    DAEMON_BRIDGE_PORTS.get().cloned()
}
/// The most that goes to Studio in one request where it can go in several:
/// Studio's window stands still while it reads one.
pub(crate) const MAX_BRIDGE_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_BRIDGE_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_BRIDGE_UNRELATED_MESSAGES: usize = 64;
const BRIDGE_CHANNEL_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const BRIDGE_SLOW_RESPONSE_TIMEOUT: Duration = Duration::from_secs(90);
const BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);

// Manual Studio Play has no Renium launch token. Resolve its owner from the
// process first, or from a unique published place; never guess between windows.
fn play_owner_runtime(
    info: &BridgeInfoPayload,
    studio_pid: Option<u32>,
    edits: impl Iterator<Item = BridgeSocketSnapshot>,
) -> Option<String> {
    if !info.launch_edit_runtime_id.is_empty() {
        return Some(info.launch_edit_runtime_id.clone());
    }
    if !matches!(
        normalize_bridge_role(&info.bridge_role),
        BRIDGE_ROLE_PLAY_CLIENT | BRIDGE_ROLE_PLAY_SERVER
    ) {
        return None;
    }
    let mut process_owners = HashSet::new();
    let mut place_owners = HashSet::new();
    for edit in edits {
        if BridgeServer::bridge_role_key_base(&edit.role_key) != BRIDGE_ROLE_EDIT
            || edit.bridge_info.runtime_id.is_empty()
        {
            continue;
        }
        let same_place = info.place_id.is_some_and(|id| id > 0)
            && info.place_id == edit.bridge_info.place_id
            && info.game_id == edit.bridge_info.game_id;
        let same_process = studio_pid.is_some() && studio_pid == edit.studio_pid;
        if same_process && (same_place || info.place_id.is_none_or(|id| id <= 0)) {
            process_owners.insert(edit.bridge_info.runtime_id.clone());
        }
        if same_place {
            place_owners.insert(edit.bridge_info.runtime_id.clone());
        }
    }
    let owners = if process_owners.is_empty() {
        place_owners
    } else {
        process_owners
    };
    (owners.len() == 1).then(|| owners.into_iter().next().unwrap())
}

/// A browser always sends the page's origin on a WebSocket upgrade, so any
/// web page could otherwise open a bridge channel on this machine and pose as
/// Studio. Studio's own client sends no origin, or one from roblox.com.
fn origin_is_studio(origin: &str) -> bool {
    let origin = origin.trim().to_ascii_lowercase();
    let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return origin != "null";
    };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    host == "roblox.com" || host.ends_with(".roblox.com")
}

/// The connections one listener loop handles at a time; a connection past
/// this bound is dropped. After a restart of the background process all open
/// Studios connect at once.
const MAX_PENDING_HANDSHAKES: usize = 512;

struct HandshakePermit(Arc<AtomicUsize>);

impl HandshakePermit {
    fn acquire(pending: &Arc<AtomicUsize>) -> Option<Self> {
        pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_PENDING_HANDSHAKES).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(pending)))
    }
}

impl Drop for HandshakePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Debug)]
struct BridgeResponseTimeout(String);

impl std::fmt::Display for BridgeResponseTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BridgeResponseTimeout {}

pub(crate) const BUSY: &str = "Studio still works on an earlier request and took no further one";
pub(crate) const ENDED: &str = "closed or crashed before this command was done";
/// Of a server or a player of a Play that is only just starting.
pub(crate) const NOT_YET: &str = "has not connected to Renium yet";
/// Of a player whose window is there and answers nothing right now.
pub(crate) const SEND_AGAIN: &str = "is busy; send the command again";

pub(crate) fn ended_text(target: BridgeTarget) -> String {
    match target {
        BridgeTarget::Edit => {
            format!("Studio {ENDED}. `rbx ro` opens the place again; then run the command again")
        }
        _ => format!("The Play or Studio it ran in {ENDED}. `rbx status` says what is still open"),
    }
}

pub(crate) fn is_response_timeout(error: &anyhow::Error) -> bool {
    error.downcast_ref::<BridgeResponseTimeout>().is_some()
}

/// Editor methods describe or change saved Edit state, never a running
/// simulation. Main intentionally prefers a play server for runtime commands,
/// so an editor transaction routed there is not found on that side and the
/// real one stays open in Edit.
pub(crate) fn is_editor_method(method: &str) -> bool {
    method.contains("Editor")
        || method.starts_with("getLiveSource")
        || method.starts_with("getSourceRange")
        || matches!(
            method,
            "getStudioChangeState"
                | "verifyPushProof"
                | "requestProtectedWriteReview"
                | "setExportOptions"
                | "recordSyncCompletion"
        )
}

/// What the plugin knows this process by, so that a push it leaves open when
/// it is killed ends with it.
pub(crate) fn this_program() -> &'static str {
    static PROGRAM: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(|| {
        let now = crate::app::timing::current_millis();
        format!("{}-{now}", std::process::id())
    })
}

fn default_method_target(method: &str) -> BridgeTarget {
    if is_editor_method(method) {
        BridgeTarget::Edit
    } else {
        BridgeTarget::Main
    }
}

fn bridge_response_timeout(method: &str) -> Duration {
    match method {
        "applyEditorChanges"
        | "applyEditorBulkProperties"
        | "beginEditorTransaction"
        | "beginEditorTransactionUpload"
        | "appendEditorTransactionUpload"
        | "finishEditorTransactionUpload"
        | "commitEditorTransaction"
        | "rollbackEditorTransaction"
        | "appendEditorBinaryImport"
        | "appendEditorPushReview"
        | "finishEditorBinaryImport"
        | "awaitEditorBinaryExport"
        | "getEditorBinaryOverlayChunk"
        | "getSourceRangeBatchCompactChunk" => BRIDGE_SLOW_RESPONSE_TIMEOUT,
        _ => BRIDGE_DEFAULT_RESPONSE_TIMEOUT,
    }
}

#[cfg(not(target_os = "macos"))]
fn changes_unsaved_setting(role: &str, method: &str, params: &Value) -> bool {
    let unsaved = match method {
        "deviceSimulator" => true,
        "networkSimulation" | "renderQuality" => role != BRIDGE_ROLE_EDIT,
        _ => false,
    };
    unsaved
        && !matches!(
            params["action"].as_str(),
            None | Some("show" | "status" | "get" | "list" | "capture-status")
        )
}

fn bridge_socket_attempt_timeout(method: &str, params: &Value, remaining: Duration) -> Duration {
    let retry_quickly = method == "getStudioState"
        || (method == "deviceSimulator"
            && matches!(
                params.get("action").and_then(Value::as_str),
                Some("capture-status" | "status")
            ));
    if retry_quickly {
        remaining.min(BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT)
    } else {
        remaining
    }
}

fn bridge_channel_lock_timeout(method: &str) -> Duration {
    match method {
        "appendEditorBinaryImport" | "appendEditorPushReview" | "appendEditorTransactionUpload" => {
            BRIDGE_SLOW_RESPONSE_TIMEOUT
        }
        _ => BRIDGE_CHANNEL_LOCK_TIMEOUT,
    }
}

/// Whether this tells Studio how native work it had allowed has ended. Studio
/// can neither keep nor undo that work before it knows.
fn reports_native_end(method: &str, params: &Value) -> bool {
    match method {
        "finishEditorBinaryImport" => params["nativePhase"] == "complete",
        "appendEditorBinaryImport" => params["nativeReceipt"] == true,
        _ => false,
    }
}

/// `steps` as one request, which has the plugin run them one after the other.
pub(crate) fn in_one(steps: &[(&str, Value)]) -> Value {
    let mut together = Value::Null;
    for (method, params) in steps.iter().rev() {
        let mut params = params.clone();
        if !together.is_null() {
            params["next"] = together;
        }
        together = json!({ "method": method, "params": params });
    }
    together
}

/// Whether there are `steps`, and one request takes them beside `more` bytes.
pub(crate) fn fit_in_one(steps: &[(&str, Value)], more: usize) -> Result<bool> {
    let sizes = (steps.iter()).map(|(_, params)| crate::settings::held::payload_len(params));
    let size = sizes.sum::<serde_json::Result<usize>>()?;
    Ok(!steps.is_empty() && size + more + 65536 <= MAX_BRIDGE_REQUEST_BYTES)
}

/// What only asks Studio something, with which another step may go.
const QUESTIONS: [&str; 5] = [
    "getEditorNamesakes",
    "getLiveSourceBatch",
    "getEditorMutationPackages",
    "getEditorServiceChangeGenerations",
    "getStudioChangeState",
];

/// A step for the Edit window with what takes its answer, whose error ends
/// the request that waits for it.
struct Beside {
    method: &'static str,
    params: Value,
    told: Box<dyn FnOnce(Result<Value>) -> Result<()>>,
}

thread_local! {
    static BESIDE: RefCell<Option<Beside>> = const { RefCell::new(None) };
}

/// A step that this thread's next request to the Edit window takes along, as
/// long as this lives.
pub(crate) struct WaitingStep(std::marker::PhantomData<*const ()>);

impl Drop for WaitingStep {
    fn drop(&mut self) {
        BESIDE.take();
    }
}

/// Whether Studio keeps the changes of a push after this. The rest of the
/// push then notes it for the next sync, also when nobody waits any more.
fn commits_a_push(method: &str, params: &Value) -> bool {
    let step = |step: &Value| {
        let method = step["method"].as_str();
        method.is_some_and(|method| commits_a_push(method, &step["params"]))
    };
    let commits = match method {
        "commitEditorTransaction" => params["prepareOnly"] != true,
        "applyEditorBulkProperties" | "applyEditorChanges" => params["commit"].is_object(),
        "beginEditorTransaction" => step(&params["first"]),
        _ => false,
    };
    commits || step(&params["next"])
}

fn bridge_request_allowed_after_cancel(method: &str, params: &Value) -> bool {
    reports_native_end(method, params)
        || (method == "startStopPlay" && params.get("start").and_then(Value::as_bool) != Some(true))
        || matches!(
            method,
            "cancelRequestLease"
                | "getEditorTransactionState"
                | "rollbackEditorTransaction"
                | "cancelEditorTransactionUpload"
                | "cancelEditorBinaryImport"
                | "cancelEditorReconcile"
                | "cancelEditorPushReview"
                | "finishEditorBinaryExport"
        )
}

#[path = "bridge_launch_forward.rs"]
mod launch_forward;
pub(crate) use launch_forward::forward_launched_studio;

#[cfg(test)]
#[path = "bridge_routing_tests.rs"]
pub(crate) mod routing_tests;

#[cfg(test)]
mod request_cancellation_tests {
    use super::*;

    #[test]
    fn manual_play_ownership_uses_process_or_unique_place_not_names() {
        let edit = |runtime: &str, place: i64, pid: u32| BridgeSocketSnapshot {
            port: 8781,
            peer: String::new(),
            studio_pid: Some(pid),
            role_key: BRIDGE_ROLE_EDIT.into(),
            bridge_info: Arc::new(BridgeInfoPayload {
                runtime_id: runtime.into(),
                bridge_role: BRIDGE_ROLE_EDIT.into(),
                game_id: Some(10),
                place_id: Some(place),
                place_name: "Place1".into(),
                ..BridgeInfoPayload::default()
            }),
        };
        let mut client = BridgeInfoPayload {
            runtime_id: "client".into(),
            bridge_role: BRIDGE_ROLE_PLAY_CLIENT.into(),
            game_id: Some(10),
            place_id: Some(20),
            place_name: "DTE @ current test".into(),
            player_name: "The_SirMeme".into(),
            ..BridgeInfoPayload::default()
        };
        let mut edits = vec![edit("dte", 20, 100), edit("baseplate", 30, 200)];
        // Duplicate bridge channels are one owner, not two Studio windows.
        edits.push(edits[0].clone());
        for role in [BRIDGE_ROLE_PLAY_CLIENT, BRIDGE_ROLE_PLAY_SERVER] {
            client.bridge_role = role.into();
            assert_eq!(
                play_owner_runtime(&client, Some(100), edits.clone().into_iter()).as_deref(),
                Some("dte")
            );
            assert_eq!(
                play_owner_runtime(&client, Some(300), edits.clone().into_iter()).as_deref(),
                Some("dte")
            );
        }
        edits.push(edit("second-dte", 20, 400));
        assert_eq!(
            play_owner_runtime(&client, Some(100), edits.clone().into_iter()).as_deref(),
            Some("dte")
        );
        assert_eq!(
            play_owner_runtime(&client, None, edits.clone().into_iter()),
            None
        );
        client.launch_edit_runtime_id = "second-dte".into();
        assert_eq!(
            play_owner_runtime(&client, Some(100), edits.clone().into_iter()).as_deref(),
            Some("second-dte")
        );
        client.launch_edit_runtime_id.clear();
        client.place_id = Some(0);
        assert_eq!(
            play_owner_runtime(&client, Some(100), edits.clone().into_iter()).as_deref(),
            Some("dte")
        );
        assert_eq!(
            play_owner_runtime(&client, None, edits.clone().into_iter()),
            None
        );
        client.place_id = Some(99);
        assert_eq!(
            play_owner_runtime(&client, Some(100), edits.into_iter()),
            None
        );
    }

    #[test]
    fn browser_origins_are_refused_at_the_upgrade() {
        assert!(super::origin_is_studio("https://www.roblox.com"));
        assert!(super::origin_is_studio("https://create.roblox.com:443/x"));
        assert!(super::origin_is_studio("rbx-studio://plugin"));
        assert!(!super::origin_is_studio("https://evil.example"));
        assert!(!super::origin_is_studio("http://localhost:8781"));
        assert!(!super::origin_is_studio("https://notroblox.com"));
        assert!(!super::origin_is_studio("null"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, peer) = listener.accept().unwrap();
            BridgeServer::accept_ready_socket(
                "127.0.0.1",
                address.port(),
                stream,
                peer.to_string(),
                "origin-test",
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        });
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        use std::io::{Read, Write};
        client
            .write_all(
                format!(
                    "GET / HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nOrigin: https://evil.example\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut response = Vec::new();
        let _ = client.read_to_end(&mut response);
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(server.join().unwrap().is_err());
    }
}

fn bridge_request_lease_id<'a>(
    method: &str,
    params: &Value,
    lease: Option<&'a BridgeRequestLease>,
) -> Option<&'a str> {
    // Studio refuses what comes under a cancelled lease, also when it was sent
    // before the cancellation.
    lease
        .filter(|_| !reports_native_end(method, params))
        .and_then(|lease| {
            (!lease.is_cancelled() || method != "getEditorTransactionState").then(|| lease.id())
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BridgeChunk {
    pub(crate) start: usize,
    pub(crate) next_start: usize,
    pub(crate) total: usize,
    pub(crate) chunk: String,
    pub(crate) plugin_server_ms: Option<f64>,
    pub(crate) plugin_encode_ms: Option<f64>,
    #[serde(default)]
    pub(crate) serialization_complete: bool,
    #[serde(default)]
    pub(crate) payload_hash: Option<String>,
    #[serde(default)]
    pub(crate) payload_cache_hit: bool,
    #[serde(default)]
    pub(crate) compression: Option<String>,
    #[serde(default)]
    pub(crate) uncompressed_bytes: Option<usize>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ChunkFetchMetrics {
    pub(crate) bytes: usize,
    pub(crate) chunks: usize,
    pub(crate) max_chunk_bytes: usize,
    pub(crate) plugin_server_ms: f64,
    pub(crate) plugin_encode_ms: f64,
    pub(crate) reassembly_ms: f64,
    pub(crate) json_parse_ms: f64,
}

pub(crate) enum BridgeResponse {
    Json(Value),
    Chunk(BridgeChunk),
}

#[derive(Debug)]
pub(crate) struct BridgeApplicationError {
    pub(crate) method: String,
    pub(crate) message: String,
}

pub(crate) const OLDER_PLUGIN: &str =
    "The Renium plugin in this Studio is older than rbx: run `rbx setup`, then restart Studio";

impl std::fmt::Display for BridgeApplicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message == "Unsupported bridge method" {
            return formatter.write_str(OLDER_PLUGIN);
        }
        let first_line = self.message.lines().next().unwrap_or(&self.message);
        let message = first_line
            .split_once(": ")
            .filter(|(prefix, _)| {
                prefix
                    .rsplit_once(':')
                    .is_some_and(|(_, line)| line.parse::<u32>().is_ok())
            })
            .map_or(first_line, |(_, message)| message);
        write!(
            formatter,
            "Bridge method {} failed: {}",
            self.method, message
        )
    }
}

impl std::error::Error for BridgeApplicationError {}

#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct BridgeInfoPayload {
    pub(crate) runtime_id: String,
    pub(crate) launch_nonce: String,
    pub(crate) launch_edit_runtime_id: String,
    pub(crate) launch_place_name: String,
    pub(crate) bridge_version: String,
    pub(crate) bridge_build_unix: i64,
    pub(crate) bridge_role: String,
    pub(crate) player_name: String,
    pub(crate) player_user_id: Option<i64>,
    pub(crate) place_id: Option<i64>,
    pub(crate) game_id: Option<i64>,
    pub(crate) place_name: String,
    /// Whether the Edit place is in a Team Create session, where Studio saves
    /// every edit to Roblox itself. Play runtimes and old plugins send nothing.
    pub(crate) team_create: Option<bool>,
    /// Settings of the Edit place in words, for the project map.
    pub(crate) place_facts: String,
    pub(crate) protocol_version: String,
    pub(crate) codec_version: String,
    pub(crate) export_all_properties: bool,
    pub(crate) registration_ack: bool,
    /// Compact columnar bulk plain-property writes inside an active transaction.
    pub(crate) bulk_property_patch: bool,
    /// Whether it looks up instances for an edit and takes native writes of
    /// many at once, which the plugin of Renium 0.7.6 does not.
    pub(crate) many_at_once: bool,
    /// Whether a review takes the number of instances that come in a new one,
    /// which the plugin of Renium 0.7.7 does not.
    pub(crate) counts_created: bool,
    /// Whether it gives the native overlays of several services at once, which
    /// the plugin of Renium 0.7.9 does not.
    pub(crate) overlays_together: bool,
}

impl BridgeInfoPayload {
    /// The published place or the file that Studio `pid` has open. None for one
    /// that is neither, which cannot be opened again.
    fn place_key(&self, pid: Option<u32>) -> Option<String> {
        let published = self.place_id.filter(|id| *id > 0);
        published.map(|id| id.to_string()).or_else(|| {
            let file = crate::editor::review::local_place_path_for_pid(pid?)?;
            Some(canonical_path(&file).unwrap_or(file).display().to_string())
        })
    }

    /// Whether what a window tells of its launch fits. A test window that did
    /// not get its arguments tells nothing.
    fn same_launch(&self, told: &Value) -> bool {
        [
            ("launchNonce", &self.launch_nonce),
            ("launchEditRuntimeId", &self.launch_edit_runtime_id),
        ]
        .iter()
        .all(|(key, known)| {
            let told = told[key].as_str().unwrap_or_default();
            told.is_empty() || told == known.as_str()
        })
    }
}

/// One Studio registers once per bridge channel; a registration made before
/// collaborators had joined says false where a later one says true.
pub(crate) fn merge_team_create(values: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    values.flatten().max()
}

pub(crate) type SourcesByIndex = HashMap<usize, String>;

pub(crate) struct BridgeSocket {
    pub(crate) port: u16,
    pub(crate) peer: String,
    pub(crate) studio_pid: Option<u32>,
    pub(crate) role: String,
    pub(crate) last_focused_at: Instant,
    pub(crate) bridge_info: BridgeInfoPayload,
    pub(crate) request_session_id: String,
    pending_player_identity: Option<(u64, Instant)>,
    active_request_lease: Option<Arc<BridgeRequestLease>>,
    cancel_request_id: Option<u64>,
    /// What a Play runtime told on its own and nobody took yet.
    news: Vec<Value>,
    /// Whether all that came was read, so that only new input can bring more.
    emptied: bool,
    pub(crate) socket: WebSocket<SharedTcpStream>,
}

// Routing metadata stays available while this connection is executing a request.
// Never hold the channel registry while waiting for this connection's I/O lock.
#[derive(Clone)]
pub(crate) struct BridgeConnection {
    port: u16,
    peer: String,
    studio_pid: Option<u32>,
    role: String,
    last_focused_at: Instant,
    bridge_info: Arc<BridgeInfoPayload>,
    io: Arc<Mutex<BridgeSocket>>,
    shutdown: SharedTcpStream,
}

impl BridgeConnection {
    fn new(socket: BridgeSocket) -> Self {
        Self {
            port: socket.port,
            peer: socket.peer.clone(),
            studio_pid: socket.studio_pid,
            role: socket.role.clone(),
            last_focused_at: socket.last_focused_at,
            bridge_info: Arc::new(socket.bridge_info.clone()),
            shutdown: socket.socket.get_ref().clone(),
            io: Arc::new(Mutex::new(socket)),
        }
    }

    fn close(&self) {
        // Also interrupts an outstanding read on a replaced/retired connection.
        let _ = self.shutdown.shutdown(Shutdown::Both);
    }

    // Both replies and idle polls can carry a rename. Native lookups use the
    // registry copy, which must keep its own routing identity and export options.
    fn sync_metadata(&mut self, channel: &BridgeChannel, key: &str, info: &BridgeInfoPayload) {
        if self.bridge_info.place_name == info.place_name
            && self.bridge_info.player_name == info.player_name
            && self.bridge_info.player_user_id == info.player_user_id
        {
            return;
        }
        let mut sockets = channel.sockets.lock_recover();
        if let Some(current) = sockets.get_mut(key)
            && Arc::ptr_eq(&current.io, &self.io)
        {
            let cached = Arc::make_mut(&mut current.bridge_info);
            cached.place_name.clone_from(&info.place_name);
            cached.player_name.clone_from(&info.player_name);
            cached.player_user_id = info.player_user_id;
            self.bridge_info = Arc::clone(&current.bridge_info);
            BridgeServer::refresh_channel_snapshots(channel, &sockets);
        }
    }

    /// Whether it still stands, found without a word to Studio, which would
    /// wake it.
    fn is_open(&self) -> bool {
        Self::stands(&self.io, self.studio_pid)
    }

    /// Tells so for as long as somebody asks, without keeping it open.
    fn watched(&self) -> impl Fn() -> bool + use<> {
        let (io, studio) = (Arc::downgrade(&self.io), self.studio_pid);
        move || io.upgrade().is_some_and(|io| Self::stands(&io, studio))
    }

    fn stands(io: &Mutex<BridgeSocket>, studio: Option<u32>) -> bool {
        let check = |socket: &BridgeSocket| {
            let stream = socket.socket.get_ref();
            if stream.set_nonblocking(true).is_err() {
                return true;
            }
            let peek = stream.peek(&mut [0u8; 1]);
            let _ = stream.set_nonblocking(false);
            match peek {
                Ok(read) => read > 0,
                Err(error) => error.kind() == io::ErrorKind::WouldBlock,
            }
        };
        BridgeServer::studio_runs(studio)
            && match io.try_lock() {
                Ok(socket) => check(&socket),
                Err(TryLockError::Poisoned(poisoned)) => check(&poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => true,
            }
    }
}

#[derive(Clone)]
struct BridgeSocketSnapshot {
    port: u16,
    peer: String,
    studio_pid: Option<u32>,
    role_key: String,
    bridge_info: Arc<BridgeInfoPayload>,
}

#[derive(Default)]
struct RuntimeRouting {
    retired: HashSet<String>,
    // The Studio process of each runtime, also once its connections are gone.
    studios: HashMap<String, u32>,
    // Only the owning edit runtime establishes the launch, never a late client.
    launches: HashMap<String, (u64, String)>,
    // The players each launch has had, under its nonce.
    joined: HashMap<String, HashSet<String>>,
}

impl RuntimeRouting {
    fn allows(&self, info: &BridgeInfoPayload) -> bool {
        self.allows_identity(
            &info.runtime_id,
            &info.bridge_role,
            &info.launch_edit_runtime_id,
            &info.launch_nonce,
        )
    }

    fn allows_identity(&self, runtime: &str, role: &str, owner: &str, nonce: &str) -> bool {
        if self.retired.contains(runtime) {
            return false;
        }
        if nonce.is_empty() || role == BRIDGE_ROLE_EDIT {
            return true;
        }
        self.launches
            .get(owner)
            .is_none_or(|(_, current)| current == nonce)
    }

    fn observe_launch(&mut self, edit: &str, sequence: u64, nonce: &str) {
        if !nonce.is_empty()
            && self
                .launches
                .get(edit)
                .is_none_or(|(previous, _)| sequence > *previous)
        {
            let last = self.launches.insert(edit.into(), (sequence, nonce.into()));
            if let Some((_, last)) = last.filter(|(_, last)| last != nonce) {
                self.joined.remove(&last);
            }
        }
    }

    /// Names the launch of a test window by the Edit window that started it.
    fn name_launch(&self, info: &mut BridgeInfoPayload, edit: &str) {
        info.launch_edit_runtime_id = edit.into();
        if let Some((_, nonce)) = self.launches.get(edit) {
            info.launch_nonce.clone_from(nonce);
        }
    }

    fn note_player(&mut self, info: &BridgeInfoPayload) {
        if info.bridge_role == BRIDGE_ROLE_PLAY_CLIENT && !info.player_name.is_empty() {
            let players = self.joined.entry(info.launch_nonce.clone()).or_default();
            if !players.contains(&info.player_name) {
                players.insert(info.player_name.clone());
            }
        }
    }
}

/// A Play runtime and, of a client, its player and the number that names it.
#[derive(Clone, Debug)]
pub(crate) struct PlayRuntime {
    pub(crate) id: String,
    pub(crate) player: String,
    pub(crate) number: usize,
    launch: String,
}

pub(crate) struct BridgeChannel {
    pub(crate) port: u16,
    pub(crate) sockets: Mutex<HashMap<String, BridgeConnection>>,
    snapshots: Mutex<HashMap<String, BridgeSocketSnapshot>>,
}

thread_local! {
    static SKIPPED_MS: Cell<f64> = const { Cell::new(0.0) };
}

/// The time that passes in a test while this thread waits for something in it.
/// Studio leaves out of it what the test itself only waits, and an answer tells
/// by how much its test went ahead meanwhile.
#[derive(Clone, Copy)]
pub(crate) struct TestClock {
    started: Instant,
    skipped: f64,
}

impl TestClock {
    pub(crate) fn start() -> Self {
        Self {
            started: Instant::now(),
            skipped: SKIPPED_MS.get(),
        }
    }

    pub(crate) fn seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64() + (SKIPPED_MS.get() - self.skipped) / 1000.0
    }

    fn note(mut answer: Value) -> Value {
        let skipped = answer
            .as_object_mut()
            .and_then(|answer| answer.remove("skippedMs"));
        if let Some(ms) = skipped.and_then(|ms| ms.as_f64()) {
            SKIPPED_MS.set(SKIPPED_MS.get() + ms);
        }
        answer
    }
}

type NativeContextPrepare = dyn Fn(u32, &str) -> Result<()> + Send + Sync;

struct NativeConnectionPreparation {
    patch_notices: Box<dyn Fn(u32) -> Result<()> + Send + Sync>,
    keep_selection: Box<dyn Fn(u32) -> Result<()> + Send + Sync>,
    skip_waits: fn(u32, &str) -> Result<()>,
    pending: Mutex<HashSet<String>>,
    prepare: Box<NativeContextPrepare>,
}

/// The Studios whose own calls are being looked up.
static LOOKUPS: (Mutex<BTreeSet<u32>>, Condvar) = (Mutex::new(BTreeSet::new()), Condvar::new());

fn find_calls(pid: u32) {
    if !LOOKUPS.0.lock_recover().insert(pid) {
        return;
    }
    thread::spawn(move || {
        let _done = OnDrop::new(|| {
            LOOKUPS.0.lock_recover().remove(&pid);
            LOOKUPS.1.notify_all();
        });
        if let Err(error) = crate::studio::native::serializer::find_panels(pid) {
            crate::app::output::log_global(
                4,
                format_args!("[renium] Studio's own calls: {error:#}"),
            );
        }
    });
}

/// A lookup takes a moment only in a version of Studio that is new here.
pub(crate) fn await_calls(pid: u32) {
    let limit = Duration::from_secs(30);
    let running = LOOKUPS.0.lock_recover();
    let _ = (LOOKUPS.1).wait_timeout_while(running, limit, |running| running.contains(&pid));
}

impl NativeConnectionPreparation {
    /// Once in a process, and without it a test only takes its time.
    fn skip_waits_of_test(&self, pid: u32, launch: &str) {
        let skip_waits = self.skip_waits;
        let test = match launch.is_empty() {
            true => format!("renium-pace-{pid}"),
            false => format!("renium-pace-{launch}"),
        };
        thread::spawn(move || {
            let started = Instant::now();
            let result = skip_waits(pid, &test);
            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] Studio's clock in tests: pid={pid} elapsed_ms={:.1} result={}",
                    elapsed_ms(started),
                    match result {
                        Ok(()) => "waits are skipped".to_string(),
                        Err(error) => format!("{error:#}"),
                    }
                ),
            );
        });
    }

    /// `tests` is whether Renium started the test that connects here.
    fn run(&self, connection: &BridgeConnection, tests: bool, alive: &Arc<AtomicBool>) {
        let Some(pid) = connection.studio_pid else {
            return;
        };
        if tests && connection.role == BRIDGE_ROLE_PLAY_CLIENT {
            let (stands, alive) = (connection.watched(), Arc::clone(alive));
            super::game_mouse::watch(pid, move || alive.load(Ordering::Relaxed) && stands());
        }
        #[cfg(not(target_os = "macos"))]
        thread::spawn(move || {
            let _ = crate::studio::native::serializer::keep_layout(pid);
        });
        #[cfg(windows)]
        crate::studio::shader_cache_windows::keep_small(pid);
        let runtime = &connection.bridge_info.runtime_id;
        if connection.role != BRIDGE_ROLE_EDIT && !connection.bridge_info.launch_nonce.is_empty() {
            crate::studio::automation::test_processes::end_with_its_edit(pid);
        }
        let headless = crate::studio::headless::of(pid);
        if connection.role != BRIDGE_ROLE_EDIT {
            self.skip_waits_of_test(pid, &connection.bridge_info.launch_edit_runtime_id);
            // The second player of a test without a window has a process of its own.
            if connection.role == BRIDGE_ROLE_PLAY_CLIENT
                && headless.as_ref().is_some_and(|it| it.is_windowless())
            {
                find_calls(pid);
            }
        }
        if connection.role != BRIDGE_ROLE_EDIT
            || runtime.is_empty()
            || !alive.load(Ordering::Relaxed)
            || !self.pending.lock_recover().insert(runtime.clone())
        {
            return;
        }
        if headless.is_none_or(|it| it.is_windowless()) {
            find_calls(pid);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (self.patch_notices)(pid);
        #[cfg(not(target_os = "linux"))]
        if let Ok(studio) = crate::studio::input::process_executable_path(pid) {
            crate::studio::native::patches::set_studio_flags(&studio);
        }
        #[cfg(target_os = "linux")]
        crate::project::workflows::vinegar::set_studio_flags();
        // No bridge registry/socket lock is held. This read-only preparation
        // reads the flag worker's stored answer; the worker alone runs engine tasks.
        let started = Instant::now();
        let result = (self.prepare)(pid, &connection.bridge_info.place_name);
        self.pending.lock_recover().remove(runtime);
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] native connection context: pid={pid} runtime={runtime} elapsed_ms={:.1} result={}",
                elapsed_ms(started),
                match result {
                    Ok(()) => "ready".to_string(),
                    Err(error) => format!("{error:#}"),
                }
            ),
        );
    }
}

/// The device that commands gave the Edit runtime `edit`.
struct KeptDevice {
    edit: String,
    device: Value,
    /// Whether it is still to be put back in the Studio of `edit`, held while
    /// that happens.
    due: Arc<Mutex<bool>>,
}

/// Each by the `place_key` of its place.
type KeptDevices = Arc<Mutex<HashMap<String, KeptDevice>>>;

#[derive(Clone)]
struct BridgeAcceptState {
    alive: Arc<AtomicBool>,
    request_session_id: String,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    routing: Arc<Mutex<RuntimeRouting>>,
    kept_devices: KeptDevices,
    device_reconciled_runtimes: Arc<Mutex<HashSet<String>>>,
    all_channels: Arc<Mutex<Vec<Arc<BridgeChannel>>>>,
    expected_channels: usize,
    reconcile_device_on_connect: bool,
    performance_manager: Option<Arc<crate::studio::performance::Manager>>,
    update_checked_runtimes: Arc<Mutex<HashSet<String>>>,
    check_updates_on_connect: bool,
    native_preparation: Option<Arc<NativeConnectionPreparation>>,
    /// The Studios on their way to other daemons.
    launched: Arc<launch_forward::Launched>,
}

pub(crate) struct BridgeServer {
    pub(crate) verified_full_pushes: crate::automation::reconcile::VerifiedFullPushCache,
    pub(crate) live_attribute_relays:
        Mutex<HashMap<String, crate::automation::reconcile::NativeRelay>>,
    pub(crate) channels: Vec<Arc<BridgeChannel>>,
    /// Where each accept loop listens; the drop connects here after clearing
    /// `alive` to wake the loop from its blocking accept.
    pub(crate) listening: Vec<std::net::SocketAddr>,
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) next_id: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) preferred_index: std::sync::atomic::AtomicUsize,

    /// The gates held now, of runtimes by their id and of projects by
    /// `project_gate`.
    runtime_gates: Mutex<HashMap<String, GateHolder>>,
    /// Edit runtimes whose gate only the claiming thread may take: a request
    /// that needs both gates and lost a free project to its own Studio's brief
    /// requests (`acquire_edit_gates`).
    runtime_claims: Mutex<HashMap<String, thread::ThreadId>>,
    active_request_leases: Mutex<HashMap<thread::ThreadId, Arc<BridgeRequestLease>>>,

    /// The pins of each selection, so that requests of several Studios keep
    /// theirs apart.
    pub(crate) runtime_pins: Mutex<HashMap<(Option<String>, RuntimePinKey), RuntimePin>>,
    routing: Arc<Mutex<RuntimeRouting>>,
    kept_devices: KeptDevices,
    /// The Edit runtimes whose device was put back or chosen.
    device_reconciled_runtimes: Arc<Mutex<HashSet<String>>>,
    performance_manager: Option<Arc<crate::studio::performance::Manager>>,
    /// Team Create state per Edit runtime as Studio last reported it, which
    /// outranks the value the plugin registered with.
    team_create: Mutex<HashMap<String, bool>>,
    /// The project whose own place an Edit runtime has open, once a command of
    /// that project met it.
    projects: Mutex<HashMap<String, PathBuf>>,
    /// The version a publish gave the place of an Edit runtime. Studio keeps
    /// reporting the version it opened until the place is opened again.
    published_versions: Mutex<HashMap<String, (u64, std::time::SystemTime)>>,
    /// How many chunks the server of a Play has run, by the Play's launch: its
    /// clients answer the next call once they have what those changed.
    server_chunks: Mutex<HashMap<String, u64>>,
    /// Since when a runtime has left what it was asked unanswered.
    silent_since: Mutex<HashMap<String, Instant>>,
    edited_since: Mutex<HashMap<String, Option<std::time::SystemTime>>>,
    pub(crate) captured_identities: crate::studio::native::identities::CapturedIdentities,
}

pub(crate) struct BridgeRequestLease {
    id: String,
    state: AtomicU8,
    continuation: bool,
    /// The Edit runtime that last took a call under this lease: where the
    /// lease's cancellation goes, whatever the shared pins say by then.
    edit_runtime: Mutex<Option<String>>,
}

/// The request holding one runtime's gate, for the busy answer and `rbx status`.
pub(crate) struct GateHolder {
    operation: &'static str,
    since: Instant,
}

/// Holds one runtime's request gate until dropped: a play runtime's, or an
/// Edit window's for the requests that run behind it alone.
pub(crate) struct RuntimeGateGuard<'a> {
    bridge: &'a BridgeServer,
    runtime_id: String,
}

impl Drop for RuntimeGateGuard<'_> {
    fn drop(&mut self) {
        self.bridge
            .runtime_gates
            .lock_recover()
            .remove(&self.runtime_id);
    }
}

/// Keeps one Edit runtime's gate for the claiming thread until dropped: no
/// other request takes that gate meanwhile, and the one that holds it
/// finishes.
struct RuntimeClaim<'a> {
    bridge: &'a BridgeServer,
    runtime_id: String,
}

impl Drop for RuntimeClaim<'_> {
    fn drop(&mut self) {
        self.bridge
            .runtime_claims
            .lock_recover()
            .remove(&self.runtime_id);
    }
}

/// The Edit gate of one request: the gate of the Edit runtime the request is
/// bound to, when it has one, and the gate of its project.
pub(crate) struct EditGateGuard<'a> {
    _project: RuntimeGateGuard<'a>,
    _runtime: Option<RuntimeGateGuard<'a>>,
}

/// A chunk that has run for so long in Play has others run beside it.
const RUNS_LONG: Duration = Duration::from_secs(1);

/// The gate of the waits of a Play runtime, which take turns.
pub(crate) fn waits_gate(runtime_id: &str) -> String {
    format!("{runtime_id}/wait")
}

/// The gate of the project at `root`. Requests that work on its files follow
/// each other also where two Studios have it open, or none.
fn project_gate(root: &str) -> String {
    format!("project {root}")
}

thread_local! {
    static REQUEST_PLAY_RUNTIME: std::cell::RefCell<Option<(RuntimePinKey, String)>> =
        const { std::cell::RefCell::new(None) };
    static REQUEST_EDIT_RUNTIME: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// The Edit runtime a request resolved before taking that runtime's gate,
/// bound to the request's thread until dropped: its Edit calls address
/// exactly that window, whatever the shared pins say meanwhile.
#[must_use]
pub(crate) struct RequestEditRuntime;

impl Drop for RequestEditRuntime {
    fn drop(&mut self) {
        REQUEST_EDIT_RUNTIME.with(|bound| bound.borrow_mut().take());
    }
}

pub(crate) fn bind_request_edit_runtime(runtime_id: &str) -> RequestEditRuntime {
    REQUEST_EDIT_RUNTIME.with(|bound| *bound.borrow_mut() = Some(runtime_id.to_string()));
    RequestEditRuntime
}

pub(crate) fn request_edit_runtime() -> Option<String> {
    REQUEST_EDIT_RUNTIME.with(|bound| bound.borrow().clone())
}

/// The play runtime a request resolved before taking its gate, bound to the
/// request's thread for its selector until dropped: the request's calls to
/// that selector address exactly the runtime whose gate it holds, whatever
/// the shared selection says meanwhile.
#[must_use]
pub(crate) struct RequestPlayRuntime;

impl Drop for RequestPlayRuntime {
    fn drop(&mut self) {
        REQUEST_PLAY_RUNTIME.with(|bound| bound.borrow_mut().take());
    }
}

pub(crate) fn bind_request_play_runtime(
    target: BridgeTarget,
    player: Option<&str>,
    runtime_id: &str,
) -> RequestPlayRuntime {
    REQUEST_PLAY_RUNTIME.with(|bound| {
        *bound.borrow_mut() = Some((
            BridgeServer::runtime_pin_key(target, player),
            runtime_id.to_string(),
        ));
    });
    RequestPlayRuntime
}

/// What a request bound to its thread, for the threads that work for it.
pub(crate) struct RequestBinding {
    selected: Option<crate::app::context::SelectedContext>,
    edit: Option<String>,
    play: Option<(RuntimePinKey, String)>,
    #[cfg(test)]
    daemon: Option<crate::daemon::TestAnswer>,
}

impl RequestBinding {
    pub(crate) fn of_this_thread() -> Self {
        Self {
            selected: crate::app::context::thread_selection(),
            edit: request_edit_runtime(),
            play: REQUEST_PLAY_RUNTIME.with(|bound| bound.borrow().clone()),
            #[cfg(test)]
            daemon: crate::daemon::TEST_DAEMON.get(),
        }
    }

    /// Has the calling thread work for the request until the guard drops.
    pub(crate) fn enter(&self) -> OnDrop<impl FnOnce() + use<>> {
        #[cfg(test)]
        let daemon = crate::daemon::TEST_DAEMON.replace(self.daemon);
        let selection = crate::app::context::select_as(self.selected.clone());
        let edit = REQUEST_EDIT_RUNTIME.with(|bound| bound.replace(self.edit.clone()));
        let play = REQUEST_PLAY_RUNTIME.with(|bound| bound.replace(self.play.clone()));
        OnDrop::new(move || {
            drop(selection);
            REQUEST_EDIT_RUNTIME.with(|bound| bound.replace(edit));
            REQUEST_PLAY_RUNTIME.with(|bound| bound.replace(play));
            #[cfg(test)]
            crate::daemon::TEST_DAEMON.set(daemon);
        })
    }
}

/// `work` for another thread, which works for this thread's request there.
pub(crate) fn for_request<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let request = RequestBinding::of_this_thread();
    move || {
        let _request = request.enter();
        work()
    }
}

/// Does `work` while `ask` waits for Studio on a thread of its own: one of the
/// shared pool that waits is missing to the commands of every other project.
pub(crate) fn while_asking<W, A: Send>(
    work: impl FnOnce() -> W,
    ask: impl FnOnce() -> A + Send,
) -> (W, A) {
    thread::scope(|threads| {
        let asked = threads.spawn(for_request(ask));
        let worked = work();
        let answer = asked.join();
        let answer = answer.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (worked, answer)
    })
}

fn request_play_runtime(key: &RuntimePinKey) -> Option<String> {
    REQUEST_PLAY_RUNTIME.with(|bound| {
        bound
            .borrow()
            .as_ref()
            .filter(|(bound_key, _)| bound_key == key)
            .map(|(_, runtime_id)| runtime_id.clone())
    })
}

const REQUEST_LEASE_PENDING: u8 = 0;
const REQUEST_LEASE_ARMED: u8 = 1;
const REQUEST_LEASE_CANCELLED: u8 = 2;
const REQUEST_LEASE_FINISHED: u8 = 3;
const REQUEST_LEASE_CANCELLED_FINISHED: u8 = 4;
const REQUEST_LEASE_KEPT: u8 = 5;

impl BridgeRequestLease {
    pub(crate) fn new(id: String) -> Self {
        Self {
            id,
            state: AtomicU8::new(REQUEST_LEASE_PENDING),
            continuation: false,
            edit_runtime: Mutex::new(None),
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    fn sent_to_edit_runtime(&self, runtime_id: &str) {
        let mut bound = self.edit_runtime.lock_recover();
        if bound.as_deref() != Some(runtime_id) {
            *bound = Some(runtime_id.to_string());
        }
    }

    fn edit_runtime(&self) -> Option<String> {
        self.edit_runtime.lock_recover().clone()
    }

    pub(crate) fn cancel(&self) -> bool {
        loop {
            let state = self.state.load(Ordering::Acquire);
            let next = match state {
                REQUEST_LEASE_PENDING | REQUEST_LEASE_ARMED => REQUEST_LEASE_CANCELLED,
                _ => return false,
            };
            if self
                .state
                .compare_exchange(state, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return state == REQUEST_LEASE_ARMED;
            }
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        matches!(
            self.state.load(Ordering::Acquire),
            REQUEST_LEASE_CANCELLED | REQUEST_LEASE_CANCELLED_FINISHED
        )
    }

    fn arm(&self) -> Result<()> {
        self.state
            .compare_exchange(
                REQUEST_LEASE_PENDING,
                REQUEST_LEASE_ARMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|state| {
                if matches!(
                    state,
                    REQUEST_LEASE_CANCELLED | REQUEST_LEASE_CANCELLED_FINISHED
                ) {
                    anyhow::anyhow!("Renium request was cancelled because its client disconnected")
                } else {
                    anyhow::anyhow!("Renium request lease is not available")
                }
            })
    }

    /// Moves an active lease to `next`, unless its client has left.
    fn leave_active(&self, next: u8) -> bool {
        [REQUEST_LEASE_ARMED, REQUEST_LEASE_KEPT]
            .iter()
            .any(|state| {
                self.state
                    .compare_exchange(*state, next, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            })
    }

    fn disarm(&self) {
        self.leave_active(REQUEST_LEASE_PENDING);
    }

    /// A client that leaves from now on no longer ends the request.
    fn keep(&self) -> Result<()> {
        self.leave_active(REQUEST_LEASE_KEPT);
        self.ensure_active()
    }

    pub(crate) fn finish(&self) {
        loop {
            let state = self.state.load(Ordering::Acquire);
            let next = match state {
                REQUEST_LEASE_CANCELLED => REQUEST_LEASE_CANCELLED_FINISHED,
                REQUEST_LEASE_CANCELLED_FINISHED | REQUEST_LEASE_FINISHED => return,
                _ => REQUEST_LEASE_FINISHED,
            };
            if self
                .state
                .compare_exchange(state, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }

    pub(crate) fn ensure_active(&self) -> Result<()> {
        if self.is_cancelled() {
            if self.continuation {
                bail!(
                    "Import settlement was cancelled; repeat rbx ps to reconcile your files, or rbx pl --replace-local to take Studio's state"
                );
            }
            bail!("Renium request was cancelled because its client disconnected");
        }
        Ok(())
    }
}

pub(crate) struct BridgeRequestLeaseGuard<'a> {
    bridge: &'a BridgeServer,
    lease: Arc<BridgeRequestLease>,
    thread_id: thread::ThreadId,
    owns_activation: bool,
}

impl Drop for BridgeRequestLeaseGuard<'_> {
    fn drop(&mut self) {
        let mut active = self.bridge.active_request_leases.lock_recover();
        if active
            .get(&self.thread_id)
            .is_some_and(|current| self.owns_activation || Arc::ptr_eq(current, &self.lease))
            && let Some(current) = active.remove(&self.thread_id)
            && self.owns_activation
        {
            current.disarm();
        }
        if self.owns_activation {
            self.lease.disarm();
        }
    }
}

pub(crate) struct BridgeListenMetrics {
    pub(crate) bind_ms: f64,
    pub(crate) wait_for_channels_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BridgeTarget {
    Edit,
    Main,
    /// The play server only. Unlike `Main`, an explicit server request never
    /// falls back to the Edit window, whose console holds only launch lines.
    Server,
    Client,
}

impl BridgeTarget {
    pub(crate) const fn main_or_client(client: bool) -> Self {
        if client { Self::Client } else { Self::Main }
    }

    fn preferred_roles(self) -> &'static [&'static str] {
        match self {
            Self::Edit => &[BRIDGE_ROLE_EDIT],
            Self::Main => &[
                BRIDGE_ROLE_PLAY_SERVER,
                BRIDGE_ROLE_EDIT,
                BRIDGE_ROLE_UNKNOWN,
            ],
            Self::Server => &[BRIDGE_ROLE_PLAY_SERVER],
            Self::Client => &[BRIDGE_ROLE_PLAY_CLIENT],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RuntimePinKey {
    pub(crate) target: BridgeTarget,
    pub(crate) player: Option<String>,
}
#[derive(Clone)]
pub(crate) struct RuntimePin {
    pub(crate) runtime_id: String,
    // An operation's explicit binding is not a role-preference cache entry.
    exact: bool,
}

struct BridgeCallContext<'a> {
    id: u64,
    method: &'a str,
    params: &'a Value,
    target: BridgeTarget,
    runtime_pin: &'a RuntimePin,
    start: usize,
    response_deadline: Option<Instant>,
    lease_id: Option<&'a str>,
    request_lease: Option<Arc<BridgeRequestLease>>,
    cancel_request_id: Option<u64>,
}

type BridgeSocketCall<T> =
    fn(&mut BridgeSocket, u64, &str, &Value, Option<Duration>, Option<&str>) -> Result<T>;

pub(crate) struct RuntimePinCandidate {
    pub(crate) ports: HashSet<u16>,
    pub(crate) role_rank: usize,
    pub(crate) last_focused_at: Instant,
}

fn normalize_bridge_role(role: &str) -> &'static str {
    match role.trim().to_ascii_lowercase().as_str() {
        "" | "edit" | "studio" | "plugin" => BRIDGE_ROLE_EDIT,
        "server" | "play" | "play-server" => BRIDGE_ROLE_PLAY_SERVER,
        "client" | "local" | "play-client" => BRIDGE_ROLE_PLAY_CLIENT,
        _ => BRIDGE_ROLE_UNKNOWN,
    }
}

impl BridgeServer {
    /// The play runtime a selector addresses, or None when it resolves to the
    /// Edit window or to nothing yet.
    pub(crate) fn play_runtime_for_selector(
        &self,
        target: BridgeTarget,
        player: Option<&str>,
    ) -> Option<String> {
        let pin = self.runtime_pin_for_selector(target, player).ok()?;
        match target {
            BridgeTarget::Client | BridgeTarget::Server => Some(pin.runtime_id),
            BridgeTarget::Main | BridgeTarget::Edit => (self.runtime_role(&pin.runtime_id)
                == Some(BRIDGE_ROLE_PLAY_SERVER))
            .then_some(pin.runtime_id),
        }
    }

    pub(crate) fn is_connected(&self, runtime_id: &str) -> bool {
        self.runtime_role(runtime_id).is_some()
    }

    /// The number in a client selector: `2`, `p2` and `Player2`.
    pub(crate) fn client_number(selector: &str) -> Option<usize> {
        let selector = selector.trim().to_ascii_lowercase();
        let number = ["player", "p"]
            .iter()
            .find_map(|prefix| selector.strip_prefix(prefix))
            .unwrap_or(&selector);
        number.parse().ok().filter(|number| *number > 0)
    }

    /// The one of `clients` a selector means: by number, by the name of its
    /// player or by its runtime id, and without a selector the first.
    pub(crate) fn pick_client<'a>(
        clients: &'a [PlayRuntime],
        selector: Option<&str>,
    ) -> Option<&'a PlayRuntime> {
        let Some(selector) = selector.map(str::trim) else {
            return clients.first();
        };
        let number = Self::client_number(selector);
        let mut meant = clients.iter().filter(|client| match number {
            Some(number) => client.number == number,
            None => client.id == selector || client.player.eq_ignore_ascii_case(selector),
        });
        meant.next().filter(|_| meant.next().is_none())
    }

    /// Whether a client that none of `clients` is may still turn up: a session
    /// whose clients are joining has a server and none of them, or one that has
    /// not told its player.
    pub(crate) fn client_may_join(clients: &[PlayRuntime]) -> bool {
        clients.is_empty() || clients.iter().any(|client| client.player.is_empty())
    }

    /// Why no client is the one `selector` means, with the ones there are.
    pub(crate) fn no_client(&self, clients: &[PlayRuntime], selector: Option<&str>) -> String {
        let selector = selector.unwrap_or("1").trim();
        let number = Self::client_number(selector);
        let name = number.map_or_else(|| selector.to_string(), |number| format!("Player{number}"));
        let session = match clients {
            [] => self.play_runtimes(BridgeTarget::Server, None).pop(),
            [client, ..] => Some(client.clone()),
        };
        if session.is_none() {
            return crate::studio::automation::sessions::no_play(self);
        }
        let closed = session.and_then(|session| {
            let routing = self.routing.lock_recover();
            let mut joined = routing.joined.get(&session.launch)?.iter();
            joined
                .find(|player| player.eq_ignore_ascii_case(&name))
                .cloned()
        });
        let has = clients
            .iter()
            .map(|client| format!("{} (-p {})", client.player, client.number))
            .collect::<Vec<_>>()
            .join(", ");
        match (closed, clients.is_empty()) {
            (Some(player), true) => {
                format!("The window of {player} has closed, and this Play has no other client")
            }
            (Some(player), false) => {
                format!("The window of {player} has closed; this Play has {has}")
            }
            (None, true) => format!("{name} {NOT_YET}"),
            (None, false) => {
                let of_test =
                    |client: &PlayRuntime| client.player == format!("Player{}", client.number);
                let more = if clients.iter().all(of_test) {
                    "`rbx play --add-players 1` adds one more".to_string()
                } else {
                    let players = clients.len() + 1;
                    format!("`rbx play -r -p {players}` restarts it with {players}")
                };
                format!("No client of this Play is {selector}; it has {has}. {more}")
            }
        }
    }

    /// The play runtime a request's selector addresses among the runtimes
    /// the bound Edit window `owner` launched. Gate assignment runs before
    /// the request selects its context, beside requests of other Studios, so
    /// it must not read the process-wide selection those requests hold.
    pub(crate) fn play_runtime_for_request(
        &self,
        target: BridgeTarget,
        player: Option<&str>,
        owner: &str,
    ) -> Option<String> {
        let runtimes = self.play_runtimes(target, Some(owner));
        let runtime = match target {
            BridgeTarget::Client => Self::pick_client(&runtimes, player),
            _ => runtimes.first().filter(|_| runtimes.len() == 1),
        };
        runtime.map(|runtime| runtime.id.clone())
    }

    /// The connections of a channel that `wanted` names and that still stand,
    /// once what came on them is read. Lets go of those that do not.
    fn standing(
        &self,
        channel: &BridgeChannel,
        wanted: impl Fn(&str, &BridgeConnection) -> bool,
    ) -> Vec<(String, BridgeConnection)> {
        let mut connections = (channel.sockets.lock_recover().iter())
            .filter(|(key, connection)| wanted(key, connection))
            .map(|(key, connection)| (key.clone(), connection.clone()))
            .collect::<Vec<_>>();
        let streams = connections
            .iter()
            .map(|(_, connection)| &connection.shutdown);
        let mut have_input = crate::system::net::have_input(streams).into_iter();
        let mut known = HashMap::new();
        connections.retain_mut(|(key, connection)| {
            let has_input = have_input.next() != Some(false);
            let pid = connection.studio_pid;
            let stands = *(known.entry(pid)).or_insert_with(|| Self::studio_runs(pid))
                && self.runtime_is_routable(&connection.bridge_info);
            let io = Arc::clone(&connection.io);
            let mut socket = match io.try_lock() {
                Ok(socket) => socket,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return stands,
            };
            let reads = has_input || !socket.emptied;
            if !stands || reads && self.drain_socket_notifications(&mut socket) {
                drop(socket);
                Self::remove_connection(channel, key, connection);
                return false;
            }
            self.request_missing_player_identity(&mut socket);
            connection.sync_metadata(channel, key, &socket.bridge_info);
            true
        });
        connections
    }

    /// The routable Play runtimes of `target` that the Edit window `owner`, or
    /// without one the window this request selected, has connected, by number.
    /// Studio numbers the players of a local test and gives no number twice;
    /// others are numbered by name.
    pub(crate) fn play_runtimes(
        &self,
        target: BridgeTarget,
        owner: Option<&str>,
    ) -> Vec<PlayRuntime> {
        let mut found: Vec<(PlayRuntime, Option<i64>)> = Vec::new();
        for channel in &self.channels {
            let wanted = |key: &str, connection: &BridgeConnection| {
                let info = &connection.bridge_info;
                let role = normalize_bridge_role(Self::bridge_role_key_base(key));
                matches!(role, BRIDGE_ROLE_PLAY_SERVER | BRIDGE_ROLE_PLAY_CLIENT)
                    && match owner {
                        Some(owner) => {
                            Self::role_matches_target(key, target)
                                && (info.runtime_id.trim() == owner
                                    || self
                                        .play_owner_runtime(info, connection.studio_pid)
                                        .as_deref()
                                        == Some(owner))
                        }
                        None => self.socket_matches_selector(key, connection, target),
                    }
            };
            for (_, connection) in self.standing(channel, wanted) {
                let info = &connection.bridge_info;
                let runtime_id = info.runtime_id.trim();
                if runtime_id.is_empty()
                    || found.iter().any(|(runtime, _)| runtime.id == runtime_id)
                {
                    continue;
                }
                let runtime = PlayRuntime {
                    id: runtime_id.to_string(),
                    player: info.player_name.trim().to_string(),
                    number: 0,
                    launch: info.launch_nonce.clone(),
                };
                found.push((runtime, info.player_user_id));
            }
        }
        found.sort_by_cached_key(|(runtime, _)| {
            let name = runtime.player.to_ascii_lowercase();
            (name.is_empty(), name, runtime.id.clone())
        });
        for (index, (runtime, user_id)) in found.iter_mut().enumerate() {
            let given = user_id.and_then(|id| usize::try_from(-id).ok());
            runtime.number = given.filter(|number| *number > 0).unwrap_or(index + 1);
        }
        found.sort_by_key(|(runtime, _)| runtime.number);
        found.into_iter().map(|(runtime, _)| runtime).collect()
    }

    fn edit_snapshots(&self, runtime_id: Option<&str>) -> Vec<BridgeSocketSnapshot> {
        self.channels
            .iter()
            .flat_map(|channel| Self::cached_channel_snapshots(channel))
            .filter(|snapshot| {
                normalize_bridge_role(Self::bridge_role_key_base(&snapshot.role_key))
                    == BRIDGE_ROLE_EDIT
                    && runtime_id.is_none_or(|id| snapshot.bridge_info.runtime_id == id)
            })
            .collect()
    }

    /// The Edit runtime a command addresses: the pinned one, or the only
    /// connected Edit window when none is pinned.
    pub(crate) fn edit_runtime(&self, runtime_id: Option<&str>) -> Option<String> {
        let mut runtimes = self
            .edit_snapshots(runtime_id)
            .into_iter()
            .map(|snapshot| snapshot.bridge_info.runtime_id.clone())
            .collect::<Vec<_>>();
        runtimes.sort();
        runtimes.dedup();
        match runtimes.as_slice() {
            [runtime] => Some(runtime.clone()),
            _ => None,
        }
    }

    /// Whether the Edit place a command wrote to is in a Team Create session:
    /// Studio's latest report for that runtime, else what its plugin registered.
    pub(crate) fn edit_team_create(&self, runtime_id: Option<&str>) -> Option<bool> {
        let runtime = self.edit_runtime(runtime_id)?;
        if let Some(known) = self.team_create.lock_recover().get(&runtime) {
            return Some(*known);
        }
        merge_team_create(
            self.edit_snapshots(Some(&runtime))
                .iter()
                .map(|snapshot| snapshot.bridge_info.team_create),
        )
    }

    /// Takes in a publish that began at `began`, with version 0 when Roblox did
    /// not name one.
    pub(crate) fn remember_publish(
        &self,
        runtime_id: &str,
        version: u64,
        began: std::time::SystemTime,
    ) {
        self.published_versions
            .lock_recover()
            .insert(runtime_id.to_string(), (version, began));
    }

    pub(crate) fn published_at(&self, runtime_id: &str) -> Option<std::time::SystemTime> {
        let published = self.published_versions.lock_recover();
        published.get(runtime_id).map(|(_, began)| *began)
    }

    /// Takes what Studio reported of an Edit runtime into its status: its
    /// Team Create state is remembered, and its place version is the one
    /// Studio reports or a later one a publish from this daemon gave it.
    pub(crate) fn status_of_runtime(&self, runtime_id: &str, state: &Value, status: &mut Value) {
        if let Some(reported) = state.get("placeVersion").and_then(Value::as_u64) {
            let published = self.published_versions.lock_recover();
            let published = published.get(runtime_id).map_or(0, |(version, _)| *version);
            status["placeVersion"] = json!(reported.max(published));
        }
        if let Some(team_create) = state.get("teamCreate").and_then(Value::as_bool) {
            self.remember_team_create(runtime_id, team_create);
        }
    }

    pub(crate) fn first_edit_since(
        &self,
        runtime_id: &str,
        saved: Option<std::time::SystemTime>,
    ) -> bool {
        let mut edited = self.edited_since.lock_recover();
        let known = edited.get(runtime_id);
        let first = known.is_none_or(|last| saved.is_some() && *last != saved);
        if first {
            edited.insert(runtime_id.to_string(), saved);
        }
        first
    }

    pub(crate) fn remember_project(&self, runtime_id: &str, root: &Path) {
        self.projects
            .lock_recover()
            .insert(runtime_id.to_string(), root.to_path_buf());
    }

    pub(crate) fn remember_team_create(&self, runtime_id: &str, team_create: bool) {
        self.team_create
            .lock_recover()
            .insert(runtime_id.to_string(), team_create);
    }

    pub(crate) fn runtime_role(&self, runtime_id: &str) -> Option<&'static str> {
        self.find_snapshot(|snapshot| {
            (snapshot.bridge_info.runtime_id == runtime_id)
                .then(|| normalize_bridge_role(Self::bridge_role_key_base(&snapshot.role_key)))
        })
    }

    /// Runs `then` once a runtime has been gone for some seconds.
    pub(crate) fn when_gone(&self, runtime_id: String, then: impl FnOnce() + Send + 'static) {
        let (channels, alive) = (self.channels.clone(), Arc::clone(&self.alive));
        thread::spawn(move || {
            let mut gone = 0;
            while gone < 3 && alive.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_secs(1));
                let is_there = channels.iter().any(|channel| {
                    let known = channel.snapshots.lock_recover();
                    let mut known = known.values();
                    known.any(|snapshot| snapshot.bridge_info.runtime_id == runtime_id)
                });
                gone = if is_there { 0 } else { gone + 1 };
            }
            then();
        });
    }

    /// The launch of the Play that a runtime belongs to.
    fn launch_of(&self, runtime_id: &str) -> Option<String> {
        let launch = self.find_snapshot(|snapshot| {
            (snapshot.bridge_info.runtime_id == runtime_id)
                .then(|| snapshot.bridge_info.launch_nonce.clone())
        });
        launch.filter(|launch| !launch.is_empty())
    }

    fn server_chunks_before(&self, client: &str) -> Option<u64> {
        if self.server_chunks.lock_recover().is_empty() {
            return None;
        }
        let launch = self.launch_of(client)?;
        self.server_chunks.lock_recover().get(&launch).copied()
    }

    fn find_snapshot<T>(&self, find: impl Fn(&BridgeSocketSnapshot) -> Option<T>) -> Option<T> {
        (self.channels.iter())
            .find_map(|channel| channel.snapshots.lock_recover().values().find_map(&find))
    }

    /// One runtime's gate, or Ok(None) when another request keeps it past
    /// `limit` (no limit always yields the guard); a cancelled lease is an error.
    pub(crate) fn acquire_runtime_gate_within(
        &self,
        runtime_id: &str,
        operation: &'static str,
        lease: Option<&BridgeRequestLease>,
        limit: Option<Duration>,
    ) -> Result<Option<RuntimeGateGuard<'_>>> {
        self.acquire_gate(runtime_id, None, (operation, lease), limit)
    }

    /// The gate of a Play runtime. Where a chunk has run there for a while, a
    /// request that is let `beside` it takes the turn of the waits instead, and
    /// with it the runtime's second connection.
    pub(crate) fn acquire_play_gate(
        &self,
        runtime_id: &str,
        beside: bool,
        operation: &'static str,
        lease: Option<&BridgeRequestLease>,
    ) -> Result<Option<RuntimeGateGuard<'_>>> {
        let lane = beside.then(|| waits_gate(runtime_id));
        self.acquire_gate(runtime_id, lane.as_deref(), (operation, lease), None)
    }

    fn acquire_gate(
        &self,
        runtime_id: &str,
        lane: Option<&str>,
        (operation, lease): (&'static str, Option<&BridgeRequestLease>),
        limit: Option<Duration>,
    ) -> Result<Option<RuntimeGateGuard<'_>>> {
        let deadline = limit.map(|limit| Instant::now() + limit);
        let mut note = WaitNote::new();
        loop {
            if let Some(lease) = lease {
                lease.ensure_active()?;
            }
            if let Some(guard) = self.try_acquire_runtime_gate(runtime_id, operation) {
                return Ok(Some(guard));
            }
            if let Some(lane) = lane
                && (self.runtime_gate_holder(runtime_id))
                    .is_some_and(|(holder, age)| holder == "luau" && age >= RUNS_LONG)
                && let Some(guard) = self.try_acquire_runtime_gate(lane, operation)
            {
                return Ok(Some(guard));
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(None);
            }
            note.tell(|| self.busy_text(runtime_id, None));
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn try_acquire_runtime_gate(
        &self,
        runtime_id: &str,
        operation: &'static str,
    ) -> Option<RuntimeGateGuard<'_>> {
        if self
            .runtime_claims
            .lock_recover()
            .get(runtime_id)
            .is_some_and(|claimant| *claimant != thread::current().id())
        {
            return None;
        }
        let mut busy = self.runtime_gates.lock_recover();
        if busy.contains_key(runtime_id) {
            return None;
        }
        busy.insert(
            runtime_id.to_string(),
            GateHolder {
                operation,
                since: Instant::now(),
            },
        );
        Some(RuntimeGateGuard {
            bridge: self,
            runtime_id: runtime_id.to_string(),
        })
    }

    /// The operation holding `runtime_id`'s gate and how long it has held it.
    pub(crate) fn runtime_gate_holder(&self, runtime_id: &str) -> Option<(&'static str, Duration)> {
        self.runtime_gates
            .lock_recover()
            .get(runtime_id)
            .map(|holder| (holder.operation, holder.since.elapsed()))
    }

    /// Whether a command or Live Sync works with any Studio or project.
    pub(crate) fn works(&self) -> bool {
        !self.runtime_gates.lock_recover().is_empty()
    }

    /// The command that keeps a runtime busy and for how long, for a reply.
    pub(crate) fn busy_with(&self, runtime_id: &str) -> Option<String> {
        let (operation, age) = self.runtime_gate_holder(runtime_id)?;
        let command = crate::cli::command_of(operation);
        Some(format!("`{command}` has run for {} s", age.as_secs()))
    }

    fn busy_text(&self, runtime_id: &str, project: Option<&str>) -> String {
        if let Some(busy) = self.busy_with(runtime_id) {
            return format!("Waiting for Studio, where {busy}");
        }
        match project.and_then(|project| self.busy_with(project)) {
            Some(busy) => format!("Waiting for this project, where {busy}"),
            None => "Waiting for another request to Studio to end".to_string(),
        }
    }

    /// Asks an Edit window for a sign of life. One that serves a request may
    /// be too busy to give any.
    pub(crate) fn check_answers(&self, runtime_id: &str) -> Result<()> {
        if self.runtime_gate_holder(runtime_id).is_some() {
            return Ok(());
        }
        self.sign_of_life(BridgeTarget::Edit, runtime_id)
    }

    fn sign_of_life(&self, target: BridgeTarget, runtime_id: &str) -> Result<()> {
        let state = self.call_for_runtime_with_timeout(
            "getStudioState",
            json!({}),
            target,
            runtime_id,
            Some(BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT),
        );
        match state {
            Err(error) if is_response_timeout(&error) => Err(error),
            _ => Ok(()),
        }
    }

    /// For how long a runtime has left every request unanswered.
    pub(crate) fn silent_for(&self, runtime_id: &str) -> Duration {
        let silent = self.silent_since.lock_recover();
        silent
            .get(runtime_id)
            .map_or(Duration::ZERO, Instant::elapsed)
    }

    /// Keeps since when a runtime answers nothing, and says that of a request
    /// it left unanswered.
    fn note_answer<T>(
        &self,
        socket: &BridgeSocket,
        asked: Instant,
        result: Result<T>,
    ) -> Result<T> {
        let runtime_id = &socket.bridge_info.runtime_id;
        match result {
            Err(error) if is_response_timeout(&error) => {
                let mut silent = self.silent_since.lock_recover();
                let since = *silent.entry(runtime_id.clone()).or_insert(asked);
                drop(silent);
                let text = silent_text(&socket.role, socket.studio_pid, since.elapsed());
                Err(BridgeResponseTimeout(text).into())
            }
            Err(error) if !error.is::<BridgeApplicationError>() => Err(error),
            answered => {
                self.silent_since.lock_recover().remove(runtime_id);
                answered
            }
        }
    }

    /// Every held gate of a runtime, longest held first.
    pub(crate) fn runtime_gate_holders(&self) -> Vec<(String, &'static str, Duration)> {
        let mut holders = self
            .runtime_gates
            .lock_recover()
            .iter()
            .filter(|(gate, _)| !gate.starts_with(&project_gate("")))
            .map(|(runtime_id, holder)| {
                (runtime_id.clone(), holder.operation, holder.since.elapsed())
            })
            .collect::<Vec<_>>();
        holders.sort_by_key(|holder| std::cmp::Reverse(holder.2));
        holders
    }

    /// Both gates of an Edit request: its Edit runtime's own, then that of the
    /// project at `root`, in that order everywhere. While the project is busy
    /// the runtime's gate is handed back between tries, so a request queued
    /// behind another Studio of the project holds nothing: its own Studio's
    /// brief requests keep running.
    ///
    /// Those brief requests cannot keep it out for good. Once the request
    /// finds the project free while its own runtime's gate is taken, it claims
    /// the runtime: the request that holds the gate finishes, no later one
    /// starts, and the request takes both gates the next time the project is
    /// free.
    fn acquire_edit_gates(
        &self,
        runtime_id: &str,
        root: &str,
        operation: &'static str,
        lease: Option<&BridgeRequestLease>,
    ) -> Result<EditGateGuard<'_>> {
        let project = project_gate(root);
        let mut claim = None;
        let mut note = WaitNote::new();
        loop {
            if let Some(lease) = lease {
                lease.ensure_active()?;
            }
            if let Some(gates) = self.try_acquire_edit_gate(Some(runtime_id), root, operation) {
                return Ok(gates);
            }
            if claim.is_none() && self.runtime_gate_holder(&project).is_none() {
                claim = self.claim_runtime(runtime_id);
            }
            note.tell(|| self.busy_text(runtime_id, Some(&project)));
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Claims `runtime_id`'s gate for the calling thread, or None while
    /// another thread's claim stands.
    fn claim_runtime(&self, runtime_id: &str) -> Option<RuntimeClaim<'_>> {
        let mut claims = self.runtime_claims.lock_recover();
        if claims.contains_key(runtime_id) {
            return None;
        }
        claims.insert(runtime_id.to_string(), thread::current().id());
        Some(RuntimeClaim {
            bridge: self,
            runtime_id: runtime_id.to_string(),
        })
    }

    /// The Edit gate of a request that works on the files of the project at
    /// `root`, which is the gate of the project alone for one bound to no Edit
    /// runtime. A cancelled lease is an error.
    pub(crate) fn acquire_edit_gate_for_lease(
        &self,
        runtime_id: Option<&str>,
        root: &str,
        operation: &'static str,
        lease: Option<&BridgeRequestLease>,
    ) -> Result<EditGateGuard<'_>> {
        if let Some(runtime_id) = runtime_id {
            return self.acquire_edit_gates(runtime_id, root, operation, lease);
        }
        let project =
            self.acquire_runtime_gate_within(&project_gate(root), operation, lease, None)?;
        Ok(EditGateGuard {
            _project: project.expect("a gate wait without a limit yields the gate"),
            _runtime: None,
        })
    }

    pub(crate) fn acquire_edit_gate(
        &self,
        runtime_id: Option<&str>,
        root: &str,
        operation: &'static str,
    ) -> EditGateGuard<'_> {
        self.acquire_edit_gate_for_lease(runtime_id, root, operation, None)
            .expect("a gate wait without a lease is never cancelled")
    }

    /// The Edit gate when both of its gates are free now, else None with
    /// neither held.
    pub(crate) fn try_acquire_edit_gate(
        &self,
        runtime_id: Option<&str>,
        root: &str,
        operation: &'static str,
    ) -> Option<EditGateGuard<'_>> {
        let runtime = match runtime_id {
            Some(runtime_id) => Some(self.try_acquire_runtime_gate(runtime_id, operation)?),
            None => None,
        };
        Some(EditGateGuard {
            _project: self.try_acquire_runtime_gate(&project_gate(root), operation)?,
            _runtime: runtime,
        })
    }

    pub(crate) fn activate_request_lease(
        &self,
        lease: Arc<BridgeRequestLease>,
    ) -> Result<BridgeRequestLeaseGuard<'_>> {
        lease.arm()?;
        let thread_id = thread::current().id();
        let mut active = self.active_request_leases.lock_recover();
        if active.contains_key(&thread_id) {
            lease.disarm();
            bail!("Another Renium request lease is already active");
        }
        active.insert(thread_id, Arc::clone(&lease));
        Ok(BridgeRequestLeaseGuard {
            bridge: self,
            lease,
            thread_id,
            owns_activation: true,
        })
    }

    /// Scoped transfer workers share cancellation and ownership with their caller;
    /// they must not arm or disarm the parent request's lease.
    pub(crate) fn inherit_request_lease(
        &self,
        lease: Option<Arc<BridgeRequestLease>>,
    ) -> Result<Option<BridgeRequestLeaseGuard<'_>>> {
        let Some(lease) = lease else {
            return Ok(None);
        };
        lease.ensure_active()?;
        let thread_id = thread::current().id();
        let mut active = self.active_request_leases.lock_recover();
        if active.contains_key(&thread_id) {
            bail!("Another Renium request lease is already active");
        }
        active.insert(thread_id, Arc::clone(&lease));
        Ok(Some(BridgeRequestLeaseGuard {
            bridge: self,
            lease,
            thread_id,
            owns_activation: false,
        }))
    }

    pub(crate) fn active_request_lease(&self) -> Option<Arc<BridgeRequestLease>> {
        self.active_request_leases
            .lock_recover()
            .get(&thread::current().id())
            .cloned()
    }

    /// Continue committed work on this thread independently of the client.
    /// The gate and runtime selection stay held; cancellation either wins
    /// before the handoff or can no longer cancel the finished client lease.
    pub(crate) fn continue_request_lease(&self) -> Result<()> {
        let thread_id = thread::current().id();
        let mut active = self.active_request_leases.lock_recover();
        let previous = active
            .get(&thread_id)
            .context("No request lease to continue")?;
        let mut lease = BridgeRequestLease::new(format!("{}-settle", previous.id));
        lease.continuation = true;
        let lease = Arc::new(lease);
        lease.arm()?;
        anyhow::ensure!(
            previous.leave_active(REQUEST_LEASE_FINISHED),
            "Client disconnected before the import settlement handoff"
        );
        active.insert(thread_id, Arc::clone(&lease));
        // The original activation guard owns this slot until the entire
        // request (including Live Sync acknowledgment) has finished.
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn listen_with_initial_wait(
        host: &str,
        ports: &[u16],
        wait_seconds: f64,
        wait_for_initial_channels: bool,
    ) -> Result<(Self, BridgeListenMetrics)> {
        Self::listen_configured(host, ports, wait_seconds, wait_for_initial_channels, false)
    }

    pub(crate) fn listen_daemon(
        host: &str,
        ports: &[u16],
        wait_seconds: f64,
    ) -> Result<(Self, BridgeListenMetrics)> {
        let _ = DAEMON_BRIDGE_PORTS.set(ports.to_vec());
        Self::listen_configured(host, ports, wait_seconds, false, true)
    }

    fn listen_configured(
        host: &str,
        ports: &[u16],
        wait_seconds: f64,
        wait_for_initial_channels: bool,
        check_updates_on_connect: bool,
    ) -> Result<(Self, BridgeListenMetrics)> {
        let bind_host = normalize_loopback_host(host)?;
        let bind_started = Instant::now();
        let alive = Arc::new(AtomicBool::new(true));
        let next_id = Arc::new(std::sync::atomic::AtomicU64::new(21335));
        // Device simulation is only reconciled once a command has asked for a
        // device state in this daemon; touching the simulator service on a
        // Studio nobody configured is both unnecessary and, on some builds,
        // fatal for Studio.
        let kept_devices = Arc::new(Mutex::new(HashMap::new()));
        let device_reconciled_runtimes = Arc::new(Mutex::new(HashSet::new()));
        let performance_manager =
            check_updates_on_connect.then(crate::studio::performance::Manager::load);
        let all_channels = Arc::new(Mutex::new(Vec::with_capacity(ports.len())));
        if check_updates_on_connect {
            let _ = DAEMON_CHANNELS.set(Arc::downgrade(&all_channels));
        }
        let verified_full_pushes = Default::default();
        let update_checked_runtimes = Arc::new(Mutex::new(HashSet::new()));
        let mut channels: Vec<Arc<BridgeChannel>> = Vec::with_capacity(ports.len());
        let request_session_id = format!(
            "{:x}-{:x}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        );
        let accept_state = BridgeAcceptState {
            alive: Arc::clone(&alive),
            request_session_id,
            next_id: Arc::clone(&next_id),
            routing: Arc::new(Mutex::new(RuntimeRouting::default())),
            kept_devices: Arc::clone(&kept_devices),
            device_reconciled_runtimes: Arc::clone(&device_reconciled_runtimes),
            all_channels: Arc::clone(&all_channels),
            expected_channels: ports.len(),
            reconcile_device_on_connect: check_updates_on_connect,
            performance_manager: performance_manager.clone(),
            update_checked_runtimes,
            check_updates_on_connect,
            launched: Default::default(),
            native_preparation: Some(Arc::new(NativeConnectionPreparation {
                patch_notices: Box::new(
                    crate::studio::native::serializer::suppress_package_notices,
                ),
                keep_selection: Box::new(|pid| {
                    // Without a window nobody has selected anything.
                    if crate::studio::headless::of(pid).is_some_and(|it| it.is_windowless()) {
                        return Ok(());
                    }
                    crate::studio::native::serializer::keep_selection_across_undo(pid)
                }),
                skip_waits: crate::studio::native::serializer::skip_waits,
                pending: Default::default(),
                prepare: Box::new(|pid, place_name| {
                    crate::studio::automation::saves::adopt(pid)?;
                    let title = crate::studio::native::serializer::target_name(pid, place_name)?;
                    crate::studio::native::serializer::prepare_context(pid, &title)
                }),
            })),
        };

        // Every port is bound before any accept loop starts: a loop blocks in
        // accept until a server is dropped, and a failed bind returns no server.
        let mut listening = Vec::new();
        let mut listeners = Vec::with_capacity(ports.len());
        for port in ports {
            let listener = launch_forward::bind_bridge_port(&bind_host, *port)
                .map_err(|error| crate::daemon::port_error(*port, error))?;
            listening.push(listener.local_addr().with_context(|| {
                format!("Failed to read the bridge listener address on {bind_host}:{port}")
            })?);
            listeners.push(listener);
        }
        for (port, listener) in ports.iter().zip(listeners) {
            crate::app::output::log_global(
                4,
                format_args!("[renium] bridge listening on {bind_host}:{port}"),
            );

            let channel = Arc::new(BridgeChannel {
                port: *port,
                sockets: Mutex::new(HashMap::new()),
                snapshots: Mutex::new(HashMap::new()),
            });
            all_channels.lock_recover().push(Arc::clone(&channel));
            Self::spawn_accept_loop(
                bind_host.clone(),
                *port,
                listener,
                Arc::clone(&channel),
                accept_state.clone(),
            );
            channels.push(channel);
        }

        Self::spawn_focus_watcher(
            channels.clone(),
            Arc::clone(&alive),
            Arc::clone(&verified_full_pushes),
        );

        let bind_ms = elapsed_ms(bind_started);
        let wait_started = Instant::now();
        let server = Self {
            channels,
            listening,
            alive,
            next_id,
            preferred_index: std::sync::atomic::AtomicUsize::new(0),
            runtime_gates: Mutex::new(HashMap::new()),
            runtime_claims: Mutex::new(HashMap::new()),
            active_request_leases: Mutex::new(HashMap::new()),
            runtime_pins: Mutex::new(HashMap::new()),
            verified_full_pushes,
            live_attribute_relays: Mutex::new(HashMap::new()),
            routing: Arc::clone(&accept_state.routing),
            kept_devices,
            device_reconciled_runtimes,
            performance_manager,
            team_create: Mutex::new(HashMap::new()),
            projects: Mutex::new(HashMap::new()),
            published_versions: Mutex::new(HashMap::new()),
            server_chunks: Mutex::default(),
            silent_since: Mutex::new(HashMap::new()),
            edited_since: Mutex::new(HashMap::new()),
            captured_identities: Default::default(),
        };

        let required_channels = server.channels.len();
        if required_channels == 0 {
            bail!("No bridge ports configured");
        }

        if wait_for_initial_channels {
            let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.max(1.0));
            let mut last_ready_channels = 0usize;
            while Instant::now() < deadline {
                let ready_channels = server.max_runtime_channel_coverage(BridgeTarget::Main);
                if ready_channels != last_ready_channels {
                    last_ready_channels = ready_channels;
                    crate::app::output::log_global(
                        4,
                        format_args!(
                            "[renium] bridge ready channels: {ready_channels}/{required_channels}"
                        ),
                    );
                }
                if ready_channels >= required_channels {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }

            let ready_channels = server.max_runtime_channel_coverage(BridgeTarget::Main);
            if ready_channels < required_channels {
                let missing_ports = server.missing_ports_for_target(BridgeTarget::Main);
                bail!(
                    "Only {}/{} plugin bridge channels connected within {:.1}s; all {} are required for stable full-speed export. Missing ports: {:?}",
                    ready_channels,
                    required_channels,
                    wait_seconds.max(1.0),
                    required_channels,
                    missing_ports
                );
            }

            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] bridge all channels ready: {ready_channels}/{required_channels}"
                ),
            );
        } else {
            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] bridge serving on {required_channels} port(s); waiting for plugin clients on demand"
                ),
            );
        }
        Ok((
            server,
            BridgeListenMetrics {
                bind_ms,
                wait_for_channels_ms: elapsed_ms(wait_started),
            },
        ))
    }

    /// Accepts plugin connections on a blocking listener while `alive` is set.
    /// Dropping the server clears `alive` and connects once to wake the
    /// accept; a loop that connection does not reach ends with the process.
    fn spawn_accept_loop(
        bind_host: String,
        port: u16,
        listener: TcpListener,
        channel: Arc<BridgeChannel>,
        state: BridgeAcceptState,
    ) {
        thread::spawn(move || {
            let pending = Arc::new(AtomicUsize::new(0));
            while state.alive.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, addr)) => {
                        if !state.alive.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(permit) = HandshakePermit::acquire(&pending) else {
                            continue;
                        };
                        let peer = addr.to_string();
                        let state = state.clone();
                        let bind_host = bind_host.clone();
                        let channel = Arc::clone(&channel);
                        thread::spawn(move || {
                            let _permit = permit;
                            let BridgeAcceptState {
                                alive,
                                request_session_id,
                                next_id,
                                routing,
                                kept_devices,
                                device_reconciled_runtimes,
                                all_channels,
                                expected_channels,
                                reconcile_device_on_connect,
                                performance_manager,
                                update_checked_runtimes,
                                check_updates_on_connect,
                                native_preparation,
                                launched,
                            } = state;
                            if let Some(studios) = launched.hear(&stream, port) {
                                Self::let_go(&all_channels, &studios);
                                return;
                            }
                            match Self::accept_ready_socket(
                                &bind_host,
                                port,
                                stream,
                                peer.clone(),
                                &request_session_id,
                            ) {
                                Ok(mut socket) => {
                                    let pid = socket.studio_pid;
                                    if let Some(ports) =
                                        pid.and_then(|pid| launched.awaited_on(pid))
                                    {
                                        launch_forward::send_on(&mut socket, &ports);
                                        return;
                                    }
                                    let tests = !socket.bridge_info.launch_nonce.is_empty();
                                    if let Some(edit) =
                                        Self::launching_window(&socket, &all_channels)
                                    {
                                        (routing.lock_recover())
                                            .name_launch(&mut socket.bridge_info, &edit);
                                    }
                                    if !alive.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    let device_runtime = (reconcile_device_on_connect
                                        && socket.role == BRIDGE_ROLE_EDIT)
                                        .then(|| socket.bridge_info.runtime_id.clone());
                                    let update_target = (check_updates_on_connect
                                        && socket.role == BRIDGE_ROLE_EDIT)
                                        .then(|| socket.bridge_info.runtime_id.clone());
                                    // Patch before exposing the Edit connection to commands.
                                    // The flag stays enabled through deferred engine work and
                                    // reconnects, including operations outside editor sync.
                                    // macOS needs the helper that only a Renium launch loads.
                                    // Without the patch, package pushes fall back to the dialog
                                    // watcher on both platforms; a Studio build the scan does not
                                    // recognise must not keep Studio from connecting.
                                    if socket.role == BRIDGE_ROLE_EDIT
                                        && let Some(preparation) = native_preparation.as_ref()
                                    {
                                        #[cfg(target_os = "macos")]
                                        let patch = socket.studio_pid
                                            .context("Could not identify Studio for its package notice patch")
                                            .and_then(|pid| (preparation.patch_notices)(pid));
                                        #[cfg(target_os = "macos")]
                                        if let Err(error) = patch {
                                            crate::app::output::log_global(
                                                4,
                                                format_args!(
                                                    "[renium] Studio package notice patch failed: {error:#}"
                                                ),
                                            );
                                        }
                                        // Undo keeps the user's selection; a failure only
                                        // leaves Studio's own behaviour in place.
                                        if let Some(pid) = socket.studio_pid
                                            && let Err(error) = (preparation.keep_selection)(pid)
                                        {
                                            crate::app::output::log_global(
                                                4,
                                                format_args!(
                                                    "[renium] Studio undo selection patch failed: {error:#}"
                                                ),
                                            );
                                        }
                                    }
                                    let mut guard = channel.sockets.lock_recover();
                                    {
                                        let mut routing = routing.lock_recover();
                                        if !routing.allows(&socket.bridge_info) {
                                            return;
                                        }
                                        routing.note_player(&socket.bridge_info);
                                        if let Some(pid) = socket.studio_pid {
                                            let runtime = socket.bridge_info.runtime_id.clone();
                                            routing.studios.insert(runtime, pid);
                                        }
                                        if socket.role == BRIDGE_ROLE_EDIT {
                                            routing.observe_launch(
                                                &socket.bridge_info.runtime_id,
                                                0,
                                                &socket.bridge_info.launch_nonce,
                                            );
                                        }
                                    }
                                    let role = socket.role.clone();
                                    guard.retain(|_, previous| {
                                        let replaced = previous.bridge_info.runtime_id
                                            == socket.bridge_info.runtime_id
                                            && previous.role == role;
                                        if replaced {
                                            previous.close();
                                        }
                                        !replaced
                                    });
                                    let socket_key =
                                        Self::bridge_socket_key(&guard, &role, &socket.peer);
                                    if socket_key == role {
                                        crate::app::output::log_global(
                                            4,
                                            format_args!(
                                                "[renium] bridge channel ready on {}:{} role={} from {} build={}",
                                                bind_host,
                                                port,
                                                socket.role,
                                                socket.peer,
                                                socket.bridge_info.bridge_build_unix
                                            ),
                                        );
                                    }
                                    let connection = BridgeConnection::new(socket);
                                    // Register before acknowledging, but don't send under the registry lock.
                                    let mut socket = connection.io.lock_recover();
                                    guard.insert(socket_key.clone(), connection.clone());
                                    Self::refresh_channel_snapshots(&channel, &guard);
                                    drop(guard);
                                    if socket.bridge_info.registration_ack {
                                        let ack = json!({
                                            "id": 0, "method": "bridgeRegistered", "params": {},
                                            "session_id": request_session_id,
                                        });
                                        if socket
                                            .socket
                                            .send(Message::Text(ack.to_string().into()))
                                            .is_err()
                                        {
                                            Self::remove_connection(
                                                &channel,
                                                &socket_key,
                                                &connection,
                                            );
                                            return;
                                        }
                                    }
                                    drop(socket);
                                    if let Some(pid) = connection.studio_pid {
                                        crate::daemon::shortage::connects(pid);
                                    }
                                    if role == BRIDGE_ROLE_EDIT
                                        && let Some(pid) = connection.studio_pid
                                    {
                                        Self::reconnect_early_tests(pid, &all_channels);
                                    }
                                    #[cfg(not(target_os = "linux"))]
                                    if let Some(pid) = connection.studio_pid {
                                        crate::studio::hang_box::close_after(pid);
                                    }
                                    // Registration is visible and acknowledged; warm the exact
                                    // connection before housekeeping, without holding bridge locks.
                                    if let Some(preparation) = native_preparation {
                                        preparation.run(&connection, tests, &alive);
                                    }
                                    if role == BRIDGE_ROLE_EDIT
                                        && let (Some(manager), Some(pid)) =
                                            (&performance_manager, connection.studio_pid)
                                    {
                                        let manager = Arc::clone(manager);
                                        thread::spawn(move || {
                                            if let Err(error) = manager.enroll(pid) {
                                                eprintln!(
                                                    "[renium] performance profile could not enroll Studio {pid}: {error:#}"
                                                );
                                            }
                                        });
                                    }
                                    if role == BRIDGE_ROLE_EDIT
                                        && let Some(pid) = connection.studio_pid
                                        && input_inject::is_started_here(pid)
                                    {
                                        input_inject::answer_start_of(pid);
                                    }
                                    if let Some(runtime_id) = device_runtime {
                                        let channels = all_channels.lock_recover().clone();
                                        let ready = channels
                                            .iter()
                                            .filter(|channel| {
                                                channel.sockets.lock_recover().values().any(
                                                    |socket| {
                                                        socket.role == BRIDGE_ROLE_EDIT
                                                            && socket.bridge_info.runtime_id
                                                                == runtime_id
                                                    },
                                                )
                                            })
                                            .count();
                                        if ready >= expected_channels
                                            && let Some((request, due)) = Self::take_over_device(
                                                &kept_devices,
                                                &channels,
                                                &connection,
                                                &device_reconciled_runtimes,
                                            )
                                        {
                                            Self::apply_desired_device_state(
                                                runtime_id,
                                                Arc::clone(&channel),
                                                Arc::clone(&next_id),
                                                request,
                                                due,
                                                Arc::clone(&device_reconciled_runtimes),
                                            );
                                        }
                                    }
                                    if let Some(runtime_id) = update_target {
                                        Self::check_for_update(
                                            runtime_id,
                                            Arc::clone(&channel),
                                            Arc::clone(&next_id),
                                            Arc::clone(&update_checked_runtimes),
                                        );
                                    }
                                }
                                Err(err) => {
                                    println!(
                                        "[renium] warning: bridge channel handshake failed on {bind_host}:{port} from {peer}: {err:#}"
                                    );
                                }
                            }
                        });
                    }
                    Err(err) => {
                        if state.alive.load(Ordering::Relaxed) {
                            println!(
                                "[renium] warning: listener accept failed on {bind_host}:{port}: {err}"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
            }
        });
    }

    fn apply_desired_device_state(
        runtime_id: String,
        channel: Arc<BridgeChannel>,
        next_id: Arc<std::sync::atomic::AtomicU64>,
        request: Value,
        due: Arc<Mutex<bool>>,
        device_reconciled_runtimes: Arc<Mutex<HashSet<String>>>,
    ) {
        thread::spawn(move || {
            let call_device = |request: &Value| -> Result<(Value, String)> {
                let sockets = channel.sockets.lock_recover();
                let socket = sockets
                    .values()
                    .find(|socket| {
                        socket.role == BRIDGE_ROLE_EDIT
                            && socket.bridge_info.runtime_id == runtime_id
                    })
                    .cloned()
                    .context("Studio disconnected before device state could be restored")?;
                drop(sockets);
                let mut socket = socket.io.lock_recover();
                let peer = socket.peer.clone();
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let result = Self::call_on_socket_with_timeout(
                    &mut socket,
                    id,
                    "deviceSimulator",
                    request,
                    None,
                    None,
                )?;
                if result.get("ok").and_then(Value::as_bool) == Some(false) {
                    bail!(
                        "{}",
                        result
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("Studio rejected the request")
                    );
                }
                Ok((result, peer))
            };
            let applied = (|| -> Result<(String, bool)> {
                let (status, peer) = call_device(&json!({
                    "action": "capture-status",
                    "includeSettle": true,
                }))?;
                let windowless = Self::studio_pid_for_peer(&peer, channel.port)
                    .is_ok_and(|pid| crate::studio::headless::of(pid).is_some());
                if let Some(settle_seconds) = status.get("settleSeconds").and_then(Value::as_f64)
                    && settle_seconds.is_finite()
                    && settle_seconds > 0.0
                    && !windowless
                {
                    thread::sleep(Duration::from_secs_f64(settle_seconds));
                }
                let mut due = due.lock_recover();
                if !std::mem::take(&mut *due) {
                    return Ok((peer, false));
                }

                let apply = |request: &Value| -> Result<String> {
                    call_device(request).map(|(_, peer)| peer)
                };
                if request.get("action").and_then(Value::as_str) == Some("set") {
                    apply(&json!({ "action": "stop" }))?;
                }
                let should_close_toolbar =
                    request.get("action").and_then(Value::as_str) == Some("stop");
                apply(&request).map(|peer| (peer, should_close_toolbar))
            })();
            let applied = applied.and_then(|(peer, should_close_toolbar)| {
                if !should_close_toolbar {
                    return Ok(());
                }
                (|| -> Result<()> {
                    let pid = Self::studio_pid_for_peer(&peer, channel.port)?;
                    let status = |closed: bool| {
                        call_device(&json!({ "action": "capture-status", "closed": closed }))
                    };
                    if status(false)?.0["keepsBar"] != true
                        && input_inject::close_device_emulator_toolbar_when_visible(pid)?
                    {
                        status(true)?;
                    }
                    Ok(())
                })()
            });
            if let Err(error) = &applied {
                eprintln!("[renium] failed to restore device simulator state: {error:#}");
            }
            if applied.is_err() {
                device_reconciled_runtimes
                    .lock_recover()
                    .remove(&runtime_id);
            }
        });
    }

    /// Has a Studio that opens the place of `edit` again go on with `device`.
    pub(crate) fn keep_device(&self, edit: &str, device: Value) -> Result<()> {
        let info = self.cached_bridge_info_for_runtime(BridgeTarget::Edit, edit)?;
        let pid = self.studio_pid_for_runtime(BridgeTarget::Edit, edit).ok();
        if let Some(place) = info.place_key(pid) {
            let edit = edit.to_string();
            let due = Arc::default();
            let mut devices = self.kept_devices.lock_recover();
            devices.insert(place, KeptDevice { edit, device, due });
        }
        Ok(())
    }

    /// Gives up putting the kept device back in the Studio of `edit`, also
    /// before that has begun, for a command that says which one it simulates.
    pub(crate) fn choose_device(&self, edit: &str) {
        self.device_reconciled_runtimes
            .lock_recover()
            .insert(edit.to_string());
        let devices = self.kept_devices.lock_recover();
        let kept = devices.values().find(|kept| kept.edit == edit);
        let due = kept.map(|kept| Arc::clone(&kept.due));
        drop(devices);
        if let Some(due) = due {
            *due.lock_recover() = false;
        }
    }

    /// The device kept for the place of a new Edit connection, once for each
    /// runtime, unless the Studio that has it is still open.
    fn take_over_device(
        devices: &KeptDevices,
        channels: &[Arc<BridgeChannel>],
        connection: &BridgeConnection,
        reconciled: &Mutex<HashSet<String>>,
    ) -> Option<(Value, Arc<Mutex<bool>>)> {
        if devices.lock_recover().is_empty() {
            return None;
        }
        let info = &connection.bridge_info;
        let place = info.place_key(connection.studio_pid)?;
        let mut devices = devices.lock_recover();
        let kept = devices.get_mut(&place)?;
        let open = |channel: &Arc<BridgeChannel>| {
            let connections = channel.sockets.lock_recover().clone();
            (connections.values()).any(|other| {
                other.bridge_info.runtime_id == kept.edit
                    && kept.edit != info.runtime_id
                    && other.is_open()
            })
        };
        if channels.iter().any(open) {
            return None;
        }
        kept.edit.clone_from(&info.runtime_id);
        let mut reconciled = reconciled.lock_recover();
        if !reconciled.insert(info.runtime_id.clone()) {
            return None;
        }
        // A choice that comes now waits for `reconciled` and takes this back.
        *kept.due.lock_recover() = true;
        Some((kept.device.clone(), Arc::clone(&kept.due)))
    }

    pub(crate) fn performance_profile_command(&self, parameters: &Value) -> Result<Value> {
        let manager = self
            .performance_manager
            .as_ref()
            .context("Performance profiles require the shared Renium daemon")?;
        let mut pids = Vec::new();
        if matches!(
            parameters.get("action").and_then(Value::as_str),
            Some("use" | "advanced")
        ) {
            let mut found = HashSet::new();
            for channel in &self.channels {
                for snapshot in Self::cached_channel_snapshots(channel) {
                    if Self::role_matches_target(&snapshot.role_key, BridgeTarget::Main)
                        && let Ok(pid) = Self::studio_pid_for_peer(&snapshot.peer, snapshot.port)
                    {
                        found.insert(pid);
                    }
                }
            }
            pids.extend(found);
        }
        manager.command_with_enrollments(parameters, &pids)
    }

    fn check_for_update(
        runtime_id: String,
        channel: Arc<BridgeChannel>,
        next_id: Arc<std::sync::atomic::AtomicU64>,
        checked_runtimes: Arc<Mutex<HashSet<String>>>,
    ) {
        {
            let mut checked = checked_runtimes.lock_recover();
            if !checked.insert(runtime_id.clone()) {
                return;
            }
        }

        thread::spawn(move || {
            let version = match update::latest_release_version() {
                Ok(version) => version,
                Err(error) => {
                    checked_runtimes.lock_recover().remove(&runtime_id);
                    eprintln!("[renium] update check failed: {error:#}");
                    return;
                }
            };
            let sockets = channel.sockets.lock_recover();
            let Some(socket) = sockets
                .values()
                .find(|socket| {
                    socket.role == BRIDGE_ROLE_EDIT && socket.bridge_info.runtime_id == runtime_id
                })
                .cloned()
            else {
                checked_runtimes.lock_recover().remove(&runtime_id);
                return;
            };
            drop(sockets);
            let mut socket = socket.io.lock_recover();
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            if let Err(error) = Self::call_on_socket_with_timeout(
                &mut socket,
                id,
                "setUpdateStatus",
                &json!({ "latestVersion": version }),
                None,
                None,
            ) {
                checked_runtimes.lock_recover().remove(&runtime_id);
                eprintln!("[renium] failed to send update status to Studio: {error:#}");
            }
        });
    }

    pub(crate) fn spawn_focus_watcher(
        channels: Vec<Arc<BridgeChannel>>,
        alive: Arc<AtomicBool>,
        verified: crate::automation::reconcile::VerifiedFullPushCache,
    ) {
        thread::spawn(move || {
            #[cfg(not(target_os = "linux"))]
            let mut last_pid: u32 = 0;
            while alive.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(300));

                if !verified.lock_recover().is_empty() {
                    // Reuse lifecycle polling; don't retain a closed DataModel
                    // or its native subscription until another push arrives.
                    let signatures = Self::connection_signatures(&channels, |_| true);
                    let evicted = {
                        let mut entries = verified.lock_recover();
                        let keys = entries
                            .iter()
                            .filter(|(runtime, entry)| {
                                entry.expired()
                                    || signatures.get(runtime.as_str()) != Some(&entry.connections)
                            })
                            .map(|(runtime, _)| runtime.clone())
                            .collect::<Vec<_>>();
                        keys.into_iter()
                            .filter_map(|key| entries.remove(&key))
                            .collect::<Vec<_>>()
                    };
                    if !evicted.is_empty() {
                        drop(evicted);
                        crate::daemon::memory::after_background_work();
                    }
                }

                #[cfg(not(target_os = "linux"))]
                Self::note_focus(&channels, &mut last_pid);
            }
        });
    }

    #[cfg(not(target_os = "linux"))]
    fn note_focus(channels: &[Arc<BridgeChannel>], last_pid: &mut u32) {
        #[cfg(windows)]
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };

        let multiple_plugins = channels.iter().any(|channel| {
            let guard = channel.sockets.lock_recover();
            guard.len() > 1
        });
        if !multiple_plugins {
            *last_pid = 0;
            return;
        }

        #[cfg(windows)]
        let pid = {
            let mut pid: u32 = 0;
            unsafe {
                let hwnd = GetForegroundWindow();
                if hwnd.is_null() {
                    return;
                }
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            pid
        };
        #[cfg(target_os = "macos")]
        let pid = match input_inject::frontmost_studio_pid() {
            Some(pid) => pid,
            None => {
                *last_pid = 0;
                return;
            }
        };
        if pid == 0 || pid == *last_pid {
            return;
        }
        *last_pid = pid;

        #[cfg(windows)]
        let studios = super::headless::shown_in(pid);
        #[cfg(target_os = "macos")]
        let studios = [pid];
        let owned_ports = studios
            .into_iter()
            .flat_map(local_tcp_ports_owned_by_pid)
            .collect::<Vec<_>>();
        if owned_ports.is_empty() {
            return;
        }

        let now = Instant::now();
        for channel in channels {
            let mut guard = channel.sockets.lock_recover();
            for socket in guard.values_mut() {
                let peer_port = socket
                    .peer
                    .rsplit_once(':')
                    .and_then(|(_, port)| port.parse::<u16>().ok());
                if let Some(peer_port) = peer_port
                    && owned_ports.contains(&peer_port)
                {
                    socket.last_focused_at = now;
                }
            }
        }
    }

    #[allow(clippy::result_large_err)]
    pub(crate) fn accept_ready_socket(
        bind_host: &str,
        port: u16,
        stream: TcpStream,
        peer: String,
        request_session_id: &str,
    ) -> Result<BridgeSocket> {
        let accepted_at = Instant::now();
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let stream = SharedTcpStream::from(stream);
        stream.set_read_timeout(Some(Duration::from_secs(5)));

        let socket_config = WebSocketConfig::default()
            .read_buffer_size(256 * 1024)
            .write_buffer_size(32 * 1024)
            .max_message_size(Some(MAX_BRIDGE_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_BRIDGE_MESSAGE_BYTES))
            .accept_unmasked_frames(false);
        let seen_origin = Arc::new(Mutex::new(None::<String>));
        let recorded_origin = Arc::clone(&seen_origin);
        let socket = accept_hdr_with_config(
            stream,
            move |request: &Request, response: Response| {
                let origin = request
                    .headers()
                    .get("origin")
                    .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
                *recorded_origin
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = origin.clone();
                match origin.as_deref() {
                    Some(origin) if !origin_is_studio(origin) => {
                        let mut refusal = ErrorResponse::new(Some(
                            "Renium accepts Studio bridge connections only".to_string(),
                        ));
                        *refusal.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                        Err(refusal)
                    }
                    _ => Ok(response),
                }
            },
            Some(socket_config),
        )
        .with_context(|| format!("WebSocket upgrade failed on {bind_host}:{port}"))?;
        let origin = seen_origin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(origin) = &origin {
            crate::app::output::log_global(
                3,
                format_args!("[renium] bridge channel from {peer} sent origin {origin}"),
            );
        }

        let mut bridge_socket = BridgeSocket {
            port,
            peer,
            studio_pid: None,
            role: BRIDGE_ROLE_UNKNOWN.to_string(),
            last_focused_at: accepted_at,
            bridge_info: BridgeInfoPayload::default(),
            request_session_id: request_session_id.to_string(),
            pending_player_identity: None,
            emptied: false,
            news: Vec::new(),
            active_request_lease: None,
            cancel_request_id: None,
            socket,
        };

        let bridge_info = Self::probe_bridge_info_on_socket_with_id(&mut bridge_socket, 1)
            .with_context(|| format!("readiness getBridgeInfo failed on {bind_host}:{port}"))?;
        bridge_socket.role = normalize_bridge_role(&bridge_info.bridge_role).to_string();
        bridge_socket.bridge_info = bridge_info;
        bridge_socket.studio_pid = Self::studio_pid_for_peer(&bridge_socket.peer, port).ok();

        bridge_socket
            .socket
            .get_ref()
            .set_read_timeout(Some(BRIDGE_DEFAULT_RESPONSE_TIMEOUT));
        let _ = bridge_socket
            .socket
            .get_mut()
            .set_write_timeout(Some(Duration::from_secs(10)));

        Ok(bridge_socket)
    }

    /// The Edit window that started a test window, told by its process. Studio
    /// drops the arguments that name it when the window that has them does not
    /// answer within 4 s: it is busy, or another Studio ended its test.
    fn launching_window(
        socket: &BridgeSocket,
        channels: &Mutex<Vec<Arc<BridgeChannel>>>,
    ) -> Option<String> {
        if socket.role == BRIDGE_ROLE_EDIT || !socket.bridge_info.launch_nonce.is_empty() {
            return None;
        }
        let test = socket.studio_pid?;
        let processes = studio_process_table();
        let channels = channels.lock_recover();
        let mut windows =
            (channels.iter()).flat_map(|channel| Self::cached_channel_snapshots(channel));
        windows
            .find(|other| {
                Self::bridge_role_key_base(&other.role_key) == BRIDGE_ROLE_EDIT
                    && (other.studio_pid)
                        .is_some_and(|edit| test_descendants(&processes, edit).contains(&test))
            })
            .map(|edit| edit.bridge_info.runtime_id.clone())
    }

    /// A test window that came before its Edit window could not be named by it
    /// and connects again.
    fn reconnect_early_tests(edit_pid: u32, channels: &Mutex<Vec<Arc<BridgeChannel>>>) {
        let tests = LazyCell::new(|| test_descendants(&studio_process_table(), edit_pid));
        for channel in channels.lock_recover().clone() {
            let mut unnamed = channel.sockets.lock_recover().clone();
            unnamed.retain(|_, test| {
                test.role != BRIDGE_ROLE_EDIT
                    && test.bridge_info.launch_edit_runtime_id.is_empty()
                    && test.studio_pid.is_some_and(|pid| tests.contains(&pid))
            });
            for (key, test) in unnamed {
                Self::remove_connection(&channel, &key, &test);
            }
        }
    }

    pub(crate) fn probe_bridge_info_on_socket_with_id(
        bridge_socket: &mut BridgeSocket,
        id: u64,
    ) -> Result<BridgeInfoPayload> {
        let value = Self::call_on_socket_with_timeout(
            bridge_socket,
            id,
            "getBridgeInfo",
            &json!({"registrationAck": true, "program": this_program()}),
            None,
            None,
        )?;
        let info: BridgeInfoPayload =
            serde_json::from_value(value).context("Invalid getBridgeInfo response from plugin")?;
        validate_bridge_info(&info)?;
        Ok(info)
    }

    pub(crate) fn bridge_role_key_base(role_key: &str) -> &str {
        role_key
            .split_once(BRIDGE_DUPLICATE_ROLE_KEY_SEPARATOR)
            .map_or(role_key, |(base, _)| base)
    }

    pub(crate) fn bridge_socket_key(
        sockets: &HashMap<String, BridgeConnection>,
        role: &str,
        peer: &str,
    ) -> String {
        if !sockets.contains_key(role) {
            return role.to_string();
        }

        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let peer_key = peer.replace(BRIDGE_DUPLICATE_ROLE_KEY_SEPARATOR, "_");
        let mut suffix = 0usize;
        loop {
            let candidate = format!(
                "{role}{BRIDGE_DUPLICATE_ROLE_KEY_SEPARATOR}{now_nanos:x}-{peer_key}-{suffix}"
            );
            if !sockets.contains_key(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    pub(crate) fn role_matches_target(role_key: &str, target: BridgeTarget) -> bool {
        let role = Self::bridge_role_key_base(role_key);
        match target {
            BridgeTarget::Edit => role == BRIDGE_ROLE_EDIT,
            BridgeTarget::Main => {
                role == BRIDGE_ROLE_EDIT
                    || role == BRIDGE_ROLE_PLAY_SERVER
                    || role == BRIDGE_ROLE_UNKNOWN
            }
            BridgeTarget::Server => role == BRIDGE_ROLE_PLAY_SERVER,
            BridgeTarget::Client => role == BRIDGE_ROLE_PLAY_CLIENT,
        }
    }

    fn play_owner_runtime(
        &self,
        info: &BridgeInfoPayload,
        studio_pid: Option<u32>,
    ) -> Option<String> {
        play_owner_runtime(
            info,
            studio_pid,
            self.channels
                .iter()
                .flat_map(|channel| Self::cached_channel_snapshots(channel)),
        )
    }

    fn bridge_info_matches_selector(
        &self,
        role_key: &str,
        info: &BridgeInfoPayload,
        studio_pid: Option<u32>,
        target: BridgeTarget,
    ) -> bool {
        if !Self::role_matches_target(role_key, target) || !self.runtime_is_routable(info) {
            return false;
        }
        if let Some(runtime_id) = crate::app::context::automation_runtime() {
            // Binding already resolved the place. Local test children can report
            // "Place1" while the owning edit runtime reports its .rbxl filename.
            // Use that exact runtime ownership, not a second mutable-name filter.
            return info.runtime_id == runtime_id
                || self.play_owner_runtime(info, studio_pid).as_deref() == Some(&runtime_id);
        }
        place_filter().is_none_or(|place| place_matches(info, &place))
    }

    pub(crate) fn socket_matches_selector(
        &self,
        role_key: &str,
        socket: &BridgeConnection,
        target: BridgeTarget,
    ) -> bool {
        self.bridge_info_matches_selector(role_key, &socket.bridge_info, socket.studio_pid, target)
    }

    pub(crate) fn distinct_places_for_selector(
        &self,
        sockets: &HashMap<String, BridgeConnection>,
        target: BridgeTarget,
    ) -> Vec<(Option<i64>, String)> {
        let mut places: Vec<(Option<i64>, String)> = Vec::new();
        for (role_key, socket) in sockets {
            if !self.socket_matches_selector(role_key.as_str(), socket, target) {
                continue;
            }
            let info = &socket.bridge_info;
            if info.place_name.trim().is_empty() && info.place_id.is_none() {
                continue;
            }
            let entry = (info.place_id, info.place_name.clone());
            if !places.contains(&entry) {
                places.push(entry);
            }
        }
        places
    }

    pub(crate) fn ensure_place_unambiguous(
        &self,
        channel: &BridgeChannel,
        sockets: &mut HashMap<String, BridgeConnection>,
        target: BridgeTarget,
    ) -> Result<()> {
        if crate::app::context::automation_runtime().is_some() {
            return Ok(());
        }
        let mut places = self.distinct_places_for_selector(sockets, target);
        if places.len() > 1 {
            let dead_keys: Vec<String> = sockets
                .iter_mut()
                .filter_map(|(key, socket)| {
                    if socket.is_open() {
                        None
                    } else {
                        Some(key.clone())
                    }
                })
                .collect();
            for key in dead_keys {
                if let Some(dead_socket) = sockets.remove(&key) {
                    dead_socket.close();
                }
            }
            Self::refresh_channel_snapshots(channel, sockets);
            places = self.distinct_places_for_selector(sockets, target);
        }
        if places.len() > 1 {
            let listing = places
                .iter()
                .map(|(id, name)| {
                    id.as_ref().map_or_else(
                        || format!("'{name}'"),
                        |id| format!("'{name}' (placeId {id})"),
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "Multiple Studio places are connected and match this command: {listing}. Pin \
                 commands to one place with --place <name|id> or the RENIUM_PLACE env var"
            );
        }
        Ok(())
    }

    pub(crate) fn target_label(target: BridgeTarget) -> &'static str {
        match target {
            BridgeTarget::Edit => "edit",
            BridgeTarget::Main => "main",
            BridgeTarget::Server => "play-server",
            BridgeTarget::Client => "play-client",
        }
    }

    pub(crate) fn role_preference_rank(role_key: &str, target: BridgeTarget) -> usize {
        let role = Self::bridge_role_key_base(role_key);
        match target {
            BridgeTarget::Edit => usize::from(role != BRIDGE_ROLE_EDIT),
            BridgeTarget::Main => match role {
                BRIDGE_ROLE_PLAY_SERVER => 0,
                BRIDGE_ROLE_EDIT => 1,
                BRIDGE_ROLE_UNKNOWN => 2,
                _ => 3,
            },
            BridgeTarget::Server => usize::from(role != BRIDGE_ROLE_PLAY_SERVER),
            BridgeTarget::Client => usize::from(role != BRIDGE_ROLE_PLAY_CLIENT),
        }
    }

    pub(crate) fn runtime_pin_key(target: BridgeTarget, player: Option<&str>) -> RuntimePinKey {
        RuntimePinKey {
            target,
            player: player.map(|value| value.trim().to_ascii_lowercase()),
        }
    }

    /// Forgets the pins of the selection.
    pub(crate) fn clear_runtime_pins(&self) {
        let selected = crate::app::context::selection_owner();
        (self.runtime_pins.lock_recover()).retain(|(owner, _), _| *owner != selected);
    }

    fn own_pin(key: RuntimePinKey) -> (Option<String>, RuntimePinKey) {
        (crate::app::context::selection_owner(), key)
    }

    fn connection_signatures(
        channels: &[Arc<BridgeChannel>],
        wanted: impl Fn(&str) -> bool,
    ) -> HashMap<String, Vec<usize>> {
        let mut signatures: HashMap<String, Vec<usize>> = HashMap::new();
        for channel in channels {
            let connections = channel
                .sockets
                .lock_recover()
                .values()
                .filter(|connection| {
                    connection.role == BRIDGE_ROLE_EDIT
                        && wanted(&connection.bridge_info.runtime_id)
                })
                .cloned()
                .collect::<Vec<_>>();
            for connection in connections.iter().filter(|connection| connection.is_open()) {
                signatures
                    .entry(connection.bridge_info.runtime_id.clone())
                    .or_default()
                    .push(Arc::as_ptr(&connection.io) as usize);
            }
        }
        for signature in signatures.values_mut() {
            signature.sort_unstable();
        }
        signatures
    }

    pub(crate) fn runtime_connection_signature(&self, runtime: &str) -> Vec<usize> {
        Self::connection_signatures(&self.channels, |known| known == runtime)
            .remove(runtime)
            .unwrap_or_default()
    }

    pub(crate) fn retire_runtime(&self, runtime_id: &str) {
        {
            let cached = self.verified_full_pushes.lock_recover().remove(runtime_id);
            drop(cached);
            let relay = self.live_attribute_relays.lock_recover().remove(runtime_id);
            drop(relay);
        }
        self.team_create.lock_recover().remove(runtime_id);
        self.projects.lock_recover().remove(runtime_id);
        self.published_versions.lock_recover().remove(runtime_id);
        self.silent_since.lock_recover().remove(runtime_id);
        self.edited_since.lock_recover().remove(runtime_id);
        self.captured_identities.forget(runtime_id);
        // Retire before best-effort cleanup: neither a busy channel nor an
        // in-flight handshake may resurrect this runtime.
        self.routing
            .lock_recover()
            .retired
            .insert(runtime_id.to_string());
        for channel in &self.channels {
            let mut retired = {
                let mut sockets = channel.sockets.lock_recover();
                let keys = sockets
                    .iter()
                    .filter(|(_, socket)| socket.bridge_info.runtime_id == runtime_id)
                    .map(|(key, _)| key.clone())
                    .collect::<Vec<_>>();
                let retired = keys
                    .into_iter()
                    .filter_map(|key| sockets.remove(&key))
                    .collect::<Vec<_>>();
                Self::refresh_channel_snapshots(channel, &sockets);
                retired
            };
            for socket in &mut retired {
                socket.close();
            }
        }
        self.runtime_pins.lock_recover().retain(|(owner, _), pin| {
            owner.as_deref() != Some(runtime_id) && pin.runtime_id != runtime_id
        });
    }

    /// Every Studio that has connected, and whether it still runs.
    pub(crate) fn studio_pids(&self) -> Vec<(u32, bool)> {
        let routing = self.routing.lock_recover();
        let mut pids = Vec::from_iter(routing.studios.values().copied());
        drop(routing);
        pids.sort_unstable();
        pids.dedup();
        let runs = |pid| (pid, crate::daemon::is_process_alive(pid));
        pids.into_iter().map(runs).collect()
    }

    /// What a command says whose runtime has ended, with what the memory had to
    /// do with it.
    pub(crate) fn ended_text(&self, runtime: &str, target: BridgeTarget) -> String {
        let pid = self.routing.lock_recover().studios.get(runtime).copied();
        let memory = pid.and_then(crate::daemon::shortage::before_end);
        let memory = memory.map_or(String::new(), |memory| format!(". {memory}"));
        ended_text(target) + memory.trim_end_matches('.')
    }

    pub(crate) fn studio_ended(&self, runtime: &str) -> bool {
        let routing = self.routing.lock_recover();
        let studio = routing.studios.get(runtime);
        routing.retired.contains(runtime)
            || studio.is_some_and(|pid| !crate::daemon::is_process_alive(*pid))
    }

    /// Fails once a runtime that is gone cannot come back: its Studio has
    /// ended, or the Play it was in.
    fn retire_ended_runtime(&self, runtime: &str, target: BridgeTarget) -> Result<()> {
        use crate::studio::automation::sessions::how_it_ended;
        let play_ended = || {
            let window = request_edit_runtime().or_else(crate::app::context::automation_runtime);
            let window = window.filter(|window| target != BridgeTarget::Edit && window != runtime);
            window.is_some_and(|window| how_it_ended(self, &window).is_some())
        };
        if self.studio_ended(runtime) || play_ended() {
            let ended = self.ended_text(runtime, target);
            self.retire_runtime(runtime);
            bail!(ended);
        }
        Ok(())
    }

    /// Refuses the rest of a request whose Studio ended after it was selected.
    fn selected_studio_runs(&self) -> Result<()> {
        let selected = crate::app::context::automation_runtime();
        if let Some(runtime) = selected.filter(|runtime| self.studio_ended(runtime)) {
            bail!(self.ended_text(&runtime, BridgeTarget::Edit));
        }
        Ok(())
    }

    pub(crate) fn pin_runtime(&self, target: BridgeTarget, runtime_id: &str) {
        self.runtime_pins.lock_recover().insert(
            Self::own_pin(Self::runtime_pin_key(target, None)),
            RuntimePin {
                runtime_id: runtime_id.to_string(),
                exact: true,
            },
        );
    }

    pub(crate) fn choose_runtime_pin(&self, target: BridgeTarget) -> Result<RuntimePin> {
        let mut candidates: HashMap<String, RuntimePinCandidate> = HashMap::new();
        let mut matching_socket_count = 0usize;

        for channel in &self.channels {
            let mut guard = channel.sockets.lock_recover();
            self.ensure_place_unambiguous(channel, &mut guard, target)?;
            for (role_key, socket) in guard.iter() {
                if !self.socket_matches_selector(role_key, socket, target) {
                    continue;
                }
                matching_socket_count += 1;
                let runtime_id = socket.bridge_info.runtime_id.trim();
                if runtime_id.is_empty() {
                    continue;
                }
                let role_rank = Self::role_preference_rank(role_key, target);
                let candidate = candidates.entry(runtime_id.to_string()).or_insert_with(|| {
                    RuntimePinCandidate {
                        ports: HashSet::new(),
                        role_rank,
                        last_focused_at: socket.last_focused_at,
                    }
                });
                candidate.ports.insert(channel.port);
                candidate.role_rank = candidate.role_rank.min(role_rank);
                candidate.last_focused_at = candidate.last_focused_at.max(socket.last_focused_at);
            }
        }

        let candidate = candidates.into_iter().max_by(|(_, left), (_, right)| {
            right
                .role_rank
                .cmp(&left.role_rank)
                .then_with(|| left.ports.len().cmp(&right.ports.len()))
                .then_with(|| left.last_focused_at.cmp(&right.last_focused_at))
        });
        if let Some((runtime_id, _)) = candidate {
            return Ok(RuntimePin {
                runtime_id,
                exact: false,
            });
        }

        if matching_socket_count == 0 {
            self.selected_studio_runs()?;
            bail!(self.not_connected(target, None));
        }
        bail!("Matching Studio bridge omitted its runtime identity; reinstall the Renium plugin")
    }

    pub(crate) fn runtime_pin_for_selector(
        &self,
        target: BridgeTarget,
        player: Option<&str>,
    ) -> Result<RuntimePin> {
        // On the server a player is who the command is about, not where it runs.
        let player = player.filter(|_| target != BridgeTarget::Server);
        let key = Self::runtime_pin_key(target, player);
        if let Some(runtime_id) = request_play_runtime(&key) {
            return Ok(RuntimePin {
                runtime_id,
                exact: true,
            });
        }
        if target == BridgeTarget::Edit
            && player.is_none()
            && let Some(runtime_id) = request_edit_runtime()
        {
            return Ok(RuntimePin {
                runtime_id,
                exact: true,
            });
        }
        if target == BridgeTarget::Client {
            let clients = self.play_runtimes(target, None);
            let client = Self::pick_client(&clients, player)
                .with_context(|| self.no_client(&clients, player))?;
            return Ok(RuntimePin {
                runtime_id: client.id.clone(),
                exact: false,
            });
        }
        let key = Self::own_pin(key);
        let existing = self.runtime_pins.lock_recover().get(&key).cloned();
        if let Some(pin) = existing {
            if pin.exact {
                return Ok(pin);
            }
            let mut best_rank = usize::MAX;
            let mut pinned_rank = None;
            for channel in &self.channels {
                for snapshot in Self::cached_channel_snapshots(channel) {
                    if !self.bridge_info_matches_selector(
                        &snapshot.role_key,
                        &snapshot.bridge_info,
                        snapshot.studio_pid,
                        target,
                    ) {
                        continue;
                    }
                    let rank = Self::role_preference_rank(&snapshot.role_key, target);
                    best_rank = best_rank.min(rank);
                    if snapshot.bridge_info.runtime_id == pin.runtime_id {
                        pinned_rank =
                            Some(pinned_rank.map_or(rank, |current: usize| current.min(rank)));
                    }
                }
            }
            if pinned_rank.is_some_and(|rank| rank <= best_rank) {
                return Ok(pin);
            }
        }
        self.runtime_pins.lock_recover().remove(&key);
        let pin = self.choose_runtime_pin(target)?;
        self.runtime_pins.lock_recover().insert(key, pin.clone());
        Ok(pin)
    }

    pub(crate) fn socket_matches_runtime_pin(socket: &BridgeConnection, pin: &RuntimePin) -> bool {
        socket.bridge_info.runtime_id == pin.runtime_id
    }

    /// The connection of `target` to call: the pinned runtime's, or without a
    /// pin one of the window this request selected.
    pub(crate) fn select_role(
        &self,
        sockets: &HashMap<String, BridgeConnection>,
        target: BridgeTarget,
        pin: Option<&RuntimePin>,
    ) -> Option<String> {
        let matches = |key: &str, socket: &BridgeConnection| {
            if let Some(pin) = pin {
                // The caller already resolved an exact runtime. In particular, a
                // background long poll must not inherit another request's selection.
                Self::socket_matches_runtime_pin(socket, pin)
                    && Self::role_matches_target(key, target)
                    && self.runtime_is_routable(&socket.bridge_info)
            } else {
                self.socket_matches_selector(key, socket, target)
            }
        };
        for role in target.preferred_roles() {
            if let Some(key) = sockets
                .iter()
                .filter(|(key, socket)| {
                    Self::bridge_role_key_base(key.as_str()) == *role
                        && matches(key.as_str(), socket)
                })
                .max_by_key(|(_, socket)| socket.last_focused_at)
                .map(|(key, _)| key.clone())
            {
                return Some(key);
            }
        }
        sockets
            .iter()
            .filter(|(key, socket)| matches(key.as_str(), socket))
            .max_by_key(|(_, socket)| socket.last_focused_at)
            .map(|(key, _)| key.clone())
    }

    pub(crate) fn wait_for_ready_channels_for_target(
        &self,
        required_channels: usize,
        timeout: Duration,
        target: BridgeTarget,
    ) -> usize {
        let deadline = Instant::now() + timeout;
        loop {
            let ready_channels = self.max_runtime_channel_coverage(target);
            if ready_channels >= required_channels || Instant::now() >= deadline {
                return ready_channels;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_for_target_channels(
        &self,
        wait_seconds: f64,
        target: BridgeTarget,
        required_channels: usize,
    ) -> Result<()> {
        let ready_channels = self.wait_for_ready_channels_for_target(
            required_channels,
            Duration::from_secs_f64(wait_seconds.max(1.0)),
            target,
        );
        if ready_channels < required_channels {
            self.selected_studio_runs()?;
            if ready_channels == 0 && matches!(target, BridgeTarget::Server | BridgeTarget::Client)
            {
                bail!(self.not_connected(target, None));
            }
            bail!(
                "Only {}/{} persistent {} plugin bridge channels are ready{}. Missing ports: {:?}",
                ready_channels,
                required_channels,
                Self::target_label(target),
                place_filter()
                    .map(|place| format!(" for place filter '{place}'"))
                    .unwrap_or_default(),
                self.missing_ports_for_target(target)
            );
        }
        let info = self.cached_bridge_info_for_target(target)?;
        validate_bridge_info(&info)
    }

    pub(crate) fn wait_for_target(&self, wait_seconds: f64, target: BridgeTarget) -> Result<()> {
        self.wait_for_target_channels(wait_seconds, target, 1)
    }

    pub(crate) fn wait_for_all_target(
        &self,
        wait_seconds: f64,
        target: BridgeTarget,
    ) -> Result<()> {
        self.wait_for_target_channels(wait_seconds, target, self.expected_channel_count())
    }

    pub(crate) fn studio_pid_for_selector(
        &self,
        target: BridgeTarget,
        player: Option<&str>,
    ) -> Result<u32> {
        let pin = self.runtime_pin_for_selector(target, player)?;
        let connection = (self.channels.iter())
            .find_map(|channel| self.pinned_connection(channel, target, &pin))
            .with_context(|| self.not_connected(target, player))?;
        (connection.studio_pid).map_or_else(
            || Self::studio_pid_for_peer(&connection.peer, connection.port),
            Ok,
        )
    }

    /// The connection of the runtime `pin` names on `channel`. A held registry
    /// is waited for, as its updates are short: skipping it would invent a
    /// disconnection.
    fn pinned_connection(
        &self,
        channel: &BridgeChannel,
        target: BridgeTarget,
        pin: &RuntimePin,
    ) -> Option<BridgeConnection> {
        let sockets = channel.sockets.lock_recover();
        let role = self.select_role(&sockets, target, Some(pin))?;
        sockets.get(&role).cloned()
    }

    /// Why no connection answers for `target`.
    fn not_connected(&self, target: BridgeTarget, player: Option<&str>) -> String {
        let clients = self.play_runtimes(BridgeTarget::Client, None);
        match target {
            BridgeTarget::Edit | BridgeTarget::Main => {
                "No connected Studio found; `rbx status` tells which are open".to_string()
            }
            BridgeTarget::Client => match Self::pick_client(&clients, player) {
                Some(client) => format!("{} {SEND_AGAIN}", client.player),
                None => self.no_client(&clients, player),
            },
            BridgeTarget::Server if clients.is_empty() => {
                crate::studio::automation::sessions::no_play(self)
            }
            BridgeTarget::Server => format!("The server of this Play {NOT_YET}"),
        }
    }

    pub(crate) fn cached_bridge_info_for_target(
        &self,
        target: BridgeTarget,
    ) -> Result<Arc<BridgeInfoPayload>> {
        let runtime_pin = self.runtime_pin_for_selector(target, None)?;
        self.cached_bridge_info_with_pin(target, &runtime_pin)
    }

    /// Whether the open place runs a plugin that takes many instances in one
    /// request where that of Renium 0.7.6 takes one, or finds them itself.
    pub(crate) fn takes_many_at_once(&self) -> bool {
        (self.cached_bridge_info_for_target(BridgeTarget::Edit)).is_ok_and(|info| info.many_at_once)
    }

    pub(crate) fn counts_created(&self) -> bool {
        let info = self.cached_bridge_info_for_target(BridgeTarget::Edit);
        info.is_ok_and(|info| info.counts_created)
    }

    pub(crate) fn gives_overlays_together(&self) -> bool {
        let info = self.cached_bridge_info_for_target(BridgeTarget::Edit);
        info.is_ok_and(|info| info.overlays_together)
    }

    pub(crate) fn cached_bridge_info_for_runtime(
        &self,
        target: BridgeTarget,
        runtime_id: &str,
    ) -> Result<Arc<BridgeInfoPayload>> {
        self.cached_bridge_info_with_pin(
            target,
            &RuntimePin {
                runtime_id: runtime_id.into(),
                exact: true,
            },
        )
    }

    fn cached_bridge_info_with_pin(
        &self,
        target: BridgeTarget,
        runtime_pin: &RuntimePin,
    ) -> Result<Arc<BridgeInfoPayload>> {
        for channel in &self.channels {
            // The registry is free again before the probe of its I/O; a busy
            // command still counts as alive.
            if let Some(socket) = self.pinned_connection(channel, target, runtime_pin)
                && self.runtime_is_routable(&socket.bridge_info)
                && socket.is_open()
            {
                return Ok(socket.bridge_info);
            }
        }
        bail!(
            "No cached {} plugin bridge info is available for the selected runtime",
            Self::target_label(target)
        );
    }

    pub(crate) fn cache_export_options_for_target(
        &self,
        target: BridgeTarget,
        export_all_properties: bool,
    ) {
        let Ok(runtime_pin) = self.runtime_pin_for_selector(target, None) else {
            return;
        };
        for channel in &self.channels {
            let mut guard = channel.sockets.lock_recover();
            for (role_key, socket) in guard.iter_mut() {
                if self.socket_matches_selector(role_key, socket, target)
                    && Self::socket_matches_runtime_pin(socket, &runtime_pin)
                {
                    let info = Arc::make_mut(&mut socket.bridge_info);
                    info.export_all_properties = export_all_properties;
                }
            }
        }
    }

    pub(crate) fn expected_channel_count(&self) -> usize {
        self.channels.len()
    }

    pub(crate) fn missing_ports_for_target(&self, target: BridgeTarget) -> Vec<u16> {
        self.channels
            .iter()
            .filter_map(|channel| {
                let guard = channel.sockets.lock_recover();
                if self.select_role(&guard, target, None).is_some() {
                    None
                } else {
                    Some(channel.port)
                }
            })
            .collect()
    }

    /// Closes what `studios` have open here, which another daemon launched and
    /// waits for: they connect again and are sent on.
    fn let_go(channels: &Mutex<Vec<Arc<BridgeChannel>>>, studios: &[u32]) {
        let channels = channels.lock_recover().clone();
        for channel in channels {
            let mut connections = channel.sockets.lock_recover().clone();
            connections.retain(|_, c| c.studio_pid.is_some_and(|pid| studios.contains(&pid)));
            for (key, connection) in connections {
                Self::remove_connection(&channel, &key, &connection);
            }
        }
    }

    fn remove_connection(channel: &BridgeChannel, key: &str, connection: &BridgeConnection) {
        let mut sockets = channel.sockets.lock_recover();
        // A late failure belongs to the old connection, never its replacement.
        if sockets
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(&current.io, &connection.io))
        {
            sockets.remove(key);
            Self::refresh_channel_snapshots(channel, &sockets);
        }
        connection.close();
    }

    fn refresh_channel_snapshots(
        channel: &BridgeChannel,
        sockets: &HashMap<String, BridgeConnection>,
    ) {
        let snapshots = sockets
            .iter()
            .map(|(role_key, socket)| {
                (
                    role_key.clone(),
                    BridgeSocketSnapshot {
                        port: socket.port,
                        peer: socket.peer.clone(),
                        studio_pid: socket.studio_pid,
                        role_key: role_key.clone(),
                        bridge_info: socket.bridge_info.clone(),
                    },
                )
            })
            .collect();
        *channel.snapshots.lock_recover() = snapshots;
    }

    fn cached_channel_snapshots(channel: &BridgeChannel) -> Vec<BridgeSocketSnapshot> {
        channel.snapshots.lock_recover().values().cloned().collect()
    }

    pub(crate) fn is_transport_error_text(text: &str) -> bool {
        text.contains("Bridge send failed")
            || text.contains("Bridge read failed")
            || text.contains("Bridge closed while waiting")
            || text.contains("Connection reset")
            || text.contains("connection reset")
            || text.contains("Broken pipe")
            || text.contains("broken pipe")
            || text.contains("WouldBlock")
            || text.contains("TimedOut")
    }

    fn retire_failed_socket(
        channel: &BridgeChannel,
        connection: &BridgeConnection,
        socket_role: &str,
        socket_port: u16,
        role: &str,
        error: anyhow::Error,
    ) -> Result<String> {
        // A slow reply does not mean the connection died. Its ID lets the next
        // read skip it; closing the channel would cancel unrelated upload leases.
        if error.downcast_ref::<BridgeApplicationError>().is_some() || is_response_timeout(&error) {
            return Err(error);
        }
        let error_text = format!("{error:#}");
        if !Self::is_transport_error_text(&error_text) {
            return Err(error);
        }
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] retiring bridge transport on port {socket_port} role {role}: {error_text}"
            ),
        );
        Self::remove_connection(channel, socket_role, connection);
        Ok(format!("port {socket_port} role {role}: {error_text}"))
    }

    fn try_call_pinned_socket<T>(
        &self,
        context: &BridgeCallContext<'_>,
        last_error: &mut Option<String>,
        call: BridgeSocketCall<T>,
    ) -> Result<(Option<T>, bool)> {
        if self
            .routing
            .lock_recover()
            .retired
            .contains(&context.runtime_pin.runtime_id)
        {
            bail!(self.ended_text(&context.runtime_pin.runtime_id, context.target));
        }
        if !bridge_request_allowed_after_cancel(context.method, context.params)
            && let Some(lease) = self.active_request_lease()
        {
            lease.ensure_active()?;
        }
        let mut connected_socket = false;
        for offset in 0..self.channels.len() {
            let channel = &self.channels[(context.start + offset) % self.channels.len()];
            let sockets = match channel.sockets.try_lock() {
                Ok(sockets) => sockets,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => continue,
            };
            let Some(socket_role) =
                self.select_role(&sockets, context.target, Some(context.runtime_pin))
            else {
                continue;
            };
            let Some(mut connection) = sockets.get(&socket_role).cloned() else {
                continue;
            };
            connected_socket = true;
            drop(sockets);
            let io = Arc::clone(&connection.io);
            let mut socket = match io.try_lock() {
                Ok(socket) => socket,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => continue,
            };
            if !self.runtime_is_routable(&socket.bridge_info) {
                continue;
            }
            let socket_port = socket.port;
            let role = socket.role.clone();
            let remaining_timeout = context
                .response_deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if remaining_timeout.is_some_and(|timeout| timeout.is_zero()) {
                bail!(
                    "Bridge call {} exceeded its response deadline",
                    context.method
                );
            }
            if context.lease_id.is_some()
                && role == BRIDGE_ROLE_EDIT
                && let Some(lease) = self.active_request_lease()
            {
                lease.sent_to_edit_runtime(&socket.bridge_info.runtime_id);
            }
            socket.active_request_lease = context.request_lease.clone();
            socket.cancel_request_id = context.cancel_request_id;
            let attempt_timeout = remaining_timeout.map(|remaining| {
                bridge_socket_attempt_timeout(context.method, context.params, remaining)
            });
            let asked = Instant::now();
            let result = call(
                &mut socket,
                context.id,
                context.method,
                context.params,
                attempt_timeout,
                context.lease_id,
            );
            let result = self.note_answer(&socket, asked, result);
            socket.active_request_lease = None;
            socket.cancel_request_id = None;
            self.drain_socket_notifications(&mut socket);
            connection.sync_metadata(channel, &socket_role, &socket.bridge_info);
            let routable = self.runtime_is_routable(&socket.bridge_info);
            drop(socket);
            if !routable {
                bail!(self.ended_text(&context.runtime_pin.runtime_id, context.target));
            }
            match result {
                Ok(result) => return Ok((Some(result), true)),
                Err(error) => {
                    *last_error = Some(Self::retire_failed_socket(
                        channel,
                        &connection,
                        &socket_role,
                        socket_port,
                        &role,
                        error,
                    )?);
                    self.retire_ended_runtime(&context.runtime_pin.runtime_id, context.target)?;
                }
            }
        }
        Ok((None, connected_socket))
    }

    fn call_pinned_socket<T>(
        &self,
        context: &BridgeCallContext<'_>,
        call: BridgeSocketCall<T>,
        label: &str,
    ) -> Result<T> {
        let mut last_error = None;
        let mut connected = false;
        let mut lock_deadline = Instant::now() + bridge_channel_lock_timeout(context.method);
        if let Some(response_deadline) = context.response_deadline {
            lock_deadline = lock_deadline.min(response_deadline);
        }
        for _ in 0..64 {
            let (result, found) = self.try_call_pinned_socket(context, &mut last_error, call)?;
            connected = found;
            if let Some(result) = result {
                return Ok(result);
            }
            if Instant::now() >= lock_deadline {
                break;
            }
            thread::yield_now();
        }

        while Instant::now() < lock_deadline {
            if !connected {
                self.retire_ended_runtime(&context.runtime_pin.runtime_id, context.target)?;
            }
            let (result, found) = self.try_call_pinned_socket(context, &mut last_error, call)?;
            connected = found;
            if let Some(result) = result {
                return Ok(result);
            }
            thread::sleep(Duration::from_millis(2));
        }

        if connected && last_error.is_none() {
            bail!("{BUSY}. `rbx status -w 60` waits until it answers; then run the command again");
        }
        bail!(
            "{label} failed for {} on {} target: {}",
            context.method,
            Self::target_label(context.target),
            last_error
                .as_deref()
                .unwrap_or("the pinned Studio runtime disconnected or has no connected channel")
        )
    }

    pub(crate) fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_for_target(method, params, default_method_target(method))
    }

    /// Calls `steps` one after the other and gives their answers: in one
    /// request, for each is a frame of Studio, where they fit in one and the
    /// plugin takes them so.
    pub(crate) fn call_in_turn(&self, steps: Vec<(&str, Value)>) -> Result<Vec<Value>> {
        self.finish_in_turn(steps, None, None)
    }

    /// The same for `steps` that Studio may have run already: then `first` is
    /// its answer to `in_one`. None follows one that failed.
    pub(crate) fn finish_in_turn(
        &self,
        steps: Vec<(&str, Value)>,
        first: Option<Value>,
        runtime_id: Option<&str>,
    ) -> Result<Vec<Value>> {
        let timeout = (steps
            .iter()
            .map(|(method, _)| bridge_response_timeout(method)))
        .max();
        let mut together = Value::Null;
        if first.is_none() && fit_in_one(&steps, 0)? {
            together = in_one(&steps[1..]);
        }
        let mut taken = first;
        let mut answers = Vec::<Value>::with_capacity(steps.len());
        for (method, mut params) in steps {
            let mut answer = match taken {
                Some(answer) => answer,
                None => {
                    if !together.is_null() {
                        params["next"] = std::mem::take(&mut together);
                    }
                    let target = default_method_target(method);
                    self.call_for_selector_runtime_with_timeout(
                        method, params, target, None, runtime_id, timeout,
                    )?
                }
            };
            taken = (answer.as_object_mut()).and_then(|answer| answer.remove("next"));
            let failed = answer["ok"] == false || answer["errors"].as_f64() > Some(0.0);
            answers.push(answer);
            if failed {
                break;
            }
        }
        Ok(answers)
    }

    /// Has a step go with the next question of this thread to the Edit window,
    /// for each request is a frame of Studio, or before anything else the
    /// thread asks of it. `told` takes its answer and says whether what waits
    /// for it goes on.
    pub(crate) fn ask_beside(
        method: &'static str,
        params: Value,
        told: impl FnOnce(Result<Value>) -> Result<()> + 'static,
    ) -> WaitingStep {
        let told = Box::new(told);
        BESIDE.set(Some(Beside {
            method,
            params,
            told,
        }));
        WaitingStep(std::marker::PhantomData)
    }

    /// Has the step that waits for this thread's next request go now.
    pub(crate) fn send_waiting(&self) -> Result<()> {
        let Some(first) = BESIDE.take() else {
            return Ok(());
        };
        let edit = BridgeTarget::Edit;
        (first.told)(self.call_for_selector(first.method, first.params, edit, None))
    }

    fn call_after(
        &self,
        first: Beside,
        (method, params): (&str, Value),
        (player, runtime_id): (Option<&str>, Option<&str>),
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let call = |method: &str, params: Value, timeout: Option<Duration>| {
            let edit = BridgeTarget::Edit;
            self.call_for_selector_runtime_with_timeout(
                method, params, edit, player, runtime_id, timeout,
            )
        };
        let steps = [(first.method, first.params), (method, params)];
        let together = QUESTIONS.contains(&method) && fit_in_one(&steps, 0)?;
        let [(first_method, mut asked), (method, params)] = steps;
        let mut limit = bridge_response_timeout(first_method);
        if together {
            asked["next"] = json!({ "method": method, "params": params });
            limit = limit.max(timeout.unwrap_or_else(|| bridge_response_timeout(method)));
        }
        let mut answer = call(first_method, asked, Some(limit));
        let next = (answer.as_mut().ok()).and_then(|answer| answer.as_object_mut()?.remove("next"));
        (first.told)(answer)?;
        next.map_or_else(|| call(method, params, timeout), Ok)
    }

    /// Tells the Edit window that works under `lease` to cancel it: the
    /// window that last took a call under the lease, or the selected one
    /// when none did.
    pub(crate) fn cancel_request_lease(&self, lease: &BridgeRequestLease) -> Result<Value> {
        let runtime_pin = match lease.edit_runtime() {
            Some(runtime_id) => RuntimePin {
                runtime_id,
                exact: true,
            },
            None => self.runtime_pin_for_selector(BridgeTarget::Edit, None)?,
        };
        let (id, start) = self.next_call()?;
        let params = json!({ "leaseId": lease.id() });
        let call_context = BridgeCallContext {
            id,
            method: "cancelRequestLease",
            params: &params,
            target: BridgeTarget::Edit,
            runtime_pin: &runtime_pin,
            start,
            response_deadline: Some(Instant::now() + BRIDGE_DEFAULT_RESPONSE_TIMEOUT),
            lease_id: None,
            request_lease: None,
            cancel_request_id: None,
        };
        self.call_pinned_socket(
            &call_context,
            Self::call_on_socket_with_timeout,
            "Bridge cancellation",
        )
    }

    pub(crate) fn call_for_target(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
    ) -> Result<Value> {
        self.call_for_selector(method, params, target, None)
    }

    pub(crate) fn call_for_selector(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
        player: Option<&str>,
    ) -> Result<Value> {
        self.call_for_selector_with_timeout(method, params, target, player, None)
    }

    pub(crate) fn call_for_selector_with_timeout(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
        player: Option<&str>,
        response_timeout: Option<Duration>,
    ) -> Result<Value> {
        self.call_for_selector_runtime_with_timeout(
            method,
            params,
            target,
            player,
            None,
            response_timeout,
        )
    }

    pub(crate) fn call_for_runtime_with_timeout(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
        runtime_id: &str,
        response_timeout: Option<Duration>,
    ) -> Result<Value> {
        self.call_for_selector_runtime_with_timeout(
            method,
            params,
            target,
            None,
            Some(runtime_id),
            response_timeout,
        )
    }

    pub(crate) fn call_for_selector_runtime_with_timeout(
        &self,
        method: &str,
        mut params: Value,
        target: BridgeTarget,
        player: Option<&str>,
        runtime_id: Option<&str>,
        response_timeout: Option<Duration>,
    ) -> Result<Value> {
        if target == BridgeTarget::Edit
            && let Some(first) = BESIDE.take()
        {
            let window = (player, runtime_id);
            return self.call_after(first, (method, params), window, response_timeout);
        }
        let response_timeout = response_timeout.unwrap_or_else(|| bridge_response_timeout(method));
        let lease = self.active_request_lease();
        let allowed_after_cancel = bridge_request_allowed_after_cancel(method, &params);
        if !allowed_after_cancel && let Some(lease) = &lease {
            if commits_a_push(method, &params) {
                lease.keep()?;
            }
            lease.ensure_active()?;
        }
        let runtime_pin = if let Some(runtime_id) = runtime_id {
            RuntimePin {
                runtime_id: runtime_id.to_string(),
                exact: true,
            }
        } else {
            self.runtime_pin_for_selector(target, player)?
        };
        if response_timeout > BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT
            && self.silent_for(&runtime_pin.runtime_id) >= BRIDGE_DEFAULT_RESPONSE_TIMEOUT
        {
            self.sign_of_life(target, &runtime_pin.runtime_id)?;
        }
        if target == BridgeTarget::Client
            && params.is_object()
            && let Some(chunks) = self.server_chunks_before(&runtime_pin.runtime_id)
        {
            params["serverChunks"] = json!(chunks);
        }
        let response_deadline = Some(Instant::now() + response_timeout);
        let (id, start) = self.next_call()?;
        let call_context = BridgeCallContext {
            id,
            method,
            params: &params,
            target,
            runtime_pin: &runtime_pin,
            start,
            response_deadline,
            lease_id: if method == "startStopPlay" && allowed_after_cancel {
                None
            } else {
                bridge_request_lease_id(method, &params, lease.as_deref())
            },
            request_lease: if allowed_after_cancel {
                None
            } else {
                lease.clone()
            },
            cancel_request_id: if allowed_after_cancel {
                None
            } else {
                lease
                    .as_ref()
                    .map(|_| self.next_id.fetch_add(1, Ordering::Relaxed))
            },
        };

        let mut result = self.call_pinned_socket(
            &call_context,
            Self::call_on_socket_with_timeout,
            "Bridge call",
        )?;
        let chunks = (result.as_object_mut()).and_then(|answer| answer.remove("serverChunks"));
        if let Some(chunks) = chunks.as_ref().and_then(Value::as_u64)
            && let Some(launch) = self.launch_of(&runtime_pin.runtime_id)
        {
            self.server_chunks.lock_recover().insert(launch, chunks);
        }
        if target == BridgeTarget::Edit
            && matches!(method, "startStopPlay" | "getStudioState" | "getBridgeInfo")
            && result.get("ok").and_then(Value::as_bool) != Some(false)
            && let Some(nonce) = result.get("launchNonce").and_then(Value::as_str)
        {
            self.routing
                .lock_recover()
                .observe_launch(&runtime_pin.runtime_id, id, nonce);
        }
        Ok(result)
    }

    pub(crate) fn channel_count_for_target(&self, target: BridgeTarget) -> usize {
        self.channel_count_for_selector(target, None)
    }

    pub(crate) fn max_runtime_channel_coverage(&self, target: BridgeTarget) -> usize {
        let mut ports_by_runtime: HashMap<String, HashSet<u16>> = HashMap::new();
        for channel in &self.channels {
            let guard = channel.sockets.lock_recover();
            for (role_key, socket) in guard.iter() {
                if !self.socket_matches_selector(role_key, socket, target) {
                    continue;
                }
                let runtime_id = socket.bridge_info.runtime_id.trim();
                if !runtime_id.is_empty() {
                    ports_by_runtime
                        .entry(runtime_id.to_string())
                        .or_default()
                        .insert(channel.port);
                }
            }
        }
        ports_by_runtime
            .values()
            .map(HashSet::len)
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn channel_count_for_selector(
        &self,
        target: BridgeTarget,
        player: Option<&str>,
    ) -> usize {
        let Ok(pin) = self.runtime_pin_for_selector(target, player) else {
            return 0;
        };
        self.channels
            .iter()
            .filter(|channel| self.pinned_connection(channel, target, &pin).is_some())
            .count()
    }

    fn capture_socket_notification(socket: &mut BridgeSocket, value: &Value) -> bool {
        if value["event"] == "news" {
            socket.news.push(value["result"].clone());
            return true;
        }
        if value["event"] == "watchdogIncident" {
            let info = &socket.bridge_info;
            let recorded_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let record = json!({
                "recordedAtUnix": recorded_at,
                "port": socket.port,
                "runtimeId": info.runtime_id,
                "bridgeRole": info.bridge_role,
                "placeId": info.place_id,
                "placeName": info.place_name,
                "incident": value["result"],
            });
            crate::app::output::record_plugin_watchdog_incident(&record);
            return true;
        }
        if value["event"] == "bridgeInfoChanged" {
            let info = &mut socket.bridge_info;
            let result = &value["result"];
            // The mutable DataModel name is native lookup metadata, never authority
            // to select another process, document, role or Play launch.
            if result["runtimeId"].as_str() == Some(info.runtime_id.as_str())
                && result["bridgeRole"].as_str() == Some(info.bridge_role.as_str())
                && result["placeId"].as_i64() == info.place_id
                && result["gameId"].as_i64() == info.game_id
                && info.same_launch(result)
                && let Some(name) = result["placeName"].as_str()
            {
                info.place_name = name.to_owned();
            }
            return true;
        }
        if socket
            .pending_player_identity
            .is_some_and(|(id, _)| value["id"].as_u64() == Some(id))
        {
            // Only enrich this connection's player metadata. A reply must never retarget it.
            let info = &socket.bridge_info;
            let result = &value["result"];
            if value["ok"] == true
                && result["runtimeId"].as_str() == Some(info.runtime_id.as_str())
                && result["bridgeRole"].as_str() == Some(info.bridge_role.as_str())
                && info.same_launch(result)
                && let Some(name) = result["playerName"]
                    .as_str()
                    .filter(|name| !name.trim().is_empty())
            {
                socket.bridge_info.player_name = name.to_owned();
                socket.bridge_info.player_user_id = result["playerUserId"].as_i64();
            }
            return true;
        }
        false
    }

    /// Takes what a socket sent on its own; says whether it closed.
    pub(crate) fn drain_socket_notifications(&self, socket: &mut BridgeSocket) -> bool {
        let closed = self.read_socket_notifications(socket);
        let info = &socket.bridge_info;
        if !socket.news.is_empty()
            && let Some(window) = self.play_owner_runtime(info, socket.studio_pid)
        {
            for news in socket.news.drain(..) {
                crate::studio::automation::play_news::note(&window, info, socket.studio_pid, &news);
            }
        }
        closed
    }

    fn read_socket_notifications(&self, socket: &mut BridgeSocket) -> bool {
        let mut closed = false;
        if socket.socket.get_mut().set_nonblocking(true).is_ok() {
            socket
                .socket
                .get_ref()
                .set_read_timeout(Some(Duration::ZERO));
            // Inventory is observational: a chatty client must not monopolize it.
            for _ in 0..128 {
                match socket.socket.read() {
                    Ok(Message::Text(text)) => {
                        let runtime_id = &socket.bridge_info.runtime_id;
                        self.silent_since.lock_recover().remove(runtime_id);
                        if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                            Self::capture_socket_notification(socket, &value);
                        }
                    }
                    Ok(Message::Ping(payload)) => {
                        let _ = socket.socket.send(Message::Pong(payload));
                    }
                    Err(tungstenite::Error::Io(error))
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        socket.emptied = true;
                        break;
                    }
                    Ok(Message::Close(_)) | Err(_) => {
                        closed = true;
                        break;
                    }
                    Ok(_) => {}
                }
            }
            let _ = socket.socket.get_mut().set_nonblocking(false);
        }
        closed
    }

    /// Wine keeps the connection of a killed Studio open, so its process counts.
    fn studio_runs(pid: Option<u32>) -> bool {
        pid.is_none_or(crate::daemon::is_process_alive)
    }

    fn request_missing_player_identity(&self, socket: &mut BridgeSocket) {
        if socket.bridge_info.bridge_role != BRIDGE_ROLE_PLAY_CLIENT
            || !socket.bridge_info.player_name.trim().is_empty()
            || socket
                .pending_player_identity
                .is_some_and(|(_, sent)| sent.elapsed() < BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT)
            || socket.socket.get_mut().set_nonblocking(true).is_err()
        {
            return;
        }
        let id = socket.pending_player_identity.map_or_else(
            || self.next_id.fetch_add(1, Ordering::Relaxed),
            |(id, _)| id,
        );
        socket.pending_player_identity = Some((id, Instant::now()));
        // The existing response drain consumes this read-only reply, including while
        // another command is running. No inventory caller waits for Studio here.
        let _ = Self::send_request(
            socket,
            id,
            "getBridgeInfo",
            &json!({"registrationAck": true, "program": this_program()}),
            None,
        );
        let _ = socket.socket.get_mut().set_nonblocking(false);
    }

    fn runtime_is_routable(&self, info: &BridgeInfoPayload) -> bool {
        self.routing.lock_recover().allows(info)
    }

    pub(crate) fn retain_current_clients(&self, clients: &mut Vec<Value>) {
        let routing = self.routing.lock_recover();
        clients.retain(|client| {
            routing.allows_identity(
                client["runtimeId"].as_str().unwrap_or_default(),
                client["role"].as_str().unwrap_or_default(),
                client["launchEditRuntimeId"].as_str().unwrap_or_default(),
                client["launchNonce"].as_str().unwrap_or_default(),
            )
        });
    }

    pub(crate) fn list_bridge_clients(&self) -> Vec<Value> {
        self.clients_where(|_, _| true)
    }

    /// The Edit windows alone.
    pub(crate) fn edit_clients(&self) -> Vec<Value> {
        self.clients_where(|info, _| normalize_bridge_role(&info.bridge_role) == BRIDGE_ROLE_EDIT)
    }

    /// One runtime alone, and with an Edit window what plays in it or for it:
    /// a command that waits for its own Studio looks at no other.
    pub(crate) fn clients_of(&self, runtime_id: &str) -> Vec<Value> {
        let window = self.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id);
        let window = window.ok();
        self.clients_where(|info, pid| {
            info.runtime_id == runtime_id
                || window.is_some() && pid == window
                || self.play_owner_runtime(info, pid).as_deref() == Some(runtime_id)
        })
    }

    pub(crate) fn clients_where(
        &self,
        wanted: impl Fn(&BridgeInfoPayload, Option<u32>) -> bool,
    ) -> Vec<Value> {
        struct ClientEntry {
            runtime_id: String,
            launch_nonce: String,
            launch_edit_runtime_id: String,
            role: String,
            player_name: String,
            player_user_id: Option<i64>,
            place_id: Option<i64>,
            game_id: Option<i64>,
            place_name: String,
            launch_place_name: String,
            team_create: Option<bool>,
            place_facts: String,
            version: String,
            build_unix: i64,
            ports: Vec<u16>,
            pid: Option<u32>,
        }
        let mut entries: Vec<ClientEntry> = Vec::new();
        for channel in &self.channels {
            let wanted = |_: &str, connection: &BridgeConnection| {
                wanted(&connection.bridge_info, connection.studio_pid)
            };
            for (key, connection) in self.standing(channel, wanted) {
                let role = Self::bridge_role_key_base(&key).to_string();
                let info = &connection.bridge_info;
                let existing = entries.iter_mut().find(|entry| {
                    entry.role == role
                        && if info.runtime_id.is_empty() {
                            entry.runtime_id.is_empty()
                                && entry.launch_nonce == info.launch_nonce
                                && entry.launch_edit_runtime_id == info.launch_edit_runtime_id
                                && entry.player_name == info.player_name
                                && entry.player_user_id == info.player_user_id
                                && entry.place_id == info.place_id
                                && entry.game_id == info.game_id
                        } else {
                            entry.runtime_id == info.runtime_id
                        }
                });
                match existing {
                    Some(entry) => {
                        if !entry.ports.contains(&connection.port) {
                            entry.ports.push(connection.port);
                        }
                        if entry.launch_nonce.is_empty() {
                            entry.launch_nonce.clone_from(&info.launch_nonce);
                        }
                        if entry.launch_edit_runtime_id.is_empty() {
                            entry.launch_edit_runtime_id = self
                                .play_owner_runtime(info, connection.studio_pid)
                                .unwrap_or_default();
                        }
                        if entry.player_name.is_empty() {
                            entry.player_name.clone_from(&info.player_name);
                        }
                        entry.player_user_id = entry.player_user_id.or(info.player_user_id);
                        entry.place_id = entry.place_id.or(info.place_id);
                        entry.game_id = entry.game_id.or(info.game_id);
                        if entry.place_name.is_empty() {
                            entry.place_name.clone_from(&info.place_name);
                        }
                        entry.team_create = entry.team_create.or(info.team_create);
                        entry.build_unix = entry.build_unix.max(info.bridge_build_unix);
                        entry.pid = entry.pid.or(connection.studio_pid);
                    }
                    None => entries.push(ClientEntry {
                        runtime_id: info.runtime_id.clone(),
                        launch_nonce: info.launch_nonce.clone(),
                        launch_edit_runtime_id: self
                            .play_owner_runtime(info, connection.studio_pid)
                            .unwrap_or_default(),
                        role,
                        player_name: info.player_name.clone(),
                        player_user_id: info.player_user_id,
                        place_id: info.place_id,
                        game_id: info.game_id,
                        place_name: info.place_name.clone(),
                        launch_place_name: info.launch_place_name.clone(),
                        team_create: info.team_create,
                        place_facts: info.place_facts.clone(),
                        version: info.bridge_version.clone(),
                        build_unix: info.bridge_build_unix,
                        ports: vec![connection.port],
                        pid: connection.studio_pid,
                    }),
                }
            }
        }
        let edit_place_names = entries
            .iter()
            .filter(|entry| entry.role == BRIDGE_ROLE_EDIT && !entry.place_name.is_empty())
            .map(|entry| (entry.runtime_id.clone(), entry.place_name.clone()))
            .collect::<HashMap<_, _>>();
        // Local test DataModels call themselves Place1 or Server; once their Edit
        // window is gone, the name it stamped into the launch still identifies them.
        for entry in &mut entries {
            match edit_place_names.get(&entry.launch_edit_runtime_id) {
                Some(place_name) => entry.place_name.clone_from(place_name),
                None if !entry.launch_place_name.is_empty() => {
                    entry.place_name = std::mem::take(&mut entry.launch_place_name);
                }
                None => {}
            }
        }
        entries.sort_by(|a, b| {
            (&a.place_name, &a.role, &a.player_name, &a.runtime_id).cmp(&(
                &b.place_name,
                &b.role,
                &b.player_name,
                &b.runtime_id,
            ))
        });
        entries
            .into_iter()
            .map(|mut entry| {
                entry.ports.sort_unstable();
                let mut object = serde_json::Map::new();
                if !entry.runtime_id.is_empty() {
                    object.insert("runtimeId".to_string(), json!(entry.runtime_id));
                }
                if !entry.launch_nonce.is_empty() {
                    object.insert("launchNonce".to_string(), json!(entry.launch_nonce));
                }
                if !entry.launch_edit_runtime_id.is_empty() {
                    object.insert(
                        "launchEditRuntimeId".to_string(),
                        json!(entry.launch_edit_runtime_id),
                    );
                }
                object.insert("role".to_string(), json!(entry.role));
                if !entry.player_name.is_empty() {
                    object.insert("playerName".to_string(), json!(entry.player_name));
                }
                if let Some(user_id) = entry.player_user_id {
                    object.insert("playerUserId".to_string(), json!(user_id));
                }
                if !entry.place_name.is_empty() {
                    object.insert("placeName".to_string(), json!(entry.place_name));
                }
                if !entry.place_facts.is_empty() {
                    object.insert("placeFacts".to_string(), json!(entry.place_facts));
                }
                if let Some(place_id) = entry.place_id {
                    object.insert("placeId".to_string(), json!(place_id));
                }
                if let Some(game_id) = entry.game_id {
                    object.insert("gameId".to_string(), json!(game_id));
                }
                let team_create = self
                    .team_create
                    .lock_recover()
                    .get(&entry.runtime_id)
                    .copied()
                    .or(entry.team_create);
                if let Some(team_create) = team_create.filter(|_| entry.role == BRIDGE_ROLE_EDIT) {
                    object.insert("teamCreate".to_string(), json!(team_create));
                }
                if let Some(project) = self.projects.lock_recover().get(&entry.runtime_id) {
                    object.insert("project".to_string(), json!(project));
                }
                if let Some(pid) = entry.pid {
                    object.insert("pid".to_string(), json!(pid));
                }
                object.insert("bridgeVersion".to_string(), json!(entry.version));
                object.insert("bridgeBuildUnix".to_string(), json!(entry.build_unix));
                object.insert("channels".to_string(), json!(entry.ports.len()));
                object.insert("ports".to_string(), json!(entry.ports));
                Value::Object(object)
            })
            .collect()
    }

    pub(crate) fn channel_count(&self) -> usize {
        self.channel_count_for_target(BridgeTarget::Main)
    }

    pub(crate) fn call_chunk(&self, method: &str, params: Value) -> Result<BridgeChunk> {
        self.call_chunk_for_target(method, params, default_method_target(method))
    }

    pub(crate) fn call_chunk_for_target(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
    ) -> Result<BridgeChunk> {
        let lease = self.active_request_lease();
        let allowed_after_cancel = bridge_request_allowed_after_cancel(method, &params);
        if !allowed_after_cancel && let Some(lease) = &lease {
            lease.ensure_active()?;
        }
        let runtime_pin = self.runtime_pin_for_selector(target, None)?;
        let (id, start) = self.next_call()?;
        let call_context = BridgeCallContext {
            id,
            method,
            params: &params,
            target,
            runtime_pin: &runtime_pin,
            start,
            response_deadline: Some(Instant::now() + bridge_response_timeout(method)),
            lease_id: bridge_request_lease_id(method, &params, lease.as_deref()),
            request_lease: if allowed_after_cancel {
                None
            } else {
                lease.clone()
            },
            cancel_request_id: lease
                .as_ref()
                .map(|_| self.next_id.fetch_add(1, Ordering::Relaxed)),
        };

        self.call_pinned_socket(
            &call_context,
            Self::call_on_socket_chunk,
            "Bridge chunk call",
        )
    }

    pub(crate) fn call_chunk_for_runtime(
        &self,
        method: &str,
        params: Value,
        target: BridgeTarget,
        runtime_id: &str,
    ) -> Result<BridgeChunk> {
        let lease = self.active_request_lease();
        let allowed_after_cancel = bridge_request_allowed_after_cancel(method, &params);
        if !allowed_after_cancel && let Some(lease) = &lease {
            lease.ensure_active()?;
        }
        let runtime_pin = RuntimePin {
            runtime_id: runtime_id.to_string(),
            exact: true,
        };
        let (id, start) = self.next_call()?;
        let call_context = BridgeCallContext {
            id,
            method,
            params: &params,
            target,
            runtime_pin: &runtime_pin,
            start,
            response_deadline: Some(Instant::now() + bridge_response_timeout(method)),
            lease_id: bridge_request_lease_id(method, &params, lease.as_deref()),
            request_lease: if allowed_after_cancel {
                None
            } else {
                lease.clone()
            },
            cancel_request_id: lease
                .as_ref()
                .map(|_| self.next_id.fetch_add(1, Ordering::Relaxed)),
        };

        self.call_pinned_socket(
            &call_context,
            Self::call_on_socket_chunk,
            "Bridge chunk call",
        )
    }

    fn next_call(&self) -> Result<(u64, usize)> {
        let total = self.channels.len();
        if total == 0 {
            bail!("No active bridge sockets");
        }
        Ok((
            self.next_id.fetch_add(1, Ordering::Relaxed),
            self.preferred_index.fetch_add(1, Ordering::Relaxed) % total,
        ))
    }

    pub(crate) fn studio_pid_for_runtime(
        &self,
        target: BridgeTarget,
        runtime_id: &str,
    ) -> Result<u32> {
        self.find_snapshot(|snapshot| {
            if !Self::role_matches_target(&snapshot.role_key, target)
                || snapshot.bridge_info.runtime_id != runtime_id
            {
                return None;
            }
            (snapshot.studio_pid)
                .or_else(|| Self::studio_pid_for_peer(&snapshot.peer, snapshot.port).ok())
        })
        .with_context(|| format!("No connected Studio bridge found for runtime {runtime_id}"))
    }

    pub(crate) fn runtime_id_for_studio_pid(
        &self,
        target: BridgeTarget,
        pid: u32,
    ) -> Result<String> {
        let mut matches = HashSet::new();
        for channel in &self.channels {
            for snapshot in Self::cached_channel_snapshots(channel) {
                if Self::role_matches_target(&snapshot.role_key, target)
                    && snapshot
                        .studio_pid
                        .or_else(|| Self::studio_pid_for_peer(&snapshot.peer, snapshot.port).ok())
                        == Some(pid)
                {
                    matches.insert(snapshot.bridge_info.runtime_id.clone());
                }
            }
        }
        match matches.len() {
            1 => Ok(matches.into_iter().next().expect("one runtime remains")),
            0 => bail!("Studio process {pid} has no connected edit bridge"),
            count => bail!("Studio process {pid} has {count} edit runtimes"),
        }
    }

    fn studio_pid_for_peer(peer: &str, bridge_port: u16) -> Result<u32> {
        let port = peer
            .rsplit(':')
            .next()
            .and_then(|value| value.parse::<u16>().ok())
            .with_context(|| format!("Could not parse peer port from '{peer}'"))?;
        pid_for_tcp_connection(port, bridge_port)
            .with_context(|| format!("Could not map bridge connection {peer} to Studio"))
    }

    pub(crate) fn call_on_socket_with_timeout(
        bridge_socket: &mut BridgeSocket,
        id: u64,
        method: &str,
        params: &Value,
        response_timeout: Option<Duration>,
        lease_id: Option<&str>,
    ) -> Result<Value> {
        match Self::request_on_socket(
            bridge_socket,
            id,
            method,
            params,
            response_timeout,
            lease_id,
        )? {
            BridgeResponse::Json(result) => Ok(result),
            BridgeResponse::Chunk(_) => {
                bail!("Bridge method {method} returned a raw chunk response unexpectedly");
            }
        }
    }

    fn call_on_socket_chunk(
        bridge_socket: &mut BridgeSocket,
        id: u64,
        method: &str,
        params: &Value,
        response_timeout: Option<Duration>,
        lease_id: Option<&str>,
    ) -> Result<BridgeChunk> {
        match Self::request_on_socket(
            bridge_socket,
            id,
            method,
            params,
            response_timeout,
            lease_id,
        )? {
            BridgeResponse::Chunk(chunk) => Ok(chunk),
            BridgeResponse::Json(result) => parse_bridge_chunk(result),
        }
    }

    fn request_on_socket(
        socket: &mut BridgeSocket,
        id: u64,
        method: &str,
        params: &Value,
        timeout: Option<Duration>,
        lease_id: Option<&str>,
    ) -> Result<BridgeResponse> {
        let _profile = crate::app::profile::span(&format!("bridge request {method}"));
        let timeout = timeout.unwrap_or_else(|| bridge_response_timeout(method));
        let _in_use =
            (socket.studio_pid).and_then(|pid| crate::studio::headless::note_use(pid, timeout));
        #[cfg(not(target_os = "macos"))]
        let _settings_change = socket
            .studio_pid
            .filter(|_| changes_unsaved_setting(&socket.role, method, params))
            .map(|pid| {
                let note = move || {
                    let _ = crate::studio::native::serializer::note_settings_change(pid);
                };
                note();
                OnDrop::new(note)
            });
        let started = Instant::now();
        if timeout.is_zero() {
            return Err(BridgeResponseTimeout(format!(
                "Bridge response timed out before {method}"
            ))
            .into());
        }
        let payload = Self::encode_request(socket, id, method, params, lease_id)?;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(BridgeResponseTimeout(format!(
                "Bridge response timed out before sending {method}"
            ))
            .into());
        }
        Self::configure_request_timeout(socket, remaining);
        Self::send_encoded_request(socket, method, payload)?;
        Self::read_response(
            socket,
            id,
            method,
            timeout.saturating_sub(started.elapsed()),
        )
    }

    pub(crate) fn configure_request_timeout(bridge_socket: &mut BridgeSocket, timeout: Duration) {
        bridge_socket
            .socket
            .get_ref()
            .set_read_timeout(Some(timeout));
        let _ = bridge_socket
            .socket
            .get_mut()
            .set_write_timeout(Some(timeout.min(Duration::from_secs(10))));
    }

    pub(crate) fn send_request(
        bridge_socket: &mut BridgeSocket,
        id: u64,
        method: &str,
        params: &Value,
        lease_id: Option<&str>,
    ) -> Result<()> {
        let payload = Self::encode_request(bridge_socket, id, method, params, lease_id)?;
        Self::send_encoded_request(bridge_socket, method, payload)
    }

    fn encode_request(
        bridge_socket: &BridgeSocket,
        id: u64,
        method: &str,
        params: &Value,
        lease_id: Option<&str>,
    ) -> Result<String> {
        let _profile = crate::app::profile::span(&format!("{method}: encode request"));
        #[derive(Serialize)]
        struct BridgeRequest<'a> {
            id: u64,
            session_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            lease_id: Option<&'a str>,
            method: &'a str,
            params: crate::settings::held::AsPayloads<'a>,
            #[serde(skip_serializing_if = "Option::is_none")]
            profile: Option<bool>,
        }

        let payload = serde_json::to_string(&BridgeRequest {
            id,
            session_id: &bridge_socket.request_session_id,
            lease_id,
            method,
            // Studio gets the payload a handle stands for.
            params: crate::settings::held::AsPayloads(params),
            profile: crate::app::profile::enabled().then_some(true),
        })?;
        Ok(payload)
    }

    fn send_encoded_request(
        bridge_socket: &mut BridgeSocket,
        method: &str,
        payload: String,
    ) -> Result<()> {
        let _profile =
            crate::app::profile::span(&format!("{method}: send {} request bytes", payload.len()));
        bridge_socket
            .socket
            .send(Message::Text(payload.into()))
            .with_context(|| {
                format!(
                    "Bridge send failed for method {method} on port {}",
                    bridge_socket.port
                )
            })?;
        Ok(())
    }

    pub(crate) fn read_response(
        bridge_socket: &mut BridgeSocket,
        id: u64,
        method: &str,
        timeout: Duration,
    ) -> Result<BridgeResponse> {
        let _profile = crate::app::profile::span(&format!("{method}: wait and receive response"));
        bridge_socket.emptied = false;
        let response_started = Instant::now();
        let deadline = Instant::now() + timeout;
        let mut checked = response_started;
        let mut unrelated_messages = 0usize;
        let mut cancel_sent = false;
        let mut cancel_acknowledged = false;
        let mut original_response: Option<Result<BridgeResponse>> = None;
        loop {
            if let Some(lease) = bridge_socket.active_request_lease.as_deref()
                && lease.continuation
                && lease.is_cancelled()
            {
                // This tail only reads accepted state. Abandon its socket and
                // journal the cancellation even when Studio cannot acknowledge.
                // Mutating requests retain the ordinary cancellation handshake.
                lease.ensure_active()?;
            }
            if cancel_acknowledged && let Some(response) = original_response.take() {
                return response;
            }
            if !cancel_sent
                && let Some(lease) = bridge_socket.active_request_lease.as_deref()
                && lease.is_cancelled()
            {
                let cancel_id = bridge_socket
                    .cancel_request_id
                    .context("Cancelled bridge request has no cancellation message id")?;
                Self::send_request(
                    bridge_socket,
                    cancel_id,
                    "cancelRequestLease",
                    &json!({ "leaseId": lease.id() }),
                    None,
                )?;
                cancel_sent = true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || checked.elapsed() >= BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT {
                checked = Instant::now();
                if !Self::studio_runs(bridge_socket.studio_pid) {
                    bail!("Bridge closed while waiting for {method}: its process has ended");
                }
            }
            if remaining.is_zero() {
                let shows = (bridge_socket.studio_pid)
                    .filter(|_| timeout >= ONLY_BUSY)
                    .and_then(shown_box)
                    .unwrap_or_else(|| "Studio is busy or shows a dialog".to_owned());
                return Err(BridgeResponseTimeout(format!(
                    "{method} timed out after {:.1} s on port {}: {shows}. See `rbx status`, then run the command again",
                    timeout.as_secs_f64(),
                    bridge_socket.port
                ))
                .into());
            }
            let poll_timeout = if bridge_socket.active_request_lease.is_some() {
                remaining.min(Duration::from_millis(5))
            } else {
                remaining.min(BRIDGE_QUICK_SOCKET_ATTEMPT_TIMEOUT)
            };
            bridge_socket
                .socket
                .get_ref()
                .set_read_timeout(Some(poll_timeout));
            let message = match bridge_socket.socket.read() {
                Ok(message) => message,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "Bridge read failed for method {method} on port {}",
                            bridge_socket.port
                        )
                    });
                }
            };
            match message {
                Message::Text(text) => {
                    let received = Instant::now();
                    let _decode = crate::app::profile::span(&format!(
                        "{method}: decode {} response bytes",
                        text.len()
                    ));
                    if text.starts_with("RBS2 ")
                        || text.starts_with("RBS3 ")
                        || text.starts_with("RBS4 ")
                        || text.starts_with("RBS5 ")
                    {
                        if let Some(header) = text
                            .strip_prefix("RBS5 ")
                            .and_then(|s| s.split_once('\n').map(|p| p.0))
                            && let Ok(metadata) = serde_json::from_str::<Value>(header)
                            && metadata["id"].as_u64() == Some(id)
                        {
                            crate::studio::native::timing::record_reply(
                                method,
                                response_started,
                                received,
                                &metadata["nativeProfile"],
                            );
                        }
                        if let Some((raw_id, chunk)) = parse_bridge_raw_chunk(text.to_string())? {
                            if raw_id != id {
                                unrelated_messages = unrelated_messages.saturating_add(1);
                                if unrelated_messages > MAX_BRIDGE_UNRELATED_MESSAGES {
                                    bail!(
                                        "Bridge sent too many unrelated responses while waiting for {method}"
                                    );
                                }
                                continue;
                            }
                            let response = Ok(BridgeResponse::Chunk(chunk));
                            if cancel_sent && !cancel_acknowledged {
                                original_response = Some(response);
                                continue;
                            }
                            return response;
                        }
                        continue;
                    }
                    let mut parsed: Value =
                        serde_json::from_str(text.as_str()).with_context(|| {
                            format!("Invalid bridge JSON message ({} bytes)", text.len())
                        })?;
                    if Self::capture_socket_notification(bridge_socket, &parsed) {
                        continue;
                    }
                    let msg_id = parsed.get("id").and_then(Value::as_u64);
                    if cancel_sent && msg_id == bridge_socket.cancel_request_id {
                        if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
                            let error = parsed
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("Studio rejected request cancellation");
                            bail!("Bridge cancellation failed while awaiting {method}: {error}");
                        }
                        cancel_acknowledged = true;
                        if let Some(response) = original_response.take() {
                            return response;
                        }
                        continue;
                    }
                    if msg_id != Some(id) {
                        unrelated_messages = unrelated_messages.saturating_add(1);
                        if unrelated_messages > MAX_BRIDGE_UNRELATED_MESSAGES {
                            bail!(
                                "Bridge sent too many unrelated responses while waiting for {method}"
                            );
                        }
                        continue;
                    }
                    let profile = (parsed.get_mut("result"))
                        .and_then(Value::as_object_mut)
                        .and_then(|result| result.remove("nativeProfile"));
                    crate::studio::native::timing::record_reply(
                        method,
                        response_started,
                        received,
                        &profile.unwrap_or_default(),
                    );
                    let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    let response = if ok {
                        let result = parsed
                            .as_object_mut()
                            .and_then(|object| object.remove("result"))
                            .unwrap_or(Value::Null);
                        Ok(BridgeResponse::Json(TestClock::note(result)))
                    } else {
                        let err = parsed
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("bridge error");
                        Err(anyhow::Error::new(BridgeApplicationError {
                            method: method.to_string(),
                            message: without_plugin_line(err).to_string(),
                        }))
                    };
                    if cancel_sent && !cancel_acknowledged {
                        original_response = Some(response);
                        continue;
                    }
                    return response;
                }
                Message::Ping(payload) => {
                    let _ = bridge_socket.socket.send(Message::Pong(payload));
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(frame) => {
                    let why = frame.map_or_else(
                        || "Studio was closed or restarted, or loaded its plugins again".into(),
                        |frame| frame.to_string(),
                    );
                    bail!("Bridge closed while waiting for {method}: {why}");
                }
            }
        }
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        for address in &self.listening {
            let _ = connect_here(address, Duration::from_millis(250));
        }
        {
            let cached = std::mem::take(&mut *self.verified_full_pushes.lock_recover());
            drop(cached);
            let relays = std::mem::take(&mut *self.live_attribute_relays.lock_recover());
            drop(relays);
        }
        for channel in &self.channels {
            let mut guard = channel.sockets.lock_recover();
            for (_, socket) in guard.drain() {
                socket.close();
            }
        }
    }
}

pub(crate) fn parse_bridge_raw_chunk(mut text: String) -> Result<Option<(u64, BridgeChunk)>> {
    if text.starts_with("RBS5 ") {
        let payload_index = text
            .find('\n')
            .context("Invalid profiled bridge frame: missing separator")?
            + 1;
        let mut metadata: Value = serde_json::from_str(&text[5..payload_index - 1])?;
        let id = metadata["id"]
            .as_u64()
            .context("Invalid profiled bridge frame id")?;
        metadata["chunk"] = Value::String(String::new());
        let mut chunk: BridgeChunk = serde_json::from_value(metadata)?;
        chunk.chunk = text.split_off(payload_index);
        validate_bridge_chunk(&chunk)?;
        return Ok(Some((id, chunk)));
    }
    let version = if text.starts_with("RBS4 ") {
        4
    } else if text.starts_with("RBS3 ") {
        3
    } else if text.starts_with("RBS2 ") {
        2
    } else {
        return Ok(None);
    };

    let payload_index = text
        .find('\n')
        .map(|index| index + 1)
        .with_context(|| "Invalid raw bridge frame: missing payload separator")?;
    let (
        id,
        start,
        next_start,
        total,
        plugin_server_ms,
        plugin_encode_ms,
        serialization_complete,
        payload_cache_hit,
        payload_hash,
        compression,
        uncompressed_bytes,
    ) = {
        let header = &text["RBS2 ".len()..payload_index - 1];
        let mut parts = header.split_whitespace();
        let id = parts
            .next()
            .with_context(|| "Invalid raw bridge frame: missing header fields")?
            .parse::<u64>()
            .context("Invalid raw bridge frame id")?;
        let start = parts
            .next()
            .with_context(|| "Invalid raw bridge frame: missing header fields")?
            .parse::<usize>()
            .context("Invalid raw bridge frame start")?;
        let next_start = parts
            .next()
            .with_context(|| "Invalid raw bridge frame: missing header fields")?
            .parse::<usize>()
            .context("Invalid raw bridge frame next start")?;
        let total = parts
            .next()
            .with_context(|| "Invalid raw bridge frame: missing header fields")?
            .parse::<usize>()
            .context("Invalid raw bridge frame total")?;
        let plugin_server_ms = parts.next().and_then(|value| value.parse::<f64>().ok());
        let plugin_encode_ms = parts.next().and_then(|value| value.parse::<f64>().ok());
        let serialization_complete = match parts.next() {
            Some("0") => false,
            Some("1") => true,
            Some(_) => bail!("Invalid raw bridge frame serialization state"),
            None => bail!("Invalid raw bridge frame: missing serialization state"),
        };
        let payload_cache_hit = if version == 3 || version == 4 {
            match parts.next() {
                Some("0") => false,
                Some("1") => true,
                Some(_) => bail!("Invalid raw bridge frame payload cache state"),
                None => bail!("Invalid raw bridge frame: missing payload cache state"),
            }
        } else {
            false
        };
        let payload_hash = if version == 3 || version == 4 {
            let value = parts
                .next()
                .filter(|value| !value.is_empty())
                .context("Invalid raw bridge frame: missing payload hash")?;
            (value != "-").then(|| value.to_string())
        } else {
            None
        };
        let compression = if version == 4 {
            Some(
                parts
                    .next()
                    .filter(|value| !value.is_empty())
                    .context("Invalid raw bridge frame: missing compression")?
                    .to_string(),
            )
        } else {
            None
        };
        let uncompressed_bytes = if version == 4 {
            Some(
                parts
                    .next()
                    .context("Invalid raw bridge frame: missing uncompressed size")?
                    .parse::<usize>()
                    .context("Invalid raw bridge frame uncompressed size")?,
            )
        } else {
            None
        };
        if parts.next().is_some() {
            bail!("Invalid raw bridge frame: too many header fields");
        }
        (
            id,
            start,
            next_start,
            total,
            plugin_server_ms,
            plugin_encode_ms,
            serialization_complete,
            payload_cache_hit,
            payload_hash,
            compression,
            uncompressed_bytes,
        )
    };
    let payload = text.split_off(payload_index);
    let chunk = BridgeChunk {
        start,
        next_start: if total == 0 { start } else { next_start },
        total,
        chunk: payload,
        plugin_server_ms,
        plugin_encode_ms,
        serialization_complete,
        payload_hash,
        payload_cache_hit,
        compression,
        uncompressed_bytes,
    };
    validate_bridge_chunk(&chunk)?;
    Ok(Some((id, chunk)))
}

/// Studio is only busy for as long as this, not held up by something.
const ONLY_BUSY: Duration = Duration::from_secs(3);

/// The window that a Studio which answers nothing shows.
fn shown_box(pid: u32) -> Option<String> {
    let hangs = crate::studio::hang_box::told(pid).map(str::to_owned);
    hangs.or_else(|| crate::daemon::questions::asked(pid))
}

/// What a command is told of a runtime that is connected and answers nothing.
fn silent_text(role: &str, pid: Option<u32>, silent: Duration) -> String {
    let (named, close) = pid.map_or_else(
        || (String::new(), "rbx sx".to_string()),
        |pid| (format!(" (pid {pid})"), format!("rbx sx --pid {pid}")),
    );
    let who = match role {
        BRIDGE_ROLE_PLAY_SERVER => "The Play server",
        BRIDGE_ROLE_PLAY_CLIENT => "The Play client",
        _ => "Studio",
    };
    let next = if let Some(pid) = pid.filter(|pid| crate::daemon::is_suspended(*pid)) {
        format!(
            "It is suspended: `kill -CONT {pid}` lets it go on with what was sent to it. `{close} --terminate` closes it without saving, and `rbx ro` opens the place again"
        )
    } else if silent < ONLY_BUSY {
        "It is busy or shows a dialog. See `rbx status`, then run the command again".to_owned()
    } else if let Some(stands) = pid.and_then(crate::studio::native::serializer::wine_stands) {
        stands
    } else if let Some(shows) = pid.and_then(shown_box) {
        format!("{shows}. `{close} --terminate` closes Studio without saving")
    } else {
        let (cause, next) = match who {
            "Studio" => (
                "It is frozen, or code that never yields blocks it",
                format!(
                    "`rbx status -w 60` waits until it answers, then run the command again. `{close} --terminate` closes it without saving, and `rbx ro` opens the place again"
                ),
            ),
            _ => (
                "It stands at a breakpoint (Resume in its window goes on), is frozen, or code that never yields blocks it",
                "Try again, or `rbx play -r` starts a new Play".to_string(),
            ),
        };
        let cause = overload().map_or_else(
            || cause.to_string(),
            |load| format!("{cause}, or it only waits for a processor. {load}"),
        );
        format!("{cause}. What was sent to it may still run. {next}")
    };
    format!(
        "{who}{named} has not answered for {} s. {next}",
        silent.as_secs().max(1)
    )
}

/// What to say when more work waits for this computer's processors than they
/// can do.
pub(crate) fn overload() -> Option<String> {
    #[cfg(unix)]
    {
        let cores = thread::available_parallelism().ok()?.get();
        let mut load = [0.0; 1];
        // SAFETY: getloadavg writes at most the one value asked for.
        let read = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        (read == 1 && load[0] > cores as f64).then(|| {
            format!(
                "This computer is overloaded, with work for {:.0} processors on its {cores}",
                load[0]
            )
        })
    }
    #[cfg(windows)]
    {
        use crate::system::processes::times;
        let (idle, total) = times()?;
        thread::sleep(Duration::from_millis(200));
        let (idle_after, total_after) = times()?;
        ((idle_after - idle) * 20.0 < total_after - total)
            .then(|| "This computer is overloaded: every processor is busy".to_string())
    }
}
