use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde_json::{Value, json};

use super::{config, workflows};
use crate::app;
use crate::automation::reconcile::{self, canonical_string, pair_state};
use crate::automation::{BoundContext, commands::daemon_result, live, op};
use crate::cli::BridgeConnectionArgs;
use crate::cloud;
use crate::cloud::place_file::{validate_file, validate_size};
use crate::editor::review::local_place_path_for_pid;
use crate::rbx::model::RbxPlaceFormat;
use crate::studio::automation::plugins::{self, OpenQuestion};
use crate::studio::automation::studio_login::StudioLogin;
use crate::studio::bridge::{BridgeApplicationError, BridgeServer, BridgeTarget};
use crate::studio::headless;
use crate::system::LockRecover;
use crate::system::files::{absolutize_for_daemon, atomic_write_note, create_unique_directory};

const PUBLISH_SECONDS: u64 = 120;
const LIVE_SYNC_SETTLE_SECONDS: f64 = 20.0;
const PUBLISH_AS: &str = "studioPublishAs";
const STUDIO_PUBLISH_ACTION: &str = "publishToRobloxAction";
const STUDIO_PUBLISH_WAIT: Duration = Duration::from_secs(600);
const STUDIO_PUBLISH_VERSION_GRACE: Duration = Duration::from_secs(2);
const STUDIO_PUBLISH_HISTORY_WAIT: Duration = Duration::from_secs(3);
const STUDIO_PUBLISH_POLL: Duration = Duration::from_millis(500);
/// Once a question has its answer, the log tells of the publish going on well
/// within this time; where the question was closed it tells nothing.
const STUDIO_ANSWER_WAIT: Duration = Duration::from_secs(10);
const STUDIO_CANCEL_WAIT: Duration = Duration::from_secs(1);
/// How long a publish runs before it says so, and between two such notes.
const STUDIO_PUBLISH_NOTE: Duration = Duration::from_secs(30);
const NO_DESTINATION: &str = "This place was opened from a file, and Renium has not published that file yet. `rbx publish --as PLACE_ID` publishes it to a place on Roblox, `rbx publish --as new` to a new private experience; from then on `rbx publish` alone takes this file there";
const NEW_EXPERIENCE_URL: &str = "https://apis.roblox.com/universes/v1/universes/create";
/// The empty baseplate from which Studio makes a new experience.
const NEW_EXPERIENCE: &str = r#"{"templatePlaceId":95206881}"#;

/// Where `--as` publishes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublishAs {
    /// A private experience made for it.
    New,
    Place(i64),
}

fn publish_as(text: &str) -> Result<PublishAs, String> {
    if text.eq_ignore_ascii_case("new") {
        return Ok(PublishAs::New);
    }
    let id = text.parse::<i64>().ok().filter(|id| *id > 0);
    id.map(PublishAs::Place)
        .ok_or_else(|| "a place id, or `new` for a new private experience".to_string())
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("publish_target").args(["open_cloud", "publish_as"]).multiple(true))]
#[command(
    after_long_help = "Default publishing (rbx publish and rbx publish --as PLACE_ID) uses Roblox Studio's own publish API, preserving UnionOperation, SurfaceAppearance, EditableImage, EditableMesh and BaseWrap instances and granting cross-experience asset permissions without an Open Cloud API key.\n\nPass --open-cloud (alone to build/upload offline files, or with --as PLACE_ID to snapshot Studio and upload via Open Cloud) when Studio cannot be opened or when you want to use an Open Cloud API key. Open Cloud uploads validate the exact file before sending; verify EditableImage, EditableMesh, PartOperation/UnionOperation, SurfaceAppearance and BaseWrap subclasses are unchanged from the destination when using --open-cloud. Use --open-cloud --file FILE --dry-run for local checks. See RENIUM/publishing.md."
)]
pub(crate) struct PublishArgs {
    #[arg(
        long,
        help = "Upload through Open Cloud using an API key (builds project files, or snapshots Studio when combined with --as)"
    )]
    open_cloud: bool,
    #[arg(
        long,
        requires = "open_cloud",
        value_name = "PLACE.rbxl|PLACE.rbxlx",
        help = "Upload this place file instead of building the project"
    )]
    file: Option<PathBuf>,
    #[arg(
        long = "as",
        value_name = "PLACE_ID|new",
        conflicts_with_all = ["file", "place_id"],
        value_parser = publish_as,
        help = "Publish the open Studio place to another place, or to a new private experience, using Studio's Publish As API (add --open-cloud to upload through Open Cloud instead)"
    )]
    publish_as: Option<PublishAs>,
    #[arg(
        long,
        requires = "publish_target",
        help = "With --as or --open-cloud, save a version without publishing it"
    )]
    saved: bool,
    #[arg(
        long,
        requires = "publish_target",
        value_parser = clap::value_parser!(i64).range(1..),
        help = "Universe of the destination place, when Roblox does not tell it"
    )]
    universe: Option<i64>,
    #[arg(
        long,
        requires = "open_cloud",
        value_parser = clap::value_parser!(i64).range(1..),
        help = "With --open-cloud, the place to publish to"
    )]
    place_id: Option<i64>,
    #[arg(
        long,
        requires = "open_cloud",
        value_name = "ENV",
        help = "API-key environment variable (default ROBLOX_API_KEY)"
    )]
    key_env: Option<String>,
    #[arg(
        long,
        requires = "open_cloud",
        value_name = "NAME",
        help = "Use this stored API key"
    )]
    key: Option<String>,
    #[arg(
        long,
        help = "Validate and show the source and destination without publishing or checking cloud permissions"
    )]
    dry_run: bool,
    #[arg(
        long,
        help = "Publish Studio as it is even when Live Sync has file changes pending or a conflict to resolve"
    )]
    allow_pending: bool,
    #[arg(
        long,
        requires = "publish_as",
        help = "With --as, publish while a Play session runs in the selected Studio"
    )]
    allow_play: bool,
    #[arg(
        long,
        value_name = "TEXT",
        conflicts_with_all = ["publish_target", "dry_run"],
        help = "Give this answer of the user to what Studio asked during the last publish, and wait for that publish; without TEXT only wait, after they answered in Studio"
    )]
    answer: Option<Option<String>>,
    #[arg(
        long,
        requires = "open_cloud",
        value_name = "SECONDS",
        default_value_t = cloud::LIVE_WAIT_DEFAULT_SECONDS,
        help = "Seconds to wait for the version history to list the upload as the current published version (0 checks once)"
    )]
    wait_live: f64,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

fn validate_args(args: &PublishArgs) -> Result<()> {
    ensure!(
        !(args.allow_pending && args.open_cloud && args.publish_as.is_none()),
        "--allow-pending applies only when publishing from an open Studio (omit --open-cloud or pass --as PLACE_ID)"
    );
    ensure!(
        args.publish_as != Some(PublishAs::New) || !(args.open_cloud || args.saved),
        "`--as new` makes the experience under Studio's login and publishes there; omit --open-cloud and --saved"
    );
    Ok(())
}

pub(crate) fn run(args: PublishArgs, project: Option<&Path>) -> Result<()> {
    validate_args(&args)?;
    let result = match (args.publish_as, args.open_cloud) {
        _ if args.answer.is_some() => daemon_result(
            op::PLACE_PUBLISH,
            project,
            json!({ "answer": args.answer.clone().flatten().unwrap_or_default(), "allowPending": true }),
            true,
            Some(&args.bridge),
        )?,
        (Some(PublishAs::Place(target)), true) => publish_as_open_cloud(&args, project, target)?,
        (Some(target), _) => publish_as_from_studio(&args, project, target)?,
        (None, true) => open_cloud(&args, project)?,
        (None, false) => publish_from_studio(&args, project).map_err(|error| {
            if !error.to_string().starts_with("Studio is not running") {
                return error;
            }
            anyhow::anyhow!(
                "{error:#} `rbx publish --open-cloud` publishes the project's files without Studio."
            )
        })?,
    };
    let mut result = result;
    if app::output::compact_text_output() {
        compact_publish_result(&mut result);
    }
    app::output::print_json_output(&result, false)?;
    if result["ok"] == false {
        return Err(app::output::ReportedFailure.into());
    }
    Ok(())
}

/// Text mode reports a successful publish by what changed: the version
/// numbers, whether players get it, and the Live Sync state it waited for.
fn compact_publish_result(result: &mut Value) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    if map.get("ok") != Some(&Value::Bool(true)) {
        return;
    }
    const KEPT: [&str; 12] = [
        "ok",
        "published",
        "dryRun",
        "versionNumber",
        "previousVersion",
        "liveSync",
        "live",
        "placeId",
        "versionType",
        "note",
        "warning",
        "hint",
    ];
    map.retain(|key, value| {
        KEPT.contains(&key.as_str())
            && !(key == "dryRun" && value == &Value::Bool(false))
            && !(key == "versionType" && value == "Published")
    });
}

struct StudioPreflight {
    live_sync: Value,
    place_version: Option<u64>,
}

/// Checks the selected Studio before its open place is published: no Play
/// session, and Live Sync, when running, settled so every file edit is in Studio.
fn studio_preflight(args: &PublishArgs, project: Option<&Path>) -> Result<StudioPreflight> {
    let status = daemon_result(
        op::STUDIO_STATUS,
        project,
        json!({ "all": false }),
        false,
        Some(&args.bridge),
    )?;
    ensure_play_stopped(&status, args.allow_play, args.publish_as.is_some())?;
    let mut live_status = daemon_result(
        op::LIVE_STATUS,
        project,
        json!({ "manageFiles": true, "filesOnly": true, "compact": true }),
        false,
        Some(&args.bridge),
    )?;
    if live_status
        .pointer("/daemon/running")
        .and_then(Value::as_bool)
        == Some(true)
    {
        live_status = daemon_result(
            op::LIVE_STATUS,
            project,
            json!({
                "manageFiles": true,
                "compact": true,
                "settleWaitSeconds": LIVE_SYNC_SETTLE_SECONDS,
            }),
            false,
            Some(&args.bridge),
        )?;
    }
    Ok(StudioPreflight {
        live_sync: live_sync_preflight(&live_status["daemon"], args.allow_pending)?,
        place_version: studio_place_version(&status),
    })
}

fn studio_place_version(status: &Value) -> Option<u64> {
    status["placeVersion"]
        .as_u64()
        .filter(|version| *version > 0)
}

fn ensure_play_stopped(status: &Value, allow_play: bool, publish_as: bool) -> Result<()> {
    if !crate::automation::presence::play_runs(status) || allow_play {
        return Ok(());
    }
    if publish_as {
        bail!(
            "A Play session is running in the selected Studio; stop Play first (rbx play -x) or pass --allow-play"
        );
    }
    bail!(
        "A Play session is running in the selected Studio; stop Play first (rbx play -x). Studio publishes its open place only from Edit"
    )
}

fn live_sync_preflight(daemon: &Value, allow_pending: bool) -> Result<Value> {
    if daemon["running"].as_bool() != Some(true) {
        return Ok(json!({ "running": false }));
    }
    let unsettled = live::unsettled_reason(daemon, &Value::Null);
    if let Some(reason) = &unsettled
        && !allow_pending
    {
        bail!(
            "Live Sync is not settled: {reason}. Let it finish (rbx lst --wait) or pass --allow-pending to publish Studio as it is"
        );
    }
    let mut result = json!({
        "pending": daemon["pendingCount"].as_u64().unwrap_or_default(),
        "settled": unsettled.is_none(),
    });
    if let Some(reason) = unsettled {
        result["unsettled"] = json!(reason);
    }
    Ok(result)
}

fn publish_from_studio(args: &PublishArgs, project: Option<&Path>) -> Result<Value> {
    let preflight = studio_preflight(args, project)?;
    let mut result = daemon_result(
        op::PLACE_PUBLISH,
        project,
        json!({ "dryRun": args.dry_run, "allowPending": args.allow_pending }),
        !args.dry_run,
        Some(&args.bridge),
    )?;
    if result["published"] == true
        && result["versionNumber"].is_null()
        && let Some(previous) = preflight.place_version
        && let Some(current) = daemon_result(
            op::STUDIO_STATUS,
            project,
            json!({ "all": false }),
            false,
            Some(&args.bridge),
        )
        .ok()
        .as_ref()
        .and_then(studio_place_version)
        .filter(|current| *current > previous)
    {
        result["versionNumber"] = json!(current);
    }
    result["previousVersion"] = json!(preflight.place_version);
    result["liveSync"] = preflight.live_sync;
    Ok(result)
}

/// The universe `place` is in: the one named, the one Roblox tells, or that of
/// the project.
fn universe_of(place: i64, args: &PublishArgs, project: Option<&Path>) -> Result<Option<i64>> {
    let named = args.universe;
    let told = named.or_else(|| crate::automation::lookup_universe_for_place(place).ok());
    match told {
        Some(universe) => Ok(Some(universe)),
        None => Ok(cloud::command::discover_identity(project, None, None)?.game_id),
    }
}

fn publish_as_from_studio(
    args: &PublishArgs,
    project: Option<&Path>,
    target: PublishAs,
) -> Result<Value> {
    let (target_place, target_universe) = match target {
        PublishAs::New => (None, None),
        PublishAs::Place(place) => (Some(place), universe_of(place, args, project)?),
    };
    let preflight = studio_preflight(args, project)?;
    let mut result = daemon_result(
        op::PLACE_PUBLISH,
        project,
        json!({
            "dryRun": args.dry_run,
            "allowPending": args.allow_pending,
            "newExperience": target == PublishAs::New,
            "targetPlaceId": target_place,
            "targetUniverseId": target_universe,
            "saved": args.saved,
        }),
        !args.dry_run,
        Some(&args.bridge),
    )?;
    result["liveSync"] = preflight.live_sync;
    Ok(result)
}

pub(crate) fn studio_result(
    context: &BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
) -> Result<Value> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("No bound Edit runtime")?;
    if let Some(expected) = parameters.get("runtimeId").and_then(Value::as_str) {
        ensure!(
            expected == runtime,
            "Studio changed after publish review; review the selected place again"
        );
    }
    let dry_run = parameters
        .get("dryRun")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let id = |key: &str| {
        let id = parameters.get(key).and_then(Value::as_i64);
        id.filter(|&id| id > 0)
    };
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let on_roblox = info.place_id.is_some_and(|id| id > 0);
    let root = Path::new(&context.root);
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
    if let Some(answer) = parameters["answer"].as_str() {
        return answered(context, bridge, runtime, answer);
    }
    if !dry_run
        && windowless(pid).is_none()
        && let Ok(Some(question)) = plugins::question_of_qt(pid)
    {
        return Ok(match ASKED.lock_recover().get(runtime) {
            Some(publishing) => publishing.asked(&question),
            None => json!({
                "ok": false,
                "published": false,
                "error": format!("Nothing is published: Studio's window has a question open. {}", question.text),
                "answers": question.answers,
                "next": "`rbx sp ANSWER` gives an answer; then publish again. Ask the user where it is theirs to decide",
            }),
        });
    }
    // A place that Studio opened from a file has no destination of its own.
    let file = if on_roblox { None } else { place_file(pid) };
    let new_experience = parameters["newExperience"] == true;
    let target = match id("targetPlaceId") {
        _ if new_experience && dry_run => {
            return Ok(json!({
                "ok": true, "published": false, "dryRun": true, "source": "studio",
                "method": PUBLISH_AS, "runtimeId": runtime,
                "note": "This makes a private experience of the Studio login's account and publishes there",
            }));
        }
        _ if new_experience => Some(create_experience(bridge)?),
        Some(place) => Some((id("targetUniverseId").or(context.game_id), place)),
        None if on_roblox => None,
        None => {
            let known = file
                .as_ref()
                .and_then(|file| published_files(root).remove(file));
            let (game, place) = known.context(NO_DESTINATION)?;
            Some((Some(game), place))
        }
    };
    let began = SystemTime::now();
    if let Some(target) = target {
        let published = under_way(runtime, pid, || {
            studio_publish_as_result(context, parameters, bridge, runtime, target, dry_run)
        });
        let mut result = match target {
            (Some(game), place) if new_experience => published.with_context(|| {
                format!(
                    "The private experience {game} was made, but nothing is published to its place yet; `rbx publish --as {place}` tries again"
                )
            })?,
            _ => published?,
        };
        note_published(root, bridge, runtime, file, began, &mut result);
        return Ok(result);
    }
    let mut result = under_way(runtime, pid, || {
        publish_open_place(context, bridge, runtime, pid, dry_run)
    })?;
    note_published(root, bridge, runtime, None, began, &mut result);
    Ok(result)
}

fn publish_open_place(
    context: &BoundContext,
    bridge: &BridgeServer,
    runtime: &str,
    pid: u32,
    dry_run: bool,
) -> Result<Value> {
    let engine = windowless(pid);
    let result = bridge
        .call_for_runtime_with_timeout(
            "publishPlace",
            json!({
                "dryRun": dry_run || engine.is_some(),
                "runtimeId": runtime,
                "gameId": context.game_id,
                "placeId": context.place_id,
            }),
            BridgeTarget::Edit,
            runtime,
            Some(Duration::from_secs(PUBLISH_SECONDS)),
        )
        .map_err(studio_failure)?;
    match crate::app::output::ensure_plugin_api_ok(&result) {
        Ok(()) => Ok(match engine.filter(|_| !dry_run) {
            Some(engine) => {
                engine.publish(None, true, STUDIO_PUBLISH_WAIT)?;
                let mut result = result;
                result["dryRun"] = json!(false);
                result["published"] = json!(true);
                result
            }
            None => result,
        }),
        Err(error) if !dry_run && save_place_api_refused(&error.to_string()) => {
            publish_with_studio_action(context, bridge, runtime, &result)
        }
        Err(error) => Err(error),
    }
}

/// The file that Studio `pid` opened its place from.
fn place_file(pid: u32) -> Option<String> {
    local_place_path_for_pid(pid).and_then(|file| canonical_string(&file).ok())
}

/// Remembers a publish that went through: where `file` goes from now on, or
/// that the open place on Roblox has its last changes.
fn note_published(
    root: &Path,
    bridge: &BridgeServer,
    runtime: &str,
    file: Option<String>,
    began: SystemTime,
    result: &mut Value,
) {
    if result["published"] != true {
        return;
    }
    if result["method"] != PUBLISH_AS {
        let version = result["versionNumber"].as_u64().unwrap_or(0);
        return bridge.remember_publish(runtime, version, began);
    }
    let (Some(file), Some(game), Some(place)) =
        (file, result["gameId"].as_i64(), result["placeId"].as_i64())
    else {
        return;
    };
    match remember_published_file(root, file, (game, place)) {
        Ok(false) => {}
        Ok(true) => {
            result["note"] = json!("From now on `rbx publish` alone takes this file there");
        }
        Err(error) => {
            result["note"] = json!(format!(
                "It is published, but Renium could not note where: {error:#}"
            ));
        }
    }
}

fn published_files_path(root: &Path) -> PathBuf {
    root.join(".renium").join("published-files.json")
}

/// The place, with its universe, each place file was last published to.
fn published_files(root: &Path) -> BTreeMap<String, (i64, i64)> {
    let bytes = fs::read(published_files_path(root)).ok();
    let files = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    files.unwrap_or_default()
}

/// Whether that is new for `file`.
fn remember_published_file(root: &Path, file: String, target: (i64, i64)) -> Result<bool> {
    let mut files = published_files(root);
    if files.insert(file, target) == Some(target) {
        return Ok(false);
    }
    super::version_control::ensure_renium_local_state_ignored(root)?;
    atomic_write_note(
        &published_files_path(root),
        &serde_json::to_vec_pretty(&files)?,
    )?;
    Ok(true)
}

/// Makes a private experience of the account Studio is signed in with.
fn create_experience(bridge: &BridgeServer) -> Result<(Option<i64>, i64)> {
    let answer = StudioLogin::connect(bridge)?
        .post(
            NEW_EXPERIENCE_URL,
            "application/json",
            NEW_EXPERIENCE.as_bytes(),
        )
        .context("Roblox made no new experience")?;
    let made: Value = serde_json::from_str(&answer).unwrap_or_default();
    match (made["universeId"].as_i64(), made["rootPlaceId"].as_i64()) {
        (Some(game), Some(place)) => Ok((Some(game), place)),
        _ => bail!("Roblox answered without the ids of the new experience: {answer}"),
    }
}

// AssetService:SavePlaceAsync only works where the Save Place API is enabled.
// Studio's own Publish to Roblox command has no such gate, so run that command
// and read its outcome from the Studio log.
/// Writes the open place of the bound Edit runtime, as Studio serializes it,
/// to the path the caller chose. For a comparison with the project's files
/// it writes a folder of that name in its place where it can tell the
/// services Studio holds otherwise, and names these and those of `beside`.
pub(crate) fn snapshot_result(
    context: &BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
) -> Result<Value> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("No bound Edit runtime")?;
    let output = parameters
        .get("output")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .context("A snapshot needs an output path")?;
    ensure!(
        output.is_absolute() && output.extension().is_some_and(|ext| ext == "rbxl"),
        "The snapshot output must be an absolute .rbxl path"
    );
    let beside = (parameters.get("beside").cloned())
        .map(serde_json::from_value::<Vec<String>>)
        .transpose()?;
    let place = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, runtime);
    let place = place.map(|info| info.place_name.clone()).ok();
    if let Some(asked) = beside {
        let folder = output.with_extension("");
        let studio = || reconcile::studio_beside_files(context, bridge, &folder, asked.clone());
        if let Some(services) = reconcile::retry_where_studio_changed(studio)? {
            return Ok(json!({ "ok": true, "services": services, "place": place }));
        }
    }
    let base = parameters
        .get("base")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|base| base.is_file());
    let instances = reconcile::retry_where_studio_changed(|| {
        crate::studio::native::editor::write_edit_place_snapshot(
            bridge,
            runtime,
            &output,
            base.as_deref(),
            pair_state(context, bridge).ok().as_ref(),
        )
    })?;
    Ok(json!({
        "ok": true,
        "runtimeId": runtime,
        "file": output,
        "base": base,
        "instances": instances,
        "gameId": context.game_id,
        "placeId": context.place_id,
        "place": place,
    }))
}

/// Saves the open Edit place as it is now to `output` and answers its name.
/// With `beside`, the services a comparison with the project's files asks for,
/// it may save a folder of that name instead and answer the services it holds
/// as well (`snapshot_result`).
pub(super) fn copy_open_place(
    output: &Path,
    project: Option<&Path>,
    beside: Option<BTreeSet<String>>,
) -> Result<(Option<BTreeSet<String>>, Option<String>)> {
    let mut parameters = json!({ "output": output });
    if let Some(beside) = beside {
        parameters["beside"] = json!(beside);
    }
    let saved = daemon_result(op::PLACE_SNAPSHOT, project, parameters, false, None)?;
    let services = saved.get("services").cloned();
    let services = services.map(serde_json::from_value).transpose()?;
    let place = saved["place"].as_str().filter(|place| !place.is_empty());
    Ok((services, place.map(str::to_string)))
}

fn publish_as_open_cloud(args: &PublishArgs, project: Option<&Path>, target: i64) -> Result<Value> {
    cloud::keys::select(args.key.clone());
    let game_id = universe_of(target, args, project)?.context(
        "Publishing as another place requires its universe; pass --universe ID when it is not the project's experience",
    )?;
    let identity = cloud::CloudIdentity {
        game_id: Some(game_id),
        place_id: Some(target),
    };
    let key_env = args.key_env.as_deref().unwrap_or(cloud::DEFAULT_KEY_ENV);
    if !args.dry_run {
        cloud::CloudAuth::from_env(false, key_env, None, "publish")
            .map_err(cloud::command::cloud_error)?;
    }
    let preflight = studio_preflight(args, project)?;
    let previous_version = cloud::place_history_page(identity, key_env, target)
        .and_then(|history| cloud::place_versions(&history).first().map(|entry| entry.0));
    let file = std::env::temp_dir().join(format!(
        "renium-publish-as-{}-{}.rbxl",
        std::process::id(),
        crate::app::timing::current_millis()
    ));
    // The previous version of the target place carries the services the
    // project does not track and the root fields Studio cannot hand the
    // plugin; a snapshot that Studio does not serialize itself is built on it.
    let base = previous_version.and_then(|version| {
        let path = std::env::temp_dir().join(format!(
            "renium-publish-base-{}-{}.rbxl",
            std::process::id(),
            crate::app::timing::current_millis()
        ));
        let request = cloud::FetchRequest {
            name: None,
            output: Some(path.clone()),
            project_root: None,
            version: Some(version),
        };
        match cloud::fetch_command(identity, key_env, None, request) {
            Ok(_) => Some(path),
            Err(error) => {
                eprintln!("[renium] publishing without the previous version as base: {error:#}");
                None
            }
        }
    });
    let result = (|| -> Result<Value> {
        let snapshot = daemon_result(
            op::PLACE_SNAPSHOT,
            project,
            json!({ "output": file, "base": base }),
            false,
            Some(&args.bridge),
        )?;
        // Studio's snapshot still goes through Open Cloud and its limitations.
        // Live uploads validate the exact body in cloud::transport.
        let bytes = fs::metadata(&file)
            .with_context(|| format!("Snapshot {} was not written", file.display()))?
            .len();
        validate_size(bytes)?;
        if args.dry_run {
            validate_file(&file)?;
        }
        let mut result = json!({
            "ok": true, "published": false, "dryRun": args.dry_run,
            "source": "studio", "sourcePlaceId": snapshot["placeId"],
            "sourceRuntimeId": snapshot["runtimeId"], "instances": snapshot["instances"],
            "gameId": game_id, "placeId": target, "bytes": bytes,
            "versionType": if args.saved { "Saved" } else { "Published" },
            "url": format!("https://www.roblox.com/games/{target}"),
            "previousVersion": previous_version, "liveSync": preflight.live_sync,
            "base": snapshot["base"],
        });
        if let Some(keep) = std::env::var_os("RENIUM_PUBLISH_SNAPSHOT") {
            fs::copy(&file, &keep).with_context(|| {
                format!(
                    "Could not keep the snapshot at {}",
                    Path::new(&keep).display()
                )
            })?;
        }
        if !args.dry_run {
            let response = upload(
                identity,
                key_env,
                target,
                cloud_request_with_type(&file, !args.saved),
            )?;
            let version = published_version(&response)?;
            result["versionNumber"] = json!(version);
            result["published"] = json!(!args.saved);
            if !args.saved {
                cloud::report_live(
                    &mut result,
                    identity,
                    key_env,
                    target,
                    version,
                    args.wait_live,
                );
            }
        }
        Ok(result)
    })();
    let _ = fs::remove_file(&file);
    if let Some(base) = base {
        let _ = fs::remove_file(base);
    }
    result
}

fn save_place_api_refused(message: &str) -> bool {
    message.contains("Save Place API") || message.contains("SavePlace")
}

fn publish_with_studio_action(
    context: &BoundContext,
    bridge: &BridgeServer,
    runtime: &str,
    plugin_result: &Value,
) -> Result<Value> {
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
    let title = crate::studio::native::serializer::target_name(pid, &info.place_name)?;
    // Only this Studio's own log can report this publish; another open Studio
    // publishing at the same time must not be mistaken for it.
    let log = crate::studio::diagnosis::studio_log_for_process(
        pid,
        crate::studio::diagnosis::studio_process_started_unix(pid),
    )
    .with_context(|| {
        format!(
            "Studio refused SavePlaceAsync and the log of Studio process {pid} could not be found to confirm its Publish command, so it was not run"
        )
    })?;
    let before_published =
        studio_publish_history_identity(context).and_then(|(identity, place_id)| {
            let history = cloud::place_history_page(identity, cloud::DEFAULT_KEY_ENV, place_id)?;
            Some(published_version_after(&history, None))
        });
    let started = SystemTime::now();
    let outcome = crate::studio::native::serializer::trigger_studio_action(
        pid,
        &title,
        STUDIO_PUBLISH_ACTION,
    )
    .with_context(|| {
        format!(
            "Studio refused SavePlaceAsync ({}) and its Publish command could not be run",
            plugin_result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no detail")
        )
    })?;
    let result = json!({
        "ok": true,
        "published": true,
        "dryRun": false,
        "source": "studio",
        "method": "studioPublishCommand",
        "runtimeId": runtime,
        "gameId": context.game_id,
        "placeId": context.place_id,
        "window": outcome.window_title,
        "actionMatches": outcome.found,
        "url": format!("https://www.roblox.com/games/{}", context.place_id.unwrap_or_default()),
    });
    let publishing = Publishing {
        pid,
        log,
        since: started,
        before: before_published,
        asked: None,
        result,
    };
    publishing.followed(context, runtime)
}

/// A Studio without a window has no Publish command, but its engine takes a
/// request for it.
fn windowless(pid: u32) -> Option<headless::Session> {
    headless::of(pid).filter(headless::Session::is_windowless)
}

fn studio_publish_as_result(
    context: &BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    runtime: &str,
    (target_universe, target_place): (Option<i64>, i64),
    dry_run: bool,
) -> Result<Value> {
    let saved = parameters
        .get("saved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let target_universe = target_universe
        .filter(|&id| id > 0)
        .context("Roblox did not tell the universe of that place; pass --universe ID")?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
    let result = json!({
        "ok": true,
        "published": !saved && !dry_run,
        "dryRun": dry_run,
        "source": "studio",
        "method": PUBLISH_AS,
        "runtimeId": runtime,
        "sourceGameId": context.game_id,
        "sourcePlaceId": context.place_id,
        "gameId": target_universe,
        "placeId": target_place,
        "versionType": if saved { "Saved" } else { "Published" },
        "url": format!("https://www.roblox.com/games/{target_place}"),
    });
    let target = (target_universe, target_place);
    match windowless(pid) {
        Some(engine) if !dry_run => {
            engine.publish(Some(target), !saved, STUDIO_PUBLISH_WAIT)?;
        }
        Some(_) => {}
        None => {
            let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
            return native_publish_as((context, runtime, pid), &info.place_name, target, result);
        }
    }
    Ok(result)
}

fn native_publish_as(
    (context, runtime, pid): (&BoundContext, &str, u32),
    place_name: &str,
    (target_universe, target_place): (i64, i64),
    mut result: Value,
) -> Result<Value> {
    let title = crate::studio::native::serializer::target_name(pid, place_name)?;
    let prepared = crate::studio::native::serializer::prepare_publish_as(
        pid,
        &title,
        target_universe,
        target_place,
        result["versionType"] == "Published",
    )
    .context("Studio's native Publish As API could not be prepared on this Studio process")?;
    if result["dryRun"] == true {
        result["window"] = json!(prepared.window_title);
        return Ok(result);
    }
    let log = crate::studio::diagnosis::studio_log_for_process(
        pid,
        crate::studio::diagnosis::studio_process_started_unix(pid),
    )
    .with_context(|| {
        format!(
            "The log of Studio process {pid} could not be found to confirm Studio Publish As, so it was not run"
        )
    })?;
    let started = SystemTime::now();
    let window = prepared
        .publish()
        .context("Studio's native Publish As API could not be invoked on this Studio process")?;
    result["window"] = json!(window);
    let publishing = Publishing {
        pid,
        log,
        since: started,
        before: None,
        asked: None,
        result,
    };
    publishing.followed(context, runtime)
}

/// The publishes that wait for an answer in Studio's window, by its runtime.
static ASKED: Mutex<BTreeMap<String, Publishing>> = Mutex::new(BTreeMap::new());
/// When those began that a command waits for.
static UNDER_WAY: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// A publish that a Studio with a window makes, whose log tells how it ends.
struct Publishing {
    pid: u32,
    log: PathBuf,
    since: SystemTime,
    /// The newest published version before it, where Roblox told.
    before: Option<Option<u64>>,
    /// When its question was last seen open.
    asked: Option<SystemTime>,
    /// The answer once it has gone through.
    result: Value,
}

/// Does `publish` in Studio `pid`, and meanwhile has `progress` know of it and
/// tells the caller now and then that it still runs.
fn under_way<T>(runtime: &str, pid: u32, publish: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    UNDER_WAY.lock_recover().insert(runtime.to_owned(), began);
    let share = crate::daemon::sharing_notices();
    let (over, ended) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            share();
            while ended.recv_timeout(STUDIO_PUBLISH_NOTE) == Err(RecvTimeoutError::Timeout) {
                let window = match windowless(pid) {
                    Some(_) => String::new(),
                    None => match plugins::open_question(pid) {
                        Ok(None) => "; its window asks nothing".to_owned(),
                        Ok(Some(question)) => format!("; its window asks: {}", question.text),
                        Err(_) => "; its window does not answer at the moment".to_owned(),
                    },
                };
                crate::daemon::tell(&format!(
                    "Studio has been publishing for {} s{window}",
                    began.elapsed().as_secs()
                ));
            }
        });
        let result = publish();
        drop(over);
        UNDER_WAY.lock_recover().remove(runtime);
        result
    })
}

enum Outcome {
    Published(Option<u64>),
    Asks(OpenQuestion),
    /// The question is gone and nothing went on from it.
    Closed,
    Failed(String),
    /// The log told nothing in time.
    Silent,
}

impl Publishing {
    /// What came of it. Where Studio asks something first, it waits in `ASKED`
    /// for `answered`.
    fn followed(mut self, context: &BoundContext, runtime: &str) -> Result<Value> {
        let outcome = self.outcome(STUDIO_PUBLISH_WAIT, STUDIO_ANSWER_WAIT)?;
        self.told(context, runtime, outcome)
    }

    fn told(mut self, context: &BoundContext, runtime: &str, outcome: Outcome) -> Result<Value> {
        match outcome {
            Outcome::Published(version) => {
                let version = version.or_else(|| read_back_published_version(context, self.before));
                self.result["versionNumber"] = json!(version);
                let refused = refused_grants(&fs::read(&self.log)?, self.since);
                if !refused.is_empty() {
                    self.result["warning"] = json!(format!(
                        "It is published, but Roblox did not let the game use these assets, so they do not load there: {}",
                        refused.into_iter().collect::<Vec<_>>().join(", ")
                    ));
                }
                Ok(self.result)
            }
            Outcome::Asks(question) => {
                let asked = self.asked(&question);
                ASKED.lock_recover().insert(runtime.to_owned(), self);
                Ok(asked)
            }
            Outcome::Closed => bail!(
                "Nothing is published: Studio's question was closed without an answer, and its log tells of no publish since. {}",
                self.again()
            ),
            Outcome::Failed(detail) => {
                bail!("Studio reported the publish did not complete: {detail}")
            }
            Outcome::Silent => bail!(
                "Studio's Publish command was triggered but its log reported no result within {} seconds; check the place's Version History before retrying",
                STUDIO_PUBLISH_WAIT.as_secs()
            ),
        }
    }

    /// How to publish there again. A new experience is made by then.
    fn again(&self) -> String {
        match self.result["placeId"].as_i64() {
            Some(place) if self.result["method"] == PUBLISH_AS => {
                format!("`rbx publish --as {place}` starts it again")
            }
            _ => "`rbx publish` starts it again".to_owned(),
        }
    }

    fn asked(&self, question: &OpenQuestion) -> Value {
        let first = question.answers.first().map_or("ANSWER", String::as_str);
        json!({
            "ok": false,
            "published": false,
            "gameId": self.result["gameId"],
            "placeId": self.result["placeId"],
            "error": format!("Nothing is published yet, Studio asks: {}", question.text),
            "answers": question.answers,
            "next": format!(
                "The user decides that: tell them what Studio asks and the answers. `rbx publish --answer \"{first}\"` gives the one they chose and waits for the publish; `rbx publish --answer` alone waits for it after they answered in Studio"
            ),
        })
    }

    // Windows leaves a log's modified time stale while Studio holds it open, so
    // the log is re-read and only the timestamps inside the lines decide.
    fn outcome(&mut self, limit: Duration, answered: Duration) -> Result<Outcome> {
        let started = Instant::now();
        let mut open_at = started;
        let mut succeeded_at: Option<Instant> = None;
        let mut asked = None;
        loop {
            let mut version = None;
            let mut succeeded = false;
            let mut goes_on = false;
            let bytes = fs::read(&self.log)
                .with_context(|| format!("Could not read {}", self.log.display()))?;
            let text = String::from_utf8_lossy(&bytes);
            for line in text.lines().rev().take(4000) {
                match studio_publish_event(line, self.since) {
                    Some(StudioPublishEvent::Succeeded { version: found }) => {
                        succeeded = true;
                        version = version.or(found);
                    }
                    Some(StudioPublishEvent::ToAnotherPlace) => {
                        return Ok(Outcome::Published(None));
                    }
                    Some(StudioPublishEvent::GoesOn(at)) => {
                        goes_on |= self.asked.is_some_and(|asked| at > asked);
                    }
                    Some(StudioPublishEvent::Failed(detail)) => {
                        return Ok(Outcome::Failed(detail));
                    }
                    None => {}
                }
            }
            if succeeded {
                let first = *succeeded_at.get_or_insert_with(Instant::now);
                if version.is_some() || first.elapsed() >= STUDIO_PUBLISH_VERSION_GRACE {
                    return Ok(Outcome::Published(version));
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            ensure!(
                crate::daemon::is_process_alive(self.pid),
                "Studio closed before its log told how the publish ended; check the place's Version History before retrying"
            );
            // One that stays open: Studio closes some by itself.
            let question = plugins::question_of_qt(self.pid);
            let answers = question.is_ok();
            let question = question.ok().flatten();
            if question.is_some() || !answers {
                open_at = Instant::now();
            }
            if question.is_some() {
                self.asked = Some(SystemTime::now());
            }
            if self.asked.is_some() && !goes_on && open_at.elapsed() >= answered {
                return Ok(Outcome::Closed);
            }
            if let Some(question) = question.clone().filter(|_| question == asked) {
                return Ok(Outcome::Asks(question));
            }
            asked = question;
            if started.elapsed() >= limit {
                return Ok(Outcome::Silent);
            }
            std::thread::sleep(STUDIO_PUBLISH_POLL);
        }
    }
}

/// The assets, each with the reason, that Roblox did not grant to the game when
/// the user agreed. Studio publishes without them all the same.
fn refused_grants(log: &[u8], since: SystemTime) -> BTreeSet<String> {
    let log = String::from_utf8_lossy(log);
    let refused = log.lines().rev().take(4000).filter_map(|line| {
        let (stamp, rest) = line.split_once(',')?;
        let (_, refused) = rest.split_once("Failed to grant universe [")?;
        let (asset, reason) = refused
            .split_once("permission to asset [")?
            .1
            .split_once(']')?;
        let reason = reason.trim_start_matches(':').trim();
        (humantime_parse(stamp)? >= since).then(|| format!("{asset} ({reason})"))
    });
    refused.collect()
}

#[derive(Debug, PartialEq, Eq)]
enum StudioPublishEvent {
    Succeeded {
        version: Option<u64>,
    },
    /// It went through to a place that is not the open one: no version follows.
    ToAnotherPlace,
    GoesOn(SystemTime),
    Failed(String),
}

/// Whether the log of a Studio tells of a publish after `since`, by whoever
/// made it.
pub(crate) fn published_since(pid: u32, since: SystemTime) -> bool {
    crate::studio::diagnosis::studio_log_end(pid).is_some_and(|log| {
        log.lines().rev().any(|line| {
            matches!(
                studio_publish_event(line, since),
                Some(StudioPublishEvent::Succeeded { .. })
            )
        })
    })
}

// Studio writes `2026-09-22T13:15:11.403Z,...,Info [FLog::CreatorOutput] Place published.`
// lines; only lines stamped after the command was triggered count.
fn studio_publish_event(line: &str, since: SystemTime) -> Option<StudioPublishEvent> {
    let (stamp, rest) = line.split_once(',')?;
    let stamped = humantime_parse(stamp)?;
    if stamped < since {
        return None;
    }
    if rest.contains("[FLog::CreatorOutput] Published ") && rest.contains("you are still editing") {
        return Some(StudioPublishEvent::ToAnotherPlace);
    }
    if rest.contains("[FLog::PublishSessionStateController] Go to PublishSuccessful")
        || rest.contains("[FLog::CreatorOutput] Place published.")
        || rest.contains("[FLog::CreatorOutput] Saved to Roblox.")
    {
        return Some(StudioPublishEvent::Succeeded { version: None });
    }
    if let Some(index) = rest.find("Add publish notes to v") {
        let digits = rest[index + "Add publish notes to v".len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();
        return Some(StudioPublishEvent::Succeeded {
            version: digits.parse().ok(),
        });
    }
    if rest.contains("[FLog::PublishSessionStateController] Go to PublishFailed")
        || rest.contains("[FLog::PublishSessionStateController] Go to PublishFailure")
        || rest.contains("[FLog::PublishSessionStateController] Go to PublishCanceled")
        || rest.contains("[FLog::PublishSessionStateController] Go to PublishCancelled")
        || rest.contains("[FLog::PublishSessionStateController] Errored '")
        || rest.contains("[FLog::StudioPublishService] publishAs: asset-permission grant failed")
        || rest.contains(
            "[FLog::StudioPublishService] publishAs: cancelled during asset-permission grant",
        )
        || rest.contains("[FLog::PublishEligibility] User cannot publish to this experience")
        || rest.contains("[FLog::PublishSessionTaskRegister] CanPublishValidation rejected")
        || rest.contains("PublishPlaceToRobloxIsCanceled")
    {
        return Some(StudioPublishEvent::Failed(rest.trim().to_string()));
    }
    if rest.contains("[FLog::PublishSessionStateController] Go to ")
        || rest.contains("[FLog::AssetPrivacyPermissionsManager]")
    {
        return Some(StudioPublishEvent::GoesOn(stamped));
    }
    None
}

pub(crate) fn humantime_parse(stamp: &str) -> Option<SystemTime> {
    let stamp = stamp.strip_suffix('Z')?;
    let (date, time) = stamp.split_once('T')?;
    let mut date_parts = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (
        date_parts.next()??,
        date_parts.next()??,
        date_parts.next()??,
    );
    let mut time_parts = time.split(':');
    let hour = time_parts.next()?.parse::<i64>().ok()?;
    let minute = time_parts.next()?.parse::<i64>().ok()?;
    let second = time_parts.next()?.parse::<f64>().ok()?;
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60;
    let total = seconds as f64 + second;
    if total < 0.0 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs_f64(total))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn published_version_after(history: &Value, previous: Option<u64>) -> Option<u64> {
    cloud::place_versions(history)
        .into_iter()
        .find(|(version, published)| *published && previous.is_none_or(|prev| *version > prev))
        .map(|(version, _)| version)
}

fn studio_publish_history_identity(context: &BoundContext) -> Option<(cloud::CloudIdentity, i64)> {
    let place_id = context.place_id.filter(|&id| id > 0)?;
    Some((
        cloud::CloudIdentity {
            game_id: context.game_id.filter(|&id| id > 0),
            place_id: Some(place_id),
        },
        place_id,
    ))
}

fn read_back_published_version(
    context: &BoundContext,
    before_published: Option<Option<u64>>,
) -> Option<u64> {
    let previous = before_published?;
    let (identity, place_id) = studio_publish_history_identity(context)?;
    let deadline = Instant::now() + STUDIO_PUBLISH_HISTORY_WAIT;
    loop {
        if let Some(history) = cloud::place_history_page(identity, cloud::DEFAULT_KEY_ENV, place_id)
            && let Some(version) = published_version_after(&history, previous)
        {
            return Some(version);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Gives the question of the publish that waits in this Studio its answer, or
/// none where the user gave it there, and follows that publish.
fn answered(
    context: &BoundContext,
    bridge: &BridgeServer,
    runtime: &str,
    answer: &str,
) -> Result<Value> {
    let mut publishing = (ASKED.lock_recover().remove(runtime))
        .context("No publish of this Studio waits for an answer. `rbx publish` starts one, and `rbx sp ANSWER` answers any other question of Studio")?;
    let mut wait = STUDIO_ANSWER_WAIT;
    if !answer.is_empty() && plugins::question_of_qt(publishing.pid)?.is_some() {
        publishing.asked = Some(SystemTime::now());
        match plugins::answer_question(publishing.pid, answer) {
            Ok(true) => wait = STUDIO_CANCEL_WAIT,
            Ok(false) => {}
            Err(error) => {
                ASKED.lock_recover().insert(runtime.to_owned(), publishing);
                return Err(error);
            }
        }
    }
    let (pid, began) = (publishing.pid, publishing.since);
    let outcome = under_way(runtime, publishing.pid, || {
        publishing.outcome(STUDIO_PUBLISH_WAIT, wait)
    })?;
    if wait == STUDIO_CANCEL_WAIT && matches!(outcome, Outcome::Failed(_) | Outcome::Closed) {
        let note = format!("Cancelled, nothing is published. {}", publishing.again());
        return Ok(json!({ "ok": true, "published": false, "note": note }));
    }
    let mut result = publishing.told(context, runtime, outcome)?;
    let root = Path::new(&context.root);
    note_published(root, bridge, runtime, place_file(pid), began, &mut result);
    Ok(result)
}

/// How far the last publish of `runtime` is, while it has not ended.
pub(crate) fn progress(runtime: &str) -> Option<String> {
    if let Some(began) = UNDER_WAY.lock_recover().get(runtime) {
        return Some(format!("under way for {} s", began.elapsed().as_secs()));
    }
    let pid = ASKED.lock_recover().get(runtime)?.pid;
    let question = plugins::question_of_qt(pid).ok()??;
    Some(format!(
        "waits for an answer (`rbx publish --answer`): {}",
        question.text
    ))
}

fn studio_failure(error: anyhow::Error) -> anyhow::Error {
    if let Some(application) = error.downcast_ref::<BridgeApplicationError>() {
        if application.message.contains("Unknown method: publishPlace") {
            return anyhow::anyhow!(
                "The selected Studio is running an older Renium plugin; update the plugin and reopen that Studio before publishing"
            );
        }
        return error;
    }
    error.context("Studio publish response was not confirmed. Check the place's Version History before trying again; the request is not automatically repeated")
}

fn open_cloud(args: &PublishArgs, project: Option<&Path>) -> Result<Value> {
    cloud::keys::select(args.key.clone());
    let loaded = if args.file.is_none() || args.universe.is_none() || args.place_id.is_none() {
        config::try_load_project(project, None)?
    } else {
        None
    };
    if args.file.is_none() && loaded.is_none() {
        bail!("No Renium project found to build; select a place project or pass --file PLACE.rbxl");
    }
    let identity = cloud::command::discover_identity(
        loaded
            .as_ref()
            .map(|loaded| loaded.path.as_path())
            .or(project),
        args.universe,
        args.place_id,
    )?;
    let game_id = identity.game_id.context(
        "Publishing requires a universe ID; configure the experience or pass --universe ID",
    )?;
    let place_id = identity
        .place_id
        .context("Publishing requires a place ID; select --place ALIAS or pass --place-id ID")?;
    if !args.dry_run {
        cloud::CloudAuth::from_env(
            false,
            args.key_env.as_deref().unwrap_or(cloud::DEFAULT_KEY_ENV),
            None,
            "publish",
        )
        .map_err(cloud::command::cloud_error)?;
    }
    let root = loaded
        .as_ref()
        .map(|loaded| loaded.root.clone())
        .or_else(|| {
            project.map(|path| {
                if path.is_dir() {
                    path.to_path_buf()
                } else {
                    path.parent().unwrap_or(Path::new(".")).to_path_buf()
                }
            })
        })
        .unwrap_or(std::env::current_dir()?);
    super::version_control::ensure_renium_local_state_ignored(&root)?;
    let directory = create_unique_directory(&root.join(".renium"), "publish-")?;
    let result = (|| {
        let (file, source, warning) = if let Some(file) = &args.file {
            let format = RbxPlaceFormat::from_path(file)?;
            validate_size(fs::metadata(file)?.len())?;
            let snapshot = directory.join(format!("place.{}", format.label()));
            fs::copy(file, &snapshot)
                .with_context(|| format!("Could not snapshot {}", file.display()))?;
            (snapshot, absolutize_for_daemon(file), None)
        } else {
            let loaded = loaded.as_ref().expect("project checked above");
            let output = directory.join("place.rbxl");
            let warning = workflows::build_once(
                loaded,
                &workflows::BuildArgs::of(loaded, &output),
                &output,
                false,
                None,
            )?;
            (output, loaded.path.clone(), warning)
        };
        let bytes = if args.dry_run {
            validate_file(&file)?
        } else {
            // The transport reads and validates once, then sends that same buffer.
            fs::metadata(&file)?.len()
        };
        let mut result = json!({
            "ok": true, "published": false, "dryRun": args.dry_run,
            "source": "open-cloud", "input": source, "gameId": game_id,
            "placeId": place_id, "bytes": bytes,
            "url": format!("https://www.roblox.com/games/{place_id}"),
        });
        if let Some(warning) = warning {
            result["warning"] = json!(warning);
        }
        result["versionType"] = json!(if args.saved { "Saved" } else { "Published" });
        if !args.dry_run {
            let key_env = args.key_env.as_deref().unwrap_or(cloud::DEFAULT_KEY_ENV);
            let response = upload(
                identity,
                key_env,
                place_id,
                cloud_request_with_type(&file, !args.saved),
            )?;
            let version = published_version(&response)?;
            result["versionNumber"] = json!(version);
            result["published"] = json!(!args.saved);
        }
        if !args.dry_run && !args.saved {
            let key_env = args.key_env.as_deref().unwrap_or(cloud::DEFAULT_KEY_ENV);
            let version = result["versionNumber"].as_u64().unwrap_or_default();
            cloud::report_live(
                &mut result,
                identity,
                key_env,
                place_id,
                version,
                args.wait_live,
            );
        }
        Ok(result)
    })();
    let cleanup = fs::remove_dir_all(&directory);
    if let Err(error) = cleanup {
        crate::log_global(
            2,
            format_args!(
                "Could not remove publish staging {}: {error}",
                directory.display()
            ),
        );
    }
    result
}

fn cloud_request_with_type(file: &Path, published: bool) -> Value {
    json!({
        "method": "POST", "path": "/universes/v1/{universe}/places/{place}/versions",
        "query": { "versionType": if published { "Published" } else { "Saved" } }, "rawFile": file,
        "timeoutSeconds": PUBLISH_SECONDS,
    })
}

fn published_version(response: &Value) -> Result<u64> {
    response.pointer("/body/versionNumber").and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .filter(|version| *version > 0)
        .context("Roblox did not return a published version number. Check Version History before retrying")
}

fn upload(
    identity: cloud::CloudIdentity,
    key_env: &str,
    place_id: i64,
    request: Value,
) -> Result<Value> {
    cloud::execute_one(identity, key_env, None, false, request).map_err(|failure| {
        let local_rejection = failure.0.c == "bad_req";
        let detail = failure.0.d.clone().unwrap_or_default();
        let error = cloud::command::cloud_error(failure);
        match detail["status"].as_u64() {
            Some(409) => {}
            // Refused, so nothing was published.
            Some(400..500) => return error,
            _ if local_rejection => return error,
            _ => return error.context("Publish was not confirmed. Check Version History before retrying; the upload is not automatically repeated"),
        }
        let report = busy_upload_report(
            cloud::team_create_members(identity, key_env, place_id).as_ref(),
            cloud::place_history_page(identity, key_env, place_id).as_ref(),
        );
        busy_upload_error(&error.to_string(), &detail["body"], report)
    })
}

// Roblox answers 409 "Server is busy" while the destination is open in a Team
// Create session; who is in it and which saves are unpublished says what blocks it.
fn busy_upload_report(members: Option<&Value>, history: Option<&Value>) -> Option<Value> {
    if members.is_none() && history.is_none() {
        return None;
    }
    let members = members.map(team_members);
    let newer_saves = history.map(|history| {
        cloud::place_versions(history)
            .into_iter()
            .take_while(|(_, published)| !published)
            .take(10)
            .map(|(version, _)| json!({ "version": version, "published": false }))
            .collect::<Vec<_>>()
    });
    let names = members
        .iter()
        .flatten()
        .filter_map(|member| member["name"].as_str())
        .collect::<Vec<_>>();
    let (code, hint) = if members.as_ref().is_some_and(|members| !members.is_empty()) {
        let who = match names.as_slice() {
            [] => "Someone has".to_string(),
            [one] => format!("{one} has"),
            [rest @ .., last] => format!("{} and {last} have", rest.join(", ")),
        };
        (
            "team_create_active",
            format!(
                "{who} this place open in Team Create, and Roblox refuses uploads while that session is open. Ask them to close it or publish from that Studio, then publish again"
            ),
        )
    } else if let Some(version) = newer_saves.iter().flatten().next() {
        (
            "unpublished_newer_save",
            format!(
                "Version {} was saved after the last published version and is not published, which happens while a Team Create session edits this place. Publish from that session or close it, then publish again",
                version["version"]
            ),
        )
    } else {
        let hint = match (&members, &newer_saves) {
            (Some(_), Some(_)) => {
                "Nothing was published. Nobody has the place open in Team Create, so Roblox itself is still busy with it, as it can be for some minutes after another upload. Publish again in 2 minutes"
            }
            _ => {
                "Nothing was published. Either a Team Create session has the place open, which has to be closed first, or Roblox is still busy with another upload; then publish again in 2 minutes"
            }
        };
        ("place_busy", hint.to_string())
    };
    let mut report = json!({ "code": code, "hint": hint });
    if let Some(members) = members {
        report["members"] = json!(members);
    }
    if let Some(newer_saves) = newer_saves {
        report["newerSaves"] = json!(newer_saves);
    }
    Some(report)
}

fn team_members(body: &Value) -> Vec<Value> {
    body.get("data")
        .unwrap_or(body)
        .as_array()
        .into_iter()
        .flatten()
        .map(|member| {
            let mut entry = json!({});
            if let Some(id) = member["id"].as_i64().or_else(|| member["userId"].as_i64()) {
                entry["id"] = json!(id);
            }
            if let Some(name) = ["name", "username", "displayName"]
                .iter()
                .find_map(|key| member[key].as_str())
            {
                entry["name"] = json!(name);
            }
            entry
        })
        .collect()
}

fn busy_upload_error(original: &str, body: &Value, report: Option<Value>) -> anyhow::Error {
    let Some(report) = report else {
        return anyhow::anyhow!(
            "{original}\nA Team Create session open on the destination place causes this; close it, then publish again"
        );
    };
    let message = body
        .as_str()
        .or_else(|| body["message"].as_str())
        .or_else(|| body.pointer("/errors/0/message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .unwrap_or("the place is busy");
    anyhow::anyhow!("Roblox refused the upload with HTTP 409 ({message}): {report}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use crate::tests::web::Web;

    #[test]
    fn a_busy_place_is_blamed_on_team_create_only_where_somebody_is_in_it() {
        let nobody = json!({ "data": [] });
        let ann = json!({ "data": [{ "id": 7, "name": "Ann" }] });
        let hint = |members: Option<&Value>, history: Option<&Value>| {
            let report = busy_upload_report(members, history).unwrap();
            report["hint"].as_str().unwrap().to_string()
        };
        assert!(hint(Some(&nobody), Some(&nobody)).contains("Nobody has the place open"));
        assert!(hint(Some(&nobody), None).contains("Either a Team Create session"));
        assert!(hint(Some(&ann), Some(&nobody)).starts_with("Ann has this place open"));
        assert!(busy_upload_report(None, None).is_none());
    }

    fn write_place(path: &Path, classes: &[&str]) {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let service = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        for class in classes {
            dom.insert(service, InstanceBuilder::new(*class));
        }
        let file = fs::File::create(path).unwrap();
        if path.extension().is_some_and(|ext| ext == "rbxlx") {
            rbx_xml::to_writer_default(file, &dom, &[service]).unwrap();
        } else {
            rbx_binary::to_writer(file, &dom, &[service]).unwrap();
        }
    }

    fn args(arguments: &[&str]) -> PublishArgs {
        let command = crate::cli::Cli::try_parse_from(arguments).unwrap().command;
        let crate::cli::Commands::Publish(args) = command else {
            panic!("publish not parsed")
        };
        args
    }

    #[test]
    fn studio_preflight_blocks_play_and_unsettled_live_sync_unless_allowed() {
        let stopped = json!({"playState": "stopped", "clients": [{"role": "edit"}]});
        assert!(ensure_play_stopped(&stopped, false, false).is_ok());
        for status in [
            json!({"playState": "running"}),
            json!({"playState": "starting"}),
            json!({"playState": "unknown", "clients": [{"role": "edit"}, {"role": "play-server"}]}),
        ] {
            let studio = ensure_play_stopped(&status, false, false)
                .unwrap_err()
                .to_string();
            assert!(
                studio.contains("stop Play first (rbx play -x)")
                    && !studio.contains("--allow-play"),
                "{studio}"
            );
            let publish_as = ensure_play_stopped(&status, false, true)
                .unwrap_err()
                .to_string();
            assert!(
                publish_as.ends_with("stop Play first (rbx play -x) or pass --allow-play"),
                "{publish_as}"
            );
            assert!(ensure_play_stopped(&status, true, true).is_ok());
        }
        assert_eq!(
            live_sync_preflight(&json!({"running": false}), false).unwrap(),
            json!({"running": false})
        );
        assert_eq!(
            live_sync_preflight(
                &json!({"running": true, "settled": true, "pendingCount": 0}),
                false
            )
            .unwrap(),
            json!({"pending": 0, "settled": true})
        );
        let pending = json!({
            "running": true, "settled": false, "pendingCount": 2,
            "pendingPaths": ["src/A.luau", "src/B.luau"],
        });
        let error = live_sync_preflight(&pending, false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("2 file changes not yet in Studio: src/A.luau, src/B.luau")
                && error.contains("--allow-pending"),
            "{error}"
        );
        let allowed = live_sync_preflight(&pending, true).unwrap();
        assert_eq!(allowed["pending"], 2);
        assert_eq!(allowed["settled"], false);
        assert!(
            live_sync_preflight(
                &json!({"running": true, "resolutionRequired": true, "error": "Size differs"}),
                false
            )
            .unwrap_err()
            .to_string()
            .contains("conflict needs resolution (Size differs)")
        );
        assert_eq!(studio_place_version(&json!({"placeVersion": 0})), None);
        assert_eq!(
            studio_place_version(&json!({"placeVersion": 2848})),
            Some(2848)
        );
    }

    #[test]
    fn publish_upload_shape_and_completion_are_explicit() {
        for extension in ["rbxl", "rbxlx"] {
            let file = PathBuf::from(format!("place.{extension}"));
            let request = cloud_request_with_type(&file, true);
            assert_eq!(request["method"], "POST");
            assert_eq!(request["query"]["versionType"], "Published");
            assert_eq!(
                cloud_request_with_type(&file, false)["query"]["versionType"],
                "Saved"
            );
            assert_eq!(request["rawFile"], json!(file));
            // Transport chooses the MIME type from the validated bytes.
            assert!(request["contentType"].is_null());
        }
        assert_eq!(
            published_version(&json!({"body":{"versionNumber":12}})).unwrap(),
            12
        );
        assert_eq!(
            published_version(&json!({"body":{"versionNumber":"13"}})).unwrap(),
            13
        );
        for response in [
            json!({}),
            json!({"body":{"versionNumber":0}}),
            json!({"body":{"versionNumber":-1}}),
        ] {
            assert!(published_version(&response).is_err());
        }
        use crate::cloud::place_file::MAX_PLACE_BYTES;
        assert!(validate_size(0).is_err());
        assert!(validate_size(MAX_PLACE_BYTES + 1).is_err());
        assert!(validate_size(MAX_PLACE_BYTES).is_ok());
        let rejected = studio_failure(
            BridgeApplicationError {
                method: "publishPlace".into(),
                message: "This Studio place is unpublished".into(),
            }
            .into(),
        );
        let said = rejected.to_string();
        assert!(said.contains("This Studio place is unpublished"), "{said}");
        assert!(!said.contains("Version History"));
        let old = studio_failure(
            BridgeApplicationError {
                method: "publishPlace".into(),
                message: "Unknown method: publishPlace".into(),
            }
            .into(),
        );
        assert!(old.to_string().contains("reopen"));
        assert!(
            studio_failure(anyhow::anyhow!("connection closed"))
                .to_string()
                .contains("Version History")
        );
    }

    #[test]
    fn publish_defaults_to_studio_and_requires_explicit_cloud_options() {
        assert!(!args(&["rbx", "publish"]).open_cloud);
        assert!(crate::cli::Cli::try_parse_from(["rbx", "publish", "--saved"]).is_err());
        assert!(
            crate::cli::Cli::try_parse_from([
                "rbx",
                "publish",
                "--open-cloud",
                "--file",
                "place.rbxl",
                "--saved"
            ])
            .is_ok()
        );
        assert!(args(&["rbx", "publish", "--allow-pending"]).allow_pending);
        assert!(
            args(&[
                "rbx",
                "publish",
                "--as",
                "5",
                "--allow-play",
                "--allow-pending"
            ])
            .allow_play
        );
        assert!(crate::cli::Cli::try_parse_from(["rbx", "publish", "--allow-play"]).is_err());
        assert!(
            validate_args(&args(&[
                "rbx",
                "publish",
                "--open-cloud",
                "--allow-pending"
            ]))
            .is_err()
        );
        assert_eq!(
            cloud_request_with_type(Path::new("a.rbxl"), false)["query"]["versionType"],
            "Saved"
        );
        for (target, expected) in [("5", PublishAs::Place(5)), ("new", PublishAs::New)] {
            let args = args(&["rbx", "publish", "--as", target]);
            assert_eq!(args.publish_as, Some(expected));
        }
        for target in ["0", "Lobby"] {
            assert!(crate::cli::Cli::try_parse_from(["rbx", "publish", "--as", target]).is_err());
        }
        assert!(validate_args(&args(&["rbx", "publish", "--as", "new", "--open-cloud"])).is_err());
        assert!(args(&["rbx", "publish", "--dry-run"]).dry_run);
        assert_eq!(args(&["rbx", "publish", "--answer"]).answer, Some(None));
        let given = args(&["rbx", "publish", "--answer", "Cancel"]).answer;
        assert_eq!(given, Some(Some("Cancel".to_owned())));
        let other = ["rbx", "publish", "--answer", "Cancel", "--as", "5"];
        assert!(crate::cli::Cli::try_parse_from(other).is_err());
        assert!(args(&["rbx", "publish", "--open-cloud"]).open_cloud);
        for options in [
            vec!["--file", "place.rbxl"],
            vec!["--universe", "123"],
            vec!["--key-env", "KEY"],
            vec!["--place-id", "456"],
        ] {
            let mut input = vec!["rbx", "publish"];
            input.extend(options);
            assert!(crate::cli::Cli::try_parse_from(input).is_err());
        }
        assert!(
            crate::cli::Cli::try_parse_from(["rbx", "publish", "--open-cloud", "--place-id", "0"])
                .is_err()
        );
    }

    #[test]
    fn studio_publish_log_lines_report_success_failure_and_version() {
        let since = humantime_parse("2026-09-22T13:15:00.000Z").unwrap();
        assert_eq!(
            studio_publish_event(
                "2026-09-22T13:15:11.403Z,486.403290,a8fc,6,Debug [FLog::PublishSessionStateController] Go to PublishSuccessful",
                since
            ),
            Some(StudioPublishEvent::Succeeded { version: None })
        );
        assert_eq!(
            studio_publish_event(
                "2026-09-22T13:15:11.414Z,486.414337,0b4c,6,Info [FLog::CreatorOutput] \u{2192} Add publish notes to v2745",
                since
            ),
            Some(StudioPublishEvent::Succeeded {
                version: Some(2745)
            })
        );
        assert_eq!(
            studio_publish_event(
                "2026-09-22T13:14:59.000Z,480.0,a8fc,6,Debug [FLog::PublishSessionStateController] Go to PublishSuccessful",
                since
            ),
            None
        );
        assert!(matches!(
            studio_publish_event(
                "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Debug [FLog::PublishSessionStateController] Go to PublishFailed",
                since
            ),
            Some(StudioPublishEvent::Failed(_))
        ));
        assert_eq!(
            studio_publish_event(
                "2026-09-22T13:15:12.000Z,487.0,a8fc,6,Info [FLog::CreatorOutput] Saved to Roblox.",
                since
            ),
            Some(StudioPublishEvent::Succeeded { version: None })
        );
        for failure_line in [
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Debug [FLog::PublishSessionStateController] Go to PublishFailure",
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Warning [FLog::PublishSessionStateController] Errored 'upload failed'. Go to PublishFailure",
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Warning [FLog::StudioPublishService] publishAs: asset-permission grant failed after 120ms; aborting publish",
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Warning [FLog::StudioPublishService] publishAs: cancelled during asset-permission grant after 120ms",
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Warning [FLog::PublishEligibility] User cannot publish to this experience 123",
            "2026-09-22T13:16:00.000Z,500.0,a8fc,6,Warning [FLog::PublishSessionTaskRegister] CanPublishValidation rejected (publishType=1)",
        ] {
            assert!(
                matches!(
                    studio_publish_event(failure_line, since),
                    Some(StudioPublishEvent::Failed(_))
                ),
                "expected failure for {failure_line}"
            );
        }
        assert!(save_place_api_refused(
            "Studio publish failed: Game:SavePlace can only be called from a server script. Save Place API must be enabled for this place"
        ));
        for refused in ["Save Place API is off", "SavePlace is off"] {
            assert!(save_place_api_refused(refused), "{refused}");
        }
        assert!(!save_place_api_refused("connection closed"));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn a_publish_ends_with_what_the_log_of_its_studio_tells() {
        let root = crate::tests::support::temp_dir("publish-outcome");
        let log = root.join("studio.log");
        let line = |text: &str| format!("2026-09-22T13:15:11.403Z,1,a8fc,6,Info {text}\n");
        let outcome_of = |pid: u32, text: String, asked: bool| {
            fs::write(&log, text).unwrap();
            let since = humantime_parse("2026-09-22T13:15:00.000Z").unwrap();
            let mut publishing = Publishing {
                pid,
                log: log.clone(),
                since,
                before: None,
                asked: asked.then_some(since),
                result: json!({ "gameId": 1, "placeId": 2 }),
            };
            publishing.outcome(Duration::ZERO, Duration::ZERO)
        };
        let outcome = |pid, text| outcome_of(pid, text, false);
        let own = std::process::id();
        let version = line("[FLog::CreatorOutput] Add publish notes to v7");
        assert!(matches!(
            outcome(own, version),
            Ok(Outcome::Published(Some(7)))
        ));
        let failed = line("[FLog::PublishSessionStateController] Go to PublishFailed");
        assert!(matches!(outcome(own, failed), Ok(Outcome::Failed(_))));
        let elsewhere = line(
            "[FLog::CreatorOutput] Published \"a.rbxl\" to Roblox, but you are still editing \"a.rbxl\".",
        );
        assert!(matches!(
            outcome(own, elsewhere),
            Ok(Outcome::Published(None))
        ));
        assert!(matches!(outcome(own, String::new()), Ok(Outcome::Silent)));
        // Its question is gone: the log tells whether the answer published.
        let goes_on = line("[FLog::PublishSessionStateController] Go to PublishInProgress");
        assert!(matches!(
            outcome_of(own, goes_on, true),
            Ok(Outcome::Silent)
        ));
        assert!(matches!(
            outcome_of(own, String::new(), true),
            Ok(Outcome::Closed)
        ));
        let mut ended = crate::tests::support::sleeper();
        ended.kill().unwrap();
        ended.wait().unwrap();
        let closed = outcome(ended.id(), String::new()).err().unwrap();
        assert!(
            closed.to_string().starts_with("Studio closed"),
            "{closed:#}"
        );
        let refused = "[FLog::AssetPrivacyPermissionsManager] Failed to grant universe [1] permission to asset [72]: CannotManageAsset";
        let log = line(refused) + &line("[FLog::CreatorOutput] Place published.");
        let since = |stamp| humantime_parse(stamp).unwrap();
        let told = refused_grants(log.as_bytes(), since("2026-09-22T13:15:00.000Z"));
        assert_eq!(told, BTreeSet::from(["72 (CannotManageAsset)".to_owned()]));
        assert!(refused_grants(log.as_bytes(), since("2026-09-22T13:16:00.000Z")).is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_publish_that_did_not_go_through_says_why_and_how_to_go_on() {
        let root = crate::tests::support::temp_dir("publish-unfinished");
        let context = context_at(&root, 20);
        let log = root.join("studio.log");
        fs::write(&log, "").unwrap();
        let publishing = |method: &str| Publishing {
            pid: std::process::id(),
            log: log.clone(),
            since: humantime_parse("2026-09-22T13:15:00.000Z").unwrap(),
            before: None,
            asked: None,
            result: json!({ "published": true, "method": method, "gameId": 10, "placeId": 21 }),
        };
        let refused = |method, outcome| {
            let told = publishing(method).told(&context, "asks", outcome);
            told.unwrap_err().to_string()
        };
        let closed = refused(PUBLISH_AS, Outcome::Closed);
        assert!(closed.contains("closed without an answer"), "{closed}");
        assert!(closed.ends_with("`rbx publish --as 21` starts it again"));
        let closed = refused("studioPublishCommand", Outcome::Closed);
        assert!(closed.ends_with("`rbx publish` starts it again"));
        let failed = refused(PUBLISH_AS, Outcome::Failed("no right".into()));
        assert!(failed.ends_with("did not complete: no right"), "{failed}");
        let silent = refused(PUBLISH_AS, Outcome::Silent);
        assert!(silent.contains("log reported no result"), "{silent}");

        let question = OpenQuestion {
            text: "Grant the assets?".into(),
            answers: vec!["Grant".into(), "Cancel".into()],
            is_drawn: false,
        };
        let asks = publishing(PUBLISH_AS).told(&context, "asks", Outcome::Asks(question));
        let asks = asks.unwrap();
        assert_eq!(
            (&asks["ok"], &asks["published"], &asks["answers"]),
            (&json!(false), &json!(false), &json!(["Grant", "Cancel"]))
        );
        assert!(
            asks["error"]
                .as_str()
                .unwrap()
                .ends_with("Grant the assets?")
        );
        assert!(
            asks["next"]
                .as_str()
                .unwrap()
                .contains("--answer \"Grant\"")
        );

        // The user answered in Studio, and its log tells that it went through.
        let went = "2026-09-22T13:15:11.403Z,1,a8fc,6,Info [FLog::CreatorOutput] Add publish notes to v7\n";
        fs::write(&log, went).unwrap();
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let told = answered(&context, &bridge, "asks", "").unwrap();
        assert_eq!(told["versionNumber"], 7);
        assert!(progress("asks").is_none());
        let none = answered(&context, &bridge, "asks", "").unwrap_err();
        assert!(none.to_string().contains("waits for an answer"), "{none}");
        let straight = publishing(PUBLISH_AS).followed(&context, "asks").unwrap();
        assert_eq!(straight["versionNumber"], 7);
        let running = under_way("asks", 0, || progress("asks"));
        assert_eq!(running.as_deref(), Some("under way for 0 s"));
    }

    fn context_at(root: &Path, place: i64) -> BoundContext {
        let root = root.to_string_lossy().into_owned();
        BoundContext {
            id: 1,
            initialized: true,
            project: String::new(),
            experience: root.clone(),
            root,
            source: String::new(),
            resource_lease: None,
            place_id: Some(place),
            game_id: Some(10),
            selector: String::new(),
            runtime_id: Some("edit".into()),
            plugin_build: None,
            fingerprint: String::new(),
        }
    }

    /// What was published is known afterwards by the window it was open in, or
    /// by the file it was opened from.
    #[test]
    fn a_publish_through_studio_is_remembered_once_it_went_through() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, respond};
        use tungstenite::{WebSocket, protocol::Role};
        let root = crate::tests::support::temp_dir("publish-open");
        let context = context_at(&root, 20);
        let publish = |answer: Value, asked: Value| {
            let bridge = fixture();
            let peer = connect(&bridge, 0, edit_info("edit", 20));
            respond(WebSocket::from_raw_socket(peer, Role::Client, None), answer);
            let told = studio_result(&context, &asked, &bridge);
            assert!(UNDER_WAY.lock_recover().get("edit").is_none());
            (told, bridge.published_at("edit").is_some())
        };
        let went = json!({ "ok": true, "published": true, "versionNumber": 9 });
        let (told, known) = publish(went, json!({}));
        assert_eq!((&told.unwrap()["versionNumber"], known), (&json!(9), true));
        let tried = json!({ "ok": true, "published": false, "dryRun": true });
        let (told, known) = publish(tried, json!({ "dryRun": true }));
        assert_eq!((&told.unwrap()["published"], known), (&json!(false), false));
        for (error, asked) in [
            ("Nobody may publish here", json!({})),
            ("Save Place API is refused", json!({ "dryRun": true })),
        ] {
            let (told, known) = publish(json!({ "ok": false, "error": error }), asked);
            assert!(told.unwrap_err().to_string().contains(error));
            assert!(!known);
        }

        let bridge = fixture();
        let note = |file: &str| {
            let mut result = json!({
                "published": true, "method": PUBLISH_AS, "gameId": 10, "placeId": 21,
            });
            let file = Some(file.to_string());
            note_published(&root, &bridge, "edit", file, SystemTime::now(), &mut result);
            result["note"].as_str().map(str::to_string)
        };
        assert!(note("Shop.rbxl").unwrap().starts_with("From now on"));
        assert_eq!(note("Shop.rbxl"), None);
        assert_eq!(published_files(&root)["Shop.rbxl"], (10, 21));
        let ignored = fs::read_to_string(root.join(".renium/.gitignore")).unwrap();
        assert!(
            !ignored.is_empty(),
            "Git would take what this computer notes"
        );
        assert!(bridge.published_at("edit").is_none());
    }

    #[test]
    fn a_publish_the_log_gives_no_version_takes_the_one_roblox_lists_since() {
        if !crate::tests::support::runs_for_a_new_user(
            "project::publish::tests::a_publish_the_log_gives_no_version_takes_the_one_roblox_lists_since",
        ) {
            return;
        }
        // SAFETY: the test has this process to itself, and no other thread runs yet.
        unsafe { std::env::set_var(cloud::DEFAULT_KEY_ENV, "the-key") };
        let _web = Web::saying(|_| {
            let version =
                |version: u64, published| json!({ "version": version, "isPublished": published });
            let all = [version(9, false), version(8, true), version(7, true)];
            Some(json!({ "placeVersions": all }).into())
        });
        let context = |place: i64| context_at(Path::new(""), place);
        let log = crate::tests::support::temp_dir("publish-version").join("studio.log");
        fs::write(&log, "").unwrap();
        let version = |place: i64, before: Option<Option<u64>>| {
            let publishing = Publishing {
                pid: 0,
                log: log.clone(),
                since: SystemTime::now(),
                before,
                asked: None,
                result: json!({ "placeId": place }),
            };
            let told = publishing.told(&context(place), "edit", Outcome::Published(None));
            told.unwrap()["versionNumber"].clone()
        };
        assert_eq!(version(20, Some(Some(7))), 8);
        assert_eq!(version(20, Some(None)), 8);
        // Nothing newer came, nobody knows what was there, or it is a file.
        assert_eq!(version(20, Some(Some(8))), Value::Null);
        assert_eq!(version(20, None), Value::Null);
        assert_eq!(version(0, Some(None)), Value::Null);
    }

    #[test]
    fn a_publish_through_studio_names_the_place_it_goes_to() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, parameters| match operation {
            op::STUDIO_STATUS => json!({ "playRunning": false }),
            op::LIVE_STATUS => json!({ "daemon": { "running": false } }),
            op::PLACE_PUBLISH => json!({ "asked": parameters }),
            op::PLACE_SNAPSHOT => {
                json!({ "services": ["Workspace"], "place": "", "asked": parameters })
            }
            other => panic!("nothing asks for {other}"),
        }));
        for (typed, target, place, universe) in [
            (
                &["--as", "20", "--universe", "10"][..],
                PublishAs::Place(20),
                json!(20),
                json!(10),
            ),
            (
                &["--as", "new", "--dry-run"],
                PublishAs::New,
                Value::Null,
                Value::Null,
            ),
        ] {
            let args = args(&[&["rbx", "publish"], typed].concat());
            let told = publish_as_from_studio(&args, None, target).unwrap();
            let asked = &told["asked"];
            assert_eq!(
                [&asked["targetPlaceId"], &asked["targetUniverseId"]],
                [&place, &universe]
            );
            assert_eq!(asked["newExperience"], json!(place.is_null()));
            assert_eq!(asked["dryRun"], json!(place.is_null()));
            assert_eq!(told["liveSync"], json!({ "running": false }));
        }
        let services = BTreeSet::from(["Workspace".to_string()]);
        let copied = copy_open_place(Path::new("a.rbxl"), None, Some(services.clone()));
        assert_eq!(copied.unwrap(), (Some(services), None));
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_place_file_keeps_the_place_it_was_published_to() {
        let root = crate::tests::support::temp_dir("published-files");
        assert!(published_files(&root).is_empty());
        let remember =
            |file: &str, target| remember_published_file(&root, file.to_string(), target).unwrap();
        assert!(remember("Game.rbxl", (10, 20)));
        assert!(!remember("Game.rbxl", (10, 20)));
        assert!(remember("Test.rbxl", (11, 21)));
        assert!(remember("Game.rbxl", (10, 22)));
        let files = published_files(&root);
        assert_eq!(files["Game.rbxl"], (10, 22));
        assert_eq!(files["Test.rbxl"], (11, 21));
    }

    /// What `rbx publish --open-cloud` of a file with `more` says for a new
    /// user whose key may publish to place 20 of universe 10.
    fn published_file(more: &[&str]) -> Result<Value> {
        let file = crate::tests::support::temp_dir("publish-file").join("Game.rbxl");
        write_place(&file, &["Part"]);
        let file = file.to_str().unwrap();
        let typed = [
            &["rbx", "publish", "--open-cloud", "--file", file][..],
            &["--universe", "10", "--place-id", "20", "--wait-live", "0"],
            &["--key-env", crate::tests::support::KEY_ENV],
            more,
        ]
        .concat();
        open_cloud(&args(&typed), None)
    }

    const UPLOAD: &str = "POST apis.roblox.com/universes/v1/10/places/20/versions?versionType=";

    #[test]
    fn an_upload_through_open_cloud_names_its_version_and_whether_players_get_it() {
        if !crate::tests::support::runs_for_a_new_user(
            "project::publish::tests::an_upload_through_open_cloud_names_its_version_and_whether_players_get_it",
        ) {
            return;
        }
        let status = std::sync::Arc::new(Mutex::new(json!([])));
        let listed = status.clone();
        let web = Web::saying(move |asked| {
            let page = asked
                .line()
                .contains("GET apis.roblox.com/place-version-history-api/v1/20/history");
            Some(match page {
                true => json!({ "placeVersions": *listed.lock().unwrap() }).into(),
                false => json!({ "versionNumber": 7 }).into(),
            })
        });
        let publish = |statuses: Value| {
            *status.lock().unwrap() = statuses;
            published_file(&[]).unwrap()
        };
        let live = publish(json!([{ "version": 7, "publishStatus": 1 }]));
        assert_eq!(live["versionNumber"], 7);
        assert_eq!(
            (&live["published"], &live["live"]),
            (&json!(true), &json!(true))
        );
        let sent = web.asked();
        assert_eq!(sent[0].line(), format!("{UPLOAD}Published"));
        assert_eq!(sent[0].header("x-api-key"), Some("the-key"));
        assert_eq!(
            sent[0].header("content-type"),
            Some("application/octet-stream")
        );
        assert!(rbx_binary::from_reader(&sent[0].body[..]).is_ok());

        let replaced = publish(json!([{ "version": 7, "publishStatus": 2 }]));
        assert_eq!(replaced["live"], false);
        assert!(replaced["hint"].as_str().unwrap().contains("later publish"));
        let stored = publish(json!([{ "version": 7, "publishStatus": 0 }]));
        assert_eq!(stored["live"], false);
        assert!(stored["hint"].as_str().unwrap().contains("as a save"));
        let unlisted = publish(json!([]));
        assert_eq!(
            (&unlisted["published"], &unlisted["live"]),
            (&json!(true), &Value::Null)
        );

        web.asked();
        let saved = published_file(&["--saved"]).unwrap();
        assert_eq!(
            (&saved["published"], &saved["versionNumber"]),
            (&json!(false), &json!(7))
        );
        assert_eq!(web.lines(), [format!("{UPLOAD}Saved")]);
        assert_eq!(saved["versionType"], "Saved");
        assert!(saved["live"].is_null(), "no player gets a save: {saved}");
    }

    /// Studio gives no snapshot of its own here: the answer of the background
    /// process is the base it was given, or a place without one.
    #[test]
    fn a_publish_as_another_place_stands_on_the_version_before_it() {
        if !crate::tests::support::runs_for_a_new_user(
            "project::publish::tests::a_publish_as_another_place_stands_on_the_version_before_it",
        ) {
            return;
        }
        let folder = crate::tests::support::temp_dir("publish-as");
        let before = folder.join("before.rbxl");
        write_place(&before, &["Part", "Model"]);
        let before = fs::read(before).unwrap();
        crate::daemon::TEST_DAEMON.set(Some(|operation, parameters| match operation {
            op::STUDIO_STATUS => json!({ "playRunning": false, "placeVersion": 3 }),
            op::LIVE_STATUS => json!({ "daemon": { "running": false } }),
            op::PLACE_SNAPSHOT => {
                let output = Path::new(parameters["output"].as_str().unwrap());
                match parameters["base"].as_str() {
                    Some(base) => drop(fs::copy(base, output).unwrap()),
                    None => write_place(output, &["Folder"]),
                }
                json!({ "ok": true, "base": parameters["base"], "instances": 3, "placeId": 5 })
            }
            other => panic!("nothing asks for {other}"),
        }));
        let known = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (has_history, place) = (known.clone(), before.clone());
        let web = Web::saying(move |asked| {
            let line = asked.line();
            if line.contains("/v1/20/history") {
                let versions = json!([{ "version": 7 }, { "version": 6 }]);
                let known = has_history.load(std::sync::atomic::Ordering::Relaxed);
                return known.then(|| json!({ "placeVersions": versions }).into());
            }
            Some(match line.as_str() {
                version if version.contains("/assetId/20/version/7") => {
                    json!({ "location": "https://files.rbxcdn.com/place" }).into()
                }
                "GET files.rbxcdn.com/place" => place.as_slice().into(),
                _ => json!({ "versionNumber": 8 }).into(),
            })
        });
        let publish = |more: &[&str]| {
            let typed = [
                &["rbx", "publish", "--open-cloud", "--as", "20"][..],
                &["--universe", "10", "--wait-live", "0"],
                &["--key-env", crate::tests::support::KEY_ENV],
                more,
            ]
            .concat();
            publish_as_open_cloud(&args(&typed), None, 20).unwrap()
        };
        let uploads = || {
            let asked = web.asked().into_iter();
            let uploads = asked.filter(|asked| asked.line().starts_with(UPLOAD));
            uploads.map(|upload| upload.body).collect::<Vec<_>>()
        };
        let kept = folder.join("kept.rbxl");
        // SAFETY: this process runs this test alone, and nothing else of it
        // reads its environment now.
        unsafe { std::env::set_var("RENIUM_PUBLISH_SNAPSHOT", &kept) };

        let tried = publish(&["--dry-run"]);
        assert_eq!(
            [&tried["published"], &tried["previousVersion"]],
            [&json!(false), &json!(7)]
        );
        assert!(uploads().is_empty());
        let typed = ["rbx", "publish", "--open-cloud", "--as", "20", "--universe"];
        let typed = [
            &typed[..],
            &["10", "--dry-run", "--key-env", "NOBODY_SET_THIS"],
        ]
        .concat();
        let without_key = publish_as_open_cloud(&args(&typed), None, 20).unwrap();
        assert_eq!(without_key["dryRun"], true);

        let done = publish(&[]);
        assert_eq!(
            [&done["published"], &done["versionNumber"]],
            [&json!(true), &json!(8)]
        );
        assert!(done["base"].is_string(), "{done}");
        assert_eq!(uploads(), std::slice::from_ref(&before));
        assert_eq!(fs::read(&kept).unwrap(), before);
        let base = Path::new(done["base"].as_str().unwrap());
        assert!(!base.exists(), "the version before it is left behind");

        known.store(false, std::sync::atomic::Ordering::Relaxed);
        let first = publish(&[]);
        assert_eq!(
            [&first["base"], &first["previousVersion"]],
            [&Value::Null; 2]
        );
        assert_eq!(uploads(), [fs::read(&kept).unwrap()]);

        crate::daemon::TEST_DAEMON.set(Some(|operation, _| {
            panic!("asked Studio for {operation} without a key")
        }));
        let refused = |key: &[&str]| {
            let typed = ["rbx", "publish", "--open-cloud", "--as", "20"];
            let typed = [&typed[..], &["--universe", "10"], key].concat();
            let told = publish_as_open_cloud(&args(&typed), None, 20).unwrap_err();
            format!("{told:#}")
        };
        let unset = refused(&["--key-env", "NOBODY_SET_THIS"]);
        assert!(unset.contains("NOBODY_SET_THIS is not set"), "{unset}");
        let env = crate::tests::support::KEY_ENV;
        let unknown = refused(&["--key-env", env, "--key", "nobodys"]);
        assert!(unknown.contains("No stored key named nobodys"), "{unknown}");
        assert!(uploads().is_empty());
    }

    #[test]
    fn a_refused_upload_says_what_is_in_its_way_and_is_not_repeated() {
        if !crate::tests::support::runs_for_a_new_user(
            "project::publish::tests::a_refused_upload_says_what_is_in_its_way_and_is_not_repeated",
        ) {
            return;
        }
        let refused = |status: u16, members: Option<Value>, history: Option<Value>| {
            let web = Web::saying(move |asked| {
                let page = |body: &Option<Value>| body.clone().map(Into::into);
                match &asked.address {
                    members_of if members_of.ends_with("/active_session/members") => page(&members),
                    history_of if history_of.contains("/v1/20/history") => page(&history),
                    _ => Some((status, json!({ "message": "Server is busy" })).into()),
                }
            });
            let told = format!("{:#}", published_file(&[]).unwrap_err());
            let uploads = web.lines();
            let uploads = uploads.iter().filter(|line| line.starts_with(UPLOAD));
            assert_eq!(uploads.count(), 1);
            told
        };
        let ann = json!({ "data": [{ "id": 7, "name": "Ann" }] });
        let history = json!({ "placeVersions": [
            { "version": 9 }, { "version": 8, "isPublished": true },
        ] });
        let nobody = json!({ "data": [] });
        let told = refused(409, Some(ann), Some(history.clone()));
        assert!(
            told.contains("team_create_active") && told.contains("Ann has"),
            "{told}"
        );
        let told = refused(409, Some(nobody), Some(history));
        assert!(
            told.contains("unpublished_newer_save") && told.contains("Version 9"),
            "{told}"
        );
        let told = refused(409, None, None);
        assert!(
            told.contains("Server is busy") && told.contains("A Team Create session"),
            "{told}"
        );
        let told = refused(403, None, None);
        assert!(
            told.contains("HTTP 403") && !told.contains("not confirmed"),
            "{told}"
        );
        let told = refused(500, None, None);
        assert!(told.contains("Publish was not confirmed"), "{told}");
    }

    #[test]
    fn publish_cloud_dry_run_needs_no_credentials_and_removes_staging() {
        let root = crate::tests::support::temp_dir("publish-dry-run");
        let project = root.join("renium.project.jsonc");
        fs::write(
            &project,
            r#"{"schemaVersion":1,"name":"Publish test","sourceRoot":"src"}"#,
        )
        .unwrap();
        fs::create_dir(root.join("src")).unwrap();
        crate::bytecode::lock_or_create_service_store(
            &root.join("instances/Workspace.renium"),
            "Workspace",
        )
        .unwrap();
        let mut options = args(&[
            "rbx",
            "publish",
            "--open-cloud",
            "--dry-run",
            "--universe",
            "123",
            "--place-id",
            "456",
            "--key-env",
            "RENIUM_PUBLISH_TEST_UNSET",
        ]);
        let result = open_cloud(&options, Some(&project)).unwrap();
        assert_eq!(result["published"], false);
        assert_eq!(result["placeId"], 456);
        assert_eq!(result["versionType"], "Published");
        let ignored = fs::read_to_string(root.join(".renium/.gitignore")).unwrap();
        assert!(!ignored.trim().is_empty());
        let file = root.join("place.rbxl");
        write_place(&file, &["Part"]);
        options.file = Some(file.clone());
        assert!(
            !open_cloud(&options, Some(&project)).unwrap()["published"]
                .as_bool()
                .unwrap()
        );
        write_place(&file, &["UnionOperation"]);
        assert_eq!(
            open_cloud(&options, Some(&project)).unwrap()["published"],
            false
        );
        assert!(!fs::read_dir(root.join(".renium")).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("publish-")
        }));
    }
}
