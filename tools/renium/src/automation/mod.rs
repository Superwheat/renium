use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::system::LockRecover;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) mod authorization;
pub(crate) mod client;
pub(crate) mod commands;
pub(crate) mod context;
pub(crate) mod live;
pub(crate) mod local;
pub(crate) mod luau_outline;
pub(crate) mod places;
pub(crate) mod property_access;
pub(crate) mod reconcile;
pub(crate) mod runtime;
pub(crate) mod script_edit;
mod stdio_proxy;
pub(crate) mod studio_args;
pub(crate) mod tools;

pub mod op {
    include!(concat!(env!("OUT_DIR"), "/operations.rs"));
}

pub const PROTOCOL_VERSION: u8 = op::PROTOCOL_VERSION;
const REVIEW_TTL: Duration = Duration::from_secs(300);
const STUDIO_LAUNCH_TTL: Duration = Duration::from_secs(60);

pub struct Opcode {
    pub id: u16,
    pub name: &'static str,
    pub review: bool,
    pub runtime: bool,
    pub queued: bool,
}

impl Opcode {
    pub(crate) fn read_only_request(&self, parameters: &Value) -> bool {
        let flag = match self.id {
            op::PUSH => "verify",
            op::PLACE_PUBLISH => "dryRun",
            op::STUDIO_OPEN => "check",
            _ => return false,
        };
        parameters.get(flag).and_then(Value::as_bool) == Some(true)
    }

    pub(crate) fn requires_review(&self, parameters: &Value, approved: bool) -> bool {
        self.review
            && !self.read_only_request(parameters)
            && (approved
                || matches!(
                    self.id,
                    op::STUDIO_OPEN | op::STUDIO_CLOSE | op::PLACE_PUBLISH
                )
                || parameters.get("destructive").and_then(Value::as_bool) == Some(true))
    }
}

pub fn registry() -> &'static [Opcode] {
    op::REGISTRY
}

pub fn opcode_by_id(id: u16) -> Result<&'static Opcode> {
    registry()
        .iter()
        .find(|operation| operation.id == id)
        .with_context(|| format!("Unknown opcode {id}"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub v: u8,
    pub id: u64,
    pub op: u16,
    #[serde(alias = "ctx", skip_serializing_if = "Option::is_none")]
    pub cx: Option<u64>,
    #[serde(alias = "args")]
    pub p: Value,
}

impl Request {
    pub fn validate(&self) -> std::result::Result<&'static Opcode, Failure> {
        if self.v != PROTOCOL_VERSION {
            return Err(Failure::new(
                "bad_req",
                format!("Expected protocol version {PROTOCOL_VERSION}"),
                false,
                "cap",
            ));
        }
        if !self.p.is_object() {
            return Err(Failure::new(
                "bad_req",
                "p must be an object",
                false,
                "context",
            ));
        }
        let operation = opcode_by_id(self.op).map_err(|_| {
            Failure::new(
                "bad_op",
                format!("Unknown opcode {}", self.op),
                false,
                "cap",
            )
        })?;
        let direct_package = matches!(
            self.op,
            op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE
        ) && self.p.get("pid").and_then(Value::as_u64).is_some();
        let global_studio = matches!(self.op, op::STUDIO_AUDIO | op::STUDIO_FPS)
            && self.p.get("global").and_then(Value::as_bool) == Some(true);
        if !matches!(
            self.op,
            op::CAP
                | op::BIND
                | op::STUDIOS
                | op::UPDATE_STUDIOS
                | op::PERFORMANCE_PROFILE
                | op::COLLAB_START
                | op::COLLAB_JOIN
                | op::COLLAB_STOP
                | op::COLLAB_STATUS
                | op::COLLAB_AWARENESS
        ) && !direct_package
            && !global_studio
            && self.cx.is_none()
        {
            return Err(Failure::new("bad_req", "cx is required", false, "bind"));
        }
        Ok(operation)
    }
}

#[derive(Serialize, Deserialize)]
pub struct ProtocolError {
    pub c: String,
    pub m: String,
    pub rt: u8,
    pub n: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d: Option<Value>,
}

/// A daemon failure as the command relays it: the message, with the
/// structured detail the daemon attached for the command's JSON error.
#[derive(Debug)]
pub struct DaemonFailure {
    pub message: String,
    pub detail: Option<Value>,
}

impl std::fmt::Display for DaemonFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DaemonFailure {}

impl From<ProtocolError> for DaemonFailure {
    fn from(error: ProtocolError) -> Self {
        Self {
            message: error.m,
            detail: error.d,
        }
    }
}

pub struct Failure(pub ProtocolError);

impl Failure {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        retry: bool,
        next: impl Into<String>,
    ) -> Self {
        Self(ProtocolError {
            c: code.into(),
            m: message.into(),
            rt: u8::from(retry),
            n: next.into(),
            d: None,
        })
    }

    pub fn detail(mut self, detail: Value) -> Self {
        self.0.d = Some(detail);
        self
    }
}

#[derive(Serialize, Deserialize)]
pub struct Response {
    pub v: u8,
    pub id: u64,
    pub ok: u8,
    pub ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e: Option<ProtocolError>,
}

impl Response {
    pub fn success(id: u64, started: Instant, mut result: Value) -> Self {
        // A result holds the payload a handle stands for.
        crate::settings::held::resolve_all(&mut result);
        Self {
            v: PROTOCOL_VERSION,
            id,
            ok: 1,
            ms: started.elapsed().as_secs_f64() * 1000.0,
            u: None,
            r: Some(result),
            e: None,
        }
    }

    pub fn failure(id: u64, started: Instant, failure: Failure) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            ok: 0,
            ms: started.elapsed().as_secs_f64() * 1000.0,
            u: None,
            r: None,
            e: Some(failure.0),
        }
    }

    /// An interim line a request may receive before its answer (`ok` 2):
    /// the daemon tells the caller what the request is waiting for.
    pub fn notice(id: u64, text: &str) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            ok: 2,
            ms: 0.0,
            u: None,
            r: Some(json!({ "notice": text })),
            e: None,
        }
    }

    pub fn is_notice(&self) -> bool {
        self.ok == 2
    }

    pub fn notice_text(&self) -> Option<&str> {
        self.r.as_ref()?.get("notice")?.as_str()
    }

    pub fn with_update(mut self, version: Option<String>) -> Self {
        self.u = version;
        self
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundContext {
    pub id: u64,
    pub initialized: bool,
    pub project: String,
    pub root: String,
    pub experience: String,
    pub source: String,
    #[serde(skip)]
    pub resource_lease: Option<renium_plugin_sdk::lease::Claim>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_id: Option<i64>,
    pub selector: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_build: Option<i64>,
    pub fingerprint: String,
}

fn studio_target_path_for_root(root: &Path) -> PathBuf {
    root.join(".renium").join("studio-target.json")
}

/// The place `rbx so` opened or `rbx sx` closed for this project, as written
/// beside the project files; a project without a cloud place id selects its
/// Studio by it when several are open.
pub(crate) fn studio_target_for_root(root: &Path) -> Option<StudioReopenTarget> {
    let bytes = std::fs::read(studio_target_path_for_root(root)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Records the place a Studio command opened or closed for this project.
pub(crate) fn write_studio_target_for_root(
    root: &Path,
    target: &StudioReopenTarget,
) -> anyhow::Result<()> {
    crate::project::version_control::ensure_renium_local_state_ignored(root)?;
    let bytes = serde_json::to_vec_pretty(target)?;
    crate::system::files::atomic_write_file(&studio_target_path_for_root(root), &bytes)
}

#[cfg(test)]
mod studio_target_tests {
    use super::*;

    #[test]
    fn the_recorded_target_reads_back_from_the_project() {
        let root = crate::tests::support::temp_dir("studio-target");
        assert!(studio_target_for_root(&root).is_none());
        let target = StudioReopenTarget {
            file: Some(root.join("B.rbxl")),
            game_id: None,
            place_id: None,
        };
        write_studio_target_for_root(&root, &target).unwrap();
        assert_eq!(studio_target_for_root(&root), Some(target));
        assert_eq!(
            parse_universe_lookup(1818, &json!({ "universeId": 13058 })).unwrap(),
            13058
        );
        let null_err = parse_universe_lookup(1818, &json!({ "universeId": null })).unwrap_err();
        assert!(null_err.to_string().contains("no universe for place 1818"));
        assert!(parse_universe_lookup(1818, &json!({ "universeId": 0 })).is_err());
    }
}

pub(crate) fn published_selector(selector: &str) -> Option<(i64, i64)> {
    let (game, place) = selector.trim().split_once(':')?;
    let game = game.parse::<i64>().ok()?;
    let place = place.parse::<i64>().ok()?;
    (game > 0 && place > 0).then_some((game, place))
}

/// A published place written in digits as `PLACE_ID` or
/// `UNIVERSE_ID:PLACE_ID`.
pub(crate) fn published_place(text: &str) -> Option<(Option<i64>, i64)> {
    let id = |text: &str| {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse::<i64>().ok().filter(|id| *id > 0))
            .flatten()
    };
    match text.split_once(':') {
        Some((game, place)) => Some((Some(id(game)?), id(place)?)),
        None => Some((None, id(text)?)),
    }
}

/// The published place a `so` or `ro` argument names. An existing file of
/// that name stays a file; other text of digits, signs, colons and spaces
/// must be a place.
pub(crate) fn published_argument(
    argument: &Path,
    is_file: bool,
) -> Result<Option<(Option<i64>, i64)>> {
    let Some(text) = argument.to_str().filter(|text| {
        !is_file
            && text
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_whitespace() || matches!(c, ':' | '+' | '-'))
    }) else {
        return Ok(None);
    };
    published_place(text).map(Some).with_context(|| {
        let parts = text.split(':').collect::<Vec<_>>();
        if parts.len() <= 2
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            let in_range = |part: &str| part.parse::<i64>().is_ok_and(|id| id > 0);
            let out_of_range = match parts.as_slice() {
                [universe, place] if !in_range(universe) && !in_range(place) => {
                    "a universe id and a place id"
                }
                [universe, _] if !in_range(universe) => "a universe id",
                _ => "a place id",
            };
            return format!("{text:?} is out of range for {out_of_range}.");
        }
        format!("{text:?} is not a place: write PLACE_ID or UNIVERSE_ID:PLACE_ID in digits only, as 123 or 4567:123.")
    })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioReopenTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place_id: Option<i64>,
}

struct StudioLaunch {
    target: StudioReopenTarget,
    started: Instant,
    result: Value,
}

/// The launch record key of a target, under which every launch is found
/// whichever project started it; a project's own launch is also keyed by its
/// project file, which never starts with `{`.
fn place_launch_key(target: &StudioReopenTarget) -> String {
    serde_json::to_string(target).unwrap_or_default()
}

pub(crate) fn parse_universe_lookup(place_id: i64, body: &Value) -> Result<i64> {
    body.get("universeId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .with_context(|| format!("Roblox returned no universe for place {place_id}: {body}"))
}

pub(crate) fn lookup_universe_for_place(place_id: i64) -> Result<i64> {
    let url = format!("https://apis.roblox.com/universes/v1/places/{place_id}/universe");
    let body =
        crate::cloud::transport::fetch_public_json(&url, "studio-open").map_err(|failure| {
            let detail = failure
                .0
                .d
                .as_ref()
                .and_then(|d| d.get("body"))
                .filter(|b| !b.is_null());
            match detail {
                Some(body) => anyhow::anyhow!("{}: {body}", failure.0.m),
                None => anyhow::anyhow!("{}", failure.0.m),
            }
        })?;
    parse_universe_lookup(place_id, &body)
}

pub(crate) fn unknown_universe_error(
    place_id: i64,
    pass: &str,
    lookup_error: &anyhow::Error,
) -> anyhow::Error {
    anyhow::anyhow!(
        "Renium does not know the universe of place {place_id} ({lookup_error:#}); pass {pass}UNIVERSE_ID:{place_id}."
    )
}

/// The universe a project's files record for a published place: Live Sync's
/// place, the place last opened or closed, or a place its experience
/// configures. What `rbx so` reads with no daemon running.
pub(crate) fn stored_universe(root: &Path, place_id: i64) -> Option<i64> {
    [
        live::saved_studio_target_for_root(root).ok().flatten(),
        studio_target_for_root(root),
    ]
    .into_iter()
    .flatten()
    .find_map(|target| target.game_id.filter(|_| target.place_id == Some(place_id)))
    .or_else(|| {
        crate::project::experience::configured_universe(root, place_id)
            .ok()
            .flatten()
    })
}

impl BoundContext {
    fn same_project_binding(&self, other: &Self) -> bool {
        self.initialized == other.initialized
            && self.project == other.project
            && self.root == other.root
            && self.experience == other.experience
            && self.source == other.source
            && self.resource_lease == other.resource_lease
            && self.place_id == other.place_id
            && self.game_id == other.game_id
            && self.selector == other.selector
            && self.fingerprint == other.fingerprint
    }
}

pub struct Review {
    pub context_id: u64,
    pub operation: u16,
    pub parameters: Value,
    pub created: Instant,
}

pub struct State {
    pub(crate) authority: std::sync::OnceLock<authorization::Authority>,
    pub(crate) property_access: Mutex<property_access::Policy>,
    next_context: AtomicU64,
    next_review: AtomicU64,
    contexts: Mutex<HashMap<u64, BoundContext>>,
    studio_reopen_targets: Mutex<HashMap<String, StudioReopenTarget>>,
    resolved_universes: Mutex<HashMap<i64, i64>>,
    studio_launches: Mutex<HashMap<String, StudioLaunch>>,
    reviews: Mutex<HashMap<String, Review>>,
    available_update: Mutex<Option<String>>,
    live_sync: live::Manager,
    collab: crate::collab::Manager,
}

impl Default for State {
    fn default() -> Self {
        Self {
            authority: std::sync::OnceLock::new(),
            property_access: Mutex::new(property_access::Policy::default()),
            next_context: AtomicU64::new(1),
            next_review: AtomicU64::new(1),
            contexts: Mutex::new(HashMap::new()),
            studio_reopen_targets: Mutex::new(HashMap::new()),
            resolved_universes: Mutex::new(HashMap::new()),
            studio_launches: Mutex::new(HashMap::new()),
            reviews: Mutex::new(HashMap::new()),
            available_update: Mutex::new(None),
            live_sync: live::Manager::default(),
            collab: crate::collab::Manager::default(),
        }
    }
}

impl State {
    pub fn set_available_update(&self, version: Option<String>) {
        *self.available_update.lock_recover() = version;
    }

    pub fn available_update(&self) -> Option<String> {
        self.available_update.lock_recover().clone()
    }

    pub fn insert_context(&self, mut context: BoundContext) -> BoundContext {
        let mut contexts = self.contexts.lock_recover();
        if let Some((id, existing)) = contexts
            .iter_mut()
            .find(|(_, existing)| existing.same_project_binding(&context))
        {
            context.id = *id;
            existing.clone_from(&context);
            return context;
        }
        let removed = contexts
            .iter()
            .filter_map(|(id, existing)| {
                (existing.root == context.root
                    && (existing.fingerprint != context.fingerprint
                        || existing.runtime_id == context.runtime_id
                            && existing.plugin_build != context.plugin_build))
                    .then_some(*id)
            })
            .collect::<Vec<_>>();
        contexts.retain(|_, existing| {
            existing.root != context.root
                || existing.fingerprint == context.fingerprint
                    && (existing.runtime_id != context.runtime_id
                        || existing.plugin_build == context.plugin_build)
        });
        context.id = self.next_context.fetch_add(1, Ordering::Relaxed);
        contexts.insert(context.id, context.clone());
        drop(contexts);
        for id in removed {
            self.live_sync.cancel(id);
        }
        context
    }

    pub fn context(&self, id: u64) -> Option<BoundContext> {
        self.contexts.lock_recover().get(&id).cloned()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn clear_context_runtime(&self, id: u64) {
        if let Some(context) = self.contexts.lock_recover().get_mut(&id) {
            context.runtime_id = None;
            context.plugin_build = None;
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn contexts_for_runtime(&self, runtime_id: &str) -> Vec<BoundContext> {
        self.contexts
            .lock_recover()
            .values()
            .filter(|context| context.runtime_id.as_deref() == Some(runtime_id))
            .cloned()
            .collect()
    }

    pub fn attach_context_runtime(
        &self,
        id: u64,
        runtime_id: String,
        plugin_build: Option<i64>,
    ) -> Option<BoundContext> {
        let mut contexts = self.contexts.lock_recover();
        let context = contexts.get_mut(&id)?;
        context.runtime_id = Some(runtime_id);
        context.plugin_build = plugin_build;
        Some(context.clone())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn remember_studio_target(&self, context: &BoundContext, target: StudioReopenTarget) {
        let _ = write_studio_target_for_root(Path::new(&context.root), &target);
        self.studio_reopen_targets
            .lock_recover()
            .insert(context.project.clone(), target);
    }

    pub fn studio_target(&self, context: &BoundContext) -> Option<StudioReopenTarget> {
        self.studio_target_for_project(Path::new(&context.project), Path::new(&context.root))
    }

    pub(crate) fn remember_universe(&self, place_id: i64, game_id: i64) {
        if place_id > 0 && game_id > 0 {
            self.resolved_universes
                .lock_recover()
                .insert(place_id, game_id);
        }
    }

    pub(crate) fn remembered_universe(&self, place_id: i64) -> Option<i64> {
        self.resolved_universes
            .lock_recover()
            .get(&place_id)
            .copied()
    }

    pub(super) fn studio_target_for_project(
        &self,
        project: &Path,
        root: &Path,
    ) -> Option<StudioReopenTarget> {
        if let Some(target) = self
            .studio_reopen_targets
            .lock_recover()
            .get(project.to_string_lossy().as_ref())
            .cloned()
        {
            return Some(target);
        }
        studio_target_for_root(root)
    }

    pub fn recent_studio_launch(
        &self,
        context: &BoundContext,
        target: &StudioReopenTarget,
    ) -> Option<Value> {
        let mut launches = self.studio_launches.lock_recover();
        launches.retain(|_, launch| {
            launch.started.elapsed() < STUDIO_LAUNCH_TTL
                && launch
                    .result
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok())
                    .is_some_and(crate::daemon::is_process_alive)
        });
        let launch = launches
            .get(&context.project)
            .filter(|launch| &launch.target == target)
            .or_else(|| launches.get(&place_launch_key(target)))?;
        let mut result = launch.result.clone();
        if let Some(object) = result.as_object_mut() {
            object.insert("alreadyOpening".to_string(), Value::Bool(true));
        }
        Some(result)
    }

    pub fn studio_launch_in_progress(&self, context: &BoundContext) -> bool {
        let mut launches = self.studio_launches.lock_recover();
        launches.retain(|_, launch| {
            launch.started.elapsed() < STUDIO_LAUNCH_TTL
                && launch
                    .result
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok())
                    .is_some_and(crate::daemon::is_process_alive)
        });
        launches.contains_key(&context.project)
    }

    pub fn remember_studio_launch(
        &self,
        context: &BoundContext,
        target: StudioReopenTarget,
        result: Value,
    ) {
        self.studio_launches.lock_recover().insert(
            context.project.clone(),
            StudioLaunch {
                target: target.clone(),
                started: Instant::now(),
                result: result.clone(),
            },
        );
        self.remember_place_launch(target, result);
    }

    /// Records a launch by its target alone: it keeps a second open of that
    /// target, from any project, from starting another Studio. A place that is
    /// not the project's is recorded only so, leaving the project's slot free.
    pub fn remember_place_launch(&self, target: StudioReopenTarget, result: Value) {
        self.studio_launches.lock_recover().insert(
            place_launch_key(&target),
            StudioLaunch {
                target,
                started: Instant::now(),
                result,
            },
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn clear_studio_launch(&self, context: &BoundContext) {
        self.studio_launches.lock_recover().remove(&context.project);
    }

    pub fn remove_context(&self, id: u64) -> bool {
        let removed = self.contexts.lock_recover().remove(&id).is_some();
        if removed {
            self.live_sync.cancel(id);
        }
        removed
    }

    pub(crate) fn live_sync(&self) -> &live::Manager {
        &self.live_sync
    }

    pub(crate) fn collab(&self) -> &crate::collab::Manager {
        &self.collab
    }

    pub fn prepare_review(
        &self,
        context: &BoundContext,
        operation: u16,
        parameters: Value,
    ) -> String {
        let sequence = self.next_review.fetch_add(1, Ordering::Relaxed);
        let id = format!("r{sequence:x}");
        let review = Review {
            context_id: context.id,
            operation,
            parameters,
            created: Instant::now(),
        };
        let mut reviews = self.reviews.lock_recover();
        reviews.retain(|_, review| review.created.elapsed() <= REVIEW_TTL);
        reviews.insert(id.clone(), review);
        id
    }

    pub fn take_review(&self, id: &str) -> Option<Review> {
        let review = self.reviews.lock_recover().remove(id)?;
        (review.created.elapsed() <= REVIEW_TTL).then_some(review)
    }

    pub fn review_operation(&self, id: &str) -> Option<u16> {
        self.reviews
            .lock_recover()
            .get(id)
            .filter(|review| review.created.elapsed() <= REVIEW_TTL)
            .map(|review| review.operation)
    }

    pub fn review_is_pid_close(&self, id: &str) -> bool {
        self.reviews
            .lock_recover()
            .get(id)
            .filter(|review| review.created.elapsed() <= REVIEW_TTL)
            .is_some_and(|review| {
                review.operation == op::STUDIO_CLOSE
                    && review
                        .parameters
                        .get("pid")
                        .and_then(Value::as_u64)
                        .is_some()
            })
    }

    pub fn reject_review(&self, id: &str) -> bool {
        self.reviews.lock_recover().remove(id).is_some()
    }
}

pub fn capabilities() -> Result<Value> {
    Ok(json!({
        "v": PROTOCOL_VERSION,
        "controlAuthentication": "local-ed25519-v1",
        "protectedPropertyDefaultMode": "ask",
        "pluginResourceLeases": 1,
        "slowImport": true,
        "ops": registry().iter().map(|operation| json!({
            "id": operation.id,
            "name": operation.name,
            "review": operation.review,
            "runtime": operation.runtime,
            "queued": operation.queued,
        })).collect::<Vec<_>>()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_review_exemptions_are_operation_specific() {
        for approved in [false, true] {
            for (operation, flag) in [
                (op::PUSH, "verify"),
                (op::PLACE_PUBLISH, "dryRun"),
                (op::STUDIO_OPEN, "check"),
            ] {
                let opcode = opcode_by_id(operation).unwrap();
                let mut parameters = json!({"destructive": true});
                parameters[flag] = json!(true);
                assert!(!opcode.requires_review(&parameters, approved));
                for value in [json!(false), json!("true"), Value::Null] {
                    parameters[flag] = value;
                    assert!(opcode.requires_review(&parameters, approved));
                }
            }
            for operation in [op::SET_PROPERTY, op::STUDIO_CLOSE, op::STUDIO_OPEN] {
                assert!(opcode_by_id(operation).unwrap().requires_review(
                    &json!({"destructive": true, "verify": true, "dryRun": true}),
                    approved
                ));
            }
            assert!(opcode_by_id(op::PUSH).unwrap().requires_review(
                &json!({"destructive": true, "verifySources": true, "dryRun": true}),
                approved
            ));
        }
    }

    #[test]
    fn a_published_place_argument_is_an_id_or_a_pair_unless_a_file_has_that_name() {
        let parse = |text: &str, is_file| published_argument(Path::new(text), is_file);
        assert_eq!(parse("123456", false).unwrap(), Some((None, 123456)));
        assert_eq!(parse("4567:123", false).unwrap(), Some((Some(4567), 123)));
        assert_eq!(parse("123456", true).unwrap(), None);
        assert_eq!(parse("missing.rbxl", false).unwrap(), None);
        for text in ["+123", "4567: 123", " 123", "-3", "4567:", "1:2:3"] {
            assert_eq!(
                parse(text, false).unwrap_err().to_string(),
                format!(
                    "{text:?} is not a place: write PLACE_ID or UNIVERSE_ID:PLACE_ID in digits only, as 123 or 4567:123."
                )
            );
        }
        for (text, ids) in [
            ("0", "a place id"),
            ("4567:0", "a place id"),
            ("99999999999999999999", "a place id"),
            ("0:123", "a universe id"),
            ("99999999999999999999:123", "a universe id"),
            ("0:99999999999999999999", "a universe id and a place id"),
        ] {
            assert_eq!(
                parse(text, false).unwrap_err().to_string(),
                format!("{text:?} is out of range for {ids}.")
            );
        }
    }

    #[test]
    fn approved_direct_edits_go_through_the_review_receipt() {
        for operation in [op::SET_PROPERTY, op::REMOVE] {
            let opcode = opcode_by_id(operation).unwrap();
            assert!(opcode.review, "{}", opcode.name);
            assert!(opcode.requires_review(&json!({ "editor": true }), true));
            assert!(!opcode.requires_review(&json!({ "editor": true }), false));
        }
    }

    #[test]
    fn requests_require_a_context_and_reject_unknown_fields() {
        let request = Request {
            v: 1,
            id: 1,
            op: op::FIND,
            cx: None,
            p: json!({}),
        };
        assert!(matches!(
            request.validate(),
            Err(Failure(ProtocolError { c, .. })) if c == "bad_req"
        ));
        assert!(
            Request {
                v: 1,
                id: 1,
                op: op::STUDIOS,
                cx: None,
                p: json!({}),
            }
            .validate()
            .is_ok()
        );
        assert!(
            Request {
                v: 1,
                id: 1,
                op: op::PACKAGE_PUBLISH,
                cx: None,
                p: json!({ "pid": 123 }),
            }
            .validate()
            .is_ok()
        );
        assert!(
            Request {
                v: 1,
                id: 1,
                op: op::PACKAGE_UPDATE,
                cx: None,
                p: json!({ "pid": 123 }),
            }
            .validate()
            .is_ok()
        );
        assert!(
            Request {
                v: 1,
                id: 1,
                op: op::PACKAGE_PUBLISH,
                cx: None,
                p: json!({}),
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_str::<Request>(r#"{"v":1,"id":1,"op":0,"p":{},"command":"find"}"#)
                .is_err()
        );
    }

    #[test]
    fn dead_studio_launch_is_not_reported_as_opening() {
        let state = State::default();
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: "project".to_string(),
            root: "root".to_string(),
            experience: "experience".to_string(),
            source: "source".to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: "fingerprint".to_string(),
        };
        let target = StudioReopenTarget {
            file: Some(PathBuf::from("place.rbxl")),
            game_id: None,
            place_id: None,
        };
        state.remember_studio_launch(&context, target.clone(), json!({ "pid": 0 }));

        assert!(state.recent_studio_launch(&context, &target).is_none());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn contexts_for_runtime_finds_only_bound_matching_contexts() {
        let state = State::default();
        let make = |n, runtime: Option<&str>| BoundContext {
            id: 0,
            initialized: true,
            project: format!("p{n}"),
            root: format!("root-{n}"),
            experience: "exp".to_string(),
            source: "src".to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: runtime.map(str::to_string),
            plugin_build: None,
            fingerprint: format!("fp{n}"),
        };
        let attached = state.insert_context(make(1, Some("rt-a")));
        let _other = state.insert_context(make(2, Some("rt-b")));
        let _project_only = state.insert_context(make(3, None));
        let matched = state.contexts_for_runtime("rt-a");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, attached.id);
    }
}
