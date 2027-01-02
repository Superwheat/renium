use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::context as bound_context;
use super::reconcile::{
    AppliedEditorChanges, BaselineSide, ComparedInstead, Conflict, Coordinator, HeldBack,
    HoldsLastSync, LiveChanges, LiveRelay, PairConfiguration, PairIdentity, PairMode, PairSetup,
    StudioBeside, deferred_fields_error, edited_aside, files_beside_unreadable,
    files_that_cannot_go, follow_unkept, held_pull_proof, is_source_path, lost_with_a_store,
    make_ready_to_send, more_than_texts, push_project_delta, retry_where_studio_changed,
    sent_again, services_to_make_ready, settle_aside, studio_change_guard_from_state, unkept_note,
};
use super::runtime::{
    acknowledge_pulled_changes, automation_failure_ref, automation_pull_args, automation_push_args,
};
use super::{BoundContext, StudioReopenTarget};
use crate::app::output::{ensure_plugin_api_ok, log_global};
use crate::app::profile;
use crate::app::timing::{current_millis, elapsed_ms};
use crate::editor::paths::service_from_changed_path;
use crate::editor::sync::{StudioChangeGuard, StudioChangedBeforePush};
use crate::project::config;
use crate::project::package_links::{propagate_shared_links_from, shared_link_sources_touched};
use crate::snapshot::export::{
    PublishEntryState, PublishedProjectChanges, PullGuard, SendsOn, is_store_path,
};
use crate::studio::automation::sessions;
use crate::studio::bridge::{BridgeRequestLease, BridgeServer, BridgeTarget};
use crate::system::LockRecover;
use crate::system::contents;
use crate::system::files::{
    OnDrop, atomic_write_file, is_spelled_otherwise, reach, read_file_if_present, sha256_hex,
    unless_gone,
};
use crate::system::listing::{
    Kind, ListedOnce, Listing, is_apple_double, is_folder, list_again, stop_listing,
};
use crate::system::path_map::PathMap;
use crate::system::watch::{FileWatcher, Waker, watch_error};

const EVENT_DEBOUNCE: Duration = Duration::from_millis(10);
const SETTLE_QUIET_PERIOD: Duration = Duration::from_millis(100);
const STUDIO_PULL_SETTLE_LIMIT: Duration = Duration::from_secs(2);
/// How long after a file was saved a command still waits for its push.
const SAVED_FILES_LIMIT: Duration = Duration::from_secs(2);
const RESCAN_RETRY: Duration = Duration::from_millis(500);
const MAX_PUSH_RETRY_DELAY: Duration = Duration::from_secs(5);
/// How long Git may work before Live Sync says that it waits for it.
const GIT_WORK_NAMED: Duration = Duration::from_secs(5);
const SHARED_LINK_SETTLE: Duration = Duration::from_millis(500);
const ENABLED_FILE: &str = "live-watch-state.enabled";

#[path = "live_scripts.rs"]
mod scripts;
#[path = "live_terrain.rs"]
mod terrain;
const ENABLED_MARKER_VERSION: u8 = 1;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnabledMarker {
    version: u8,
    target: String,
}

pub(super) fn log_live_timing(label: &str, started: Instant) {
    log_global(
        4,
        format_args!("[renium] live {label}: {:.1}ms", elapsed_ms(started)),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    directory: bool,
    /// A symbolic link that is not followed.
    link: bool,
    length: u64,
    hash: u64,
}

/// What a `FileStamp` knows the contents with the digest `sha256` by.
fn content_hash(sha256: &str) -> u64 {
    let start = sha256.get(..16).unwrap_or_default();
    u64::from_str_radix(start, 16).unwrap_or_default()
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    running: bool,
    mode: String,
    pull_changes: bool,
    paused: bool,
    syncing: bool,
    pending_paths: Vec<String>,
    pushes: u64,
    pulls: u64,
    resolution_required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    auto_desynced_packages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_desynced_at_push: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    read_only_links_restored: Vec<Value>,
    /// What the start sent again, until something else is synced.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// Which stores the project lost, as long as they are missing.
    #[serde(skip)]
    missing_stores: Option<String>,
    /// Where Studio's changes stood at a pull that left only what waits for the
    /// stores of a project from before Renium: Live Sync is settled there.
    #[serde(skip_serializing_if = "Option::is_none")]
    left_for_stores: Option<u64>,
    /// The files the last pull that changed any wrote, and when.
    #[serde(skip)]
    wrote: Option<(Instant, Vec<PathBuf>)>,
    /// What Studio changed that no file of the project can say.
    #[serde(skip)]
    unheld: Vec<config::Unheld>,
    /// Whether there was such a change since both sides were compared whole.
    #[serde(skip)]
    differs: bool,
    /// Which symbolic links the project has.
    #[serde(skip)]
    links: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    terrain_observation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflicts: Option<Arc<Vec<Conflict>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    differences: Option<Vec<String>>,
}

/// How the error of a pull, or of waiting for one, begins.
const PULL_FAILED: &str = "Studio live sync failed: ";

impl Status {
    /// Takes what a comparison of both sides whole found.
    fn tell_unheld(&mut self, unheld: Vec<config::Unheld>) {
        self.differs = !unheld.is_empty();
        self.unheld = unheld;
    }

    /// Drops the error, and the last one with it unless the session holds back
    /// all it has.
    fn settle_error(&mut self) {
        self.error = None;
        if self.mode != PairMode::Verify.name() {
            (self.last_error, self.last_error_at) = (None, None);
        }
    }

    fn pull_failed(&self) -> bool {
        (self.error.as_ref()).is_some_and(|error| error.starts_with(PULL_FAILED))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginLiveStatus {
    running: bool,
    paused: bool,
    read_only: bool,
    resolution_required: bool,
    error: Option<String>,
}

impl Control {
    fn plugin_live_status(&self) -> PluginLiveStatus {
        let status = self.status.lock_recover();
        PluginLiveStatus {
            running: status.running,
            paused: status.paused,
            read_only: status.mode == "verify",
            resolution_required: status.resolution_required,
            error: status.error.clone(),
        }
    }
}

fn report_plugin_live_status(bridge: &BridgeServer, runtime_id: &str, status: &PluginLiveStatus) {
    if let Err(error) = send_plugin_live_status(bridge, runtime_id, status) {
        log_global(
            5,
            format_args!("[renium] live status display update failed: {error:#}"),
        );
    }
}

fn send_plugin_live_status(
    bridge: &BridgeServer,
    runtime_id: &str,
    status: &PluginLiveStatus,
) -> Result<()> {
    let result = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "compact": true, "start": false, "liveSyncStatus": status }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(1)),
    )?;
    ensure_plugin_api_ok(&result)
}

/// A collaborator as the lock names them: display name, user name and id.
fn collaborator_text(person: &Value) -> String {
    let id = person["userId"].as_u64().unwrap_or(0);
    let name = person["name"].as_str().unwrap_or_default();
    let display = person["displayName"].as_str().unwrap_or_default();
    match (name.is_empty(), display.is_empty() || display == name) {
        (true, _) if id > 0 => format!("user {id}"),
        (true, _) => "another collaborator".to_string(),
        (false, true) => format!("@{name} (user {id})"),
        (false, false) => format!("{display} (@{name}, user {id})"),
    }
}

/// The collaborator whose Renium runs Live Sync of a Team Create place, with
/// how long and on which Renium, or whose Rojo syncs it.
pub(crate) fn live_sync_holder_text(holder: &Value) -> String {
    let mut text = collaborator_text(holder);
    if let Some(program) = holder["program"].as_str() {
        text.push_str(&format!(", with {program}"));
    }
    let now = (crate::app::timing::current_millis() / 1000) as u64;
    if let Some(since) = holder["since"].as_u64().filter(|since| *since > 0) {
        let minutes = now.saturating_sub(since) / 60;
        text.push_str(&match minutes {
            0 => ", for under a minute".to_string(),
            1..=119 => format!(", for {minutes} min"),
            _ => format!(", for {} h", minutes / 60),
        });
    }
    if let Some(version) = holder["version"]
        .as_str()
        .filter(|version| !version.is_empty())
    {
        text.push_str(&format!(", Renium {version}"));
    }
    text
}

const STAYS_CONNECTED: &str = "One Renium at a time runs Live Sync of a Team Create place. This Studio stays connected and every other command works here (`rbx ps`, `rbx pl`, `rbx l`, Play); the holder's Live Sync carries a push into their files.";

/// Why this session does not run Live Sync of its Team Create place, from
/// the plugin's word on the place's Live Sync lock; None where it holds it or
/// the place is not in Team Create.
pub(crate) fn live_sync_refusal(lock: &Value) -> Option<String> {
    if lock["teamCreate"] != true || lock["held"] == true {
        return None;
    }
    let holder = lock.get("holder").filter(|holder| holder.is_object());
    Some(match (lock.get("lost").filter(|lost| lost.is_object()), holder) {
        (Some(_), Some(holder)) => format!(
            "Live Sync stopped here: {} took it over for this Team Create place. {STAYS_CONNECTED} `rbx lon --take-over` takes it back and ends theirs.",
            live_sync_holder_text(holder)
        ),
        (Some(_), None) => "Live Sync stopped here: a collaborator's Renium removed this session's claim on the Team Create place (a Renium older than 0.7.1 does that when its user takes the place over). `rbx lon` starts Live Sync again.".to_string(),
        (None, Some(holder)) if holder["program"] == "Rojo" => format!(
            "{} syncs this Team Create place with Rojo, and two syncs would overwrite each other. Ask them to press Disconnect in Rojo's panel, then run `rbx lon` again; every other command works here (`rbx ps`, `rbx pl`, `rbx l`, Play). `rbx lon --take-over` starts Live Sync all the same, but does not end theirs.",
            collaborator_text(holder)
        ),
        (None, Some(holder)) => format!(
            "Live Sync of this Team Create place runs in a collaborator's Renium: {}. {STAYS_CONNECTED} `rbx lon --take-over` moves Live Sync here and ends theirs.",
            live_sync_holder_text(holder)
        ),
        (None, None) => "This session's claim on Live Sync of the Team Create place did not hold; `rbx lon` claims it again.".to_string(),
    })
}

/// Claims Live Sync of the Edit window's place for this session where Studio
/// is tracked already: what Studio answers a start that claims it.
pub(crate) fn claim_live_sync(
    bridge: &BridgeServer,
    runtime_id: &str,
    shares_with_rojo: bool,
) -> Result<Value> {
    let result = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "compact": true,
            "start": false,
            "liveSyncLock": "acquire",
            "sharesWithRojo": shares_with_rojo,
            "nativeTerrainRelay": true,
        }),
        BridgeTarget::Edit,
        runtime_id,
        None,
    )?;
    ensure_plugin_api_ok(&result)?;
    Ok(result)
}

/// The collaborators connected through a Renium older than 0.7.1, which cannot
/// say whether its Live Sync runs, from the plugin's word on the lock.
pub(crate) fn older_sessions(lock: &Value) -> Vec<String> {
    (lock["olderSessions"].as_array())
        .map(|sessions| sessions.iter().map(collaborator_text).collect())
        .unwrap_or_default()
}

/// Gives up this session's claim after a Live Sync start that failed.
pub(crate) fn release_live_sync(bridge: &BridgeServer, runtime_id: &str) {
    let released = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "compact": true, "start": false, "liveSyncLock": "release" }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(5)),
    );
    if let Err(error) = released.and_then(|state| ensure_plugin_api_ok(&state)) {
        log_global(
            5,
            format_args!("[renium] live sync claim release failed: {error:#}"),
        );
    }
}

#[derive(Default)]
struct LivePushResult {
    accepted: PathMap<Option<PublishEntryState>>,
    auto_desynced_packages: Vec<String>,
    unchanged: bool,
    /// The files at which Studio deferred fields of the push, and what the
    /// session says of them.
    deferred: Option<(Vec<PathBuf>, String)>,
}

/// Holds the files at which Studio deferred fields of a push as files whose
/// push failed: pending, and pushed again once they change.
fn hold_deferred(
    deferred: &[PathBuf],
    captured: &PathMap<Option<FileStamp>>,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
) {
    for path in deferred {
        let attempted = match captured.get(path) {
            Some(attempted) => *attempted,
            None => stamp(path).unwrap_or(None),
        };
        baseline.remove(path);
        pending.insert(path.clone());
        blocked.insert(path.clone(), attempted);
    }
}

/// Holds the files of a push that failed until one of them changes, or only
/// those that `cannot` go, with the folders they are in: the others go again.
fn hold_failed(
    (paths, captured): (&[PathBuf], &PathMap<Option<FileStamp>>),
    cannot: &BTreeSet<PathBuf>,
    baseline: &PathMap<FileStamp>,
    blocked: &mut PathMap<Option<FileStamp>>,
) {
    let captured = |path: &PathBuf| captured.get(path).copied().flatten();
    let is_folder = |path: &&PathBuf| {
        let stamp = captured(path).or(baseline.get(*path).copied());
        stamp.is_some_and(|stamp| stamp.directory)
    };
    let (folders, files) = (paths.iter()).partition::<Vec<_>, _>(is_folder);
    let failed = files.into_iter();
    for path in failed.filter(|path| cannot.is_empty() || cannot.contains(*path)) {
        blocked.insert(path.clone(), captured(path));
    }
    for folder in folders {
        if blocked.at_and_below(folder).next().is_some() {
            blocked.insert(folder.clone(), captured(folder));
        }
    }
}

fn auto_desynced_packages(summary: &serde_json::Map<String, Value>) -> Vec<String> {
    summary
        .get("autoDesyncedPackages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

pub(super) fn joined<const N: usize>(notes: [Option<String>; N]) -> Option<String> {
    (notes.into_iter().flatten()).reduce(|said, more| format!("{said} {more}"))
}

fn record_successful_push(status: &mut Status, auto_desynced_packages: Vec<String>) {
    status.pushes = status.pushes.saturating_add(1);
    status.note = None;
    if !auto_desynced_packages.is_empty() {
        status.auto_desynced_packages = auto_desynced_packages;
        status.auto_desynced_at_push = Some(status.pushes);
    }
}

struct Control {
    stop: AtomicBool,
    observer_lease: Mutex<Option<Arc<BridgeRequestLease>>>,
    observer_thread: Mutex<Option<thread::JoinHandle<()>>>,
    /// Ends the wait of the session's worker for the next event.
    waker: OnceLock<Waker>,
    retry: AtomicBool,
    retry_pull: AtomicBool,
    review_settled: AtomicBool,
    reset: AtomicBool,
    pull_changes: AtomicBool,
    writes_enabled: AtomicBool,
    file_pause_count: AtomicU64,
    replace_hold: AtomicBool,
    generation: AtomicU64,
    /// When the session last did something that a wait for it to settle waits out.
    last_activity: Mutex<Instant>,
    file_changes: Mutex<FileChanges>,
    saved: Mutex<SavedFiles>,
    marks: AtomicUsize,
    saved_settled: Condvar,
    sync_active: Mutex<bool>,
    sync_idle: Condvar,
    reset_serial: Mutex<()>,
    reset_state: Mutex<ResetState>,
    reset_event: Condvar,
    root: PathBuf,
    status: Mutex<Status>,
    plugin_state: Mutex<Value>,
    studio_wait_error: Mutex<Option<String>>,
    terrain_observer: Mutex<terrain::Observer>,
    /// When the extension of an editor last asked how the session stands.
    editor_looked: Mutex<Option<Instant>>,
    /// While a thread opens scripts that Studio wants opened.
    opens_scripts: AtomicBool,
    finished: Mutex<bool>,
    finished_event: Condvar,
}

#[derive(Default)]
struct FileChanges {
    notified: BTreeSet<PathBuf>,
    queued: BTreeSet<PathBuf>,
    settled: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct ResetState {
    requested: u64,
    completed: u64,
    error: Option<String>,
    rebase: Option<RebaseRequest>,
}

enum Rebase {
    Captured(CapturedState),
    Published(Box<PublishedProjectChanges>),
}

struct RebaseRequest {
    value: Rebase,
    resume: bool,
}

pub(crate) struct CapturedState {
    full: bool,
    scopes: BTreeSet<PathBuf>,
    entries: PathMap<Option<FileStamp>>,
    /// The files that a push left to be sent.
    left: BTreeSet<PathBuf>,
}

impl CapturedState {
    /// What counts as sent after a push with that `answer`. Where a note says
    /// that some of what was captured may have stayed, that is only what the
    /// push sent beyond it, and the rest stays to be sent.
    pub(crate) fn sent_by(mut self, answer: &Value) -> Option<Self> {
        if (answer.as_object()).is_some_and(super::reconcile::push_applied_nothing) {
            return None;
        }
        if answer.get("note").is_some() {
            self.full = false;
            self.scopes.clear();
        }
        Some(self)
    }
}

impl Control {
    fn new(
        root: PathBuf,
        pull_changes: bool,
        files_paused: bool,
        mode: PairMode,
        resolution_required: bool,
    ) -> Self {
        Self {
            stop: AtomicBool::new(false),
            observer_lease: Mutex::new(None),
            observer_thread: Mutex::new(None),
            waker: OnceLock::new(),
            retry: AtomicBool::new(false),
            retry_pull: AtomicBool::new(false),
            review_settled: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            pull_changes: AtomicBool::new(pull_changes),
            writes_enabled: AtomicBool::new(mode.writes()),
            file_pause_count: AtomicU64::new(u64::from(files_paused)),
            replace_hold: AtomicBool::new(files_paused),
            generation: AtomicU64::new(0),
            last_activity: Mutex::new(Instant::now()),
            file_changes: Mutex::new(FileChanges::default()),
            saved: Mutex::default(),
            marks: AtomicUsize::default(),
            saved_settled: Condvar::new(),
            sync_active: Mutex::new(false),
            sync_idle: Condvar::new(),
            reset_serial: Mutex::new(()),
            reset_state: Mutex::new(ResetState::default()),
            reset_event: Condvar::new(),
            root,
            status: Mutex::new(Status {
                running: true,
                mode: mode.name().to_string(),
                pull_changes,
                paused: files_paused,
                resolution_required,
                ..Status::default()
            }),
            plugin_state: Mutex::new(json!({})),
            studio_wait_error: Mutex::new(None),
            terrain_observer: Mutex::new(terrain::Observer::default()),
            editor_looked: Mutex::new(None),
            opens_scripts: AtomicBool::new(false),
            finished: Mutex::new(false),
            finished_event: Condvar::new(),
        }
    }

    fn settle(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths = paths
            .into_iter()
            .map(|path| absolute(path, &self.root))
            .collect::<Vec<_>>();
        let mut changes = self.file_changes.lock_recover();
        for path in paths {
            changes.notified.remove(&path);
            changes.queued.remove(&path);
            changes.settled.insert(path);
        }
        drop(changes);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake();
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.get() {
            waker.wake();
        }
    }

    fn queue(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths = paths
            .into_iter()
            .map(|path| absolute(path, &self.root))
            .collect::<Vec<_>>();
        let mut changes = self.file_changes.lock_recover();
        for path in &paths {
            changes.notified.remove(path);
            changes.settled.remove(path);
            changes.queued.insert(path.clone());
        }
        drop(changes);
        let mut status = self.status.lock_recover();
        let mut pending = status
            .pending_paths
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        pending.extend(paths.iter().map(|path| {
            path.strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        }));
        status.pending_paths = pending.into_iter().collect();
        drop(status);
        self.notify_sync_state();
        self.wake();
    }

    fn notify_files(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut changes = self.file_changes.lock_recover();
        changes
            .notified
            .extend(paths.into_iter().map(|path| absolute(path, &self.root)));
        drop(changes);
        self.notify_sync_state();
        self.wake();
    }

    fn rebase_then_resume(&self, rebase: Rebase) -> Result<()> {
        self.rebase(rebase, true)
    }

    fn rebase_without_resume(&self, rebase: Rebase) -> Result<()> {
        self.rebase(rebase, false)
    }

    fn rebase(&self, rebase: Rebase, resume: bool) -> Result<()> {
        let _serial = self.reset_serial.lock_recover();
        *self.file_changes.lock_recover() = FileChanges::default();
        let sequence = {
            let mut state = self.reset_state.lock_recover();
            state.requested = state.requested.saturating_add(1);
            state.error = None;
            state.rebase = Some(RebaseRequest {
                value: rebase,
                resume,
            });
            state.requested
        };
        self.reset.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake();
        let mut state = self.reset_state.lock_recover();
        while state.completed < sequence {
            // A session that ended reads the files anew when it starts again.
            if *self.finished.lock_recover() {
                self.release_pause();
                return Ok(());
            }
            state = self
                .reset_event
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if let Some(error) = state.error.take() {
            anyhow::bail!(error);
        }
        Ok(())
    }

    fn take_rebase(&self) -> Option<(u64, RebaseRequest)> {
        let mut state = self.reset_state.lock_recover();
        let sequence = state.requested;
        state.rebase.take().map(|rebase| (sequence, rebase))
    }

    fn complete_reset(&self, sequence: u64, error: Option<String>) {
        let mut state = self.reset_state.lock_recover();
        state.completed = sequence;
        state.error = error;
        drop(state);
        self.reset_event.notify_all();
    }

    fn retry(&self) {
        self.retry.store(true, Ordering::Release);
        self.status.lock_recover().error = None;
        self.notify_sync_state();
        self.wake();
    }

    /// What came of recording a push or pull as the last sync: where that
    /// decided the last open conflict, the session compares both sides and
    /// goes on.
    fn note_recorded(&self, settled: &Result<bool>) {
        match settled {
            Ok(true) => {
                self.review_settled.store(true, Ordering::Release);
                self.set_resolution_required(false);
                self.clear_error();
            }
            Ok(false) => {}
            Err(error) => {
                self.set_mode(PairMode::Verify);
                self.fail(format!(
                    "Live sync could not record the shared state: {error:#}"
                ));
            }
        }
    }

    fn set_pull_changes(&self, pull_changes: bool) {
        let changed = self.pull_changes.swap(pull_changes, Ordering::AcqRel) != pull_changes;
        self.status.lock_recover().pull_changes = pull_changes;
        if changed && pull_changes {
            self.retry_pull.store(true, Ordering::Release);
        }
        if changed {
            self.notify_sync_state();
            self.wake();
        }
    }

    fn set_mode(&self, mode: PairMode) {
        self.writes_enabled.store(mode.writes(), Ordering::Release);
        self.status.lock_recover().mode = mode.name().to_string();
    }

    /// Whether the session sends file edits to Studio by itself: it runs,
    /// writes, is not paused or stopping, has not stopped on an error and
    /// waits for no decision.
    fn delivers_file_edits(&self) -> bool {
        let status = self.status.lock_recover();
        status.running
            && !status.paused
            && !status.resolution_required
            && status.error.is_none()
            && !self.stop.load(Ordering::Acquire)
            && self.writes_enabled.load(Ordering::Acquire)
    }

    fn set_resolution_required(&self, required: bool) {
        let mut status = self.status.lock_recover();
        if status.resolution_required != required {
            status.resolution_required = required;
            drop(status);
            self.notify_sync_state();
        }
    }

    fn pause(&self) {
        self.file_pause_count.fetch_add(1, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.status.lock_recover().paused = true;
        self.notify_sync_state();
        let mut active = self.sync_active.lock_recover();
        while *active {
            active = self
                .sync_idle
                .wait(active)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Replaces only this session's own hold; holds taken by an in-flight
    /// pull or acknowledgement stay counted.
    fn replace_pause(&self, paused: bool) {
        self.file_pause_count.fetch_add(1, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.status.lock_recover().paused = true;
        self.notify_sync_state();
        let mut active = self.sync_active.lock_recover();
        while *active {
            active = self
                .sync_idle
                .wait(active)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let previously_held = self.replace_hold.swap(paused, Ordering::AcqRel);
        let release = 1 + u64::from(previously_held) - u64::from(paused);
        let remaining = self
            .file_pause_count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(release))
            })
            .map_or(0, |count| count.saturating_sub(release));
        self.status.lock_recover().paused = remaining > 0;
        self.notify_sync_state();
        self.wake();
    }

    fn resume(&self, paths: impl IntoIterator<Item = PathBuf>) {
        self.settle(paths);
        self.release_pause();
    }

    fn release_pause(&self) {
        let previous = self
            .file_pause_count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(1))
            })
            .unwrap_or(0);
        self.status.lock_recover().paused = previous > 1;
        self.notify_sync_state();
        self.wake();
    }

    fn begin_sync(&self, generation: u64) -> Option<SyncActivity<'_>> {
        if self.file_pause_count.load(Ordering::Acquire) > 0 {
            return None;
        }
        let mut active = self.sync_active.lock_recover();
        if self.file_pause_count.load(Ordering::Acquire) > 0
            || self.generation.load(Ordering::Acquire) != generation
        {
            return None;
        }
        *active = true;
        self.status.lock_recover().syncing = true;
        Some(SyncActivity { control: self })
    }

    /// Waits until the files saved by now are read, nothing is left to sync
    /// and nothing went on for the quiet period, which begins when it was
    /// `asked` at the earliest.
    fn wait_settled(&self, asked: Instant, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mark = self.mark();
        let mut active = self.sync_active.lock_recover();
        loop {
            let is_read = self.saved.lock_recover().read >= mark;
            let status = self.status.lock_recover();
            let plugin = self.plugin_state.lock_recover();
            let plugin_pending = studio_has_pending_changes(&plugin)
                && !waits_for_stores(status.left_for_stores, &plugin);
            let settled = is_read
                && !*active
                && !status.paused
                && status.pending_paths.is_empty()
                && !plugin_pending
                && !self.review_settled.load(Ordering::Acquire);
            let cannot_progress = !status.running
                || status.paused
                || status.error.is_some()
                || status.resolution_required
                || (plugin_pending && !self.pull_changes.load(Ordering::Acquire));
            drop(plugin);
            drop(status);
            if cannot_progress {
                return false;
            }
            let quiet_since = (*self.last_activity.lock_recover()).max(asked);
            let quiet_left = SETTLE_QUIET_PERIOD.saturating_sub(quiet_since.elapsed());
            if settled && quiet_left.is_zero() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                log_global(
                    5,
                    format_args!(
                        "[renium] live settle deadline: active={} daemon={} plugin={}",
                        *active,
                        self.snapshot(),
                        self.plugin_snapshot()
                    ),
                );
                return false;
            }
            let wait_for = remaining.min(if settled {
                quiet_left
            } else {
                SETTLE_QUIET_PERIOD
            });
            (active, _) = self
                .sync_idle
                .wait_timeout(active, wait_for)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Waits until the files saved by now are in Studio: what runs there next
    /// finds them, and holds back no push of them while it runs. A push that
    /// failed or may not go is not waited for, nor one that waits since long.
    /// While another command held Studio, until `free`, none could go, and the
    /// news of a file may still be unread.
    fn wait_for_saved_files(&self, free: Option<Instant>) {
        let mark = free.map_or(0, |_| self.mark());
        let mut saved = self.saved.lock_recover();
        while saved.since.is_some() || saved.read < mark {
            let waited = saved
                .since
                .max(free)
                .map_or(Duration::MAX, |at| at.elapsed());
            let remaining = SAVED_FILES_LIMIT.saturating_sub(waited);
            if remaining.is_zero() || !self.delivers_file_edits() {
                return;
            }
            (saved, _) = self
                .saved_settled
                .wait_timeout(saved, remaining)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Puts a mark behind the news of files that came so far; 0 where none fits.
    fn mark(&self) -> usize {
        let mark = self.marks.fetch_add(1, Ordering::Relaxed) + 1;
        let waker = self.waker.get();
        if waker.is_some_and(|waker| waker.mark(mark)) {
            mark
        } else {
            0
        }
    }

    fn has_read(&self, mark: usize) {
        let mut saved = self.saved.lock_recover();
        if saved.read < mark {
            saved.read = mark;
            drop(saved);
            self.saved_settled.notify_all();
            self.sync_idle.notify_all();
        }
    }

    fn notify_sync_state(&self) {
        *self.last_activity.lock_recover() = Instant::now();
        self.sync_idle.notify_all();
        self.saved_settled.notify_all();
    }

    fn snapshot(&self) -> Value {
        let mut status = self.status.lock_recover().clone();
        status.last_error.take_if(|_| status.error.is_some());
        let notes = [
            &mut status.note,
            &mut status.missing_stores,
            &mut config::unheld_note(&status.unheld),
            &mut status.links,
        ];
        status.note = joined(notes.map(Option::take));
        json!(status)
    }

    fn set_plugin_state(&self, state: Value) {
        let mut current = self.plugin_state.lock_recover();
        if state["runtimeId"].as_str() == current["runtimeId"].as_str()
            && state["snapshotSeq"]
                .as_u64()
                .zip(current["snapshotSeq"].as_u64())
                .is_some_and(|(incoming, retained)| incoming < retained)
        {
            log_global(
                5,
                format_args!(
                    "[renium] live ignored stale Studio snapshot: {} < {}",
                    state["snapshotSeq"], current["snapshotSeq"]
                ),
            );
            return;
        }
        let changed = !current["runtimeId"].is_null()
            && studio_sync_activity(&state) != studio_sync_activity(&current);
        log_global(
            5,
            format_args!(
                "[renium] live cached Studio state: snapshot={} seq={} pending={} dirty={}",
                state["snapshotSeq"], state["seq"], state["pendingChanges"], state["dirtyServices"]
            ),
        );
        *current = state;
        drop(current);
        if changed {
            self.notify_sync_state();
        }
    }

    fn plugin_snapshot(&self) -> Value {
        self.plugin_state.lock_recover().clone()
    }

    fn update_pending(&self, pending: &BTreeSet<PathBuf>) {
        let mut saved = self.saved.lock_recover();
        saved.since = (!pending.is_empty()).then(|| saved.since.unwrap_or_else(Instant::now));
        drop(saved);
        self.saved_settled.notify_all();
        self.status.lock_recover().pending_paths = pending
            .iter()
            .map(|path| {
                path.strip_prefix(&self.root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        self.notify_sync_state();
    }

    fn fail(&self, error: String) {
        self.fail_with_review(error, Arc::default(), Vec::new());
    }

    /// Fails with what waits for a decision: open conflicts, or verify
    /// mode's differences.
    fn fail_with_review(
        &self,
        error: String,
        conflicts: Arc<Vec<Conflict>>,
        differences: Vec<String>,
    ) {
        log_global(3, format_args!("[renium] live sync error: {error}"));
        let mut status = self.status.lock_recover();
        status.last_error = Some(error.clone());
        status.last_error_at = Some((crate::app::timing::current_millis() / 1000) as u64);
        status.error = Some(error);
        status.conflicts = (!conflicts.is_empty()).then_some(conflicts);
        status.differences = (!differences.is_empty()).then_some(differences);
        drop(status);
        self.notify_sync_state();
    }

    fn clear_error(&self) {
        let mut status = self.status.lock_recover();
        status.settle_error();
        status.conflicts = None;
        status.differences = None;
        drop(status);
        self.notify_sync_state();
    }

    /// Drops the error once the files are well again. That of a pull stays until
    /// one goes through, which is tried again: what stopped it may be gone.
    fn clear_files_error(&self) {
        if self.status.lock_recover().pull_failed() {
            self.retry_pull.store(true, Ordering::Release);
        } else {
            self.clear_error();
        }
    }

    fn show_links(&self, project: &WatchProject, files: &PathMap<FileStamp>) {
        let links = (files.iter())
            .filter(|(_, stamp)| stamp.link)
            .map(|(path, _)| path.as_path());
        self.status.lock_recover().links = super::reconcile::link_message(&project.root, links);
    }

    /// A scan that went through makes up for what the watcher missed.
    fn clear_watcher_error(&self) {
        let error = self.status.lock_recover().error.clone();
        if let Some(error) = error.filter(|error| error.starts_with("Project watcher ")) {
            self.clear_error_if(&error);
        }
    }

    fn clear_error_if(&self, error: &str) {
        let mut status = self.status.lock_recover();
        if status.error.as_deref() != Some(error) {
            return;
        }
        status.settle_error();
        drop(status);
        self.notify_sync_state();
    }

    fn fail_studio_wait(&self, message: String) {
        *self.studio_wait_error.lock_recover() = Some(message.clone());
        self.fail(message);
    }

    /// For how long Studio may wait for a change before it answers. After a wait
    /// that failed it answers at once, or the error would outlast its cause.
    fn studio_wait_seconds(&self) -> f64 {
        if self.studio_wait_error.lock_recover().is_some() {
            return 0.0;
        }
        self.terrain_observer.lock_recover().wait_seconds()
    }

    fn clear_studio_wait_error(&self) {
        let expected = self.studio_wait_error.lock_recover().take();
        let mut status = self.status.lock_recover();
        if expected
            .as_ref()
            .is_some_and(|error| status.error.as_ref() == Some(error))
        {
            status.settle_error();
        }
    }

    fn finish(&self) {
        self.request_stop();
        if let Some(observer) = self.observer_thread.lock_recover().take()
            && observer.join().is_err()
        {
            self.fail("Live sync Studio observer panicked".to_string());
        }
        {
            let mut status = self.status.lock_recover();
            status.running = false;
            status.terrain_observation = None;
        }
        self.notify_sync_state();
        *self.finished.lock_recover() = true;
        self.finished_event.notify_all();
        self.reset_event.notify_all();
    }

    fn wait_finished(&self) {
        let mut finished = self.finished.lock_recover();
        while !*finished {
            finished = self
                .finished_event
                .wait(finished)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
        if let Some(lease) = self.observer_lease.lock_recover().as_ref() {
            lease.cancel();
        }
    }

    fn begin_studio_wait(&self) -> Result<Arc<BridgeRequestLease>> {
        static NEXT_OBSERVER: AtomicU64 = AtomicU64::new(0);
        let mut current = self.observer_lease.lock_recover();
        if self.stop.load(Ordering::Acquire) {
            bail!("Live sync Studio observer stopped");
        }
        // A disconnected socket cancels its last lease in Studio. A subsequent
        // wait must not reuse that lease, even when the same observer survives.
        let lease = Arc::new(BridgeRequestLease::new(format!(
            "live-{:x}-{:x}-{:x}",
            std::process::id(),
            current_millis(),
            NEXT_OBSERVER.fetch_add(1, Ordering::Relaxed),
        )));
        *current = Some(Arc::clone(&lease));
        Ok(lease)
    }

    fn stop_and_wait(&self) {
        self.request_stop();
        self.wait_finished();
    }
}

fn studio_has_pending_changes(state: &Value) -> bool {
    ["pendingChanges", "changeCount", "propertyChangeCount"]
        .iter()
        .any(|field| state[field].as_u64().unwrap_or(0) > 0)
        || state["dirtyServices"]
            .as_array()
            .is_some_and(|services| !services.is_empty())
}

/// Whether all that Studio has pending was `left` there until the project has
/// its stores again.
fn waits_for_stores(left: Option<u64>, studio: &Value) -> bool {
    left.is_some() && left == studio["seq"].as_u64()
}

/// Why Live Sync is not settled, from its daemon status and the Studio change
/// state (`Value::Null` ignores Studio-side changes); None when nothing is
/// pending and no pass is running.
pub(crate) fn unsettled_reason(daemon: &Value, studio: &Value) -> Option<String> {
    if daemon["running"].as_bool() != Some(true) {
        return None;
    }
    let error = daemon["error"].as_str().filter(|error| !error.is_empty());
    let paths = daemon["pendingPaths"]
        .as_array()
        .map(|paths| paths.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let pending = daemon["pendingCount"]
        .as_u64()
        .map_or(paths.len(), |count| count as usize)
        .max(paths.len());
    let reason = if daemon["resolutionRequired"].as_bool() == Some(true) {
        format!(
            "a conflict needs resolution ({}); `rbx lst` lists each conflict: decide them with rbx lon --resolve ID=studio|editor, or all with --prefer studio|editor",
            error.unwrap_or("Studio and project files changed the same content")
        )
    } else if let Some(error) = error {
        format!("Live Sync stopped on an error: {error}")
    } else if daemon["paused"].as_bool() == Some(true) {
        "file syncing is paused while another command writes project files".to_string()
    } else if daemon["syncing"].as_bool() == Some(true) {
        "a sync pass is still running".to_string()
    } else if pending > 0 {
        let noun = if pending == 1 { "change" } else { "changes" };
        let mut reason = format!("{pending} file {noun} not yet in Studio");
        if !paths.is_empty() {
            reason.push_str(": ");
            reason.push_str(&paths.iter().take(3).copied().collect::<Vec<_>>().join(", "));
            if pending > 3 {
                reason.push_str(&format!(" and {} more", pending - 3));
            }
        }
        reason
    } else if studio_has_pending_changes(studio)
        && !waits_for_stores(daemon["leftForStores"].as_u64(), studio)
    {
        if daemon["pullChanges"].as_bool() == Some(false) {
            "Studio has changes that Live Sync does not pull into files".to_string()
        } else {
            let reason = "Studio changes are still being pulled into files";
            (daemon["note"].as_str())
                .map_or_else(|| reason.into(), |note| format!("{reason}. {note}"))
        }
    } else {
        return None;
    };
    Some(
        match daemon["lastError"]
            .as_str()
            .filter(|last| error.is_none() && !last.is_empty())
        {
            Some(last) => format!("{reason}; last error: {last}"),
            None => reason,
        },
    )
}

/// Scripts to open and changed settings wait for an editor, not for a sync, but
/// an editor that follows the session has to hear of them.
fn studio_sync_activity(state: &Value) -> (Option<&str>, Option<u64>, bool, [u64; 2]) {
    (
        state["runtimeId"].as_str(),
        state["seq"].as_u64(),
        studio_has_pending_changes(state),
        ["editorActionCount", "runtimeSettingChangeCount"]
            .map(|field| state[field].as_u64().unwrap_or(0)),
    )
}

struct SyncActivity<'a> {
    control: &'a Control,
}

impl Drop for SyncActivity<'_> {
    fn drop(&mut self) {
        *self.control.sync_active.lock_recover() = false;
        self.control.status.lock_recover().syncing = false;
        self.control.notify_sync_state();
    }
}

#[derive(Default)]
pub(crate) struct Manager {
    sessions: Mutex<HashMap<String, Session>>,
    aliases: Mutex<HashMap<u64, SessionAlias>>,
    starts: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    transitions: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    next_session: AtomicU64,
    coordinator: Arc<Coordinator>,
    restore_failures: Mutex<HashMap<PathBuf, String>>,
}

#[derive(Clone, PartialEq, Eq)]
struct SessionAlias {
    key: String,
    session_id: u64,
}

struct Session {
    id: u64,
    control: Arc<Control>,
    runtime_id: Option<String>,
}

pub(crate) struct StartResult {
    pub(crate) status: Value,
    created: Option<SessionAlias>,
}

impl Manager {
    pub(crate) fn saved_studio_target(
        &self,
        context: &BoundContext,
    ) -> Result<Option<StudioReopenTarget>> {
        saved_studio_target_for_root(Path::new(&context.root))
    }

    pub(crate) fn saved_local_file(&self, context: &BoundContext) -> Result<Option<PathBuf>> {
        self.coordinator.saved_local_file(context)
    }

    /// Held while Live Sync of the project at `root` starts or stops.
    pub(crate) fn transition_lock(&self, root: &Path) -> Arc<Mutex<()>> {
        let mut transitions = self.transitions.lock_recover();
        Arc::clone(transitions.entry(root.to_path_buf()).or_default())
    }

    pub(crate) fn note_restore_failure(&self, context: &BoundContext, message: String) {
        self.restore_failures
            .lock_recover()
            .insert(enabled_path(Path::new(&context.root)), message);
    }

    pub(crate) fn clear_restore_failure(&self, context: &BoundContext) {
        self.restore_failures
            .lock_recover()
            .remove(&enabled_path(Path::new(&context.root)));
    }

    pub(crate) fn restore_failure(&self, context: &BoundContext) -> Option<String> {
        self.restore_failures
            .lock_recover()
            .get(&enabled_path(Path::new(&context.root)))
            .cloned()
    }

    pub(crate) fn ensure_target_available(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<()> {
        if let Some(owner) = self.coordinator.target_owner(context, bridge)? {
            bail!(
                "This Studio place is synced by another project folder, {owner}: run from that folder (the `cwd` of the call) to work on the same files, or stop its Live Sync there first"
            );
        }
        Ok(())
    }

    fn start_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut starts = self.starts.lock_recover();
        Arc::clone(
            starts
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }
    fn session_alias(&self, context_id: u64) -> Option<SessionAlias> {
        self.aliases.lock_recover().get(&context_id).cloned()
    }

    pub(crate) fn session_key(&self, context_id: u64) -> Option<String> {
        let alias = self.session_alias(context_id)?;
        self.sessions
            .lock_recover()
            .get(&alias.key)
            .filter(|session| session.id == alias.session_id)
            .map(|_| alias.key)
    }

    /// A session of this context that writes.
    #[cfg(test)]
    pub(crate) fn fixture_writing(&self, context_id: u64, root: &Path, runtime: Option<&str>) {
        let (key, session_id) = ("place".to_string(), 1);
        let control = Control::new(root.into(), true, false, PairMode::Reconcile, false);
        let session = Session {
            id: session_id,
            control: Arc::new(control),
            runtime_id: runtime.map(str::to_string),
        };
        self.sessions.lock_recover().insert(key.clone(), session);
        let alias = SessionAlias { key, session_id };
        self.aliases.lock_recover().insert(context_id, alias);
    }

    #[cfg(test)]
    pub(crate) fn fixture_waiting(&self, context_id: u64, file: &str) {
        let control = self.control(context_id).unwrap();
        (control.status.lock_recover().pending_paths).push(file.into());
    }

    pub(crate) fn note_editor(&self, context_id: u64) {
        if let Some(control) = self.control(context_id) {
            control.note_editor();
        }
    }

    fn control(&self, context_id: u64) -> Option<Arc<Control>> {
        let alias = self.session_alias(context_id)?;
        self.sessions
            .lock_recover()
            .get(&alias.key)
            .filter(|session| session.id == alias.session_id)
            .map(|session| Arc::clone(&session.control))
    }

    /// The session that runs for `root` with the Studio `runtime`, whatever its
    /// place was called as it began.
    fn running(&self, root: &Path, runtime: Option<&str>) -> Option<SessionAlias> {
        let sessions = self.sessions.lock_recover();
        let session = sessions.iter().find(|(_, session)| {
            session.control.root == root
                && session.runtime_id.as_deref() == runtime
                && session.control.status.lock_recover().running
                && !session.control.stop.load(Ordering::Acquire)
        });
        session.map(|(key, session)| SessionAlias {
            key: key.clone(),
            session_id: session.id,
        })
    }

    /// Ends the session with the Studio `runtime`, whose place `was` is `now`.
    /// One that is to run again is restored for that.
    pub(crate) fn leave_name(
        &self,
        root: &Path,
        runtime: &str,
        [was, now]: [&PairIdentity; 2],
    ) -> Result<()> {
        let transition = self.transition_lock(root);
        let _transition = transition.lock_recover();
        if let Some(alias) = self.running(root, Some(runtime)) {
            self.stop_session(&alias);
        }
        let path = enabled_path(root);
        match read_file_if_present(&path)? {
            Some(bytes) if enabled_marker_matches(&bytes, &was.target_key()) => {
                write_enabled(&path, now.target_key())
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn runs(&self, context: &BoundContext) -> bool {
        self.running(Path::new(&context.root), context.runtime_id.as_deref())
            .is_some()
    }

    pub(crate) fn attach(&self, context: &BoundContext) -> Result<bool> {
        crate::plugins::verify_place_lease(context.place_id, context.resource_lease.as_ref())?;
        let alias = self.running(Path::new(&context.root), context.runtime_id.as_deref());
        if let Some(alias) = alias {
            self.aliases.lock_recover().insert(context.id, alias);
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn start(
        &self,
        context: BoundContext,
        bridge: Arc<BridgeServer>,
        pull_changes: Option<bool>,
        (files_paused, reset_files_paused): (bool, bool),
        configuration: PairConfiguration,
        begun: Value,
    ) -> Result<StartResult> {
        let _listed = ListedOnce::of_request();
        let phase = Instant::now();
        if !configuration.decisions.is_empty() && self.attach(&context)? {
            let key = self.coordinator.pair_key(&context, &bridge)?;
            Coordinator::refuse_stale_decisions(&context, &key, &configuration.decisions)?;
        }
        let setup = self.coordinator.prepare(&context, &bridge, configuration)?;
        log_live_timing("startup pair preparation", phase);
        let pair_key = setup.key.clone();
        let mut release_owner = OnDrop::new(|| self.coordinator.release_target(&pair_key));
        let (mut result, captures) = crate::studio::native::capture::collect_reports(|| {
            self.start_prepared(
                context,
                bridge,
                pull_changes,
                (files_paused, reset_files_paused),
                setup,
                Some(begun),
            )
        });
        if let Ok(started) = &mut result
            && !captures.is_empty()
        {
            started.status["nativeCapture"] = json!(captures);
        }
        if result.is_ok() {
            release_owner.disarm();
        }
        result
    }

    fn start_prepared(
        &self,
        context: BoundContext,
        bridge: Arc<BridgeServer>,
        pull_changes: Option<bool>,
        (files_paused, reset_files_paused): (bool, bool),
        mut setup: PairSetup,
        begun: Option<Value>,
    ) -> Result<StartResult> {
        let total_started = Instant::now();
        log_global(
            5,
            format_args!(
                "[renium] live start prepared: cx={} pair={} reconcile={}",
                context.id, setup.key, setup.requires_reconcile
            ),
        );
        let start_lock = self.start_lock(&setup.key);
        let _start = start_lock.lock_recover();
        let mut sessions = self.sessions.lock_recover();
        while let Some((session_id, control, runtime_id)) =
            sessions.get(&setup.key).map(|session| {
                (
                    session.id,
                    Arc::clone(&session.control),
                    session.runtime_id.clone(),
                )
            })
        {
            let running = control.status.lock_recover().running;
            if running
                && !control.stop.load(Ordering::Acquire)
                && runtime_id == context.runtime_id
                && !setup.requires_reconcile
            {
                control.set_mode(setup.mode);
                control.set_resolution_required(setup.resolution_required);
                if let Some(pull_changes) = pull_changes {
                    control.set_pull_changes(pull_changes);
                }
                if reset_files_paused {
                    control.replace_pause(files_paused);
                } else if files_paused && control.file_pause_count.load(Ordering::Acquire) == 0 {
                    control.pause();
                }
                drop(sessions);
                self.aliases.lock_recover().insert(
                    context.id,
                    SessionAlias {
                        key: setup.key,
                        session_id,
                    },
                );
                return Ok(StartResult {
                    status: control.snapshot(),
                    created: None,
                });
            }
            drop(sessions);
            control.stop_and_wait();
            list_again();
            if begun.is_some()
                && let Some(runtime) = &context.runtime_id
            {
                // The comparison takes all that Studio changed until here.
                let taken = json!({ "start": false, "reset": true });
                super::reconcile::studio_change_state(&bridge, runtime, taken)?;
            }
            sessions = self.sessions.lock_recover();
            if sessions.get(&setup.key).is_some_and(|current| {
                current.id == session_id && Arc::ptr_eq(&current.control, &control)
            }) {
                sessions.remove(&setup.key);
            }
            drop(sessions);
            self.aliases
                .lock_recover()
                .retain(|_, alias| alias.key != setup.key || alias.session_id != session_id);
            sessions = self.sessions.lock_recover();
        }
        drop(sessions);
        if let Some(owner) = self.coordinator.claim_setup_target(&setup) {
            bail!(
                "This Studio place is synced by another project folder, {owner}: run from that folder (the `cwd` of the call) to work on the same files, or stop its Live Sync there first"
            );
        }
        let phase = Instant::now();
        let (terrain_observer, _step) = terrain::Observer::start(&context, &bridge, begun);
        retry_where_studio_changed(|| self.coordinator.reconcile(&context, &bridge, &mut setup))?;
        let moot_decisions = std::mem::take(&mut setup.moot_decisions);
        log_live_timing("startup reconcile", phase);
        let phase = Instant::now();
        let project = WatchedProject::open(&context)?;
        log_live_timing("startup watcher open", phase);
        let phase = Instant::now();
        let current = scan(&project)?;
        log_live_timing("startup filesystem scan", phase);
        let phase = Instant::now();
        let mut baseline = current.clone();
        // Files edited since the startup reconcile read them start out pending.
        let left = (&setup.key[..], &setup.unsynced_paths[..]);
        for path in unsynced_files(&self.coordinator, &context, left, (&project, &current))? {
            if is_store_path(&path) && !path.exists() {
                let gone = FileStamp {
                    directory: false,
                    link: false,
                    length: 0,
                    hash: 0,
                };
                baseline.insert(path, gone);
            } else {
                baseline.remove(&path);
            }
        }
        log_live_timing("startup baseline clone", phase);
        let control = Arc::new(Control::new(
            PathBuf::from(&context.root),
            pull_changes.unwrap_or(true),
            files_paused,
            setup.mode,
            setup.resolution_required,
        ));
        if let Some(error) = setup.error.clone() {
            control.fail_with_review(error, setup.conflicts.clone(), setup.differences.clone());
        }
        {
            let mut status = control.status.lock_recover();
            status.note = joined([sent_again(&context, &setup.identity)?, setup.note.take()]);
            status.tell_unheld(std::mem::take(&mut setup.unheld));
        }
        control.status.lock_recover().terrain_observation = terrain_observer.error.clone();
        *control.terrain_observer.lock_recover() = terrain_observer;
        let session_id = self.next_session.fetch_add(1, Ordering::Relaxed) + 1;
        let context_id = context.id;
        let runtime_id = context.runtime_id.clone();
        let pair_key = setup.key.clone();
        let worker_control = Arc::clone(&control);
        let coordinator = Arc::clone(&self.coordinator);
        let owner_coordinator = Arc::clone(&coordinator);
        let owner_key = pair_key.clone();
        let report_bridge = Arc::clone(&bridge);
        let report_runtime = runtime_id.clone();
        let (start_sender, start_receiver) = mpsc::sync_channel(0);
        thread::Builder::new()
            .name(format!("renium-live-{context_id}"))
            .spawn(move || {
                if start_receiver.recv().is_err() {
                    owner_coordinator.release_target(&owner_key);
                    worker_control.finish();
                    return;
                }
                crate::system::go_first();
                let _selection = bound_context::select_for_thread(&context);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(Worker {
                        context,
                        bridge,
                        project,
                        baseline,
                        current,
                        control: worker_control.clone(),
                        coordinator,
                        pair_key,
                    })
                })) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        log_global(5, format_args!("[renium] live worker failed: {error:#}"));
                        worker_control.fail(live_failure_message(&error));
                    }
                    Err(panic) => {
                        let message = panic
                            .downcast_ref::<&str>()
                            .map(|message| (*message).to_string())
                            .or_else(|| panic.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "unknown panic".to_string());
                        worker_control.fail(format!("Live sync watcher panicked: {message}"));
                    }
                }
                worker_control.request_stop();
                worker_control.status.lock_recover().running = false;
                if let Some(runtime_id) = report_runtime.as_deref() {
                    report_plugin_live_status(
                        &report_bridge,
                        runtime_id,
                        &worker_control.plugin_live_status(),
                    );
                }
                owner_coordinator.release_target(&owner_key);
                worker_control.finish();
            })
            .context("Failed to start live sync watcher")?;
        let session_key = setup.key;
        let session_alias = SessionAlias {
            key: session_key.clone(),
            session_id,
        };
        self.sessions.lock_recover().insert(
            session_key.clone(),
            Session {
                id: session_id,
                control: Arc::clone(&control),
                runtime_id,
            },
        );
        self.aliases
            .lock_recover()
            .insert(context_id, session_alias.clone());
        if start_sender.send(()).is_err() {
            self.stop_session(&session_alias);
            bail!("Live sync watcher stopped before startup");
        }
        log_live_timing("startup total", total_started);
        let mut status = control.snapshot();
        if !moot_decisions.is_empty() {
            status["mootDecisions"] = json!(moot_decisions);
        }
        Ok(StartResult {
            status,
            created: Some(session_alias),
        })
    }

    pub(crate) fn update_runtime_settings(
        &self,
        context: BoundContext,
        bridge: Arc<BridgeServer>,
        configuration: PairConfiguration,
    ) -> Result<Option<Value>> {
        let Some(control) = self.control(context.id) else {
            return Ok(None);
        };
        let setup = self.coordinator.prepare(&context, &bridge, configuration)?;
        log_global(
            5,
            format_args!(
                "[renium] live runtime settings: cx={} reconcile={}",
                context.id, setup.requires_reconcile
            ),
        );
        if !setup.requires_reconcile {
            return Ok(None);
        }
        let pull_changes = control.pull_changes.load(Ordering::Acquire);
        let files_paused = control.file_pause_count.load(Ordering::Acquire) > 0;
        self.start_prepared(
            context,
            bridge,
            Some(pull_changes),
            (files_paused, true),
            setup,
            None,
        )
        .map(|started| Some(started.status))
    }

    pub(crate) fn rollback_start(&self, started: &StartResult) {
        if let Some(alias) = &started.created {
            self.stop_session(alias);
        }
    }

    pub(crate) fn status(&self, context_id: u64) -> Value {
        self.control(context_id)
            .as_deref()
            .map_or_else(|| json!({ "running": false }), |control| control.snapshot())
    }

    pub(crate) fn plugin_status(&self, context_id: u64) -> Value {
        self.control(context_id)
            .as_deref()
            .map_or_else(|| json!({}), Control::plugin_snapshot)
    }

    pub(crate) fn set_plugin_status(&self, context_id: u64, state: Value) {
        if let Some(control) = self.control(context_id) {
            control.set_plugin_state(state);
        }
    }

    pub(crate) fn wait_settled(&self, context_id: u64, asked: Instant, timeout: Duration) -> bool {
        self.control(context_id)
            .as_deref()
            .is_some_and(|control| control.wait_settled(asked, timeout))
    }

    /// Whether the session knows that Studio moved since it answered `state`.
    pub(crate) fn studio_moved_since(&self, context_id: u64, state: &Value) -> bool {
        studio_sync_activity(&self.plugin_status(context_id)) != studio_sync_activity(state)
    }

    /// Before a command runs something in the Edit window of its project, which
    /// others held until `free` where it had to wait for them.
    pub(crate) fn wait_for_saved_files(&self, context_id: u64, free: Option<Instant>) {
        if let Some(control) = self.control(context_id) {
            control.wait_for_saved_files(free);
        }
    }

    pub(crate) fn set_enabled(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        enabled: bool,
    ) -> Result<()> {
        let path = enabled_path(Path::new(&context.root));
        if enabled {
            write_enabled(&path, self.coordinator.target_key(context, bridge)?)
        } else {
            reach(&path, |at| {
                unless_gone(crate::system::files::remove_file(at))
            })
            .map(drop)
        }
    }

    pub(crate) fn enabled(&self, context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
        let bytes = match fs::read(enabled_path(Path::new(&context.root))) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).context("Failed to read persisted Live Sync state"),
        };
        Ok(enabled_marker_matches(
            &bytes,
            &self.coordinator.target_key(context, bridge)?,
        ))
    }

    pub(crate) fn retry(&self, context_id: u64) -> Value {
        if let Some(control) = self.control(context_id) {
            control.retry();
        }
        self.status(context_id)
    }

    pub(crate) fn capture(
        &self,
        context: &BoundContext,
        paths: Option<&[PathBuf]>,
    ) -> Result<Option<CapturedState>> {
        if self.control(context.id).is_none() {
            return Ok(None);
        }
        let project = read_watch_project(context)?;
        let (full, scopes, entries) = if let Some(paths) = paths {
            let scopes = paths
                .iter()
                .cloned()
                .map(|path| absolute(path, &project.root))
                .collect::<BTreeSet<_>>();
            let paths = scopes.iter().cloned().collect::<Vec<_>>();
            let entries = capture_pending(&project, &PathMap::new(), &paths)?;
            (false, scopes, entries)
        } else {
            (
                true,
                BTreeSet::new(),
                scan(&project)?
                    .into_iter()
                    .map(|(path, stamp)| (path, Some(stamp)))
                    .collect(),
            )
        };
        Ok(Some(CapturedState {
            full,
            scopes,
            entries,
            left: BTreeSet::new(),
        }))
    }

    pub(crate) fn discard(&self, context: &BoundContext, bridge: &BridgeServer) -> Result<Value> {
        if let Some(control) = self.control(context.id) {
            // The discarded file edits become the shared baseline for their
            // paths: the next comparison counts them as synchronized, so a
            // Studio value that differs is Studio's own change and is pulled.
            let discarded = control
                .status
                .lock_recover()
                .pending_paths
                .iter()
                .map(|path| control.root.join(path))
                .collect::<Vec<_>>();
            control.pause();
            let captured = match self.capture(context, Some(&discarded)) {
                Ok(Some(captured)) => captured,
                Ok(None) => {
                    control.release_pause();
                    return Ok(self.status(context.id));
                }
                Err(error) => {
                    control.release_pause();
                    return Err(error);
                }
            };
            if discarded.is_empty() {
                control.rebase_then_resume(Rebase::Captured(captured))?;
            } else {
                return self.acknowledge_then_resume(
                    context,
                    bridge,
                    captured,
                    BaselineSide::Editor,
                );
            }
        }
        Ok(self.status(context.id))
    }

    pub(crate) fn settle(&self, context_id: u64, paths: impl IntoIterator<Item = PathBuf>) {
        if let Some(control) = self.control(context_id) {
            control.settle(paths);
        }
    }

    pub(crate) fn queue(&self, context_id: u64, paths: impl IntoIterator<Item = PathBuf>) -> Value {
        if let Some(control) = self.control(context_id) {
            control.queue(paths);
        }
        self.status(context_id)
    }

    pub(crate) fn notify_files(
        &self,
        context_id: u64,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Value {
        if let Some(control) = self.control(context_id) {
            control.notify_files(paths);
        }
        self.status(context_id)
    }

    pub(crate) fn rebase_then_resume(
        &self,
        context_id: u64,
        captured: CapturedState,
    ) -> Result<Value> {
        if let Some(control) = self.control(context_id) {
            control.rebase_then_resume(Rebase::Captured(captured))?;
        }
        Ok(self.status(context_id))
    }

    pub(crate) fn acknowledge_then_resume(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        captured: CapturedState,
        side: BaselineSide,
    ) -> Result<Value> {
        self.acknowledge_then_resume_inner(context, bridge, captured, side, false)
    }

    pub(crate) fn acknowledge_then_resume_with_gate_held(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        captured: CapturedState,
        side: BaselineSide,
    ) -> Result<Value> {
        self.acknowledge_then_resume_inner(context, bridge, captured, side, true)
    }

    fn acknowledge_then_resume_inner(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        mut captured: CapturedState,
        side: BaselineSide,
        request_gate_held: bool,
    ) -> Result<Value> {
        let full = captured.full;
        let paths = captured.scopes.iter().cloned().collect::<Vec<_>>();
        if let Some(control) = self.control(context.id) {
            let result = (|| {
                let (settled, left) = if full {
                    log_global(
                        5,
                        format_args!("[renium] reconcile reason: full acknowledgment"),
                    );
                    if !request_gate_held {
                        bail!("Full push acknowledgment requires the bridge request gate");
                    }
                    let key = self
                        .session_key(context.id)
                        .context("Live sync has no reconciliation context")?;
                    self.coordinator
                        .record_full_editor_push_with_gate_held(context, &key, bridge)?
                } else if let Some(key) = self.session_key(context.id) {
                    self.coordinator
                        .advance_baseline(context, bridge, &key, &paths, side)?
                } else {
                    return Ok(false);
                };
                captured.left = left.iter().map(|path| control.root.join(path)).collect();
                Ok(settled)
            })();
            if let Err(error) = control.rebase_without_resume(Rebase::Captured(captured)) {
                control.set_mode(PairMode::Verify);
                control.fail(format!(
                    "Live sync could not rebase its file watcher: {error:#}"
                ));
                control.release_pause();
                return Err(error);
            }
            control.note_recorded(&result);
            control.release_pause();
            result?;
        }
        Ok(self.status(context.id))
    }

    pub(crate) fn reconcile_then_resume(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        mut published: PublishedProjectChanges,
    ) -> Result<Value> {
        let pulled = published.take_pulled();
        published.previous = None;
        if let Some(control) = self.control(context.id) {
            control.status.lock_recover().read_only_links_restored =
                published.read_only_links_restored.clone();
            if let Err(error) =
                control.rebase_without_resume(Rebase::Published(Box::new(published)))
            {
                control.set_mode(PairMode::Verify);
                control.fail(format!(
                    "Live sync could not rebase its file watcher: {error:#}"
                ));
                control.release_pause();
                return Err(error);
            }
            let result = if let Some(key) = self.session_key(context.id) {
                self.coordinator
                    .advance_pulled_baseline(context, bridge, &key, pulled)
            } else {
                Ok(false)
            };
            control.note_recorded(&result);
            control.release_pause();
            result?;
        }
        Ok(self.status(context.id))
    }

    pub(crate) fn has_session(&self, context_id: u64) -> bool {
        self.control(context_id).is_some()
    }

    /// Whether Live Sync writes Studio changes of this context into the
    /// files: a running session in reconcile mode whose pulls are enabled.
    pub(crate) fn pulls_studio_changes(&self, context_id: u64) -> bool {
        self.control(context_id).is_some_and(|control| {
            control.status.lock_recover().running
                && control.writes_enabled.load(Ordering::Acquire)
                && control.pull_changes.load(Ordering::Acquire)
        })
    }

    /// Whether Live Sync sends this context's file edits to Studio by itself.
    pub(crate) fn delivers_file_edits(&self, context_id: u64) -> bool {
        self.control(context_id)
            .is_some_and(|control| control.delivers_file_edits())
    }

    /// Which files the session wrote a moment ago, for a pull after it that
    /// finds nothing new.
    pub(crate) fn wrote_lately(&self, context_id: u64) -> Option<String> {
        const LATELY: Duration = Duration::from_secs(600);
        let control = self.control(context_id)?;
        let status = control.status.lock_recover();
        let (at, files) = status.wrote.as_ref()?;
        let ago = at.elapsed();
        (ago < LATELY).then(|| {
            format!(
                "The files have Studio's changes already: Live Sync wrote {} {} s ago.",
                super::reconcile::named_paths(files),
                ago.as_secs()
            )
        })
    }

    pub(crate) fn note_pull(&self, context_id: u64) {
        if let Some(control) = self.control(context_id) {
            control.status.lock_recover().pulls += 1;
            control.notify_sync_state();
        }
    }

    pub(crate) fn pause(&self, context_id: u64) -> Value {
        if let Some(control) = self.control(context_id) {
            control.pause();
        }
        self.status(context_id)
    }

    pub(crate) fn resume(
        &self,
        context_id: u64,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Value {
        if let Some(control) = self.control(context_id) {
            control.resume(paths);
        }
        self.status(context_id)
    }

    /// Keeps the last sync of the stopped session `key` as the baseline for
    /// the commands after it, where Studio and the files still hold it. `stop`
    /// ends Studio's tracking, and is not called where nothing can be kept.
    pub(crate) fn hold_last_sync(
        &self,
        context: &BoundContext,
        key: &str,
        bridge: &BridgeServer,
        stop: &mut dyn FnMut() -> Result<Value>,
    ) {
        let studio = (context, bridge);
        hold_last_sync(&self.coordinator, studio, key, (Some(stop), true, None));
    }

    pub(crate) fn stop(&self, context_id: u64) -> Value {
        let Some(alias) = self.session_alias(context_id) else {
            return json!({ "running": false });
        };
        self.stop_session(&alias)
    }

    /// Stops what is left of the sessions of `root` whose Studio is gone.
    pub(crate) fn stop_ended(&self, root: &Path, bridge: &BridgeServer) -> Value {
        let ended = (self.sessions.lock_recover().iter())
            .filter(|(_, session)| {
                let runtime = session.runtime_id.as_deref();
                session.control.root == root && runtime.is_some_and(|it| bridge.studio_ended(it))
            })
            .map(|(key, session)| SessionAlias {
                key: key.clone(),
                session_id: session.id,
            })
            .collect::<Vec<_>>();
        for alias in &ended {
            self.stop_session(alias);
        }
        json!({ "running": false })
    }

    fn stop_session(&self, alias: &SessionAlias) -> Value {
        let session = {
            self.sessions
                .lock_recover()
                .get(&alias.key)
                .filter(|session| session.id == alias.session_id)
                .map(|session| Arc::clone(&session.control))
        };
        if let Some(control) = session {
            control.stop_and_wait();
            let mut sessions = self.sessions.lock_recover();
            if sessions.get(&alias.key).is_some_and(|current| {
                current.id == alias.session_id && Arc::ptr_eq(&current.control, &control)
            }) {
                sessions.remove(&alias.key);
            }
            drop(sessions);
            self.aliases
                .lock_recover()
                .retain(|_, current| current != alias);
            let mut stopped = control.snapshot();
            if let Some(object) = stopped.as_object_mut()
                && let Some(error) = object.remove("error")
            {
                object.insert("previousError".to_string(), error);
            }
            stopped
        } else {
            self.aliases
                .lock_recover()
                .retain(|_, current| current != alias);
            json!({ "running": false })
        }
    }

    pub(crate) fn cancel(&self, context_id: u64) {
        let mut aliases = self.aliases.lock_recover();
        let Some(alias) = aliases.remove(&context_id) else {
            return;
        };
        let still_shared = aliases.values().any(|current| current == &alias);
        drop(aliases);
        if !still_shared {
            self.stop_session(&alias);
        }
    }
}

fn enabled_path(root: &Path) -> PathBuf {
    root.join(".renium").join(ENABLED_FILE)
}

/// Whether the Live Sync of a project was turned on and not off since.
pub(crate) fn is_wanted(root: &Path) -> bool {
    enabled_path(root).is_file()
}

fn write_enabled(path: &Path, target: String) -> Result<()> {
    let marker = EnabledMarker {
        version: ENABLED_MARKER_VERSION,
        target,
    };
    atomic_write_file(path, &serde_json::to_vec(&marker)?)
}

pub(crate) fn saved_studio_target_for_root(root: &Path) -> Result<Option<StudioReopenTarget>> {
    let path = enabled_path(root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Failed to read persisted Live Sync state at {}",
                    path.display()
                )
            });
        }
    };
    Ok(saved_studio_target(&bytes))
}

fn enabled_marker_matches(bytes: &[u8], target: &str) -> bool {
    serde_json::from_slice::<EnabledMarker>(bytes)
        .is_ok_and(|marker| marker.version == ENABLED_MARKER_VERSION && marker.target == target)
}

fn saved_studio_target(bytes: &[u8]) -> Option<StudioReopenTarget> {
    let marker = serde_json::from_slice::<EnabledMarker>(bytes).ok()?;
    if marker.version != ENABLED_MARKER_VERSION {
        return None;
    }
    if let Some(ids) = marker.target.strip_prefix("published:") {
        let (game_id, place_id) = ids.split_once(':')?;
        let game_id = game_id.parse::<i64>().ok().filter(|id| *id > 0)?;
        let place_id = place_id.parse::<i64>().ok().filter(|id| *id > 0)?;
        return Some(StudioReopenTarget {
            file: None,
            game_id: Some(game_id),
            place_id: Some(place_id),
        });
    }
    marker
        .target
        .strip_prefix("local-file:")
        .filter(|path| !path.is_empty())
        .map(|path| StudioReopenTarget {
            file: Some(PathBuf::from(path)),
            game_id: None,
            place_id: None,
        })
}

struct WatchProject {
    root: PathBuf,
    source: PathBuf,
    git: Option<PathBuf>,
    roots: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    full_push: BTreeSet<PathBuf>,
    shares_with_rojo: bool,
    /// The project without the values its tree gives.
    layout: Option<Value>,
    /// The parts of the file with the tree, one for each service it names.
    parts: Vec<PathBuf>,
}

/// A project and what tells of changes to its files.
struct WatchedProject {
    inputs: WatchProject,
    watcher: FileWatcher,
    /// The layout both sides are known to have.
    synced: Option<Value>,
}

impl std::ops::Deref for WatchedProject {
    type Target = WatchProject;

    fn deref(&self) -> &WatchProject {
        &self.inputs
    }
}

impl WatchedProject {
    fn open(context: &BoundContext) -> Result<Self> {
        let inputs = read_watch_project(context)?;
        let mut watcher = FileWatcher::new(4096)?;
        watcher.set_inputs(&inputs.files, &inputs.roots)?;
        let synced = inputs.layout.clone();
        Ok(Self {
            inputs,
            watcher,
            synced,
        })
    }

    /// Reads anew what belongs to the project. The watcher goes on, as Linux is
    /// given each folder by itself.
    fn reread(&mut self, context: &BoundContext) -> Result<()> {
        let _span = profile::span("project watched");
        let inputs = read_watch_project(context)?;
        (self.watcher).set_inputs(&inputs.files, &inputs.roots)?;
        self.inputs = inputs;
        self.synced = None;
        Ok(())
    }
}

fn read_watch_project(context: &BoundContext) -> Result<WatchProject> {
    let loaded = config::load_project(Some(Path::new(&context.project)), None)?;
    crate::project::version_control::ensure_renium_local_state_ignored(&loaded.root)?;
    let inputs = config::project_watch_inputs(&loaded)?;
    let roots = inputs
        .directories
        .into_iter()
        .map(|path| absolute(path, Path::new(&context.root)))
        .collect::<BTreeSet<_>>();
    let files = inputs
        .files
        .into_iter()
        .map(|path| absolute(path, Path::new(&context.root)))
        .collect::<BTreeSet<_>>();
    let full_push = inputs
        .full_push
        .into_iter()
        .map(|path| absolute(path, Path::new(&context.root)))
        .collect::<BTreeSet<_>>();
    let services = super::reconcile::sync_services();
    let named = (loaded.project.tree.keys()).filter(|service| services.contains(service));
    let parts = named.map(|service| absolute(loaded.tree_file().join(service), &loaded.root));
    Ok(WatchProject {
        root: PathBuf::from(&context.root),
        source: PathBuf::from(&context.source),
        git: crate::project::version_control::git_folder(Path::new(&context.root)),
        roots,
        files,
        full_push,
        shares_with_rojo: loaded.shares_with_rojo(),
        parts: parts.collect(),
        layout: config::without_values(&loaded)?,
    })
}

impl WatchProject {
    /// Whether the files are those of a commit from before Renium: no store is
    /// left of those the last sync had, in a project shared with Rojo.
    fn is_from_before_renium(&self, synced: &PathMap<FileStamp>) -> bool {
        self.shares_with_rojo && !(synced.keys()).any(|path| is_store_path(path) && path.exists())
    }

    /// The parts of the project file that `paths` name, where all that changed
    /// in the project since it was `synced` is values in them.
    fn changed_values(&self, synced: Option<&Value>, paths: &[PathBuf]) -> Vec<PathBuf> {
        let file = self.parts.first().and_then(|part| part.parent());
        let mut whole = paths.iter().filter(|path| self.full_push.contains(*path));
        let alone = whole.all(|path| Some(path.as_path()) == file);
        let same = synced.is_some() && synced == self.layout.as_ref();
        if alone && same {
            self.parts.clone()
        } else {
            Vec::new()
        }
    }

    fn lost_with_a_store(&self, synced: &PathMap<FileStamp>, path: &Path) -> bool {
        let held = || synced.below(path).filter(|(_, was)| !was.directory);
        let held_only_stores =
            held().next().is_some() && held().all(|(path, _)| is_store_path(path));
        let had = |store: &Path| synced.contains_key(self.root.join(store));
        held_only_stores
            || lost_with_a_store([&self.root, &self.source], path, had)
                && (is_store_path(path) || !self.is_from_before_renium(synced))
    }
}

fn absolute(path: PathBuf, root: &Path) -> PathBuf {
    crate::system::files::absolutize_under(root, &path)
}

fn ignored_under(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.ends_with(".renium.lock")
                    || name.ends_with(".rbxl.lock")
                    || name.ends_with(".rbxlx.lock")
            })
            || relative.components().any(|component| {
                component
                    .as_os_str()
                    .to_str()
                    .is_some_and(|name| matches!(name, ".git" | ".renium"))
            })
    })
}

impl WatchProject {
    /// Has this thread find the projects in the mapped folders by what stands
    /// there as Live Sync knows it, which are the `synced` files and those of
    /// `pending`, and list no folder for them.
    fn tell_projects(&self, synced: &PathMap<FileStamp>, pending: &BTreeSet<PathBuf>) {
        let links = synced.iter().filter(|(_, stamp)| stamp.link);
        let links = links.map(|(path, _)| path.clone()).collect::<Vec<_>>();
        let roots = self.roots.iter().cloned().collect();
        Listing::saw(roots, synced.keys().chain(pending), &links);
    }

    /// `stamp` of what the disk has under this very name.
    fn stamp(&self, path: &Path) -> Result<Option<FileStamp>> {
        let roots = self.roots.iter().filter(|root| path.starts_with(root));
        let root = roots.max_by_key(|root| root.components().count());
        match root.is_some_and(|root| is_spelled_otherwise(root, path)) {
            true => Ok(None),
            false => stamp(path),
        }
    }
}

fn relevant(project: &WatchProject, path: &Path) -> bool {
    watched((&project.files, &project.roots), path)
}

fn watched((files, roots): (&BTreeSet<PathBuf>, &BTreeSet<PathBuf>), path: &Path) -> bool {
    files.contains(path)
        || roots
            .iter()
            .any(|root| path == root || path.starts_with(root) && !ignored_under(path, root))
}

fn unpushed_edits_guard(
    project: &WatchProject,
    baseline: &PathMap<FileStamp>,
    unpushed: BTreeSet<PathBuf>,
    aside: BTreeSet<PathBuf>,
    pair_key: &str,
) -> PullGuard {
    let (root, source) = (project.root.clone(), project.source.clone());
    let (files, roots) = (project.files.clone(), project.roots.clone());
    let known = Arc::new((baseline.clone(), unpushed));
    let gone = {
        let (root, known) = (root.clone(), Arc::clone(&known));
        move |scope: &Path, there: &PathMap<PublishEntryState>| {
            let (baseline, unpushed) = &*known;
            let had = |store: &Path| baseline.contains_key(root.join(store));
            let scope = root.join(scope);
            let mut known = baseline.at_and_below(&scope);
            known.find_map(|(path, stamp)| {
                let relative = path.strip_prefix(&root).ok()?;
                let is_gone = !stamp.directory
                    && !there.contains_key(relative)
                    && !unpushed.contains(path)
                    && unless_gone(fs::symlink_metadata(path)).is_ok_and(|it| it.is_none())
                    && !lost_with_a_store([&root, &source], path, had);
                is_gone.then(|| relative.to_path_buf())
            })
        }
    };
    PullGuard::new(move |relative, state| {
        let (baseline, unpushed) = &*known;
        if aside.contains(relative) {
            return false;
        }
        if let Some((file, _)) = config::project_part(relative) {
            let file = root.join(file);
            return !unpushed.contains(&file)
                && stamp(&file).is_ok_and(|now| now == baseline.get(&file).copied());
        }
        let path = root.join(relative);
        !unpushed.contains(&path)
            && (!watched((&files, &roots), &path)
                || published_state_matches(&root, relative, state, baseline.get(&path)))
    })
    .stopping_at(gone)
    .of_live_sync(super::reconcile::unkept_path(&project.root, pair_key))
}

#[cfg(not(target_os = "macos"))]
fn transient_file_read_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(target_os = "macos")]
fn transient_file_read_error(_error: &std::io::Error) -> bool {
    false
}

fn file_digest(path: &Path) -> std::io::Result<(String, u64)> {
    let mut retries = 0;
    loop {
        match contents::sha256(path) {
            Err(error) if retries < 20 && transient_file_read_error(&error) => {
                retries += 1;
                thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

fn stamp(path: &Path) -> Result<Option<FileStamp>> {
    let metadata = unless_gone(fs::symlink_metadata(path))
        .with_context(|| format!("Failed to read {}", path.display()))?;
    // Reading a pipe would wait for its writer.
    match metadata.and_then(|metadata| Kind::at(path, metadata.file_type())) {
        Some(kind) if !is_apple_double(path) => stamp_of(path, kind),
        _ => Ok(None),
    }
}

fn stamp_of(path: &Path, kind: Kind) -> Result<Option<FileStamp>> {
    let held = match kind {
        Kind::Folder => Ok((0, 0)),
        Kind::File => file_digest(path).map(|(sha256, length)| (length, content_hash(&sha256))),
        Kind::Link => fs::read_link(path).map(|target| {
            let target = target.into_os_string().into_encoded_bytes();
            (target.len() as u64, content_hash(&sha256_hex(&target)))
        }),
    };
    let held = unless_gone(held).with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(held.map(|(length, hash)| FileStamp {
        directory: kind == Kind::Folder,
        link: kind == Kind::Link,
        length,
        hash,
    }))
}

/// What stands below `folder`, but for what no session watches.
fn standing_below(folder: &Path) -> Result<Vec<(PathBuf, Kind)>> {
    let listing = Listing::anew(folder);
    let kinds = [
        (listing.all_under(folder)?, Kind::File),
        (listing.folders_under(folder), Kind::Folder),
        (listing.links_under(folder), Kind::Link),
    ];
    let below = kinds
        .into_iter()
        .flat_map(|(paths, kind)| paths.iter().map(move |path| (path, kind)));
    Ok(below
        .filter(|(path, _)| *path != folder && !ignored_under(path, folder))
        .map(|(path, kind)| (path.clone(), kind))
        .collect())
}

fn scan(project: &WatchProject) -> Result<PathMap<FileStamp>> {
    use rayon::prelude::*;
    let _span = profile::span("project files scanned");
    let mut found = PathMap::new();
    for path in project.files.iter().chain(&project.roots) {
        found.extend(stamp(path)?.map(|stamp| (path.clone(), stamp)));
    }
    for root in project.roots.iter().filter(|root| root.is_dir()) {
        let below = standing_below(root)?
            .into_par_iter()
            .filter_map(|(path, kind)| {
                let stamp = stamp_of(&path, kind).transpose()?;
                Some(stamp.map(|stamp| (path, stamp)))
            });
        found.extend(below.collect::<Result<Vec<_>>>()?);
    }
    Ok(found)
}

/// The files that a reconcile `left` to be pushed, and those that `current`
/// holds otherwise than it recorded them.
fn unsynced_files(
    coordinator: &Coordinator,
    context: &BoundContext,
    (key, left): (&str, &[PathBuf]),
    (project, current): (&WatchProject, &PathMap<FileStamp>),
) -> Result<BTreeSet<PathBuf>> {
    let root = &project.root;
    let now = current.keys().filter(|path| relevant(project, path));
    let edited = coordinator.edited_since_sync(
        context,
        key,
        now.filter_map(|path| path.strip_prefix(root).ok()),
        |path, digest| {
            let path = root.join(path);
            !relevant(project, &path)
                || (current.get(&path))
                    .is_some_and(|stamp| stamp.link || stamp.hash == content_hash(digest))
        },
    )?;
    let paths = left.iter().cloned().chain(edited);
    Ok(paths.map(|path| absolute(path, root)).collect())
}

fn capture_pending(
    project: &WatchProject,
    baseline: &PathMap<FileStamp>,
    paths: &[PathBuf],
) -> Result<PathMap<Option<FileStamp>>> {
    let mut captured = paths
        .iter()
        .map(|path| Ok((path.clone(), project.stamp(path)?)))
        .collect::<Result<PathMap<_>>>()?;
    for path in paths {
        let there = captured.get(path).copied().flatten();
        let directory = there.is_some_and(|stamp| stamp.directory)
            || baseline.get(path).is_some_and(|stamp| stamp.directory);
        if !directory {
            continue;
        }
        for (descendant, _) in baseline.at_and_below(path) {
            captured.or_insert(descendant.clone(), None);
        }
        if there.is_none() || !is_folder(path) {
            continue;
        }
        for (below, kind) in standing_below(path)? {
            if relevant(project, &below)
                && let Some(stamp) = stamp_of(&below, kind)?
            {
                captured.insert(below, Some(stamp));
            }
        }
    }
    Ok(captured)
}

/// A directory that is renamed into place, created or removed raises one
/// event for itself; the files it brought along or took away raise none of
/// their own. A publish that swaps a staged directory over the project's copy
/// (a sync-history restore, a pull of a new service) and a `mv` of a folder
/// of scripts both arrive that way, so the directory's current files and the
/// baseline entries beneath it are queued from a walk.
fn directory_event_paths(
    project: &mut WatchedProject,
    baseline: &PathMap<FileStamp>,
    event: &notify::Event,
) -> Vec<PathBuf> {
    use notify::EventKind;
    use notify::event::ModifyKind;
    let structural = matches!(
        event.kind,
        EventKind::Any
            | EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Name(_))
    );
    let mut paths = BTreeSet::new();
    for path in &event.paths {
        let path = absolute(path.clone(), &project.root);
        let folder = is_folder(&path);
        let directory = folder || baseline.get(&path).is_some_and(|stamp| stamp.directory);
        if structural && directory && relevant(project, &path) {
            paths.extend(baseline.at_and_below(&path).map(|(held, _)| held.clone()));
            if folder {
                // A failure comes as an event of its own.
                let _ = project.watcher.cover(&path);
                let below = standing_below(&path).unwrap_or_default();
                paths.extend(below.into_iter().map(|(below, _)| below));
            }
        }
        paths.insert(path);
    }
    paths.into_iter().collect()
}

fn queue_changed(
    project: &WatchProject,
    baseline: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    paths: impl IntoIterator<Item = PathBuf>,
) -> Result<bool> {
    let mut changed = false;
    for path in paths {
        let path = absolute(path, &project.root);
        if !relevant(project, &path) {
            continue;
        }
        let current = project.stamp(&path)?;
        changed |= queue_path(project, baseline, (&path, current), pending, blocked);
    }
    Ok(changed)
}

fn queue_scan_changes(
    project: &WatchProject,
    baseline: &PathMap<FileStamp>,
    current: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
) -> bool {
    let mut changed = false;
    for (path, [_, current]) in baseline.beside(current) {
        changed |= queue_path(
            project,
            baseline,
            (path, current.copied()),
            pending,
            blocked,
        );
    }
    changed
}

/// Queues `path` for a push where it is not as it was synced last. A store the
/// project lost is held instead, and what was lost with one is left alone.
fn queue_path(
    project: &WatchProject,
    baseline: &PathMap<FileStamp>,
    (path, current): (&Path, Option<FileStamp>),
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
) -> bool {
    let edited_after_failure = (blocked.get(path)).is_some_and(|attempted| *attempted != current);
    if edited_after_failure {
        // What failed with it goes with it again.
        blocked.retain(|path, attempted| attempted.is_none() && is_store_path(path));
        blocked.remove(path);
    }
    let synced = baseline.get(path).copied() == current;
    if synced || current.is_none() && project.lost_with_a_store(baseline, path) {
        blocked.remove(path);
        if !synced && is_store_path(path) {
            blocked.insert(path.to_path_buf(), None);
        }
        return pending.remove(path);
    }
    pending.insert(path.to_path_buf()) || edited_after_failure
}

/// What Live Sync says in a project shared with Rojo that has no store left.
const BEFORE_RENIUM: &str = "The project has no stores of Renium now, as a commit from before \
    Renium. Scripts and what else Rojo reads are in sync. What only Studio has stays there and \
    goes into no file until the stores are back or `rbx pl` writes them.";

fn missing_stores(blocked: &PathMap<Option<FileStamp>>) -> impl Iterator<Item = &PathBuf> {
    (blocked.iter())
        .filter(|(path, attempted)| attempted.is_none() && is_store_path(path))
        .map(|(path, _)| path)
}

/// Whether files that failed to go to Studio are held, beside missing stores.
fn holds_failed(blocked: &PathMap<Option<FileStamp>>) -> bool {
    blocked.len() > missing_stores(blocked).count()
}

/// The pending files that nothing holds back. A file of no service, `is_mapped`
/// into none either, waits while a store is missing: it is pushed with the
/// whole project.
fn paths_to_push(
    source: &Path,
    pending: &BTreeSet<PathBuf>,
    blocked: &PathMap<Option<FileStamp>>,
    is_mapped: impl Fn(&[&PathBuf]) -> HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let unheld = pending.iter().filter(|path| !blocked.contains_key(*path));
    if missing_stores(blocked).next().is_none() {
        return unheld.cloned().collect();
    }
    let (mut goes, elsewhere) =
        unheld.partition::<Vec<_>, _>(|path| service_from_changed_path(source, path).is_some());
    if !elsewhere.is_empty() {
        let mapped = is_mapped(&elsewhere);
        goes.extend(elsewhere.into_iter().filter(|path| mapped.contains(*path)));
        goes.sort();
    }
    goes.into_iter().cloned().collect()
}

fn unblock_full_push(project: &WatchProject, blocked: &mut PathMap<Option<FileStamp>>) {
    blocked.retain(|path, _| !project.full_push.contains(path));
}

fn push_full(
    context: &BoundContext,
    bridge: &BridgeServer,
    guard: Option<&StudioChangeGuard>,
) -> Result<LivePushResult> {
    let parameters = json!({ "verifySources": true, "yes": true });
    let _selection = bound_context::select_for_thread(context);
    bridge.clear_runtime_pins();
    if let Some(runtime_id) = context.runtime_id.as_deref() {
        bridge.pin_runtime(BridgeTarget::Edit, runtime_id);
    }
    let services = super::reconcile::sync_services();
    let summary = push_project_delta(
        context,
        bridge,
        &services,
        automation_push_args(context, &parameters, false)?,
        guard,
    )?;
    if summary.get("skippedByReview").and_then(Value::as_bool) == Some(true) {
        bail!("Studio changes are waiting for review");
    }
    Ok(LivePushResult {
        accepted: PathMap::new(),
        auto_desynced_packages: auto_desynced_packages(&summary),
        unchanged: summary.get("unchanged") == Some(&Value::Bool(true)),
        deferred: None,
    })
}

struct PulledStudioChanges {
    published: PublishedProjectChanges,
    services: Vec<String>,
    seq: u64,
    runtime_id: String,
}

/// Keeps the last sync of the session `key` as the baseline where Studio
/// still holds it: for its next pull, or once it `stopped` for the commands
/// after it.
fn hold_last_sync(
    coordinator: &Coordinator,
    (context, bridge): (&BoundContext, &BridgeServer),
    key: &str,
    how: HoldsLastSync<'_, '_>,
) {
    if let Err(error) = coordinator.hold_last_sync(context, key, bridge, how) {
        log_global(
            5,
            format_args!("[renium] baseline: not kept as Live Sync leaves it: {error:#}"),
        );
    }
}

fn pull_studio_changes(
    (context, key): (&BoundContext, &str),
    (bridge, coordinator): (&BridgeServer, &Coordinator),
    control: &Control,
    pending_state: Option<Value>,
    guard: &PullGuard,
) -> Result<Option<PulledStudioChanges>> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Live sync context has no Studio runtime")?;
    let state = if let Some(state) = pending_state {
        state
    } else {
        read_live_studio_change_state(bridge, runtime_id)?
    };
    let state = settle_studio_change_state(bridge, runtime_id, state)?;
    // Reconciliation may already have acknowledged this queued notification.
    // Publish the fresh empty state too, or --wait retains the old dirty cache
    // until the next long-poll response despite all data already being synced.
    control.set_plugin_state(state.clone());
    if state["twoWaySyncEnabled"].as_bool() == Some(false) {
        return Ok(None);
    }
    let services = state["dirtyServices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    if services.is_empty() {
        return Ok(None);
    }
    let seq = state["seq"]
        .as_u64()
        .context("Studio change state did not include seq")?;
    let state_runtime_id = state["runtimeId"]
        .as_str()
        .context("Studio change state did not include runtimeId")?
        .to_string();
    let _selection = bound_context::select_for_thread(context);
    let _listed = ListedOnce::begin();
    bridge.clear_runtime_pins();
    bridge.pin_runtime(BridgeTarget::Edit, runtime_id);
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let mut args = automation_pull_args(context, &json!({}))?;
    let last_sync = crate::automation::reconcile::pair_state(context, bridge)?;
    let held_back = Arc::new(OnceLock::from(HeldBack::told(&state)));
    let guard = guard.clone();
    args.guard = Some(guard.holding_back(held_back, last_sync.state.clone()));
    args.pair_state = Some(last_sync);
    let changes = LiveChanges {
        services: &services,
        paths_moved: state["referencePathsMayChange"] == true,
    };
    let (published, services) =
        coordinator.pull_live_changes((context, key), bridge, &info, &mut args, &changes)?;
    if !published.preserved.is_empty() {
        let mut kept = published
            .preserved
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        kept.sort();
        log_global(
            3,
            format_args!(
                "[renium] live pull left unsynced file edits in place: {}",
                kept.join(", ")
            ),
        );
    }
    Ok(Some(PulledStudioChanges {
        published,
        services,
        seq,
        runtime_id: state_runtime_id,
    }))
}

fn read_live_studio_change_state(bridge: &BridgeServer, runtime_id: &str) -> Result<Value> {
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "start": true }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(1)),
    )?;
    ensure_plugin_api_ok(&state)?;
    Ok(state)
}

fn settle_studio_change_state(
    bridge: &BridgeServer,
    runtime_id: &str,
    mut state: Value,
) -> Result<Value> {
    ensure_plugin_api_ok(&state)?;
    let deadline = Instant::now() + STUDIO_PULL_SETTLE_LIMIT;
    loop {
        thread::sleep(SETTLE_QUIET_PERIOD);
        let next = read_live_studio_change_state(bridge, runtime_id)?;
        let revision = studio_change_revision(&state);
        let settled = revision.is_some() && revision == studio_change_revision(&next);
        state = next;
        if settled || Instant::now() >= deadline {
            return Ok(state);
        }
    }
}

fn studio_change_revision(state: &Value) -> Option<(&str, u64)> {
    Some((state["runtimeId"].as_str()?, state["seq"].as_u64()?))
}

type AskedAhead = Receiver<Result<StudioPushState>>;

struct StudioPushState {
    pending: bool,
    holds_back: bool,
    guard: StudioChangeGuard,
}

fn studio_push_state(context: &BoundContext, bridge: &BridgeServer) -> Result<StudioPushState> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Live sync context has no Studio runtime")?;
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "start": true,
            "includeGenerations": true,
            "pulledPushProof": held_pull_proof(bridge, runtime_id),
        }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    let guard = studio_change_guard_from_state(context, &state)?;
    Ok(StudioPushState {
        pending: state["dirtyServices"]
            .as_array()
            .is_some_and(|services| !services.is_empty()),
        holds_back: HeldBack::told(&state).is_some(),
        guard,
    })
}

enum StudioEvent {
    State(Value),
    Error(anyhow::Error),
}

fn wait_for_studio_event(
    context: &BoundContext,
    bridge: &BridgeServer,
    control: &Control,
) -> Result<Value> {
    let _lease = bridge.activate_request_lease(control.begin_studio_wait()?)?;
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Live sync context has no Studio runtime")?;
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "start": false,
            "waitSeconds": control.studio_wait_seconds(),
            "compact": true,
            "nativeTerrainRelay": true,
            "liveSyncLock": "keep",
        }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(27)),
    )?;
    ensure_plugin_api_ok(&state)?;
    let mut observer = control.terrain_observer.lock_recover();
    observer.refresh(context, bridge, &state);
    control.status.lock_recover().terrain_observation = observer.error.clone();
    Ok(state)
}

fn start_studio_event_waiter(
    context: BoundContext,
    bridge: Arc<BridgeServer>,
    control: Arc<Control>,
) -> Result<(Receiver<StudioEvent>, SyncSender<()>)> {
    let (event_sender, events) = mpsc::channel();
    let (resume, resume_receiver) = mpsc::sync_channel(1);
    let observer_control = Arc::clone(&control);
    let observer = thread::Builder::new()
        .name(format!("renium-studio-events-{}", context.id))
        .spawn(move || {
            let control = observer_control;
            let _selection = bound_context::select_for_thread(&context);
            while !control.stop.load(Ordering::Acquire) && bridge.alive.load(Ordering::Acquire) {
                let event = match wait_for_studio_event(&context, &bridge, &control) {
                    Ok(state) => {
                        scripts::open_wanted(&context, &bridge, &control, &state);
                        StudioEvent::State(state)
                    }
                    Err(error) => StudioEvent::Error(error),
                };
                if event_sender.send(event).is_err() {
                    break;
                }
                control.wake();
                loop {
                    if control.stop.load(Ordering::Acquire) || !bridge.alive.load(Ordering::Acquire)
                    {
                        return;
                    }
                    match resume_receiver.recv_timeout(Duration::from_millis(50)) {
                        Ok(()) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        })
        .context("Failed to start Studio event waiter")?;
    *control.observer_thread.lock_recover() = Some(observer);
    Ok((events, resume))
}

#[derive(Default)]
struct StudioEventState {
    wait_paused: bool,
    resume_at: Option<Instant>,
    pull_ready: bool,
    retry_delay: Duration,
    pending_payload: Option<Value>,
    /// Where Studio's changes stood at a pull that could not take all of them.
    pulled_seq: Option<u64>,
    /// Where they stood at the last pull. One that failed is not due again
    /// before its delay while Studio has nothing new.
    tried_seq: Option<u64>,
}

fn poll_studio_event(
    control: &Control,
    events: &Receiver<StudioEvent>,
    resume: &SyncSender<()>,
    state: &mut StudioEventState,
) -> Result<()> {
    if state
        .resume_at
        .is_some_and(|resume_at| Instant::now() >= resume_at)
    {
        let _ = resume.try_send(());
        state.wait_paused = false;
        state.resume_at = None;
    }
    if state.wait_paused {
        return Ok(());
    }
    match events.try_recv() {
        Ok(StudioEvent::State(payload)) => {
            if let Some(moved) = live_sync_refusal(&payload["liveSyncLock"]) {
                bail!(moved);
            }
            control.set_plugin_state(payload.clone());
            control.clear_studio_wait_error();
            let has_changes = payload["dirtyServices"]
                .as_array()
                .is_some_and(|services| !services.is_empty());
            let enabled = payload["twoWaySyncEnabled"].as_bool() != Some(false);
            let seq = payload["seq"].as_u64();
            let seen = has_changes && state.pulled_seq.is_some_and(|pulled| seq == Some(pulled));
            if has_changes && enabled && !seen {
                state.pending_payload = Some(payload);
                state.wait_paused = true;
                state.pull_ready = true;
                if std::mem::replace(&mut state.tried_seq, seq) != seq {
                    state.retry_delay = Duration::ZERO;
                }
                return Ok(());
            }
            state.pending_payload = None;
            if enabled && !seen {
                let _ = resume.try_send(());
            } else {
                state.wait_paused = true;
                state.resume_at = Some(Instant::now() + RESCAN_RETRY);
            }
        }
        Ok(StudioEvent::Error(error)) => {
            let failure = automation_failure_ref(&error);
            if failure.0.c == "no_studio" {
                return Err(error);
            }
            control.fail_studio_wait(format!("{PULL_FAILED}{}", failure.0.m));
            state.wait_paused = true;
            state.retry_delay = next_retry_delay(state.retry_delay);
            state.resume_at = Some(Instant::now() + state.retry_delay);
        }
        Err(TryRecvError::Empty) => {}
        Err(TryRecvError::Disconnected) => bail!("Studio change waiter stopped"),
    }
    Ok(())
}

fn next_retry_delay(current: Duration) -> Duration {
    if current.is_zero() {
        Duration::from_millis(250)
    } else {
        (current * 2).min(MAX_PUSH_RETRY_DELAY)
    }
}

fn published_state_matches(
    root: &Path,
    relative: &Path,
    expected: Option<&PublishEntryState>,
    current: Option<&FileStamp>,
) -> bool {
    match (expected, current) {
        (None, None) => true,
        (Some(PublishEntryState::Directory), Some(current)) => current.directory,
        (Some(PublishEntryState::File { length, sha256 }), Some(current)) => {
            !current.directory
                && !current.link
                && current.length == *length
                && current.hash == content_hash(sha256)
        }
        (Some(PublishEntryState::Symlink(target)), Some(_)) => {
            fs::read_link(root.join(relative)).is_ok_and(|actual| actual == *target)
        }
        _ => false,
    }
}

fn published_state_label(state: Option<&PublishEntryState>) -> String {
    match state {
        None => "missing".to_string(),
        Some(PublishEntryState::Directory) => "directory".to_string(),
        Some(PublishEntryState::File { length, sha256 }) => {
            format!("file({length},{:016x})", content_hash(sha256))
        }
        Some(PublishEntryState::Symlink(target)) => format!("symlink({})", target.display()),
    }
}

fn file_stamp_label(state: Option<&FileStamp>) -> String {
    match state {
        None => "missing".to_string(),
        Some(state) if state.directory => "directory".to_string(),
        Some(state) => format!("file({},{:016x})", state.length, state.hash),
    }
}

/// Adds to the entries a push `accepted` the files `captured` for it that it did
/// not find: they were gone as it read them, whatever is there before and after.
fn add_unread(
    captured: &PathMap<Option<FileStamp>>,
    accepted: &mut PathMap<Option<PublishEntryState>>,
) {
    for path in captured.keys() {
        accepted.or_insert(path.clone(), None);
    }
}

/// Has the file at `path` count as sent where no instance is made of it, an
/// `init` file that another one of its folder goes before.
fn note_unread(
    path: &Path,
    current: FileStamp,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
) -> bool {
    let is_unread = crate::editor::twins::is_unread(path);
    if is_unread {
        baseline.insert(path.to_path_buf(), current);
        pending.remove(path);
    }
    is_unread
}

fn record_accepted_stamp(
    root: &Path,
    path: &Path,
    expected: Option<&PublishEntryState>,
    current: Option<&FileStamp>,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
) {
    let matches = published_state_matches(root, path, expected, current);
    // Advance to the bytes actually accepted, even if the editor has since
    // changed back to the old baseline. A later event must not cancel that edit.
    let accepted = match expected {
        Some(PublishEntryState::Directory) => Some(FileStamp {
            directory: true,
            link: false,
            length: 0,
            hash: 0,
        }),
        Some(PublishEntryState::File { length, sha256 }) => Some(FileStamp {
            directory: false,
            link: false,
            length: *length,
            hash: content_hash(sha256),
        }),
        Some(PublishEntryState::Symlink(_)) if matches => current.copied(),
        _ => None,
    };
    if let Some(accepted) = accepted {
        baseline.insert(path.to_path_buf(), accepted);
    } else {
        baseline.remove(path);
    }
    if matches {
        pending.remove(path);
    } else {
        pending.insert(path.to_path_buf());
    }
}

fn reconcile_published_changes(
    project: &WatchProject,
    baseline: &mut PathMap<FileStamp>,
    current: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    published: &PublishedProjectChanges,
) {
    let expected = published
        .expected
        .keys()
        .map(|path| project.root.join(path));
    let moved = (baseline.unlike(current).cloned())
        .chain(expected)
        .collect::<BTreeSet<_>>();
    pending.retain(|path| moved.contains(path) || !baseline.contains_key(path));
    let kept = (published.preserved.iter().map(PathBuf::as_path)).collect::<BTreeSet<_>>();
    for path in moved {
        // Publication also contains generated sourcemaps, link locks and
        // displaced-file backups, which are not editor inputs to this watcher.
        if !relevant(project, &path) {
            baseline.remove(&path);
            pending.remove(&path);
            continue;
        }
        if let Some(current) = current.get(&path)
            && note_unread(&path, *current, baseline, pending)
        {
            continue;
        }
        let relative = path.strip_prefix(&project.root).unwrap_or(&path);
        let expected = published.expected.get(relative);
        if expected.is_some() && kept.contains(relative) {
            // A merged file holds what both sides do and work of its own, so
            // no state of it is known to be Studio's.
            baseline.remove(&path);
            pending.insert(path);
        } else if let Some(expected) = expected {
            record_accepted_stamp(
                &project.root,
                &path,
                expected.as_ref(),
                current.get(&path),
                baseline,
                pending,
            );
        } else {
            log_global(
                5,
                format_args!(
                    "[renium] live publish mismatch: {} expected={} current={}",
                    relative.display(),
                    published_state_label(
                        published.expected.get(relative).and_then(Option::as_ref)
                    ),
                    file_stamp_label(current.get(&path))
                ),
            );
            pending.insert(path);
        }
    }
}

struct Worker {
    context: BoundContext,
    bridge: Arc<BridgeServer>,
    project: WatchedProject,
    baseline: PathMap<FileStamp>,
    current: PathMap<FileStamp>,
    control: Arc<Control>,
    coordinator: Arc<Coordinator>,
    pair_key: String,
}

const PRESERVED_PULL_RETRY_DELAY: Duration = Duration::from_secs(5);

/// The services among `services` that own a preserved path, by store file
/// stem (`instances/Workspace.renium`) or source directory (`src/Workspace`).
fn preserved_services(preserved: &[PathBuf], services: &[String]) -> Vec<String> {
    services
        .iter()
        .filter(|service| {
            preserved.iter().any(|path| {
                path.components().any(|part| {
                    let part = part.as_os_str().to_string_lossy();
                    part == service.as_str()
                        || part
                            .strip_suffix(".renium")
                            .is_some_and(|stem| stem == service.as_str())
                })
            })
        })
        .cloned()
        .collect()
}

fn acknowledge_live_pull_services<F>(
    preserved: &[PathBuf],
    services: &[String],
    acknowledge: F,
) -> Option<Result<Value>>
where
    F: FnOnce(&[String]) -> Result<Value>,
{
    let preserved = preserved_services(preserved, services);
    let acknowledged = services
        .iter()
        .filter(|service| !preserved.contains(service))
        .cloned()
        .collect::<Vec<_>>();
    if acknowledged.is_empty() {
        return None;
    }
    Some(acknowledge(&acknowledged))
}

#[derive(Default)]
struct ProjectEventOutcome {
    changed: bool,
    rescan: bool,
    mark: Option<usize>,
}

fn receive_project_event(
    project: &mut WatchedProject,
    baseline: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    control: &Control,
    timeout: Duration,
) -> Result<ProjectEventOutcome> {
    let mut outcome = ProjectEventOutcome::default();
    match project.watcher.next_within(timeout) {
        Ok(Ok(event)) if event.paths.is_empty() => outcome.mark = event.tracker(),
        Ok(Ok(_)) if control.file_pause_count.load(Ordering::Acquire) > 0 => {
            outcome.rescan = true;
        }
        Ok(Ok(event)) => {
            let had_failed = holds_failed(blocked);
            let paths = directory_event_paths(project, baseline, &event);
            match queue_changed(project, baseline, pending, blocked, paths) {
                Ok(changed) => {
                    outcome.changed = changed;
                    if changed {
                        unblock_full_push(project, blocked);
                        control.update_pending(pending);
                    }
                }
                Err(error) => {
                    control.fail(format!(
                        "Project watcher could not read a changed file: {error:#}"
                    ));
                    outcome.rescan = true;
                }
            }
            if had_failed && !holds_failed(blocked) {
                control.clear_files_error();
            }
        }
        Ok(Err(error)) => {
            control.fail(format!("Project watcher failed: {:#}", watch_error(error)));
            outcome.rescan = true;
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            bail!("Project watcher stopped")
        }
    }
    Ok(outcome)
}

fn rescan_project_if_due(
    project: &mut WatchedProject,
    baseline: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    control: &Control,
    last_rescan: &mut Instant,
    rescan_pending: &mut bool,
) -> bool {
    if !*rescan_pending
        || control.file_pause_count.load(Ordering::Acquire) > 0
        || last_rescan.elapsed() < RESCAN_RETRY
    {
        return false;
    }
    *last_rescan = Instant::now();
    let WatchedProject {
        inputs, watcher, ..
    } = &mut *project;
    let watched = watcher.set_inputs(&inputs.files, &inputs.roots);
    match watched.and_then(|()| scan(project)) {
        Ok(current) => {
            control.clear_watcher_error();
            let had_failed = holds_failed(blocked);
            let changed = queue_scan_changes(project, baseline, &current, pending, blocked);
            if changed {
                unblock_full_push(project, blocked);
                control.update_pending(pending);
            }
            if had_failed && !holds_failed(blocked) {
                control.clear_files_error();
            }
            *rescan_pending = false;
            changed
        }
        Err(error) => {
            control.fail(format!("Project watcher rescan failed: {error:#}"));
            false
        }
    }
}

/// Has the scripts that a push `left` go to Studio, which holds something else
/// than those files, also where that is not what it held before the push.
fn note_left(
    project: &WatchProject,
    baseline: &mut PathMap<FileStamp>,
    left: impl IntoIterator<Item = PathBuf>,
) {
    let other = FileStamp {
        directory: false,
        link: false,
        length: 0,
        hash: 0,
    };
    let scripts = (left.into_iter()).filter(|path| is_source_path(path) && relevant(project, path));
    baseline.extend(scripts.map(|path| (path, other)));
}

fn apply_captured_rebase(
    project: &WatchProject,
    baseline: &mut PathMap<FileStamp>,
    snapshot: &PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    captured: CapturedState,
) {
    if captured.full {
        let left = &captured.left;
        baseline.retain(|path, _| left.contains(path));
        let taken = captured
            .entries
            .into_iter()
            .filter(|(path, _)| relevant(project, path) && !left.contains(path));
        baseline.extend(taken.filter_map(|(path, stamp)| Some((path, stamp?))));
    } else {
        let scopes = super::reconcile::ScopeSet::new(&captured.scopes);
        let moved = (baseline.unlike(snapshot))
            .filter(|path| scopes.contains(path) && !captured.left.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        for path in moved {
            let expected = captured.entries.get(&path).copied().unwrap_or(None);
            if !relevant(project, &path) || snapshot.get(&path).copied() != expected {
                continue;
            }
            if let Some(stamp) = expected {
                baseline.insert(path, stamp);
            } else {
                baseline.remove(&path);
            }
        }
    }
    note_left(project, baseline, captured.left);
    blocked.clear();
    pending.clear();
    queue_scan_changes(project, baseline, snapshot, pending, blocked);
}

fn apply_rebase_request(
    context: &BoundContext,
    project: &mut WatchedProject,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    control: &Control,
) -> Result<Option<bool>> {
    if !control.reset.swap(false, Ordering::AcqRel) {
        return Ok(None);
    }
    let (reset_sequence, rebase) = control
        .take_rebase()
        .context("Live sync rebase request was missing")?;
    let RebaseRequest { value, resume } = rebase;
    project.watcher.skip_told();
    let refreshed = project.reread(context).and_then(|()| scan(project));
    match refreshed {
        Ok(snapshot) => {
            match value {
                Rebase::Captured(captured) => {
                    apply_captured_rebase(project, baseline, &snapshot, pending, blocked, captured);
                }
                Rebase::Published(published) => {
                    blocked.clear();
                    reconcile_published_changes(project, baseline, &snapshot, pending, &published);
                }
            }
            control.update_pending(pending);
            control.clear_watcher_error();
            control.clear_files_error();
            if resume {
                control.release_pause();
            }
            control.complete_reset(reset_sequence, None);
            Ok(Some(!pending.is_empty()))
        }
        Err(error) => {
            let message = format!("Live sync could not refresh the project: {error:#}");
            control.fail(message.clone());
            if resume {
                control.release_pause();
            }
            control.complete_reset(reset_sequence, Some(message));
            Err(error)
        }
    }
}

#[derive(Default)]
struct FileControlOutcome {
    push_ready: Option<bool>,
    push_immediately: bool,
    retry_later: bool,
}

fn record_current_stamp(
    project: &WatchProject,
    path: &Path,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
) -> Result<()> {
    record_stamp(path, project.stamp(path)?, baseline, pending, blocked);
    Ok(())
}

fn record_stamp(
    path: &Path,
    current: Option<FileStamp>,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
) {
    if let Some(current) = current {
        baseline.insert(path.to_path_buf(), current);
    } else {
        baseline.remove(path);
    }
    pending.remove(path);
    blocked.remove(path);
}

fn apply_file_control_changes(
    project: &WatchProject,
    baseline: &mut PathMap<FileStamp>,
    pending: &mut BTreeSet<PathBuf>,
    blocked: &mut PathMap<Option<FileStamp>>,
    control: &Control,
) -> Result<FileControlOutcome> {
    let (notified, queued, settled) = {
        let mut changes = control.file_changes.lock_recover();
        (
            std::mem::take(&mut changes.notified),
            std::mem::take(&mut changes.queued),
            std::mem::take(&mut changes.settled),
        )
    };
    let mut outcome = FileControlOutcome::default();
    if !notified.is_empty() && queue_changed(project, baseline, pending, blocked, notified)? {
        unblock_full_push(project, blocked);
        outcome.push_ready = Some(true);
        outcome.push_immediately = true;
        control.update_pending(pending);
    }
    if !queued.is_empty() {
        let mut accepted = false;
        for path in queued {
            if relevant(project, &path) {
                blocked.remove(&path);
                pending.insert(path);
                accepted = true;
            }
        }
        if accepted {
            unblock_full_push(project, blocked);
            outcome.push_ready = Some(true);
            outcome.push_immediately = true;
        }
        control.update_pending(pending);
    }
    if settled.is_empty() {
        return Ok(outcome);
    }
    for path in settled {
        if !relevant(project, &path) {
            continue;
        }
        if let Err(error) = record_current_stamp(project, &path, baseline, pending, blocked) {
            control.file_changes.lock_recover().settled.insert(path);
            control.fail(format!(
                "Live sync could not settle a written file: {error:#}"
            ));
            outcome.retry_later = true;
        }
    }
    outcome.push_ready = Some(pending.iter().any(|path| !blocked.contains_key(path)));
    control.update_pending(pending);
    Ok(outcome)
}

struct PreparedPush {
    paths: Vec<PathBuf>,
    /// The parts of the project file that go for it, where only values of it
    /// changed.
    parts: Vec<PathBuf>,
    refresh_project: bool,
    captured: PathMap<Option<FileStamp>>,
    guard: StudioChangeGuard,
}

impl PreparedPush {
    fn sent(&self) -> Vec<PathBuf> {
        let file = self.parts.first().and_then(|part| part.parent());
        let paths = self
            .paths
            .iter()
            .filter(|path| Some(path.as_path()) != file);
        paths.chain(&self.parts).cloned().collect()
    }
}

/// What a command that runs in Studio next waits for.
#[derive(Default)]
struct SavedFiles {
    /// Since when saved files wait for their push.
    since: Option<Instant>,
    /// The mark up to which the news of files is read.
    read: usize,
}

/// Another thread finds what to make ready, or makes the copies of `service`.
struct Readying {
    service: Option<String>,
    work: thread::JoinHandle<Vec<String>>,
}

struct LiveLoop {
    context: BoundContext,
    bridge: Arc<BridgeServer>,
    project: WatchedProject,
    baseline: PathMap<FileStamp>,
    control: Arc<Control>,
    coordinator: Arc<Coordinator>,
    pair_key: String,
    pending: BTreeSet<PathBuf>,
    blocked: PathMap<Option<FileStamp>>,
    push_ready: bool,
    /// What Studio is asked before a push, from the moment a file changed: the
    /// answer takes a frame of Studio, in which the save of the file ends.
    asked_ahead: Option<AskedAhead>,
    last_event: Instant,
    studio_events: Receiver<StudioEvent>,
    studio_resume: SyncSender<()>,
    studio: StudioEventState,
    last_pull_attempt: Instant,
    last_rescan: Instant,
    push_retry_delay: Duration,
    rescan_pending: bool,
    reconcile_retry: Option<Instant>,
    reconcile_retry_delay: Duration,
    concurrent_edit_retries: u32,
    git_works: Option<(Instant, String)>,
    /// The last mark that came with the news of files.
    mark: usize,
    _sends_on: SendsOn,
    /// The services to make ready for their first push, once these are known.
    unready: Option<Vec<String>>,
    readying: Option<Readying>,
    /// The stores last said to be missing.
    missing: BTreeSet<PathBuf>,
    // Files a pull kept back while Studio also changed them: their next
    // push goes through the three-way comparison instead of overwriting.
    studio_conflicts: BTreeSet<PathBuf>,
    /// Whether a switch of Studio's panel held something back when a push last
    /// asked, and the stores that Studio holds otherwise for it.
    holds_back: bool,
    beside: Option<StudioBeside>,
    shared_links_due: Option<Instant>,
    shared_links_error: Option<String>,
}

impl LiveLoop {
    fn new(worker: Worker) -> Result<Self> {
        let Worker {
            context,
            bridge,
            project,
            baseline,
            current,
            control,
            coordinator,
            pair_key,
        } = worker;
        let _ = control.waker.set(project.watcher.waker());
        let mut pending = BTreeSet::new();
        let mut blocked = PathMap::new();
        let push_ready =
            queue_scan_changes(&project, &baseline, &current, &mut pending, &mut blocked);
        let last_event = if push_ready {
            Instant::now() - EVENT_DEBOUNCE
        } else {
            Instant::now()
        };
        let (studio_events, studio_resume) =
            start_studio_event_waiter(context.clone(), Arc::clone(&bridge), Arc::clone(&control))?;
        control.update_pending(&pending);
        control.show_links(&project, &current);
        Ok(Self {
            context,
            bridge,
            project,
            baseline,
            control,
            coordinator,
            pair_key,
            pending,
            blocked,
            push_ready,
            asked_ahead: None,
            last_event,
            studio_events,
            studio_resume,
            studio: StudioEventState::default(),
            last_pull_attempt: Instant::now(),
            last_rescan: Instant::now() - RESCAN_RETRY,
            push_retry_delay: Duration::ZERO,
            rescan_pending: false,
            reconcile_retry: None,
            reconcile_retry_delay: Duration::ZERO,
            concurrent_edit_retries: 0,
            git_works: None,
            mark: 0,
            _sends_on: SendsOn::begin(),
            unready: None,
            readying: None,
            missing: BTreeSet::new(),
            studio_conflicts: BTreeSet::new(),
            holds_back: false,
            beside: None,
            shared_links_due: None,
            shared_links_error: None,
        })
    }

    fn note_shared_link_changes(&mut self, paths: &[PathBuf]) {
        match shared_link_sources_touched(&self.project.root, paths) {
            Ok(true) => self.shared_links_due = Some(Instant::now() + SHARED_LINK_SETTLE),
            Ok(false) => {}
            Err(error) => self
                .control
                .fail(format!("Shared link check failed: {error:#}")),
        }
    }

    fn maybe_propagate_shared_links(&mut self) -> bool {
        if self
            .shared_links_due
            .is_none_or(|due| Instant::now() < due || !self.pending.is_empty())
        {
            return false;
        }
        self.shared_links_due = None;
        let started = Instant::now();
        let outcome = propagate_shared_links_from(&self.project.root);
        log_live_timing("shared link propagation", started);
        let failure = match outcome {
            Ok(outcome) => {
                if let Some(summary) = outcome.summary {
                    log_global(3, format_args!("[renium] shared links: {summary}"));
                }
                outcome.failure
            }
            Err(error) => Some(format!("{error:#}")),
        };
        match failure {
            Some(failure) => {
                let message = format!("Shared link propagation failed: {failure}");
                self.control.fail(message.clone());
                self.shared_links_error = Some(message);
            }
            None => {
                if let Some(message) = self.shared_links_error.take() {
                    self.control.clear_error_if(&message);
                }
            }
        }
        true
    }

    fn running(&self) -> bool {
        !self.control.stop.load(Ordering::Acquire) && self.bridge.alive.load(Ordering::Acquire)
    }

    fn receive_timeout(&self) -> Duration {
        if !self.push_waits() {
            return Duration::from_millis(50);
        }
        let least = match self.readying {
            Some(_) => EVENT_DEBOUNCE,
            None => Duration::ZERO,
        };
        EVENT_DEBOUNCE
            .max(self.push_retry_delay)
            .saturating_sub(self.last_event.elapsed())
            .min(Duration::from_millis(50))
            .max(least)
    }

    fn process_events(&mut self) -> Result<bool> {
        let receive_timeout = self.receive_timeout();
        let project_event = receive_project_event(
            &mut self.project,
            &self.baseline,
            &mut self.pending,
            &mut self.blocked,
            &self.control,
            receive_timeout,
        )?;
        poll_studio_event(
            &self.control,
            &self.studio_events,
            &self.studio_resume,
            &mut self.studio,
        )?;
        if project_event.changed {
            self.last_event = Instant::now();
            self.push_retry_delay = Duration::ZERO;
            self.push_ready = true;
            if self.asked_ahead.is_none() && self.push_waits() {
                self.ask_ahead();
            }
        }
        self.rescan_pending |= project_event.rescan || self.project.watcher.take_overflowed();
        if rescan_project_if_due(
            &mut self.project,
            &self.baseline,
            &mut self.pending,
            &mut self.blocked,
            &self.control,
            &mut self.last_rescan,
            &mut self.rescan_pending,
        ) {
            self.push_ready = true;
            self.last_event = Instant::now();
            self.push_retry_delay = Duration::ZERO;
        }
        if let Some(ready) = apply_rebase_request(
            &self.context,
            &mut self.project,
            &mut self.baseline,
            &mut self.pending,
            &mut self.blocked,
            &self.control,
        )? {
            self.push_ready = ready;
            self.push_retry_delay = Duration::ZERO;
            self.rescan_pending = false;
            // A pull that preserved a blocked file left Studio's own changes
            // to that service unwritten. A rebase that drops the file edits
            // (a discard, a CLI push) must bring those changes in now, or
            // they stay unsynced until the next full comparison.
            if !self.studio_conflicts.is_empty() {
                let _guard = self.reconcile_concurrent_changes()?;
            } else if !self.control.status.lock_recover().unheld.is_empty() {
                // The command may have settled what Studio alone had.
                self.reconcile_retry = Some(Instant::now());
            }
        }
        let file_control = apply_file_control_changes(
            &self.project,
            &mut self.baseline,
            &mut self.pending,
            &mut self.blocked,
            &self.control,
        )?;
        if let Some(ready) = file_control.push_ready {
            self.push_ready = ready;
        }
        if file_control.push_immediately {
            self.last_event = Instant::now() - EVENT_DEBOUNCE;
            self.push_retry_delay = Duration::ZERO;
        }
        self.mark = project_event.mark.unwrap_or(self.mark);
        // A look at all files is still to find what came during a pause.
        if !self.rescan_pending {
            self.control.has_read(self.mark);
        }
        self.apply_retry_requests();
        Ok(file_control.retry_later)
    }

    fn apply_retry_requests(&mut self) {
        if self.control.review_settled.swap(false, Ordering::AcqRel) {
            self.reconcile_retry = Some(Instant::now());
            self.reconcile_retry_delay = Duration::ZERO;
        }
        if self.control.retry.swap(false, Ordering::AcqRel) {
            if self.reconcile_retry.is_some() {
                self.reconcile_retry = Some(Instant::now());
                self.reconcile_retry_delay = Duration::ZERO;
            }
            self.blocked.clear();
            self.push_retry_delay = Duration::ZERO;
            self.studio.retry_delay = Duration::ZERO;
            self.push_ready = true;
            self.studio.pull_ready = true;
            if self.studio.wait_paused {
                self.studio.resume_at = None;
            }
        }
        if self.control.retry_pull.swap(false, Ordering::AcqRel) {
            self.studio.pull_ready = true;
        }
    }

    /// Whether nothing but its time holds back a push.
    fn push_waits(&self) -> bool {
        self.push_ready
            && self.control.writes_enabled.load(Ordering::Acquire)
            && !self.rescan_pending
            && self.control.file_pause_count.load(Ordering::Acquire) == 0
            && self
                .pending
                .iter()
                .any(|path| !self.blocked.contains_key(path))
    }

    fn push_due(&self) -> bool {
        self.push_waits() && self.last_event.elapsed() >= EVENT_DEBOUNCE.max(self.push_retry_delay)
    }

    fn ask_ahead(&mut self) {
        let (tell, answer) = mpsc::sync_channel(1);
        let (context, bridge) = (self.context.clone(), Arc::clone(&self.bridge));
        thread::spawn(move || _ = tell.send(studio_push_state(&context, &bridge)));
        self.asked_ahead = Some(answer);
    }

    /// Studio's state for a push. One from before the push was due will do
    /// unless it told of changes, which may have been taken in since: the push
    /// ends where Studio is no longer at it.
    fn push_state(&self, ahead: Option<AskedAhead>) -> Result<StudioPushState> {
        match ahead.and_then(|answer| answer.recv().ok()) {
            Some(Ok(state)) if !state.pending => Ok(state),
            _ => studio_push_state(&self.context, &self.bridge),
        }
    }

    fn push_guard(
        &mut self,
        paths: &[PathBuf],
        ahead: Option<AskedAhead>,
    ) -> Result<Option<StudioChangeGuard>> {
        match self.push_state(ahead) {
            Ok(state) => {
                let Some(goes_beside) = self.goes_beside(&state, paths) else {
                    return Ok(None);
                };
                if goes_beside && !state.pending || self.pulled_around(&state.guard) {
                    return Ok(Some(state.guard));
                }
                if (paths.iter()).any(|path| self.project.full_push.contains(path))
                    && let Err(error) = self.project.reread(&self.context)
                {
                    self.block_unreadable_push(paths, &error);
                    return Ok(None);
                }
                self.reconcile_concurrent_changes()
            }
            Err(error) if automation_failure_ref(&error).0.c == "no_studio" => Err(error),
            Err(error) => {
                self.control.fail(format!(
                    "Live sync could not inspect Studio changes: {error:#}"
                ));
                self.push_ready = false;
                self.rescan_pending = true;
                Ok(None)
            }
        }
    }

    /// Whether the edits at `paths` can go from the last sync, or beside what a
    /// switch of Studio's panel holds back. `None` while a command is at work,
    /// which finds the baseline that this takes meanwhile.
    fn goes_beside(&mut self, state: &StudioPushState, paths: &[PathBuf]) -> Option<bool> {
        self.holds_back = state.holds_back;
        self.beside = None;
        let kept = |path: &Path| path.is_file() && self.baseline.contains_key(path);
        if !state.holds_back || !more_than_texts(paths, kept) {
            return Some(true);
        }
        if state.pending {
            return Some(false);
        }
        let _gate = self.bridge.try_acquire_edit_gate(
            self.context.runtime_id.as_deref(),
            &self.context.root,
            "live-sync",
        )?;
        let studio = (&self.context, &self.pair_key[..]);
        let beside = (self.coordinator).studio_beside_edits(studio, &self.bridge, paths);
        self.beside = beside.unwrap_or_else(|error| {
            log_global(
                5,
                format_args!("[renium] what Studio holds is compared: {error:#}"),
            );
            None
        });
        Some(self.beside.is_some())
    }

    /// Whether what Studio changed is only what a pull left for the stores the
    /// project lost: it wrote the rest around the edited files.
    fn pulled_around(&self, guard: &StudioChangeGuard) -> bool {
        !self.missing.is_empty() && self.studio.pulled_seq == Some(guard.change_seq)
    }

    /// Whether a pull left in Studio only what goes into the stores of a project
    /// that is from before Renium now.
    fn left_only_for_stores(&self, preserved: &[PathBuf]) -> bool {
        self.project.is_from_before_renium(&self.baseline)
            && preserved.iter().all(|path| {
                let path = self.project.root.join(path);
                !path.exists()
                    && (is_store_path(&path)
                        || self.missing.iter().any(|store| store.starts_with(&path)))
            })
    }

    /// Whether Git is moving files or stopped halfway for a conflict. The
    /// files are then neither read nor written.
    fn git_works(&mut self) -> bool {
        let works =
            (self.project.git.as_deref()).and_then(crate::project::version_control::git_work);
        match (&self.git_works, works) {
            (Some((since, told)), Some(works)) if *told == works => {
                if since.elapsed() >= GIT_WORK_NAMED {
                    self.control.fail(works);
                }
            }
            (told, works) => {
                if let Some((_, told)) = told {
                    self.control.clear_error_if(told);
                }
                self.git_works = works.map(|works| (Instant::now(), works));
            }
        }
        self.git_works.is_some()
    }

    /// Takes back what a command wrote that was stopped halfway, before it goes
    /// to Studio.
    fn take_back_unfinished(&self) {
        if !self.push_ready {
            return;
        }
        let root = Path::new(&self.context.root);
        match super::reconcile::history::take_back_unfinished(root) {
            Ok(commands) => {
                for command in commands {
                    log_global(
                        2,
                        format_args!(
                            "[renium] took back what `rbx {command}` had written when it was stopped"
                        ),
                    );
                }
            }
            Err(error) => self.control.fail(format!("{error:#}")),
        }
    }

    /// Looks for the stores the project lost: the news of a removed one can
    /// come after that of a file beside it.
    fn look_for_stores(&mut self) {
        let gone = (self.baseline.keys())
            .filter(|path| is_store_path(path) && !path.exists())
            .map(|path| (path.clone(), None))
            .collect::<Vec<_>>();
        self.blocked.extend(gone);
        self.hold_missing_stores();
    }

    /// Holds the stores the project lost until their files are back, with what
    /// was lost beside them, and says which they are. The rest goes on.
    fn hold_missing_stores(&mut self) {
        let unheld = (self.pending.iter())
            .filter(|path| is_store_path(path) && !path.exists())
            .map(|path| (path.clone(), None))
            .collect::<Vec<_>>();
        let held = unheld.is_empty();
        self.blocked.extend(unheld);
        let missing = missing_stores(&self.blocked).cloned().collect();
        if held && missing == self.missing {
            return;
        }
        if !self.missing.is_subset(&missing) {
            // What waited for a store that is back is looked at again.
            self.blocked.retain(|path, _| missing.contains(path));
            self.studio.pulled_seq = None;
            self.control.status.lock_recover().left_for_stores = None;
            self.rescan_pending = true;
            self.push_ready = true;
            self.last_event = Instant::now();
        }
        let (project, baseline) = (&self.project, &self.baseline);
        if !missing.is_empty() && project.is_from_before_renium(baseline) {
            // While a store was left, what was gone seemed lost with its own.
            self.rescan_pending = true;
            self.push_ready = true;
        }
        (self.pending).retain(|path| path.exists() || !project.lost_with_a_store(baseline, path));
        let shown = (missing.iter())
            .map(|path| path.strip_prefix(&project.root).unwrap_or(path))
            .collect::<Vec<_>>();
        let none_left = (baseline.keys())
            .filter(|path| is_store_path(path))
            .all(|path| missing.contains(path));
        let note = if shown.is_empty() {
            None
        } else if none_left && super::runtime::shares_with_rojo(&self.context) {
            Some(BEFORE_RENIUM.to_string())
        } else {
            let message = super::reconcile::missing_store_message(&shown);
            Some(format!("{message}."))
        };
        self.control.status.lock_recover().missing_stores = note;
        self.control.update_pending(&self.pending);
        self.missing = missing;
    }

    fn reconcile_concurrent_changes(&mut self) -> Result<Option<StudioChangeGuard>> {
        let both = std::mem::take(&mut self.studio_conflicts);
        self.look_for_stores();
        if self.git_works() {
            self.push_ready = false;
            self.reconcile_retry = Some(Instant::now() + RESCAN_RETRY);
            return Ok(None);
        }
        if !self.missing.is_empty() {
            // Nothing says what a lost store held, so the sides are not
            // compared: a pull goes around the edited files, which are sent
            // after it. One that Studio changed too waits for the stores.
            for path in both.into_iter().filter(|path| self.pending.contains(path)) {
                let held = self.project.stamp(&path).unwrap_or(None);
                self.blocked.insert(path, held);
            }
            let waits = !self.pending_push_paths().is_empty();
            self.reconcile_retry = waits.then(|| Instant::now() + RESCAN_RETRY);
            self.studio.pull_ready |= waits;
            self.push_ready = false;
            return Ok(None);
        }
        log_global(
            5,
            format_args!("[renium] reconcile reason: concurrent editor and Studio changes"),
        );
        let generation = self.control.generation.load(Ordering::Acquire);
        let Some(gate) = self.bridge.try_acquire_edit_gate(
            self.context.runtime_id.as_deref(),
            &self.context.root,
            "live-sync",
        ) else {
            return Ok(None);
        };
        let Some(activity) = self.control.begin_sync(generation) else {
            return Ok(None);
        };
        match self
            .coordinator
            .reconcile_current_with_gate_held(&self.context, &self.bridge)
        {
            Ok(setup) => {
                self.control.set_mode(setup.mode);
                self.control
                    .set_resolution_required(setup.resolution_required);
                (self.control.status.lock_recover()).tell_unheld(setup.unheld);
                if let Some(error) = setup.error.clone() {
                    self.control.fail_with_review(
                        error,
                        setup.conflicts.clone(),
                        setup.differences.clone(),
                    );
                } else {
                    self.control.clear_error();
                }
                if setup.note.is_some() {
                    self.control.status.lock_recover().note = setup.note;
                }
                self.baseline = scan(&self.project)?;
                self.pending.clear();
                self.blocked.clear();
                // Files edited since the reconcile read them are not in Studio
                // yet. Dropping them from the stamp baseline keeps later watcher
                // events for them from counting as already synchronized.
                let left = (&setup.key[..], &setup.unsynced_paths[..]);
                let now = (&*self.project, &self.baseline);
                for path in unsynced_files(&self.coordinator, &self.context, left, now)? {
                    self.baseline.remove(&path);
                    self.pending.insert(path);
                }
                self.control.update_pending(&self.pending);
                self.push_ready = !self.pending.is_empty();
                self.studio.pending_payload = None;
                self.studio.pull_ready = true;
                self.last_event = Instant::now();
                self.reconcile_retry = None;
                self.reconcile_retry_delay = Duration::ZERO;
                self.concurrent_edit_retries = 0;
            }
            Err(error) if automation_failure_ref(&error).0.c == "no_studio" => return Err(error),
            Err(error) => {
                drop((activity, gate));
                self.reconcile_failed("Live sync could not reconcile changes", &error);
            }
        }
        Ok(None)
    }

    /// Has a comparison that failed start over.
    fn reconcile_failed(&mut self, what: &str, error: &anyhow::Error) {
        self.push_ready = false;
        self.rescan_pending = true;
        // Project files changed under a reconcile that was already
        // running. That is ordinary activity, not a failure: try again
        // shortly with the newer files and only report it if it persists.
        if is_concurrent_edit_failure(error)
            && self.concurrent_edit_retries < CONCURRENT_EDIT_RETRY_LIMIT
        {
            self.concurrent_edit_retries += 1;
            log_global(
                3,
                format_args!(
                    "[renium] reconcile retry {} after concurrent edits: {error:#}",
                    self.concurrent_edit_retries
                ),
            );
            self.reconcile_retry = Some(Instant::now() + CONCURRENT_EDIT_RETRY_DELAY);
            return;
        }
        self.concurrent_edit_retries = 0;
        self.control.set_mode(PairMode::Verify);
        self.control
            .fail(format!("{what}: {}", live_failure_message(error)));
        // Studio still holds its changes and the files may never change
        // again, so nothing else would try again; retry with backoff.
        self.reconcile_retry_delay = if self.reconcile_retry_delay.is_zero() {
            Duration::from_secs(1)
        } else {
            (self.reconcile_retry_delay * 2).min(Duration::from_secs(30))
        };
        self.reconcile_retry = Some(Instant::now() + self.reconcile_retry_delay);
    }

    fn maybe_retry_reconcile(&mut self) -> Result<bool> {
        let Some(due) = self.reconcile_retry else {
            return Ok(false);
        };
        if Instant::now() < due
            || self.rescan_pending
            || self.control.file_pause_count.load(Ordering::Acquire) > 0
        {
            return Ok(false);
        }
        self.reconcile_retry = Some(Instant::now() + RESCAN_RETRY);
        self.reconcile_concurrent_changes()?;
        crate::daemon::memory::after_background_work();
        Ok(true)
    }

    fn pending_push_paths(&self) -> Vec<PathBuf> {
        paths_to_push(
            Path::new(&self.context.source),
            &self.pending,
            &self.blocked,
            |paths| self.mapped_into_a_service(paths),
        )
    }

    /// Those of `paths` that the project maps into a service, as `$path` of a
    /// Rojo project does.
    fn mapped_into_a_service(&self, paths: &[&PathBuf]) -> HashSet<PathBuf> {
        let Ok(loaded) = config::load_project(Some(Path::new(&self.context.project)), None) else {
            return HashSet::new();
        };
        let is_mapped = |path: &&&PathBuf| {
            !self.project.full_push.contains(**path)
                && config::services_of_source(&loaded, path).is_ok_and(|into| !into.is_empty())
        };
        paths
            .iter()
            .filter(is_mapped)
            .map(|path| (*path).clone())
            .collect()
    }

    fn prepare_push(&mut self, guard: StudioChangeGuard) -> Result<PreparedPush> {
        let paths = self.pending_push_paths();
        let mut refresh_project = paths
            .iter()
            .any(|path| self.project.full_push.contains(path));
        let mut parts = Vec::new();
        if refresh_project {
            let synced = self.project.synced.clone();
            self.project.reread(&self.context)?;
            parts = self.project.changed_values(synced.as_ref(), &paths);
            if !parts.is_empty() {
                self.project.synced = synced;
                refresh_project = false;
            }
        }
        let captured = if refresh_project {
            scan(&self.project)?
                .into_iter()
                .map(|(path, stamp)| (path, Some(stamp)))
                .collect()
        } else {
            capture_pending(&self.project, &self.baseline, &paths)?
        };
        Ok(PreparedPush {
            paths,
            parts,
            refresh_project,
            captured,
            guard,
        })
    }

    fn block_unreadable_push(&mut self, paths: &[PathBuf], error: &anyhow::Error) {
        self.control
            .fail(format!("Live sync could not read pending files: {error:#}"));
        for path in paths {
            self.blocked
                .insert(path.clone(), self.project.stamp(path).unwrap_or(None));
        }
        self.push_ready = false;
        self.rescan_pending = true;
    }

    fn execute_push(&self, push: &PreparedPush) -> Option<Result<LivePushResult>> {
        let generation = self.control.generation.load(Ordering::Acquire);
        let gate = self.bridge.try_acquire_edit_gate(
            self.context.runtime_id.as_deref(),
            &self.context.root,
            "live-sync",
        )?;
        let _activity = self.control.begin_sync(generation)?;
        if self.control.generation.load(Ordering::Acquire) != generation
            || self.control.file_pause_count.load(Ordering::Acquire) > 0
        {
            return None;
        }
        let push_started = Instant::now();
        // A whole push hands the observer on itself.
        let relay = (!push.refresh_project).then(|| self.held_relay());
        let mut left_by_push = None;
        let mut push_changes = || {
            if push.refresh_project {
                let validation_paths = push.captured.keys().cloned().collect::<Vec<_>>();
                self.coordinator
                    .validate_editor_changes(&self.context, &self.pair_key, &validation_paths)
                    .and_then(|()| push_full(&self.context, &self.bridge, Some(&push.guard)))
            } else {
                self.coordinator
                    .push_editor_changes(
                        &self.context,
                        &self.pair_key,
                        &self.bridge,
                        &push.sent(),
                        (Some(&push.guard), self.beside.as_ref()),
                    )
                    .and_then(
                        |AppliedEditorChanges {
                             accepted,
                             summary,
                             deferred,
                             left,
                         }| {
                            left_by_push = left;
                            let deferred = deferred_fields_error(&summary)?.map(|error| {
                                let files = (deferred.into_iter())
                                    .map(|path| absolute(path, &self.project.root))
                                    .collect();
                                (files, error)
                            });
                            Ok(LivePushResult {
                                accepted,
                                auto_desynced_packages: auto_desynced_packages(&summary),
                                unchanged: summary.get("unchanged") == Some(&Value::Bool(true)),
                                deferred,
                            })
                        },
                    )
            }
        };
        let result = match push_changes() {
            Err(error) if automation_failure_ref(&error).0.rt == 1 => {
                thread::sleep(Duration::from_millis(100));
                stop_listing();
                push_changes()
            }
            result => result,
        };
        stop_listing();
        if result.is_ok() && !push.refresh_project {
            let studio = (&self.context, &*self.bridge);
            let how = (None, self.holds_back, left_by_push.as_ref());
            hold_last_sync(&self.coordinator, studio, &self.pair_key, how);
        }
        drop(relay);
        drop(gate);
        log_global(
            5,
            format_args!(
                "[renium] live push execution: {:.1}ms",
                push_started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        Some(result)
    }

    fn record_full_push(&mut self, push: &PreparedPush) -> Result<bool> {
        log_global(
            5,
            format_args!("[renium] reconcile reason: full project push"),
        );
        match self
            .coordinator
            .reconcile_current(&self.context, &self.bridge)
        {
            Ok(setup) => {
                self.control.set_mode(setup.mode);
                self.control
                    .set_resolution_required(setup.resolution_required);
                (self.control.status.lock_recover()).tell_unheld(setup.unheld);
                if let Some(error) = setup.error.clone() {
                    self.control.fail_with_review(
                        error,
                        setup.conflicts.clone(),
                        setup.differences.clone(),
                    );
                    self.push_ready = false;
                    return Ok(false);
                }
            }
            Err(error) if automation_failure_ref(&error).0.c == "no_studio" => return Err(error),
            Err(error) => {
                self.reconcile_failed(
                    "Live sync applied files in Studio but could not record the shared state",
                    &error,
                );
                return Ok(false);
            }
        }
        self.project.synced.clone_from(&self.project.inputs.layout);
        let current = scan(&self.project)?;
        self.baseline = push
            .captured
            .iter()
            .filter_map(|(path, stamp)| stamp.map(|stamp| (path.clone(), stamp)))
            .collect();
        let (_, left) = self.coordinator.advance_baseline(
            &self.context,
            &self.bridge,
            &self.pair_key,
            &[],
            BaselineSide::Pushed,
        )?;
        let left = (left.iter()).map(|path| self.project.root.join(path));
        note_left(&self.project, &mut self.baseline, left);
        self.blocked.clear();
        self.pending.clear();
        queue_scan_changes(
            &self.project,
            &self.baseline,
            &current,
            &mut self.pending,
            &mut self.blocked,
        );
        Ok(true)
    }

    fn record_incremental_push(
        &mut self,
        push: &PreparedPush,
        mut accepted: PathMap<Option<PublishEntryState>>,
    ) {
        accepted.retain(|path, _| !push.parts.contains(path));
        if let Some(file) = push.parts.first().and_then(|part| part.parent()) {
            let sent = push.captured.get(file).copied().flatten();
            let sent = sent.map(|sent| PublishEntryState::File {
                sha256: format!("{:016x}", sent.hash),
                length: sent.length,
            });
            accepted.insert(file.to_path_buf(), sent);
        }
        add_unread(&push.captured, &mut accepted);
        for (path, expected) in accepted {
            let current = self.project.stamp(&path);
            if let Ok(Some(current)) = &current
                && note_unread(&path, *current, &mut self.baseline, &mut self.pending)
            {
                self.blocked.remove(&path);
                continue;
            }
            record_accepted_stamp(
                &self.project.root,
                &path,
                expected.as_ref(),
                current.as_ref().ok().and_then(|value| value.as_ref()),
                &mut self.baseline,
                &mut self.pending,
            );
            self.blocked.remove(&path);
            if let Err(error) = current {
                self.pending.insert(path);
                self.control.fail(format!(
                    "Live sync could not verify an accepted file: {error:#}"
                ));
                self.rescan_pending = true;
            }
        }
    }

    fn record_push_success(&mut self, push: &PreparedPush, result: LivePushResult) -> Result<bool> {
        let LivePushResult {
            accepted,
            auto_desynced_packages,
            unchanged,
            deferred,
        } = result;
        if push.refresh_project {
            if !self.record_full_push(push)? {
                return Ok(true);
            }
        } else {
            self.record_incremental_push(push, accepted);
        }
        if let Some((files, _)) = &deferred {
            hold_deferred(
                files,
                &push.captured,
                &mut self.baseline,
                &mut self.pending,
                &mut self.blocked,
            );
        }
        let root = Path::new(&self.context.root);
        let note = unkept_note(root, &self.pair_key)?;
        let mut sent = (push.sent().iter())
            .map(|path| path.strip_prefix(root).unwrap_or(path).to_path_buf())
            .collect::<Vec<_>>();
        // A metadata file says the rest of what the file beside it gives.
        let beside = (self.control.status.lock_recover().unheld.iter())
            .map(|unheld| unheld.path.clone())
            .filter(|path| sent.contains(&path.with_extension("meta.json")))
            .collect::<Vec<_>>();
        sent.extend(beside);
        settle_aside(root, &self.pair_key, &sent, true)?;
        let mut status = self.control.status.lock_recover();
        (status.unheld).retain(|unheld| !sent.contains(&unheld.path));
        if !unchanged {
            record_successful_push(&mut status, auto_desynced_packages);
            status.note = note;
        }
        if status.pull_failed() {
            self.studio.pull_ready = true;
        } else if !holds_failed(&self.blocked) {
            status.settle_error();
        }
        drop(status);
        let runtime = self.bridge.edit_runtime(self.context.runtime_id.as_deref());
        if let Some(runtime) = runtime.filter(|_| !unchanged) {
            sessions::outdate(&runtime, sessions::scripts(&push.paths));
        }
        if let Some((_, error)) = deferred {
            self.control.fail(error);
        }
        self.control.update_pending(&self.pending);
        self.control.show_links(&self.project, &self.baseline);
        self.push_ready = self
            .pending
            .iter()
            .any(|path| !self.blocked.contains_key(path));
        self.push_retry_delay = Duration::ZERO;
        self.last_event = Instant::now();
        self.note_shared_link_changes(&push.paths);
        Ok(false)
    }

    fn record_push_failure(&mut self, push: &PreparedPush, error: anyhow::Error) -> Result<bool> {
        if error.is::<StudioChangedBeforePush>() {
            self.push_ready = true;
            self.push_retry_delay = Duration::ZERO;
            self.last_event = Instant::now() - EVENT_DEBOUNCE;
            return Ok(true);
        }
        let failure = automation_failure_ref(&error);
        if failure.0.c == "no_studio" {
            return Err(error);
        }
        let retry = failure.0.rt == 1;
        self.control.fail(live_failure_message(&error));
        self.push_ready = retry;
        if retry {
            self.push_retry_delay = next_retry_delay(self.push_retry_delay);
            self.last_event = Instant::now();
        } else {
            let mut cannot = files_that_cannot_go(&self.project.root, &push.paths);
            let project = Some(Path::new(&self.context.project));
            if let Ok(loaded) = config::load_project(project, None) {
                let held = self.blocked.keys();
                cannot.extend(files_beside_unreadable(&loaded, &push.paths, held));
            }
            let failed = (&push.paths[..], &push.captured);
            hold_failed(failed, &cannot, &self.baseline, &mut self.blocked);
            self.push_ready = !cannot.is_empty();
        }
        Ok(false)
    }

    fn maybe_push(&mut self) -> Result<bool> {
        if !self.push_due() || self.waits_for_a_copy() {
            return Ok(false);
        }
        let ahead = self.asked_ahead.take();
        self.look_for_stores();
        let paths = self.pending_push_paths();
        if paths.is_empty() {
            self.push_ready = false;
            return Ok(false);
        }
        let alone = self.is_small(&paths);
        let push = || self.push_files(&paths, ahead);
        profile::logged("live push", || match alone {
            true => rayon_core::alone(push),
            false => push(),
        })
    }

    /// Whether so little is in the project and in the push of `paths` that
    /// other threads would not have it done sooner.
    fn is_small(&self, paths: &[PathBuf]) -> bool {
        let stores = self.baseline.iter();
        let stores = stores.filter(|(path, _)| path.extension().is_some_and(|it| it == "renium"));
        paths.len() <= 8
            && self.baseline.len() <= 2048
            && stores.map(|(_, stamp)| stamp.length).sum::<u64>()
                <= crate::system::contents::FEW_BYTES as u64
    }

    fn push_files(&mut self, paths: &[PathBuf], ahead: Option<AskedAhead>) -> Result<bool> {
        let project_moved = paths
            .iter()
            .any(|path| self.project.full_push.contains(path));
        // A push of the whole project would take from Studio what it alone has,
        // and one of a file in a place Studio lacks would make that anew.
        let compares = {
            let status = self.control.status.lock_recover();
            let gone = |path: &PathBuf| {
                let mut unheld = status
                    .unheld
                    .iter()
                    .filter(|it| it.kind == config::UnheldKind::Gone);
                unheld.any(|unheld| path.starts_with(self.project.root.join(&unheld.path)))
            };
            status.differs && (project_moved || paths.iter().any(gone))
        };
        if compares && let Err(error) = self.project.reread(&self.context) {
            self.block_unreadable_push(paths, &error);
            return Ok(true);
        }
        // The look at what Studio has and the push list the folders once.
        let _listed = ListedOnce::begin();
        if !self.rescan_pending {
            self.project.tell_projects(&self.baseline, &self.pending);
        }
        let conflicts = &self.studio_conflicts;
        let guard = if compares || paths.iter().any(|path| conflicts.contains(path)) {
            self.reconcile_concurrent_changes()?
        } else {
            self.push_guard(paths, ahead)?
        };
        let Some(guard) = guard else {
            return Ok(true);
        };
        let push = match self.prepare_push(guard) {
            Ok(push) => push,
            Err(error) => {
                self.block_unreadable_push(paths, &error);
                return Ok(true);
            }
        };
        let result = self.execute_push(&push);
        crate::daemon::memory::after_background_work();
        let Some(result) = result else {
            return Ok(true);
        };
        if (result.as_ref()).is_err_and(|error| error.is::<ComparedInstead>()) {
            self.reconcile_concurrent_changes()?;
            return Ok(true);
        }
        match result {
            Ok(generated_paths) => self.record_push_success(&push, generated_paths),
            Err(error) => self.record_push_failure(&push, error),
        }
    }

    /// Finds the services to make ready, or begins to make the copies of one
    /// that its first push would wait for, while nothing else is to do. Only
    /// pushes go on meanwhile, and the end of the session does not wait.
    fn make_ready(&mut self) {
        let is_quiet = !self.push_ready && !self.studio.pull_ready && self.pending.is_empty();
        if !is_quiet
            || self.last_event.elapsed() < SETTLE_QUIET_PERIOD
            || self.unready.as_ref().is_some_and(Vec::is_empty)
            || !self.control.writes_enabled.load(Ordering::Acquire)
        {
            return;
        }
        let context = self.context.clone();
        let waker = self.project.watcher.waker();
        let mut known = self.unready.take();
        let service = known.as_mut().and_then(Vec::pop);
        let files = match known {
            Some(_) => Vec::new(),
            None => self.baseline.keys().cloned().collect(),
        };
        let copied = service.clone();
        let work = thread::spawn(move || {
            let _selection = bound_context::select_for_thread(&context);
            let left = match (known, copied) {
                (Some(left), Some(service)) => {
                    make_ready_to_send(&context, &service).map(|()| left)
                }
                _ => services_to_make_ready(&context, files.iter()),
            };
            crate::daemon::memory::after_background_work();
            waker.wake();
            left.unwrap_or_else(|error| {
                // The push itself tells what is wrong.
                log_global(4, format_args!("[renium] no push made ready: {error:#}"));
                Vec::new()
            })
        });
        self.readying = Some(Readying { service, work });
    }

    fn still_copies(&mut self) -> bool {
        if let Some(done) = self.readying.take_if(|it| it.work.is_finished()) {
            self.unready = Some(done.work.join().unwrap_or_default());
        }
        self.readying.is_some()
    }

    /// Whether the push that is due may send some of the service whose copies
    /// are being made.
    fn waits_for_a_copy(&mut self) -> bool {
        if !self.still_copies() {
            return false;
        }
        let Some(service) = self.readying.as_ref().and_then(|it| it.service.as_ref()) else {
            return false;
        };
        let project = Some(Path::new(&self.context.project));
        let sent = config::load_project(project, None)
            .and_then(|loaded| config::services_of_sources(&loaded, &self.pending_push_paths()));
        !sent.is_ok_and(|sent| sent.is_some_and(|sent| !sent.contains(service)))
    }

    fn pull_due(&self) -> bool {
        self.studio.pull_ready
            && self.control.writes_enabled.load(Ordering::Acquire)
            && self.control.pull_changes.load(Ordering::Acquire)
            && self.control.file_pause_count.load(Ordering::Acquire) == 0
            && (!self.push_ready && !self.missing.is_empty()
                || (self.pending.iter()).all(|path| self.blocked.contains_key(path)))
            && self.last_pull_attempt.elapsed() >= self.studio.retry_delay
    }

    fn pull_studio(&mut self) -> Result<Option<PulledStudioChanges>> {
        let payload = self.studio.pending_payload.take();
        let unpushed = self
            .pending
            .iter()
            .chain(self.blocked.keys())
            .cloned()
            .collect();
        let (project, baseline) = (&self.project, &self.baseline);
        let aside = edited_aside(&project.root, &self.pair_key)?;
        let guard = unpushed_edits_guard(project, baseline, unpushed, aside, &self.pair_key);
        let _relay = self.held_relay();
        let pull = |payload| {
            let session = (&self.context, self.pair_key.as_str());
            let studio = (&*self.bridge, &*self.coordinator);
            pull_studio_changes(session, studio, &self.control, payload, &guard)
        };
        match pull(payload) {
            Err(error) if automation_failure_ref(&error).0.rt == 1 => {
                thread::sleep(Duration::from_millis(100));
                pull(None)
            }
            result => result,
        }
    }

    fn held_relay(&self) -> Option<LiveRelay<'_>> {
        let runtime = self.context.runtime_id.as_deref()?;
        Some(LiveRelay::hold(&self.bridge, runtime))
    }

    fn finish_studio_wait(&mut self) {
        self.studio.pull_ready = false;
        self.studio.wait_paused = false;
        let _ = self.studio_resume.try_send(());
    }

    fn acknowledge_pull(&self, pulled: &mut PulledStudioChanges) -> Result<()> {
        if let Err(error) = self.coordinator.advance_pulled_baseline(
            &self.context,
            &self.bridge,
            &self.pair_key,
            pulled.published.take_pulled(),
        ) {
            self.control.set_mode(PairMode::Verify);
            self.control.fail(format!(
                "Live sync saved Studio changes but could not record the shared state: {error:#}"
            ));
            return Ok(());
        }
        // A service whose store stayed pending (its push is blocked) was not
        // written; leaving it unacknowledged keeps the plugin's record of
        // those Studio changes, so a later pull delivers them once the
        // blocked edit is pushed or discarded.
        let Some(result) = acknowledge_live_pull_services(
            &pulled.published.preserved,
            &pulled.services,
            |acknowledged| {
                acknowledge_pulled_changes(
                    &self.bridge,
                    acknowledged,
                    pulled.seq,
                    &pulled.runtime_id,
                )
            },
        ) else {
            log_global(
                5,
                format_args!(
                    "[renium] live pull left seq {} unacknowledged while all pulled services are preserved",
                    pulled.seq
                ),
            );
            return Ok(());
        };
        match result {
            Ok(state) => {
                self.control.set_plugin_state(state);
                let differs = self.control.status.lock_recover().differs;
                if let Err(error) = self.coordinator.record_studio_checkpoint(
                    &self.context,
                    &self.pair_key,
                    (&self.control.plugin_snapshot(), differs),
                ) {
                    log_global(
                        5,
                        format_args!("[renium] Studio checkpoint update failed: {error:#}"),
                    );
                }
                log_global(
                    5,
                    format_args!("[renium] live pull acknowledged seq {}", pulled.seq),
                );
                Ok(())
            }
            Err(error) if automation_failure_ref(&error).0.c == "no_studio" => Err(error),
            Err(error) => {
                self.control.fail(format!(
                    "Live sync saved Studio changes but could not acknowledge them: {error:#}"
                ));
                Ok(())
            }
        }
    }

    fn record_pull(&mut self, mut pulled: PulledStudioChanges) -> Result<()> {
        let current = scan(&self.project)?;
        log_global(
            5,
            format_args!(
                "[renium] live pull publish: roots={} expected={}",
                pulled.published.changed_roots.len(),
                pulled.published.expected.len()
            ),
        );
        reconcile_published_changes(
            &self.project,
            &mut self.baseline,
            &current,
            &mut self.pending,
            &pulled.published,
        );
        log_global(
            5,
            format_args!(
                "[renium] live pull pending after publish: {}",
                self.pending.len()
            ),
        );
        let mut aside = BTreeSet::new();
        if !pulled.published.preserved.is_empty() {
            aside = edited_aside(&self.project.root, &self.pair_key)?;
        }
        for path in &pulled.published.preserved {
            if aside.contains(path) {
                self.reconcile_retry = Some(Instant::now());
            }
            self.studio_conflicts.insert(self.project.root.join(path));
        }
        // The undo entry is written; the replaced files need not outlive it.
        pulled.published.previous = None;
        let preserved = &pulled.published.preserved;
        let preserved_any = !preserved.is_empty();
        let for_stores = preserved_any && self.left_only_for_stores(preserved);
        let written = pulled.published.changed_roots.iter();
        follow_unkept(
            &self.project.root,
            &self.pair_key,
            written.map(PathBuf::as_path),
            false,
        )?;
        let note = unkept_note(&self.project.root, &self.pair_key)?;
        let mut status = self.control.status.lock_recover();
        status.left_for_stores = for_stores.then_some(pulled.seq);
        status.pulls = status.pulls.saturating_add(1);
        let wrote = (pulled.published.changed_roots.iter())
            .filter(|path| !super::reconcile::derived_project_path(path))
            .cloned()
            .collect::<Vec<_>>();
        if !wrote.is_empty() {
            status.wrote = Some((Instant::now(), wrote));
        }
        status.note = note;
        status.read_only_links_restored = pulled.published.read_only_links_restored.clone();
        status.differs |= !pulled.published.unheld.is_empty();
        (status.unheld).retain(|unheld| !pulled.services.contains(&unheld.service));
        status.unheld.append(&mut pulled.published.unheld);
        if !holds_failed(&self.blocked) {
            status.settle_error();
        }
        drop(status);
        self.control.update_pending(&self.pending);
        self.push_ready = !self.pending_push_paths().is_empty();
        self.studio.pulled_seq = preserved_any.then_some(pulled.seq);
        self.studio.retry_delay = if preserved_any && !for_stores {
            PRESERVED_PULL_RETRY_DELAY
        } else {
            Duration::ZERO
        };
        self.acknowledge_pull(&mut pulled)?;
        self.finish_studio_wait();
        if preserved_any && !for_stores {
            // The unwritten Studio changes are still pending on the plugin
            // side; look again after the delay instead of waiting for a new
            // Studio edit to announce them.
            self.studio.pull_ready = true;
        }
        let pulled_paths = pulled
            .published
            .expected
            .keys()
            .map(|path| self.project.root.join(path))
            .collect::<Vec<_>>();
        self.note_shared_link_changes(&pulled_paths);
        Ok(())
    }

    fn record_empty_pull(&mut self) {
        if !self.studio.retry_delay.is_zero() && !holds_failed(&self.blocked) {
            self.control.clear_error();
        } else {
            let mut status = self.control.status.lock_recover();
            if status.error.is_none() {
                status.settle_error();
            }
        }
        self.push_ready = !self.pending_push_paths().is_empty();
        self.studio.retry_delay = Duration::ZERO;
        self.finish_studio_wait();
    }

    fn record_pull_failure(&mut self, error: anyhow::Error) -> Result<()> {
        log_global(3, format_args!("[renium] live pull failed: {error:#}"));
        let failure = automation_failure_ref(&error);
        if failure.0.c == "no_studio" {
            return Err(error);
        }
        // A project file changed while Studio's side was exported. Those
        // edits are pending pushes; the next pass reconciles both sides.
        if is_concurrent_edit_failure(&error) {
            self.studio.pull_ready = true;
            self.studio.retry_delay = CONCURRENT_EDIT_RETRY_DELAY;
            return Ok(());
        }
        let retry = failure.0.rt == 1;
        self.control.fail(format!("{PULL_FAILED}{}", failure.0.m));
        // Observation resumes either way, with backoff: a pull that fails on
        // the current files (a store the daemon cannot decode) is tried again
        // once Studio reports a change, not parked until the session restarts.
        self.studio.retry_delay = next_retry_delay(self.studio.retry_delay);
        if retry {
            self.studio.pull_ready = true;
        } else {
            self.finish_studio_wait();
        }
        Ok(())
    }

    fn maybe_pull(&mut self) -> Result<bool> {
        if !self.pull_due() {
            return Ok(false);
        }
        profile::logged("live pull", || self.pull_files())
    }

    fn pull_files(&mut self) -> Result<bool> {
        let current = scan(&self.project)?;
        if queue_scan_changes(
            &self.project,
            &self.baseline,
            &current,
            &mut self.pending,
            &mut self.blocked,
        ) && !self.pending.is_empty()
        {
            self.control.update_pending(&self.pending);
            self.push_ready = true;
            self.last_event = Instant::now();
            return Ok(true);
        }
        self.last_pull_attempt = Instant::now();
        let generation = self.control.generation.load(Ordering::Acquire);
        let control = Arc::clone(&self.control);
        let bridge = Arc::clone(&self.bridge);
        let Some(_gate) = bridge.try_acquire_edit_gate(
            self.context.runtime_id.as_deref(),
            &self.context.root,
            "live-sync",
        ) else {
            return Ok(true);
        };
        let Some(_activity) = control.begin_sync(generation) else {
            return Ok(true);
        };
        match self.pull_studio() {
            Ok(Some(pulled)) => {
                self.record_pull(pulled)?;
                crate::daemon::memory::after_background_work();
            }
            Ok(None) => self.record_empty_pull(),
            Err(error) => self.record_pull_failure(error)?,
        }
        Ok(false)
    }

    fn run(mut self) -> Result<()> {
        let mut reported_status = None;
        while self.running() {
            if self.push_ready || self.studio.pull_ready {
                crate::plugins::verify_place_lease(
                    self.context.place_id,
                    self.context.resource_lease.as_ref(),
                )?;
            }
            let status = self.control.plugin_live_status();
            if reported_status.as_ref() != Some(&status) {
                if let Some(runtime_id) = self.context.runtime_id.as_deref() {
                    report_plugin_live_status(&self.bridge, runtime_id, &status);
                }
                reported_status = Some(status);
            }
            if self.process_events()? {
                thread::sleep(RESCAN_RETRY);
                continue;
            }
            if self.git_works() {
                thread::sleep(EVENT_DEBOUNCE);
                continue;
            }
            self.take_back_unfinished();
            self.hold_missing_stores();
            if self.maybe_push()? || self.still_copies() {
                continue;
            }
            if self.maybe_retry_reconcile()? {
                continue;
            }
            if self.maybe_propagate_shared_links() {
                continue;
            }
            self.maybe_pull()?;
            self.make_ready();
        }
        Ok(())
    }
}

fn run(worker: Worker) -> Result<()> {
    LiveLoop::new(worker)?.run()
}

const CONCURRENT_EDIT_RETRY_LIMIT: u32 = 20;
const CONCURRENT_EDIT_RETRY_DELAY: Duration = Duration::from_millis(500);

// A file or Studio change that landed while a sync pass was staged is
// ordinary activity (an editor saving, a collaborator moving a part), not a
// failure: the next pass simply starts from the newer state.
fn live_failure_message(error: &anyhow::Error) -> String {
    if let Some(refusal) = error.downcast_ref::<crate::editor::sync::SlowImportRequired>() {
        return refusal.live_message();
    }
    if error.is::<super::reconcile::SkippedPushReview>() {
        return format!("[review_skipped] {error:#}");
    }
    automation_failure_ref(error).0.m
}

fn is_concurrent_edit_failure(error: &anyhow::Error) -> bool {
    if error.is::<crate::editor::sync::SlowImportRequired>()
        || error.is::<super::reconcile::SkippedPushReview>()
        || error.is::<crate::snapshot::export::IncompleteRollback>()
    {
        return false;
    }
    is_concurrent_edit_message(&format!("{error:#}"))
}

/// Whether the failure a request answered with is of edits that raced its
/// sync pass, which a retry starts over from. One whose code names a review
/// or a recovery is not, whatever its text quotes.
pub(crate) fn is_concurrent_edit_reply(failure: &super::Failure) -> bool {
    !matches!(
        failure.0.c.as_str(),
        "slow_import_required" | "review_skipped" | "recovery_required"
    ) && is_concurrent_edit_message(&failure.0.m)
}

fn is_concurrent_edit_message(message: &str) -> bool {
    let retryable =
        message.contains("retry the sync") || message.contains("retry without overwriting");
    retryable
        && (message.contains("changed while")
            || message.contains("changed during")
            || message.contains("Studio changed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_that_a_push_marked_changed_stay_named() {
        let mut status = Status::default();
        let summary = json!({ "autoDesyncedPackages": ["ReplicatedStorage.Shop"] });
        let packages = auto_desynced_packages(summary.as_object().unwrap());
        record_successful_push(&mut status, packages);
        // A later push that marks none leaves them, as they still wait to be published.
        record_successful_push(&mut status, auto_desynced_packages(&serde_json::Map::new()));
        let told = json!(status);
        assert_eq!(
            [
                &told["autoDesyncedPackages"],
                &told["autoDesyncedAtPush"],
                &told["pushes"]
            ],
            [&json!(["ReplicatedStorage.Shop"]), &json!(1), &json!(2)]
        );
    }

    #[test]
    fn live_sync_of_two_projects_starts_at_the_same_time() {
        let live = Manager::default();
        let start = |root: &str| live.transition_lock(Path::new(root));
        let (one, two, again) = (start("one"), start("two"), start("one"));
        let _starts = one.lock_recover();
        assert!(two.try_lock().is_ok());
        assert!(again.try_lock().is_err());
    }

    #[test]
    fn edits_racing_a_reconcile_are_retried_quietly_and_real_failures_are_not() {
        for message in [
            "Project file src/A.luau changed while its Studio update was being prepared; retry the sync",
            "Project files changed while Studio export was running; retry without overwriting: instances/Workspace.renium",
            "Project files changed while Studio recovery was being captured; retry the sync",
            "Project store instances/Workspace.renium changed while Studio changes to the same instances were being applied; retry the sync",
            "Studio changed Workspace while native import was staged; retry the sync",
            "Bridge method getEditorBinaryOverlayChunk failed: Studio changed Workspace while native sync was staged: Workspace.Car.Body (property CFrame); retry the sync",
            "Bridge method finishEditorBinaryExport failed: Studio changed Workspace during native export; retry the sync",
            "Bridge method readEditorBinaryExport failed: Studio changed the place during native export; retry the sync",
            "Studio native Workspace snapshot contains 14632 instances; expected 14633: Studio changed Workspace during native export; retry the sync",
        ] {
            assert!(
                is_concurrent_edit_failure(&anyhow::anyhow!(message)),
                "{message}"
            );
        }
        for message in [
            "Studio did not retain the reconciled project state: src/A.luau",
            "Sync needs review: src/A.luau changed on both sides",
            "Studio changed Workspace while native import was staged",
            "Bridge call getStudioChangeState exceeded its response deadline",
        ] {
            assert!(
                !is_concurrent_edit_failure(&anyhow::anyhow!(message)),
                "{message}"
            );
        }
    }

    /// A publication that could not put back all it moved aside quotes the
    /// race that stopped it. It is shown as a failure that names the folder
    /// holding the files, at the pull, the reconcile and the restore.
    #[test]
    fn an_incomplete_rollback_is_shown_and_not_retried_as_a_racing_edit() {
        let container = Path::new("project/.renium/export-1");
        let rollback = crate::snapshot::export::IncompleteRollback::after_changed_files(container);
        let error = anyhow::Error::new(rollback).context("live pull");
        assert!(is_concurrent_edit_message(&format!("{error:#}")));
        assert!(!is_concurrent_edit_failure(&error));
        let failure = automation_failure_ref(&error);
        assert_eq!(failure.0.c, "recovery_required");
        assert_eq!(failure.0.rt, 0);
        assert!(!is_concurrent_edit_reply(&failure));
        assert!(
            failure.0.m.contains(&container.display().to_string()),
            "{}",
            failure.0.m
        );
        let race = automation_failure_ref(&anyhow::anyhow!(
            "Project files changed while Studio recovery was being captured; retry the sync"
        ));
        assert!(is_concurrent_edit_reply(&race));
    }

    #[test]
    fn a_wait_counts_the_quiet_from_when_it_was_asked() {
        let control = Control::new("root".into(), true, false, PairMode::Reconcile, false);
        let asked = Instant::now() - SETTLE_QUIET_PERIOD;
        let settled = || control.wait_settled(asked, Duration::ZERO);
        *control.last_activity.lock_recover() = asked;
        assert!(settled());
        let told = |seq: u64| control.set_plugin_state(json!({"runtimeId": "a", "seq": seq}));
        told(1);
        assert!(settled(), "Studio's first word is no change");
        told(2);
        assert!(!settled());
        assert!(control.wait_settled(asked, Duration::from_secs(5)));
        control.set_plugin_state(json!({
            "runtimeId": "a", "seq": 2, "runtimeSettingChangeCount": 1, "editorActionCount": 1,
        }));
        *control.last_activity.lock_recover() = asked;
        assert!(settled(), "what waits for an editor is no sync");
        control.set_plugin_state(json!({"runtimeId": "a", "seq": 2, "pendingChanges": 1}));
        *control.last_activity.lock_recover() = asked;
        assert!(!settled());
        let unsettled = || unsettled_reason(&control.snapshot(), &control.plugin_snapshot());
        control.status.lock_recover().running = true;
        assert!(unsettled().is_some());
        for (left, waits) in [(1, false), (2, true)] {
            control.status.lock_recover().left_for_stores = Some(left);
            *control.last_activity.lock_recover() = asked;
            assert_eq!((settled(), unsettled().is_none()), (waits, waits), "{left}");
        }
        let watcher = crate::system::watch::FileWatcher::new(8).unwrap();
        control.waker.set(watcher.waker()).unwrap();
        let limit = Duration::from_secs(10);
        thread::scope(|scope| {
            let wait = scope.spawn(|| control.wait_settled(asked, limit));
            let news = watcher.receiver().recv_timeout(limit).unwrap().unwrap();
            thread::sleep(SETTLE_QUIET_PERIOD * 2);
            assert!(!wait.is_finished(), "a file just saved may be unread");
            control.has_read(news.tracker().unwrap());
            assert!(wait.join().unwrap());
        });
    }

    #[test]
    fn studio_pull_settles_only_on_the_same_runtime_revision() {
        let initial = json!({ "runtimeId": "runtime-a", "seq": 10 });
        let same = json!({ "runtimeId": "runtime-a", "seq": 10 });
        let advanced = json!({ "runtimeId": "runtime-a", "seq": 11 });
        let replaced = json!({ "runtimeId": "runtime-b", "seq": 10 });

        assert_eq!(
            studio_change_revision(&initial),
            studio_change_revision(&same)
        );
        assert_ne!(
            studio_change_revision(&initial),
            studio_change_revision(&advanced)
        );
        assert_ne!(
            studio_change_revision(&initial),
            studio_change_revision(&replaced)
        );
    }

    #[test]
    fn a_team_create_place_names_who_runs_live_sync() {
        for free in [
            Value::Null,
            json!({ "teamCreate": false, "held": false }),
            json!({ "teamCreate": true, "held": true, "holder": { "userId": 11 } }),
        ] {
            assert!(live_sync_refusal(&free).is_none(), "{free}");
        }
        let since = (crate::app::timing::current_millis() / 1000) as u64 - 600;
        let bob = json!({
            "userId": 22, "name": "bob", "displayName": "Bob B", "since": since, "version": "0.7.1",
        });
        let held = live_sync_refusal(&json!({ "teamCreate": true, "held": false, "holder": bob }))
            .unwrap();
        assert!(
            held.contains("Bob B (@bob, user 22), for 10 min, Renium 0.7.1")
                && held.contains("`rbx lon --take-over`")
                && held.contains("stays connected"),
            "{held}"
        );
        let taken = live_sync_refusal(&json!({
            "teamCreate": true, "held": false, "holder": bob, "lost": { "userId": 22, "at": since },
        }))
        .unwrap();
        assert!(
            taken.starts_with("Live Sync stopped here: Bob B (@bob, user 22)"),
            "{taken}"
        );
        let removed = live_sync_refusal(&json!({
            "teamCreate": true, "held": false, "lost": { "at": since },
        }))
        .unwrap();
        assert!(removed.contains("older than 0.7.1"), "{removed}");
        let rojo = live_sync_refusal(&json!({
            "teamCreate": true, "held": false,
            "holder": { "userId": 22, "name": "bob", "displayName": "Bob B", "program": "Rojo" },
        }))
        .unwrap();
        assert!(
            rojo.starts_with("Bob B (@bob, user 22) syncs this Team Create place with Rojo"),
            "{rojo}"
        );
        assert_eq!(
            live_sync_holder_text(&json!({ "userId": 22, "name": "bob", "displayName": "bob" })),
            "@bob (user 22)"
        );
        assert_eq!(live_sync_holder_text(&json!({ "userId": 22 })), "user 22");
    }

    #[test]
    fn persisted_live_sync_restores_its_exact_studio_target() {
        let published = serde_json::to_vec(&EnabledMarker {
            version: ENABLED_MARKER_VERSION,
            target: "published:123:456".to_string(),
        })
        .unwrap();
        assert_eq!(
            saved_studio_target(&published),
            Some(StudioReopenTarget {
                file: None,
                game_id: Some(123),
                place_id: Some(456),
            })
        );

        let local = serde_json::to_vec(&EnabledMarker {
            version: ENABLED_MARKER_VERSION,
            target: "local-file:e:/downloads/TestPlace.rbxl".to_string(),
        })
        .unwrap();
        assert_eq!(
            saved_studio_target(&local),
            Some(StudioReopenTarget {
                file: Some(PathBuf::from("e:/downloads/TestPlace.rbxl")),
                game_id: None,
                place_id: None,
            })
        );
        assert_eq!(saved_studio_target(b"{}"), None);
    }

    fn project_at(root: &Path) -> WatchProject {
        WatchProject {
            root: root.to_path_buf(),
            source: root.join("src"),
            git: None,
            roots: BTreeSet::from([root.join("src"), root.join("instances")]),
            files: BTreeSet::new(),
            full_push: BTreeSet::new(),
            shares_with_rojo: false,
            layout: None,
            parts: Vec::new(),
        }
    }

    #[test]
    fn only_a_project_file_with_other_values_goes_by_its_parts() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-project-values");
        let _cleanup = crate::system::files::OnDrop::new(|| drop(fs::remove_dir_all(&root)));
        fs::create_dir_all(root.join("lib"))?;
        let file = root.join("default.project.json");
        let context = BoundContext {
            project: file.display().to_string(),
            root: root.display().to_string(),
            source: root.join("src").display().to_string(),
            experience: root.display().to_string(),
            id: 1,
            initialized: true,
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        let read = |hour: u8, path: &str| {
            let tree = format!(
                r#""$className":"DataModel","Lighting":{{"$properties":{{"ClockTime":{hour}}}}},"ReplicatedStorage":{{"Lib":{{"$path":"{path}"}}}}"#
            );
            fs::write(&file, format!(r#"{{"name":"g","tree":{{{tree}}}}}"#))?;
            read_watch_project(&context)
        };
        let synced = read(9, "lib")?.layout;
        assert!(synced.is_some());
        let now = read(7, "lib")?;
        let script = root.join("lib/Main.luau");
        let parts = ["Lighting", "ReplicatedStorage"].map(|service| file.join(service));
        let edited = [file.clone(), script];
        assert_eq!(now.changed_values(synced.as_ref(), &edited), parts);
        let mapped = [file.clone(), root.join("lib")];
        for (synced, paths) in [(None, &edited), (synced.as_ref(), &mapped)] {
            assert!(now.changed_values(synced, paths).is_empty());
        }
        fs::create_dir_all(root.join("other"))?;
        let other = read(7, "other")?;
        assert!(other.changed_values(synced.as_ref(), &edited).is_empty());
        Ok(())
    }

    /// A push of Live Sync finds them so, also one that is new and not synced.
    #[test]
    fn the_files_live_sync_knows_tell_what_projects_there_are() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-told-projects");
        for folder in ["src/shared/In", "one", "two"] {
            fs::create_dir_all(root.join(folder))?;
        }
        let tree = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#;
        fs::write(root.join("default.project.json"), tree)?;
        let project_of = |name: &str| {
            let file = root.join(format!("src/shared/In/{name}.project.json"));
            let tree = format!(r#"{{"name":"{name}","tree":{{"$path":"../../../{name}"}}}}"#);
            fs::write(&file, tree).map(|()| file)
        };
        project_of("one")?;
        let project = read_watch_project(&crate::tests::support::bound_to(&root))?;
        let synced = scan(&project)?;
        let pending = BTreeSet::from([project_of("two")?]);
        let loaded = config::load_project(None, Some(&root))?;
        let _request = ListedOnce::of_request();
        crate::system::listing::LISTED.take();
        project.tell_projects(&synced, &pending);
        let found = config::sources_elsewhere(&loaded)?;
        assert_eq!(found, ["one", "two"].map(|name| root.join(name)));
        let listed = crate::system::listing::LISTED.take();
        let again = listed.iter().filter(|at| at.starts_with(root.join("src")));
        assert_eq!(again.count(), 0, "{listed:?}");
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_script_gone_with_every_store_of_a_rojo_project_is_deleted() {
        let root = crate::tests::support::project_dir("live-before-renium");
        let [script, store, other] = [
            "src/ReplicatedStorage/Main.luau",
            "instances/ReplicatedStorage.renium",
            "instances/Lighting.renium",
        ]
        .map(|path| root.join(path));
        for path in [&script, &store, &other] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "1").unwrap();
        }
        let mut project = project_at(&root);
        let baseline = scan(&project).unwrap();
        fs::remove_file(&script).unwrap();
        fs::remove_file(&store).unwrap();
        for (shares, is_other_left, goes) in [
            (true, true, false),
            (false, false, false),
            (true, false, true),
        ] {
            project.shares_with_rojo = shares;
            if !is_other_left {
                let _ = fs::remove_file(&other);
            }
            let current = scan(&project).unwrap();
            let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
            queue_scan_changes(&project, &baseline, &current, &mut pending, &mut blocked);
            assert_eq!(pending.contains(&script), goes, "{shares} {is_other_left}");
            assert!(!pending.contains(&store) && blocked.contains_key(&store));
        }
    }

    /// What a push left to be sent stays so, whether it was one of all files.
    #[test]
    fn files_that_a_push_did_not_send_stay_pending() {
        let root = crate::tests::support::project_dir("live-left");
        let project = project_at(&root);
        let [sent, left, gone] = ["Sent", "Left", "Gone"]
            .map(|name| root.join(format!("src/ReplicatedStorage/{name}.luau")));
        let stamp = |hash| FileStamp {
            directory: false,
            link: false,
            length: 1,
            hash,
        };
        for full in [true, false] {
            let snapshot = PathMap::from([(sent.clone(), stamp(2)), (left.clone(), stamp(2))]);
            let before = [&sent, &left, &gone].map(|path| (path.clone(), stamp(1)));
            let (mut baseline, mut pending) = (PathMap::from(before), BTreeSet::new());
            let entries = snapshot
                .iter()
                .map(|(path, now)| (path.clone(), Some(*now)));
            let captured = CapturedState {
                full,
                scopes: BTreeSet::from([root.join("src")]),
                entries: entries.collect(),
                left: BTreeSet::from([left.clone(), gone.clone()]),
            };
            apply_captured_rebase(
                &project,
                &mut baseline,
                &snapshot,
                &mut pending,
                &mut PathMap::new(),
                captured,
            );
            assert_eq!(pending, [&left, &gone].map(PathBuf::clone).into(), "{full}");
        }
    }

    #[test]
    fn files_written_into_new_folders_are_all_queued() {
        let root = crate::tests::support::project_dir("live-new-folders");
        let source = root.join("src");
        fs::create_dir_all(&source).unwrap();
        let mut project = WatchedProject {
            inputs: project_at(&root),
            watcher: FileWatcher::new(100_000).unwrap(),
            synced: None,
        };
        project
            .watcher
            .set_inputs(&BTreeSet::new(), &BTreeSet::from([source.clone()]))
            .unwrap();
        let control = Control::new(root.clone(), true, false, PairMode::Reconcile, false);
        let writer = thread::spawn(move || {
            let mut written = BTreeSet::new();
            for folder in 0..400 {
                for file in 0..20 {
                    fs::write(source.join(format!("Old{file}.luau")), folder.to_string()).unwrap();
                }
                let inner = source.join(format!("D{folder}/In"));
                fs::create_dir_all(&inner).unwrap();
                for (index, folder) in [inner.parent().unwrap(), &inner].iter().enumerate() {
                    let file = folder.join(format!("F{index}.luau"));
                    fs::write(&file, "return 1\n").unwrap();
                    written.insert(file);
                }
            }
            written
        });
        let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
        let mut told = false;
        let mut receive = |pending: &mut BTreeSet<PathBuf>| {
            let event = receive_project_event(
                &mut project,
                &PathMap::new(),
                pending,
                &mut blocked,
                &control,
                Duration::from_millis(50),
            )
            .unwrap();
            told |= event.rescan || project.watcher.take_overflowed();
            event.changed
        };
        while !writer.is_finished() {
            receive(&mut pending);
        }
        let written = writer.join().unwrap();
        // A busy computer can take seconds to tell of a change.
        let mut quiet = Instant::now();
        while !written.is_subset(&pending) && quiet.elapsed() < Duration::from_secs(20) {
            if receive(&mut pending) {
                quiet = Instant::now();
            }
        }
        // A Windows too busy to keep up says so, and Live Sync looks through all files.
        let missing = written.difference(&pending).collect::<Vec<_>>();
        assert!(
            missing.is_empty() || cfg!(windows) && told,
            "told: {told}, {missing:?}"
        );
    }

    #[test]
    fn files_written_after_the_watched_folder_came_back_are_queued() {
        let root = crate::tests::support::project_dir("live-folder-back");
        let source = root.join("src/server");
        fs::create_dir_all(source.join("Old")).unwrap();
        let mut inputs = project_at(&root);
        inputs.files = BTreeSet::from([root.join("renium.project.json")]);
        inputs.roots = BTreeSet::from([source.clone()]);
        let mut watcher = FileWatcher::new(8).unwrap();
        (watcher.set_inputs(&inputs.files, &inputs.roots)).unwrap();
        let mut project = WatchedProject {
            inputs,
            watcher,
            synced: None,
        };
        let control = Control::new(root.clone(), true, false, PairMode::Reconcile, false);
        let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
        let mut settle = |project: &mut WatchedProject| {
            let mut quiet = Instant::now();
            while quiet.elapsed() < Duration::from_secs(1) {
                let event = receive_project_event(
                    project,
                    &PathMap::new(),
                    &mut pending,
                    &mut blocked,
                    &control,
                    Duration::from_millis(50),
                )
                .unwrap();
                let mut lost = event.rescan || project.watcher.take_overflowed();
                let changed = rescan_project_if_due(
                    project,
                    &PathMap::new(),
                    &mut pending,
                    &mut blocked,
                    &control,
                    &mut (Instant::now() - RESCAN_RETRY),
                    &mut lost,
                );
                if event.changed || changed {
                    quiet = Instant::now();
                }
            }
            pending.clone()
        };
        for (round, moved) in [false, true].into_iter().enumerate() {
            if moved {
                fs::rename(&source, root.join("src/old")).unwrap();
            } else {
                fs::remove_dir_all(&source).unwrap();
            }
            settle(&mut project);
            fs::create_dir_all(&source).unwrap();
            for name in ["First", "Second"] {
                let file = source.join(format!("{name}{round}.luau"));
                let companion = source.join(format!("._{name}{round}.luau"));
                fs::write(&companion, [0, 5, 22, 7]).unwrap();
                fs::write(&file, "return 1\n").unwrap();
                let queued = settle(&mut project);
                assert!(queued.contains(&file), "{name}, {moved}");
                assert!(!queued.contains(&companion), "{name}, {moved}");
            }
        }
        // All files are looked through only where news of them was lost, not
        // twice at once, and not while they are paused.
        let (now, before) = (Instant::now(), Instant::now() - RESCAN_RETRY);
        for (lost, paused, last) in [
            (true, false, before),
            (false, false, before),
            (true, false, now + RESCAN_RETRY * 100),
            (true, true, before),
        ] {
            if paused {
                control.pause();
            }
            let (mut at, mut still_lost) = (last, lost);
            rescan_project_if_due(
                &mut project,
                &PathMap::new(),
                &mut pending,
                &mut blocked,
                &control,
                &mut at,
                &mut still_lost,
            );
            let looks = lost && !paused && last == before;
            assert_eq!(at != last, looks, "{lost}, {paused}");
            assert_eq!(still_lost, lost && !looks);
        }
    }

    #[test]
    fn a_failed_pull_waits_longer_until_studio_has_something_new() {
        let control = Control::new("game".into(), true, false, PairMode::Reconcile, false);
        let (send, events) = mpsc::channel();
        let (resume, _resumed) = mpsc::sync_channel(1);
        let mut state = StudioEventState::default();
        let delay = Duration::from_secs(2);
        for (seq, waits) in [(1, Duration::ZERO), (1, delay), (2, Duration::ZERO)] {
            let payload = json!({ "seq": seq, "dirtyServices": ["Workspace"] });
            send.send(StudioEvent::State(payload)).unwrap();
            poll_studio_event(&control, &events, &resume, &mut state).unwrap();
            assert!(state.pull_ready);
            assert_eq!(state.retry_delay, waits);
            state.retry_delay = delay;
            state.wait_paused = false;
        }
    }

    #[test]
    fn an_error_of_waiting_for_studio_goes_once_studio_answers() {
        let control = Control::new("game".into(), true, false, PairMode::Reconcile, false);
        let (send, events) = mpsc::channel();
        let (resume, _resumed) = mpsc::sync_channel(1);
        let mut state = StudioEventState::default();
        let frozen = StudioEvent::Error(anyhow::anyhow!("Studio has not answered for 4 s"));
        let answer = StudioEvent::State(json!({ "seq": 1, "dirtyServices": [] }));
        for (event, failed, waits) in [(frozen, true, 0.), (answer, false, 25.)] {
            send.send(event).unwrap();
            poll_studio_event(&control, &events, &resume, &mut state).unwrap();
            assert_eq!(control.status.lock_recover().error.is_some(), failed);
            assert_eq!(control.studio_wait_seconds(), waits);
            state.wait_paused = false;
        }
    }

    #[test]
    fn files_that_failed_together_go_again_once_one_of_them_changed() {
        let root = PathBuf::from("test-project");
        let project = project_at(&root);
        let [bad, good, lost] =
            ["src/bad.luau", "src/good.luau", "src/Gone.renium"].map(|path| root.join(path));
        let attempted = FileStamp {
            directory: false,
            link: false,
            length: 8,
            hash: 1,
        };
        let edited = FileStamp {
            hash: 2,
            ..attempted
        };
        for (now, left) in [(Some(attempted), 3), (Some(edited), 1), (None, 1)] {
            let mut pending = BTreeSet::from([bad.clone(), good.clone()]);
            let mut blocked = PathMap::from([
                (bad.clone(), Some(attempted)),
                (good.clone(), Some(attempted)),
                (lost.clone(), None),
            ]);
            let baseline = PathMap::new();
            let again = queue_path(&project, &baseline, (&bad, now), &mut pending, &mut blocked);
            assert_eq!((again, blocked.len()), (left == 1, left));
        }
    }

    #[test]
    fn a_file_that_cannot_go_holds_back_only_itself_and_its_folder() {
        let root = PathBuf::from("test-project");
        let [new, bad, beside, later, empty] = [
            "src/New",
            "src/New/Bad.luau",
            "src/New/Good.luau",
            "src/Z.luau",
            "src/None",
        ]
        .map(|path| root.join(path));
        let stamp = |directory| {
            Some(FileStamp {
                directory,
                link: false,
                length: 8,
                hash: 1,
            })
        };
        let captured = [
            (&new, true),
            (&bad, false),
            (&beside, false),
            (&later, false),
            (&empty, true),
        ];
        let captured = captured.map(|(path, folder)| (path.clone(), stamp(folder)));
        let captured = PathMap::from(captured);
        let paths = captured.keys().cloned().collect::<Vec<_>>();
        for (cannot, held) in [
            (BTreeSet::from([bad.clone()]), vec![&new, &bad]),
            (BTreeSet::new(), vec![&new, &bad, &beside, &later]),
        ] {
            let mut blocked = PathMap::new();
            hold_failed((&paths, &captured), &cannot, &PathMap::new(), &mut blocked);
            assert_eq!(blocked.keys().collect::<Vec<_>>(), held);
        }
    }

    #[test]
    fn acknowledged_intermediate_state_does_not_erase_a_later_revert() {
        let root = PathBuf::from("test-project");
        let project = project_at(&root);
        let path = root.join("src/changed.luau");
        let old = FileStamp {
            directory: false,
            link: false,
            length: 8,
            hash: 1,
        };
        let sent = FileStamp {
            directory: false,
            link: false,
            length: 8,
            hash: 2,
        };
        for (before, accepted) in [
            (Some(old), Some(sent)),
            (None, Some(sent)),
            (Some(old), None),
        ] {
            let mut baseline = before
                .map(|value| (path.clone(), value))
                .into_iter()
                .collect();
            let current = before
                .map(|value| (path.clone(), value))
                .into_iter()
                .collect();
            let mut pending = BTreeSet::from([path.clone()]);
            let expected = accepted.map(|value| PublishEntryState::File {
                sha256: format!("{:016x}", value.hash),
                length: value.length,
            });
            record_accepted_stamp(
                &root,
                &path,
                expected.as_ref(),
                before.as_ref(),
                &mut baseline,
                &mut pending,
            );
            assert!(baseline.get(&path).copied() == accepted);
            queue_scan_changes(
                &project,
                &baseline,
                &current,
                &mut pending,
                &mut PathMap::new(),
            );
            assert_eq!(pending, BTreeSet::from([path.clone()]));
            record_accepted_stamp(
                &root,
                &path,
                expected.as_ref(),
                accepted.as_ref(),
                &mut baseline,
                &mut pending,
            );
            assert!(pending.is_empty());
        }
    }

    #[test]
    fn a_file_gone_only_while_a_push_read_the_files_is_pushed_again() {
        let root = PathBuf::from("test-project");
        let [back, gone] = ["src/Back/init.luau", "src/Gone.luau"].map(|path| root.join(path));
        let there = FileStamp {
            directory: false,
            link: false,
            length: 8,
            hash: 1,
        };
        let captured = PathMap::from([(back.clone(), Some(there)), (gone.clone(), Some(there))]);
        let mut accepted = PathMap::new();
        add_unread(&captured, &mut accepted);
        let mut baseline = PathMap::new();
        let mut pending = BTreeSet::from([back.clone(), gone]);
        for (path, expected) in accepted {
            let current = (path == back).then_some(&there);
            let expected = expected.as_ref();
            record_accepted_stamp(&root, &path, expected, current, &mut baseline, &mut pending);
        }
        assert!(baseline.is_empty());
        assert_eq!(pending, BTreeSet::from([back]));
    }

    #[test]
    fn a_rename_in_case_alone_is_sent_there_and_back() {
        let root = crate::tests::support::project_dir("live-case-rename");
        let service = root.join("src/ReplicatedStorage");
        fs::create_dir_all(service.join("Kit")).unwrap();
        fs::write(service.join("Config.luau"), "return 1\n").unwrap();
        fs::write(service.join("Kit/Tool.luau"), "return 2\n").unwrap();
        let mut project = WatchedProject {
            inputs: project_at(&root),
            watcher: FileWatcher::new(8).unwrap(),
            synced: None,
        };
        let mut baseline = scan(&project).unwrap();
        for (from, to, below) in [
            ("Config.luau", "config.luau", None),
            ("config.luau", "Config.luau", None),
            ("Kit", "kit", Some("Tool.luau")),
            ("kit", "Kit", Some("Tool.luau")),
        ] {
            let [old, new] = [from, to].map(|name| service.join(name));
            // Wine leaves a file as it is where only the case of its name changes.
            fs::rename(&old, root.join("aside")).unwrap();
            fs::rename(root.join("aside"), &new).unwrap();
            let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
            for (mode, path) in [
                (notify::event::RenameMode::From, &old),
                (notify::event::RenameMode::To, &new),
            ] {
                let kind = notify::event::ModifyKind::Name(mode);
                let event = notify::Event::new(notify::EventKind::Modify(kind));
                let event = event.add_path(path.clone());
                let paths = directory_event_paths(&mut project, &baseline, &event);
                queue_changed(&project, &baseline, &mut pending, &mut blocked, paths).unwrap();
            }
            let gone = std::iter::once(old.clone()).chain(below.map(|name| old.join(name)));
            let there = std::iter::once(new.clone()).chain(below.map(|name| new.join(name)));
            let (gone, there) = (gone.collect::<Vec<_>>(), there.collect::<Vec<_>>());
            let both = gone.iter().chain(&there).cloned().collect::<BTreeSet<_>>();
            assert_eq!(pending, both);
            let paths = pending.into_iter().collect::<Vec<_>>();
            let captured = capture_pending(&project, &baseline, &paths).unwrap();
            assert_eq!(captured.len(), both.len());
            assert!(gone.iter().all(|path| captured[path].is_none()));
            assert!(there.iter().all(|path| captured[path].is_some()));
            baseline = scan(&project).unwrap();
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_renamed_directory_queues_its_old_entries_and_its_new_files() {
        let root = crate::tests::support::project_dir("live-directory-rename");
        fs::remove_dir(root.join("instances")).unwrap();
        let source_root = root.join("src");
        let service = source_root.join("ReplicatedStorage");
        let shared = service.join("Shared");
        fs::create_dir_all(&shared).unwrap();
        let util = shared.join("Util.luau");
        fs::write(&util, "return 1\n").unwrap();
        #[cfg(unix)]
        {
            let socket = std::env::temp_dir().join(format!("rs{}", std::process::id()));
            std::os::unix::net::UnixListener::bind(&socket).unwrap();
            fs::rename(socket, shared.join("Socket.luau")).unwrap();
        }
        let mut project = WatchedProject {
            inputs: project_at(&root),
            watcher: FileWatcher::new(8).unwrap(),
            synced: None,
        };
        // A fresh project has no instances directory until the first pull.
        let baseline = scan(&project).unwrap();
        assert!(!root.join("instances").exists());
        let renamed = service.join("Shared2");
        let renamed_util = renamed.join("Util.luau");
        fs::rename(&shared, &renamed).unwrap();

        let rename_events = [
            notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
                notify::event::RenameMode::From,
            )))
            .add_path(shared.clone()),
            notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
                notify::event::RenameMode::To,
            )))
            .add_path(renamed.clone()),
        ];
        let create_remove_events = [
            notify::Event::new(notify::EventKind::Remove(notify::event::RemoveKind::Folder))
                .add_path(shared.clone()),
            notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::Folder))
                .add_path(renamed.clone()),
        ];
        for events in [rename_events, create_remove_events] {
            let mut pending = BTreeSet::new();
            let mut blocked = PathMap::new();
            for event in events {
                let paths = directory_event_paths(&mut project, &baseline, &event);
                assert!(
                    queue_changed(&project, &baseline, &mut pending, &mut blocked, paths).unwrap()
                );
            }
            assert_eq!(
                pending,
                BTreeSet::from([
                    shared.clone(),
                    util.clone(),
                    renamed.clone(),
                    renamed_util.clone()
                ])
            );
        }
        // A store that is gone is held, and what is gone with it left alone.
        let store = root.join("instances/ReplicatedStorage.renium");
        fs::create_dir(root.join("instances")).unwrap();
        fs::write(&store, "1").unwrap();
        let baseline = scan(&project).unwrap();
        fs::remove_file(&store).unwrap();
        fs::remove_dir_all(&renamed).unwrap();
        let current = scan(&project).unwrap();
        let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
        queue_scan_changes(&project, &baseline, &current, &mut pending, &mut blocked);
        assert_eq!(pending, BTreeSet::new());
        assert!(blocked == PathMap::from([(store, None)]));
    }

    #[test]
    fn a_live_pull_keeps_every_edit_the_worker_has_not_pushed() {
        let root = crate::tests::support::temp_dir("live-pull-guard");
        let service = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&service).unwrap();
        for name in ["Synced.luau", "Queued.luau"] {
            fs::write(service.join(name), "1").unwrap();
        }
        let project = project_at(&root);
        let queued = BTreeSet::from([service.join("Queued.luau")]);
        let guard = unpushed_edits_guard(
            &project,
            &scan(&project).unwrap(),
            queued,
            BTreeSet::new(),
            "pair",
        );
        let synced = |name: &str, text: Option<&str>| {
            let state =
                text.map(|text| crate::snapshot::export::file_publish_state(text.as_bytes()));
            guard.synced(
                &Path::new("src/ReplicatedStorage").join(name),
                state.as_ref(),
            )
        };
        assert!(synced("Synced.luau", Some("1")));
        assert!(!synced("Synced.luau", Some("2")));
        assert!(!synced("Synced.luau", None));
        assert!(!synced("New.luau", Some("1")));
        assert!(synced("New.luau", None));
        assert!(!synced("Queued.luau", Some("1")));
        assert!(guard.synced(Path::new("sourcemap.json"), None));
    }

    /// Studio's copy of what somebody deletes as a pull begins would come back as
    /// something new, in the file that a script without one gets.
    #[test]
    fn a_live_pull_brings_nothing_back_that_went_as_it_began() -> Result<()> {
        use crate::snapshot::export::{ExportProjectStage, finish_export_publication};
        use crate::tests::support::{settings_document, settings_instance};

        let services = ["ReplicatedStorage".to_string()];
        let store = "instances/ReplicatedStorage.renium";
        // What goes, which of it waits for its push already, and whether the pull stops.
        let cases: [(&[&str], &[&str], bool); 7] = [
            (&[], &[], false),
            (&["Kit"], &[], true),
            (&["Kit/init.luau"], &[], true),
            (&["Lib/default.project.json"], &[], true),
            (&["README.md"], &[], true),
            (&["Kit"], &["Kit", "Kit/init.luau"], false),
            (&["Kit", store], &[], false),
        ];
        for (goes, waits, stops) in cases {
            let root = crate::tests::support::temp_dir("live-pull-gone");
            let _cleanup = OnDrop::new(|| drop(fs::remove_dir_all(&root)));
            let service = root.join("src/ReplicatedStorage");
            fs::create_dir_all(service.join("Kit"))?;
            fs::create_dir_all(service.join("Lib/lib"))?;
            let file = root.join("renium.project.jsonc");
            fs::write(&file, r#"{"schemaVersion":1,"sourceRoot":"src"}"#)?;
            config::load_project(Some(&file), None)?;
            let project_file = r#"{"name":"Lib","tree":{"$path":"lib"}}"#;
            fs::write(service.join("Kit/init.luau"), "return 1")?;
            fs::write(service.join("Lib/default.project.json"), project_file)?;
            fs::write(service.join("Lib/lib/init.luau"), "return 1")?;
            fs::write(service.join("README.md"), "words")?;
            let row = settings_instance("s", "ReplicatedStorage", "ReplicatedStorage", None);
            settings_document(vec![row]).write_file(&root.join(store))?;
            let project = project_at(&root);
            let baseline = scan(&project)?;
            for path in goes {
                let path = match path.starts_with("instances") {
                    true => root.join(path),
                    false => service.join(path),
                };
                match path.is_dir() {
                    true => fs::remove_dir_all(path)?,
                    false => fs::remove_file(path)?,
                }
            }
            let waits = waits.iter().map(|path| service.join(path)).collect();
            let guard = unpushed_edits_guard(&project, &baseline, waits, BTreeSet::new(), "pair");
            let mut stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
            stage.pull_guard = Some(guard);
            let staged = stage.project_root.join("src/ReplicatedStorage");
            fs::write(staged.join("New.luau"), "return 'studio'")?;
            let published = finish_export_publication(Some(stage), &root, false, None, || Ok(()));
            assert_eq!(service.join("New.luau").exists(), !stops, "{goes:?}");
            match published.err() {
                Some(error) => assert!(stops && is_concurrent_edit_failure(&error), "{error:#}"),
                None => assert!(!stops, "{goes:?}"),
            }
        }
        Ok(())
    }

    #[test]
    fn a_file_in_which_a_pull_kept_edits_goes_to_studio() {
        let root = crate::tests::support::temp_dir("live-merged-pull");
        let service = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&service).unwrap();
        let (merged, taken) = (service.join("Merged.luau"), service.join("Taken.luau"));
        for path in [&merged, &taken] {
            fs::write(path, "1").unwrap();
        }
        let project = project_at(&root);
        let mut baseline = scan(&project).unwrap();
        let relative = |path: &Path| path.strip_prefix(&root).unwrap().to_path_buf();
        let mut published = PublishedProjectChanges {
            preserved: vec![relative(&merged)],
            ..Default::default()
        };
        for path in [&merged, &taken] {
            fs::write(path, "2").unwrap();
            let state = crate::snapshot::export::file_publish_state(b"2");
            published.expected.insert(relative(path), Some(state));
        }
        let current = scan(&project).unwrap();
        let mut pending = BTreeSet::new();
        reconcile_published_changes(&project, &mut baseline, &current, &mut pending, &published);
        assert_eq!(pending, BTreeSet::from([merged]));
        let (mut queued, mut blocked) = (BTreeSet::new(), PathMap::new());
        queue_scan_changes(&project, &baseline, &current, &mut queued, &mut blocked);
        assert_eq!(queued, pending);
    }

    #[test]
    fn restored_pull_rebases_own_files_but_keeps_a_later_editor_save_pending() {
        use crate::snapshot::export::{ExportProjectStage, finish_export_publication};
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("live-restored-pull");
        let source = root.join("src/ReplicatedStorage/Pkg/Config.luau");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("links")).unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src"}"#,
        )
        .unwrap();
        config::load_project(Some(&root.join("renium.project.jsonc")), None).unwrap();
        let mut script = settings_instance("config", "Config", "ModuleScript", Some(0));
        script
            .properties
            .insert("Source".into(), json!("return 'package'"));
        settings_document(vec![
            settings_instance("pkg", "Pkg", "Folder", None),
            script.clone(),
        ])
        .write_file(&root.join("links/pkg.renium"))
        .unwrap();
        script.parent_index = Some(1);
        script.properties.insert(
            "Source".into(),
            json!(crate::settings::EXTERNAL_SOURCE_MARKER),
        );
        settings_document(vec![
            settings_instance("service", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("pkg", "Pkg", "Folder", Some(0)),
            script,
        ])
        .write_file(&root.join("instances/ReplicatedStorage.renium"))
        .unwrap();
        fs::write(&source, "return 'before'").unwrap();
        fs::write(root.join("renium-link.json"), r#"{"version":1,"links":[{"id":"pkg","source":{"type":"local","path":"links/pkg.renium"},"targets":[{"service":"ReplicatedStorage","path":["Pkg"]}]}],"broken":[]}"#).unwrap();
        let project = project_at(&root);
        let mut baseline = scan(&project).unwrap();
        let mut stage =
            ExportProjectStage::create(&root, Path::new("src"), &["ReplicatedStorage".into()])
                .unwrap();
        stage
            .prepare_read_only_links(&root, Path::new("src"), &["ReplicatedStorage".into()])
            .unwrap();
        fs::write(
            stage.project_root.join(source.strip_prefix(&root).unwrap()),
            "return 'studio'",
        )
        .unwrap();
        let published =
            finish_export_publication(Some(stage), &root, false, None, || Ok(())).unwrap();
        let mut pending = BTreeSet::new();
        reconcile_published_changes(
            &project,
            &mut baseline,
            &scan(&project).unwrap(),
            &mut pending,
            &published,
        );
        assert!(pending.is_empty(), "{pending:?}");
        crate::system::files::set_path_readonly(&source, false).unwrap();
        fs::write(&source, "return 'later user edit'").unwrap();
        reconcile_published_changes(
            &project,
            &mut baseline,
            &scan(&project).unwrap(),
            &mut pending,
            &published,
        );
        assert!(pending.contains(&source));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_command_behind_another_one_waits_for_the_files_saved_meanwhile() {
        let root = crate::tests::support::temp_dir("live-behind");
        let session = Control::new(root.clone(), true, false, PairMode::Reconcile, false);
        let watcher = crate::system::watch::FileWatcher::new(8).unwrap();
        session.waker.set(watcher.waker()).unwrap();
        let saved = BTreeSet::from([root.join("src/A.luau")]);
        for known in [false, true] {
            if known {
                session.update_pending(&saved);
                session.saved.lock_recover().since = Instant::now().checked_sub(SAVED_FILES_LIMIT);
            }
            let sent = AtomicBool::new(false);
            thread::scope(|scope| {
                let command = scope.spawn(|| {
                    session.wait_for_saved_files(Some(Instant::now()));
                    sent.load(Ordering::Acquire)
                });
                let limit = Duration::from_secs(10);
                let news = watcher.receiver().recv_timeout(limit).unwrap().unwrap();
                session.update_pending(&saved);
                session.has_read(news.tracker().unwrap());
                thread::sleep(Duration::from_millis(60));
                sent.store(true, Ordering::Release);
                session.update_pending(&BTreeSet::new());
                assert!(command.join().unwrap(), "known: {known}");
            });
        }
        drop(watcher);
        let began = Instant::now();
        session.wait_for_saved_files(Some(began));
        assert!(began.elapsed() < SAVED_FILES_LIMIT / 2);
    }

    #[test]
    fn a_session_delivers_file_edits_only_while_it_runs_and_writes() {
        let root = crate::tests::support::temp_dir("live-delivers");
        let session = |mode, resolution_required| {
            Control::new(root.clone(), true, false, mode, resolution_required)
        };
        let writing = session(PairMode::Reconcile, false);
        assert!(writing.delivers_file_edits());
        writing.pause();
        assert!(!writing.delivers_file_edits());
        writing.resume(Vec::new());
        assert!(writing.delivers_file_edits());
        writing.fail("Studio rejected the push".to_string());
        assert!(!writing.delivers_file_edits());
        let errors = |control: &Control| {
            let status = control.snapshot();
            ["error", "lastError"].map(|key| status[key].as_str().map(str::to_string))
        };
        let rejected = || Some("Studio rejected the push".to_string());
        assert_eq!(errors(&writing), [rejected(), None]);
        writing.retry();
        assert_eq!(errors(&writing), [None, rejected()]);
        writing.clear_error();
        assert_eq!(errors(&writing), [None, None]);
        assert!(writing.delivers_file_edits());
        writing.fail(format!("{PULL_FAILED}no answer"));
        writing.clear_files_error();
        assert_eq!(errors(&writing)[0], Some(format!("{PULL_FAILED}no answer")));
        assert!(writing.retry_pull.swap(false, Ordering::AcqRel));
        writing.fail("Studio rejected the push".to_string());
        writing.clear_files_error();
        assert_eq!(errors(&writing), [None, None]);
        assert!(!writing.retry_pull.load(Ordering::Acquire));
        writing.set_mode(PairMode::Verify);
        assert!(!writing.delivers_file_edits());
        writing.fail("Studio rejected the push".to_string());
        writing.clear_error();
        assert_eq!(errors(&writing), [None, rejected()]);
        assert!(!session(PairMode::Verify, false).delivers_file_edits());
        assert!(!session(PairMode::Reconcile, true).delivers_file_edits());

        let waits = |session: &Control| {
            let began = Instant::now();
            session.wait_for_saved_files(None);
            began.elapsed()
        };
        let long = SAVED_FILES_LIMIT / 2;
        let saved = BTreeSet::from([root.join("src/A.luau")]);
        assert!(waits(&writing) < long);
        writing.update_pending(&saved);
        assert!(waits(&writing) < long, "a session that only compares");
        writing.set_mode(PairMode::Reconcile);
        let delivered = AtomicBool::new(false);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                let waited = waits(&writing);
                (waited, delivered.load(Ordering::Acquire))
            });
            thread::sleep(Duration::from_millis(60));
            delivered.store(true, Ordering::Release);
            writing.update_pending(&BTreeSet::new());
            let (waited, after_delivery) = waiting.join().unwrap();
            assert!(after_delivery && waited < long, "{waited:?}");
        });
        writing.update_pending(&saved);
        writing.saved.lock_recover().since = Instant::now().checked_sub(SAVED_FILES_LIMIT);
        assert!(waits(&writing) < long, "it waits since long");
        writing.update_pending(&BTreeSet::new());
        writing.update_pending(&saved);
        writing.fail("Studio rejected the push".to_string());
        assert!(waits(&writing) < long, "its push failed");
        writing.clear_error();

        let stopped = session(PairMode::Reconcile, false);
        stopped.status.lock_recover().running = false;
        assert!(!stopped.delivers_file_edits());
        let stopping = session(PairMode::Reconcile, false);
        stopping.request_stop();
        assert!(!stopping.delivers_file_edits());

        let (live, bridge) = (
            Manager::default(),
            crate::studio::bridge::routing_tests::fixture(),
        );
        let ended = SessionAlias {
            key: "place".into(),
            session_id: 1,
        };
        stopping.finish();
        // A push that ends after the session is done all the same.
        let pushed = Rebase::Captured(CapturedState {
            full: false,
            scopes: BTreeSet::new(),
            entries: PathMap::new(),
            left: BTreeSet::new(),
        });
        stopping.rebase_without_resume(pushed).unwrap();
        live.sessions.lock_recover().insert(
            ended.key.clone(),
            Session {
                id: ended.session_id,
                control: Arc::new(stopping),
                runtime_id: Some("closed".into()),
            },
        );
        live.aliases.lock_recover().insert(7, ended);
        live.stop_ended(&root, &bridge);
        assert!(live.control(7).is_some());
        bridge.retire_runtime("closed");
        live.stop_ended(&root, &bridge);
        assert!(live.control(7).is_none());
    }

    /// The loop of a session of the project at `root` with its files as they are.
    fn live_loop(root: &Path) -> Result<LiveLoop> {
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src"}"#,
        )?;
        let context = crate::tests::support::bound_to(root);
        let project = WatchedProject::open(&context)?;
        let files = scan(&project)?;
        let control = Control::new(root.into(), true, false, PairMode::Reconcile, false);
        LiveLoop::new(Worker {
            context,
            bridge: Arc::new(crate::studio::bridge::routing_tests::fixture()),
            project,
            baseline: files.clone(),
            current: files,
            control: Arc::new(control),
            coordinator: Arc::default(),
            pair_key: "pair".into(),
        })
    }

    /// The files of a pull are known as written and are no edits to push, but
    /// for the one it kept, which goes once Studio was looked at again.
    #[test]
    fn what_a_pull_wrote_is_told_and_what_it_kept_is_looked_at_again() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-pulled");
        let service = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&service)?;
        let files = ["Kept.luau", "Taken.luau"].map(|name| service.join(name));
        for file in &files {
            fs::write(file, "1")?;
        }
        let mut live = live_loop(&root)?;
        let relative = |path: &Path| path.strip_prefix(&root).unwrap().to_path_buf();
        let [kept, taken] = files.each_ref().map(|file| relative(file));
        let mut published = PublishedProjectChanges {
            preserved: vec![kept],
            changed_roots: vec![taken.clone()],
            ..Default::default()
        };
        for file in &files {
            fs::write(file, "2")?;
            let state = crate::snapshot::export::file_publish_state(b"2");
            published.expected.insert(relative(file), Some(state));
        }
        live.record_pull(PulledStudioChanges {
            published,
            services: vec!["ReplicatedStorage".into()],
            seq: 3,
            runtime_id: "runtime".into(),
        })?;
        assert_eq!(live.pending, BTreeSet::from([files[0].clone()]));
        assert_eq!(live.studio_conflicts, live.pending);
        let status = live.control.snapshot();
        assert_eq!(status["pulls"], 1);
        let wrote = live.control.status.lock_recover().wrote.take();
        assert_eq!(wrote.map(|(_, files)| files), Some(vec![taken]));
        assert_eq!(live.studio.pulled_seq, Some(3));
        assert_eq!(live.studio.retry_delay, PRESERVED_PULL_RETRY_DELAY);
        assert!(live.studio.pull_ready);
        live.control.request_stop();
        Ok(())
    }

    #[test]
    fn a_pull_that_fails_is_told_and_goes_again_once_studio_has_something_new() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-failed-pulls");
        fs::create_dir_all(root.join("src"))?;
        let mut live = live_loop(&root)?;
        for delay in [250, 500, 1000] {
            (live.studio.pull_ready, live.studio.wait_paused) = (true, true);
            live.record_pull_failure(anyhow::anyhow!("The store cannot be read"))?;
            assert_eq!(live.studio.retry_delay, Duration::from_millis(delay));
            assert!(!live.studio.pull_ready && !live.studio.wait_paused);
        }
        let status = live.control.snapshot();
        let told = format!("{PULL_FAILED}The store cannot be read");
        assert_eq!(status["error"], *told);
        live.control.retry();
        let status = live.control.snapshot();
        assert_eq!(status["lastError"], *told);
        assert!(
            status["lastErrorAt"].as_u64() > Some(1_700_000_000),
            "{status}"
        );
        live.control.request_stop();
        Ok(())
    }

    /// The copies of a large service take a while, and only a push that sends
    /// some of it waits for them.
    #[test]
    fn a_push_waits_only_for_the_copies_of_its_own_service() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-copies");
        let [copied, other] = ["ServerStorage", "ReplicatedStorage"].map(|service| {
            let file = root.join("src").join(service).join("A.luau");
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "return 1").unwrap();
            file
        });
        let mut live = live_loop(&root)?;
        let (ended, copies) = mpsc::channel::<()>();
        live.readying = Some(Readying {
            service: Some("ServerStorage".into()),
            work: thread::spawn(move || {
                let _ = copies.recv();
                vec!["ReplicatedStorage".into()]
            }),
        });
        live.pending.insert(other);
        assert!(!live.waits_for_a_copy());
        live.pending.insert(copied);
        assert!(live.waits_for_a_copy());
        drop(ended);
        while live.still_copies() {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!live.waits_for_a_copy());
        // The next one begins, and the loop goes on meanwhile.
        live.pending.clear();
        live.last_event = Instant::now().checked_sub(SETTLE_QUIET_PERIOD).unwrap();
        live.make_ready();
        let begun = live.readying.take().and_then(|begun| begun.service);
        assert_eq!(begun.as_deref(), Some("ReplicatedStorage"));
        live.control.request_stop();
        Ok(())
    }

    #[test]
    fn a_session_that_ended_does_not_try_the_terrain_again() {
        let session = Control::new("root".into(), true, false, PairMode::Reconcile, false);
        session.status.lock_recover().terrain_observation = Some("retrying".into());
        assert_eq!(session.snapshot()["terrainObservation"], "retrying");
        session.finish();
        assert!(session.snapshot()["terrainObservation"].is_null());
    }

    /// A pull beside Live Sync that finds nothing new names the files the
    /// session wrote just before it.
    #[test]
    fn a_pull_after_live_sync_hears_what_that_wrote() {
        let live = Manager::default();
        let control = Control::new("root".into(), true, false, PairMode::Reconcile, false);
        let alias = SessionAlias {
            key: "place".into(),
            session_id: 1,
        };
        let session = Session {
            id: 1,
            control: Arc::new(control),
            runtime_id: None,
        };
        live.sessions.lock_recover().insert("place".into(), session);
        live.aliases.lock_recover().insert(7, alias);
        let control = live.control(7).unwrap();
        assert!(control.delivers_file_edits());
        live.pause(7);
        assert!(!control.delivers_file_edits());
        live.resume(7, []);
        assert!(control.delivers_file_edits());
        let wrote = |ago: u64| {
            let at = Instant::now().checked_sub(Duration::from_secs(ago));
            let files = vec![PathBuf::from("src/Workspace/Door.server.luau")];
            control.status.lock_recover().wrote = at.map(|at| (at, files));
            live.wrote_lately(7)
        };
        assert_eq!(live.wrote_lately(7), None);
        let told = wrote(3).unwrap();
        assert!(
            told.contains("src/Workspace/Door.server.luau 3 s ago"),
            "{told}"
        );
        assert_eq!(wrote(3600), None);
    }

    /// An editor tells which files it wrote: those to send, those to look at
    /// and those that Studio has already.
    #[test]
    fn files_of_an_editor_go_to_studio_or_count_as_there() -> Result<()> {
        let root = crate::tests::support::temp_dir("live-editor-files");
        fs::create_dir_all(root.join("src"))?;
        let [sent, changed, same] = ["Sent", "Changed", "Same"].map(|name| {
            let path = root.join(format!("src/{name}.luau"));
            fs::write(&path, "return 1").unwrap();
            path
        });
        let project = project_at(&root);
        let mut baseline = scan(&project)?;
        fs::write(&changed, "return 22")?;
        let live = Manager::default();
        live.fixture_writing(7, &root, None);
        let control = live.control(7).unwrap();
        let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
        let told = live.queue(7, [PathBuf::from("src/Sent.luau"), "../Other.luau".into()]);
        assert!(told.to_string().contains("Sent.luau"), "{told}");
        live.notify_files(7, [changed.clone(), "src/Same.luau".into()]);
        let mut apply = || {
            let (baseline, pending) = (&mut baseline, &mut pending);
            let outcome =
                apply_file_control_changes(&project, baseline, pending, &mut blocked, &control)?;
            anyhow::Ok((outcome.push_ready, pending.clone(), baseline.clone()))
        };
        let (ready, pending, before) = apply()?;
        assert_eq!(ready, Some(true));
        assert_eq!(pending, BTreeSet::from([sent.clone(), changed.clone()]));
        fs::write(&sent, "return 333")?;
        fs::remove_file(&same)?;
        live.settle(7, ["src/Sent.luau".into(), changed.clone(), same.clone()]);
        let (ready, pending, held) = apply()?;
        assert_eq!((ready, pending.len()), (Some(false), 0));
        assert_eq!(held[&sent].length, 10);
        assert!(before[&sent].length == 8 && !held.contains_key(&same));
        Ok(())
    }

    #[test]
    fn a_session_takes_the_switches_of_a_start_beside_the_holds_of_others() {
        let control = Control::new("root".into(), false, false, PairMode::Reconcile, false);
        control.set_pull_changes(false);
        assert!(!control.retry_pull.load(Ordering::Acquire));
        control.set_pull_changes(true);
        assert!(control.retry_pull.load(Ordering::Acquire));
        assert!(control.status.lock_recover().pull_changes);
        let held = || {
            let count = control.file_pause_count.load(Ordering::Acquire);
            assert_eq!(control.status.lock_recover().paused, count > 0);
            count
        };
        control.replace_pause(true);
        control.replace_pause(true);
        assert_eq!(held(), 1);
        control.pause();
        control.replace_pause(false);
        assert_eq!(held(), 1);
        control.release_pause();
        control.replace_pause(false);
        assert_eq!(held(), 0);
    }

    #[test]
    fn what_a_command_sent_is_taken_over_before_the_session_goes_on() {
        let live = Manager::default();
        live.fixture_writing(7, Path::new("root"), None);
        let control = live.control(7).unwrap();
        for failure in [None, Some("The files do not read")] {
            let captured = CapturedState {
                full: false,
                scopes: BTreeSet::new(),
                entries: PathMap::new(),
                left: BTreeSet::new(),
            };
            let told = thread::scope(|scope| {
                let resumes = scope.spawn(|| {
                    let limit = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < limit {
                        if let Some((sequence, rebase)) = control.take_rebase() {
                            control.complete_reset(sequence, failure.map(str::to_string));
                            return rebase.resume;
                        }
                        thread::yield_now();
                    }
                    false
                });
                let told = live.rebase_then_resume(7, captured);
                assert!(resumes.join().unwrap());
                told
            });
            let error = told.err().map(|error| error.to_string());
            assert_eq!(error.as_deref(), failure);
        }
    }

    #[test]
    fn a_start_that_came_to_nothing_leaves_no_session_but_its_reason() {
        let root = crate::tests::support::temp_dir("live-undone");
        let context = crate::tests::support::bound_to(&root);
        let live = Manager::default();
        live.fixture_writing(7, &root, None);
        let started = |created| StartResult {
            status: json!({}),
            created,
        };
        live.rollback_start(&started(None));
        let control = live.control(7).unwrap();
        control.finish();
        live.rollback_start(&started(live.session_alias(7)));
        assert!(live.control(7).is_none());
        assert_eq!(live.restore_failure(&context), None);
        live.note_restore_failure(&context, "Studio is busy".into());
        let reason = live.restore_failure(&context);
        assert_eq!(reason.as_deref(), Some("Studio is busy"));
        live.clear_restore_failure(&context);
        assert_eq!(live.restore_failure(&context), None);
    }

    /// What a push took out of Studio while its file was away is sent again,
    /// also with the text it had before.
    #[test]
    fn a_script_that_a_push_left_goes_to_studio_unchanged_too() {
        let root = PathBuf::from("test-project");
        let project = project_at(&root);
        let [left, kept] = ["Left", "Kept"].map(|name| root.join(format!("src/{name}.luau")));
        let held = FileStamp {
            directory: false,
            link: false,
            length: 8,
            hash: 1,
        };
        let snapshot = PathMap::from([(left.clone(), held), (kept, held)]);
        for full in [false, true] {
            let mut baseline = snapshot.clone();
            let entries = (snapshot.iter()).map(|(path, held)| (path.clone(), Some(*held)));
            let captured = CapturedState {
                full,
                scopes: BTreeSet::new(),
                entries: entries.collect(),
                left: BTreeSet::from([left.clone()]),
            };
            let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
            apply_captured_rebase(
                &project,
                &mut baseline,
                &snapshot,
                &mut pending,
                &mut blocked,
                captured,
            );
            assert_eq!(pending, BTreeSet::from([left.clone()]), "{full}");
        }
    }

    /// A file Studio deferred fields of after a push is not synchronized: it
    /// leaves the stamps the session holds as pushed, stays pending, and is
    /// held back from the next push until it changes from what was tried.
    #[test]
    fn a_file_studio_deferred_fields_of_stays_pending_and_held() {
        let path = PathBuf::from("store");
        let attempted = FileStamp {
            directory: false,
            link: false,
            length: 3,
            hash: 7,
        };
        let mut baseline = PathMap::from([(path.clone(), attempted)]);
        let (mut pending, mut blocked) = (BTreeSet::new(), PathMap::new());
        let captured = PathMap::from([(path.clone(), Some(attempted))]);
        hold_deferred(
            std::slice::from_ref(&path),
            &captured,
            &mut baseline,
            &mut pending,
            &mut blocked,
        );
        assert!(!baseline.contains_key(&path), "its stamp counts as pushed");
        assert!(pending.contains(&path), "it is not pending");
        assert!(
            blocked.get(&path) == Some(&Some(attempted)),
            "it is pushed again unchanged"
        );
        let lost = PathBuf::from("game/instances/Lighting.renium");
        let script = |service: &str| PathBuf::from(format!("game/src/{service}/A.luau"));
        pending.extend([lost.clone(), script("Lighting"), script("Teams")]);
        pending.insert("game/src".into());
        blocked.insert(lost, None);
        assert_eq!(
            paths_to_push(Path::new("game/src"), &pending, &blocked, |_| HashSet::new(
            )),
            [script("Lighting"), script("Teams")]
        );
        let mapped = PathBuf::from("game/lib/Kit.luau");
        pending.insert(mapped.clone());
        let into = |_: &[&PathBuf]| HashSet::from([mapped.clone()]);
        assert_eq!(
            paths_to_push(Path::new("game/src"), &pending, &blocked, into),
            [mapped.clone(), script("Lighting"), script("Teams")]
        );
    }

    /// A file that cannot be read ends with its error at once.
    #[test]
    fn a_file_that_is_gone_is_not_read_again_and_again() {
        let root = crate::tests::support::temp_dir("digest-of-no-file");
        let error = file_digest(&root.join("gone.luau")).expect_err("it has a digest");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}
