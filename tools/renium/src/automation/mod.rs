use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::studio::headless::same_place;
use crate::studio::renium::Kind;
use crate::system::LockRecover;
use crate::system::files::canonical_path;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) mod authorization;
mod backdoors;
mod block_move;
pub(crate) mod chunk_names;
pub(crate) mod client;
pub(crate) mod commands;
pub(crate) mod context;
mod kept_types;
pub(crate) mod live;
mod luau_constants;
pub(crate) mod luau_names;
pub(crate) mod luau_outline;
pub(crate) mod luau_random;
mod luau_statements;
pub(crate) mod luau_types;
pub(crate) mod luau_words;
mod newer_types;
pub(crate) mod places;
pub(crate) mod presence;
pub(crate) mod property_access;
pub(crate) mod reconcile;
mod remotes;
pub(crate) mod requires;
pub(crate) mod runtime;
pub(crate) mod script_edit;
mod script_query;
pub(crate) mod sounds;
mod stdio_proxy;
pub(crate) mod studio_args;
pub(crate) mod studio_tool;
mod texts;
pub(crate) mod tools;
pub(crate) mod turn;

pub mod op {
    include!(concat!(env!("OUT_DIR"), "/operations.rs"));
}

pub const PROTOCOL_VERSION: u8 = op::PROTOCOL_VERSION;
pub(crate) const PLACE_NOT_SAVED: &str = "place not saved";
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
    pub code: String,
    pub message: String,
    pub detail: Option<Value>,
}

impl std::fmt::Display for DaemonFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DaemonFailure {}

impl DaemonFailure {
    /// Whether the daemon did nothing because another one has to serve it.
    pub fn is_for_another(&self) -> bool {
        self.code == HANDED_OVER || self.detail.as_ref().is_some_and(|it| it["begun"] == false)
    }
}

impl From<ProtocolError> for DaemonFailure {
    fn from(error: ProtocolError) -> Self {
        Self {
            code: error.c,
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

    /// Of a daemon that ends for another one and did nothing of the request.
    pub fn handed_over() -> Self {
        let message = "The Renium daemon is being replaced. Run the command again";
        Self::new(HANDED_OVER, message, true, "retry")
    }

    /// Of a request bound by the daemon before, of which nothing was done.
    pub fn of_another_daemon() -> Self {
        Self::new("stale_cx", "Context is no longer valid", false, "bind")
            .detail(json!({ "begun": false }))
    }
}

const HANDED_OVER: &str = "handed_over";

/// Whether an operation only waits or looks, so that one that was cut off can
/// be asked again.
pub(crate) fn does_nothing(operation: &str) -> bool {
    matches!(
        operation,
        "cap" | "bind" | "studios" | "studio-status" | "review-prepare" | "collab-status" | "turn"
    )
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

    /// A notice that is told after the answer.
    pub fn last_notice(id: u64, text: &str) -> Self {
        let mut notice = Self::notice(id, text);
        notice.r = Some(json!({ "notice": text, "last": true }));
        notice
    }

    /// A last notice for whose sake the command fails.
    pub fn failing(id: u64, text: &str) -> Self {
        let mut notice = Self::notice(id, text);
        notice.r = Some(json!({ "notice": text, "last": true, "fails": true }));
        notice
    }

    pub fn is_failing(&self) -> bool {
        (self.r.as_ref()).is_some_and(|notice| notice["fails"] == true)
    }

    pub fn is_last_notice(&self) -> bool {
        self.r.as_ref().is_some_and(|notice| notice["last"] == true)
    }

    pub fn is_notice(&self) -> bool {
        self.ok == 2
    }

    pub fn handed_over(&self) -> bool {
        self.e.as_ref().is_some_and(|error| error.c == HANDED_OVER)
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

/// Of how many places a project remembers in which Studio they were open.
const MOST_PLACES: usize = 30;

fn studio_target_path_for_root(root: &Path) -> PathBuf {
    root.join(".renium").join("studio-target.json")
}

/// The place `rbx so` opened or `rbx sx` closed for this project, as written
/// beside the project files; a project without a cloud place id selects its
/// Studio by it when several are open.
pub(crate) fn studio_target_for_root(root: &Path) -> Option<StudioReopenTarget> {
    let bytes = std::fs::read(studio_target_path_for_root(root)).ok()?;
    let target = serde_json::from_slice::<StudioReopenTarget>(&bytes).ok()?;
    target.names_a_place().then_some(target)
}

/// What is written there: the place opened last, and those before it.
#[derive(Deserialize, Serialize)]
struct OpenedPlaces {
    #[serde(flatten)]
    last: OpenStudio,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    before: Vec<OpenStudio>,
}

/// The places that the project opened, the last one first.
fn opened_places(root: &Path) -> impl Iterator<Item = OpenStudio> + use<> {
    let opened = std::fs::read(studio_target_path_for_root(root)).unwrap_or_default();
    let opened = serde_json::from_slice::<OpenedPlaces>(&opened).ok();
    opened
        .into_iter()
        .flat_map(|opened| std::iter::once(opened.last).chain(opened.before))
        .filter(|open| open.target.names_a_place())
}

fn last_open(root: &Path) -> Option<OpenStudio> {
    opened_places(root).next()
}

/// The place that the project opened last, and the process of the Studio in
/// which it did, while that runs.
pub(crate) fn opened_studio(root: &Path) -> Option<(StudioReopenTarget, u32)> {
    let open = last_open(root)?;
    let pid = open
        .pid
        .filter(|pid| crate::daemon::is_process_alive(*pid))?;
    Some((open.target, pid))
}

/// The Studio in which a place of the project was last open.
pub(crate) fn last_studio(root: &Path, target: &StudioReopenTarget) -> Kind {
    if crate::studio::headless::had_open(target) {
        return Kind::Headless;
    }
    opened_places(root)
        .find(|open| same_place(&open.target, target))
        .map_or(Kind::Usual, |open| open.studio)
}

/// Records the place a Studio command opened or closed for this project.
pub(crate) fn write_studio_target_for_root(root: &Path, open: &OpenStudio) -> anyhow::Result<()> {
    crate::project::version_control::ensure_renium_local_state_ignored(root)?;
    let before = opened_places(root).filter(|other| !same_place(&other.target, &open.target));
    let opened = OpenedPlaces {
        before: before.take(MOST_PLACES).collect(),
        last: open.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&opened)?;
    crate::system::files::atomic_write_file(&studio_target_path_for_root(root), &bytes)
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

impl StudioReopenTarget {
    /// A new place that was never saved has neither a file nor an id.
    pub(crate) fn names_a_place(&self) -> bool {
        self.file.is_some() || self.place_id.is_some()
    }
}

/// A place that is or was open, and in which Studio.
#[derive(Clone, Deserialize, Serialize)]
pub struct OpenStudio {
    #[serde(flatten)]
    pub target: StudioReopenTarget,
    #[serde(default)]
    pub studio: Kind,
    /// Its process, unless it was closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

impl OpenStudio {
    /// The one that a launch, or a Studio that was open, answered with.
    pub(crate) fn that_opened(target: StudioReopenTarget, result: &Value) -> Self {
        Self {
            target,
            studio: Kind::that_opened(result),
            pid: result["pid"].as_u64().and_then(|pid| pid.try_into().ok()),
        }
    }
}

struct StudioLaunch {
    /// The one whose own place it is.
    context: Option<BoundContext>,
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

#[cfg(test)]
#[test]
fn the_universe_of_a_place_is_what_roblox_says_or_why_it_says_none() {
    let _web = crate::tests::web::Web::saying(|asked| {
        let id = asked
            .address
            .strip_prefix("apis.roblox.com/universes/v1/places/")?;
        Some(match id {
            "20/universe" => json!({ "universeId": 10 }).into(),
            "21/universe" => json!({ "universeId": null }).into(),
            _ => (400, json!({ "message": "Invalid place" })).into(),
        })
    });
    assert_eq!(lookup_universe_for_place(20).unwrap(), 10);
    for (place, why) in [(21, "no universe for place 21"), (22, "Invalid place")] {
        let error = lookup_universe_for_place(place).unwrap_err();
        let told = format!("{:#}", unknown_universe_error(place, "--place ", &error));
        assert!(told.contains(why), "{told}");
        assert!(
            told.contains(&format!("pass --place UNIVERSE_ID:{place}")),
            "{told}"
        );
    }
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

/// A Live Sync that runs for as long as the `rbx serve` that started it.
pub(crate) struct Served {
    pub(crate) context: BoundContext,
    pub(crate) pid: u32,
    pub(crate) started: String,
}

pub struct State {
    pub(crate) authority: std::sync::OnceLock<authorization::Authority>,
    pub(crate) property_access: Mutex<property_access::Policy>,
    /// From the time of the start, so that no number of a daemon before this
    /// one leads to another project here.
    next_context: AtomicU64,
    next_review: AtomicU64,
    contexts: Mutex<HashMap<u64, BoundContext>>,
    studio_reopen_targets: Mutex<HashMap<String, StudioReopenTarget>>,
    resolved_universes: Mutex<HashMap<i64, i64>>,
    studio_launches: Mutex<HashMap<String, StudioLaunch>>,
    /// The Edit runtimes that requests have worked with.
    met_runtimes: Mutex<HashSet<String>>,
    reviews: Mutex<HashMap<String, Review>>,
    available_update: Mutex<Option<String>>,
    live_sync: live::Manager,
    pub(crate) served: Mutex<Vec<Served>>,
    collab: crate::collab::Manager,
}

impl Default for State {
    fn default() -> Self {
        Self {
            authority: std::sync::OnceLock::new(),
            property_access: Mutex::new(property_access::Policy::default()),
            next_context: AtomicU64::new(crate::app::timing::current_millis() as u64),
            next_review: AtomicU64::new(1),
            contexts: Mutex::new(HashMap::new()),
            studio_reopen_targets: Mutex::new(HashMap::new()),
            resolved_universes: Mutex::new(HashMap::new()),
            studio_launches: Mutex::new(HashMap::new()),
            met_runtimes: Mutex::new(HashSet::new()),
            reviews: Mutex::new(HashMap::new()),
            available_update: Mutex::new(None),
            live_sync: live::Manager::default(),
            served: Mutex::default(),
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

    pub(crate) fn first_request_to(&self, runtime_id: &str) -> bool {
        let mut met = self.met_runtimes.lock_recover();
        !met.contains(runtime_id) && met.insert(runtime_id.to_string())
    }

    /// Whether nothing told yet what the place of this Studio lost.
    pub(crate) fn first_told_lost(&self, context: &BoundContext) -> bool {
        let studio = context.runtime_id.as_deref().unwrap_or_default();
        self.first_request_to(&format!("{studio} lost"))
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
        let served = self.served.lock_recover();
        let is_served = |project: &str| served.iter().any(|it| it.context.project == project);
        let gives_way = |existing: &BoundContext| {
            // A served project goes on beside another one of its folder.
            let stays = existing.project != context.project && is_served(&existing.project);
            existing.root == context.root
                && (existing.fingerprint != context.fingerprint && !stays
                    || existing.runtime_id == context.runtime_id
                        && existing.plugin_build != context.plugin_build)
        };
        let removed = (contexts.iter())
            .filter(|(_, existing)| gives_way(existing))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        contexts.retain(|id, _| !removed.contains(id));
        drop(served);
        context.id = self.next_context.fetch_add(1, Ordering::Relaxed);
        contexts.insert(context.id, context.clone());
        drop(contexts);
        for id in removed {
            self.live_sync.cancel(id);
        }
        context
    }

    /// Whether every project that commands worked in is gone.
    pub(crate) fn lost_its_projects(&self) -> bool {
        let contexts = self.contexts.lock_recover();
        let roots = contexts.values().map(|context| context.root.clone().into());
        let roots = roots.collect::<Vec<PathBuf>>();
        drop(contexts);
        !roots.is_empty() && !roots.iter().any(|root| root.is_dir())
    }

    pub fn context(&self, id: u64) -> Option<BoundContext> {
        self.contexts.lock_recover().get(&id).cloned()
    }

    pub fn clear_context_runtime(&self, id: u64) {
        if let Some(context) = self.contexts.lock_recover().get_mut(&id) {
            context.runtime_id = None;
            context.plugin_build = None;
        }
    }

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

    pub fn remember_studio(&self, context: &BoundContext, open: OpenStudio) {
        if !open.target.names_a_place() {
            return;
        }
        let _ = write_studio_target_for_root(Path::new(&context.root), &open);
        self.studio_reopen_targets
            .lock_recover()
            .insert(context.project.clone(), open.target);
    }

    /// The place `was`, where it is the one that the project opened, is `now`.
    fn follow_studio_target(
        &self,
        project: &Path,
        root: &Path,
        was: &StudioReopenTarget,
        now: StudioReopenTarget,
    ) {
        let opened = last_open(root).filter(|open| {
            let file = open.target.file.as_deref();
            let file = file.map(|file| canonical_path(file).unwrap_or_else(|_| file.into()));
            (&file, open.target.place_id) == (&was.file, was.place_id)
        });
        if let Some(open) = opened {
            let target = now.clone();
            let _ = write_studio_target_for_root(root, &OpenStudio { target, ..open });
            self.studio_reopen_targets
                .lock_recover()
                .insert(project.to_string_lossy().into_owned(), now);
        }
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
        // `rbx so` writes the file alone, so what this process remembers can be older.
        studio_target_for_root(root).or_else(|| {
            let remembered = self.studio_reopen_targets.lock_recover();
            remembered.get(project.to_string_lossy().as_ref()).cloned()
        })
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
                context: Some(context.clone()),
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
                context: None,
                target,
                started: Instant::now(),
                result,
            },
        );
    }

    /// The Studio of `client` has connected. A place on Roblox that was
    /// launched in it as a project's own is remembered from now on, as its
    /// universe is known to be right.
    pub fn confirm_studio_launch(&self, client: &Value) {
        let launches = self.studio_launches.lock_recover();
        let own = launches.values().find_map(|launch| {
            let is_right = launch.result["pid"] == client["pid"]
                && launch.target.place_id.is_some()
                && launch.target.place_id == client["placeId"].as_i64()
                && launch.target.game_id == client["gameId"].as_i64();
            let context = launch.context.clone().filter(|_| is_right)?;
            let open = OpenStudio::that_opened(launch.target.clone(), &launch.result);
            Some((context, open))
        });
        drop(launches);
        if let Some((context, open)) = own {
            self.remember_studio(&context, open);
        }
    }

    /// The Studio `pid` closes: it opens nothing any more, though its process
    /// is there for a moment yet.
    pub fn clear_studio_launch(&self, pid: u32) {
        let mut launches = self.studio_launches.lock_recover();
        launches.retain(|_, launch| launch.result["pid"] != pid);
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

    /// What a review decides on. The review stays.
    pub fn reviewed(&self, id: &str) -> Option<(u16, Value)> {
        let reviews = self.reviews.lock_recover();
        let review = reviews.get(id)?;
        Some((review.operation, review.parameters.clone()))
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
            .is_some_and(|review| runtime::names_studio_pid(review.operation, &review.parameters))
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
        "separateSaves": true,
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
pub(crate) mod tests {
    use super::*;

    pub(crate) fn context_in(root: &str, project: &str, fingerprint: &str) -> BoundContext {
        BoundContext {
            id: 0,
            initialized: true,
            project: project.to_string(),
            root: root.to_string(),
            experience: root.to_string(),
            source: format!("{root}/src"),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: fingerprint.to_string(),
        }
    }

    #[test]
    fn a_daemon_is_left_once_all_its_projects_are_gone() {
        let state = State::default();
        assert!(!state.lost_its_projects(), "it had none yet");
        let roots = ["left-one", "left-other"].map(crate::tests::support::temp_dir);
        for root in &roots {
            state.insert_context(context_in(&root.to_string_lossy(), "dev", "1"));
        }
        std::fs::remove_dir_all(&roots[0]).unwrap();
        assert!(!state.lost_its_projects());
        std::fs::remove_dir_all(&roots[1]).unwrap();
        assert!(state.lost_its_projects());
    }

    #[test]
    fn a_number_of_the_daemon_before_leads_to_no_project() {
        let before = State::default();
        let old = before.insert_context(context_in("one", "one", "1"));
        std::thread::sleep(Duration::from_millis(20));
        let after = State::default();
        after.insert_context(context_in("other", "other", "1"));
        assert!(after.context(old.id).is_none());
    }

    #[test]
    fn a_served_project_goes_on_beside_another_of_its_folder() {
        let state = State::default();
        let context = |project: &str, fingerprint: &str| context_in("game", project, fingerprint);
        let dev = state.insert_context(context("dev", "1"));
        let main = state.insert_context(context("main", "2"));
        assert!(state.context(dev.id).is_none());
        let dev = state.insert_context(context("dev", "1"));
        assert!(state.context(main.id).is_none());
        state.served.lock_recover().push(Served {
            context: dev.clone(),
            pid: 1,
            started: String::new(),
        });
        state.insert_context(context("main", "2"));
        assert!(state.context(dev.id).is_some());
        state.insert_context(context("dev", "3"));
        assert!(state.context(dev.id).is_none(), "its file changed");
    }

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
    fn what_changes_nothing_is_never_reviewed() {
        let destructive = json!({"destructive": true});
        for operation in [op::CAP, op::STUDIOS, op::STUDIO_STATUS] {
            let opcode = opcode_by_id(operation).unwrap();
            assert!(
                !opcode.requires_review(&destructive, true),
                "{}",
                opcode.name
            );
        }
    }

    #[test]
    fn a_package_command_alone_names_its_studio_instead_of_a_context() {
        let asks = |op, p| {
            let (v, id, cx) = (PROTOCOL_VERSION, 1, None);
            Request { v, id, op, cx, p }.validate().is_ok()
        };
        for operation in [op::PACKAGE_DESYNC, op::PACKAGE_PUBLISH, op::PACKAGE_UPDATE] {
            assert!(asks(operation, json!({"pid": 7})));
            assert!(!asks(operation, json!({})));
        }
        for operation in [op::PUSH, op::PULL, op::LUAU] {
            assert!(!asks(operation, json!({"pid": 7})));
        }
    }

    #[test]
    fn requests_require_a_context_and_reject_unknown_fields() {
        for p in [json!({}), json!({ "pid": 123 })] {
            let request = Request {
                v: 1,
                id: 1,
                op: op::PUSH,
                cx: None,
                p,
            };
            assert!(matches!(
                request.validate(),
                Err(Failure(ProtocolError { c, .. })) if c == "bad_req"
            ));
        }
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
    fn a_project_bound_again_keeps_its_context() {
        let state = State::default();
        let context = |root: &str, runtime: &str| BoundContext {
            id: 0,
            initialized: true,
            project: String::new(),
            root: root.into(),
            experience: String::new(),
            source: String::new(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: Some(runtime.into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let first = state.insert_context(context("a", "one"));
        let other = state.insert_context(context("b", "one"));
        let again = state.insert_context(context("a", "two"));
        assert_eq!(first.id, again.id);
        assert_ne!(first.id, other.id);
        let held = state.context(first.id).unwrap();
        assert_eq!(held.runtime_id.as_deref(), Some("two"));
    }
}
