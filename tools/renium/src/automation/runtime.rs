use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::output::{ensure_plugin_api_ok, log_global};
use crate::automation::context as bound_context;
use crate::automation::places;
use crate::automation::presence::{self, DEFAULT_WAIT_SECONDS, waits_for_turn};
use crate::automation::reconcile::{
    self, BaselineSide, HeldBack, NOTHING_SENT, NamesakesNotPlaced, SentEdit, forget_told_changes,
    push_project_delta, push_project_replacement, selected_push_delta_services, sync_services,
    synced_files,
};
use crate::automation::studio_args;
use crate::automation::{self, op};
use crate::bytecode::edit::{Standing, StudioChunk};
use crate::bytecode::explorer::bytecode_explorer_batch_result;
use crate::cli::{
    ApplyEditorDeleteArgs, ApplyEditorPropertyArgs, BridgeConnectionArgs,
    BytecodeExplorerBatchArgs, BytecodeFileArgs, EditorMutationArgs, ProjectSourceArgs, PullArgs,
    PushEditorChangesArgs,
};
use crate::daemon::transport::MAX_DAEMON_LINE_BYTES;
use crate::editor::review::local_place_path_for_pid;
use crate::editor::sync::resolve_editor_package_target;
use crate::editor::sync::{
    EditedAreMissing, ScriptLeft, StudioChangedScripts, apply_editor_delete_with_warm_bridge,
    apply_editor_property_with_warm_bridge, keeps_out_of_undo, load_unsized_meshes,
    push_editor_changes_with_warm_bridge,
};
use crate::project::{copies, workflows};
use crate::snapshot::export::{
    ExportPurpose, MovedOnBothSides, PublishedProjectChanges, ToldSwitches,
    export_snapshots_with_warm_bridge,
};
use crate::snapshot::import::parse_services;
use crate::studio::automation::{
    compact_live_status, condition_client, editor_review_decision_result, execute_luau_result,
    fixed_wait_seconds, get_console_output_result, goto_result, input_result, kill_orphans_result,
    load_view, orphan_summaries, pass_time, play_news, press_result, record_end_result,
    record_start_result, screen_condition, screen_result, sessions, shot_result,
    start_stop_play_result, studio_change_state_result, type_result, ui_result, wait_until_result,
};
use crate::studio::bridge::{
    BridgeRequestLease, BridgeServer, BridgeTarget, EditGateGuard, RequestEditRuntime,
    RuntimeGateGuard, bind_request_edit_runtime, ended_text, request_edit_runtime,
};
use crate::studio::line::{self, Measures, Starts};
use crate::studio::renium::Kind;
use crate::system::LockRecover;
use crate::system::listing::ListedOnce;

const RECENT_STUDIO_LAUNCH_WAIT_SECONDS: f64 = 30.0;

thread_local! {
    static IMPORT_REPLY_PARAMETERS: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn respond_to_verified_import(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    summary: &Map<String, Value>,
) {
    let _span = crate::app::profile::span("verified import answer");
    let parameters = IMPORT_REPLY_PARAMETERS
        .with(|slot| slot.borrow().clone())
        .unwrap_or(json!({}));
    let mut result = Value::Object(compact_push_summary(summary, &parameters, false));
    result["filesSettling"] = json!(true);
    report_persistence(
        &mut result,
        bridge,
        context.runtime_id.as_deref(),
        &parameters,
    );
    crate::daemon::respond_before_settle(result);
}

fn automation_object(
    value: &Value,
) -> std::result::Result<&Map<String, Value>, automation::Failure> {
    value
        .as_object()
        .ok_or_else(|| automation::Failure::new("bad_req", "p must be an object", false, "context"))
}

fn automation_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn automation_bool(object: &Map<String, Value>, key: &str, default: bool) -> Result<bool> {
    match object.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("p.{key} must be a boolean"),
    }
}

fn automation_number<T>(object: &Map<String, Value>, key: &str, default: T) -> Result<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    let Some(value) = automation_string(object, key) else {
        return Ok(default);
    };
    value
        .parse()
        .map_err(|error| anyhow::anyhow!("p.{key} has an invalid numeric value: {error}"))
}

fn automation_strings(object: &Map<String, Value>, key: &str) -> Vec<String> {
    match object.get(key) {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(value)) => value.split(',').map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn automation_bridge(
    object: &Map<String, Value>,
    default_wait: f64,
) -> Result<BridgeConnectionArgs> {
    let mut bridge = BridgeConnectionArgs::local(automation_number(
        object,
        "bridgeWaitSeconds",
        default_wait,
    )?);
    if let Some(ports) = automation_string(object, "bridgePorts") {
        bridge.ports = ports;
    }
    Ok(bridge)
}

pub(super) fn automation_failure(error: anyhow::Error) -> automation::Failure {
    automation_failure_ref(&error)
}

pub(super) fn automation_failure_ref(error: &anyhow::Error) -> automation::Failure {
    let failure = classify_failure(error);
    if let Some(foreign) = error.downcast_ref::<crate::editor::sync::ForeignPackages>() {
        return failure.detail(json!({ "foreignPackages": foreign.0 }));
    }
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::app::output::LuauRunFailure>())
    {
        Some(run) if !run.console_errors.is_empty() => {
            failure.detail(json!({ "consoleErrors": run.console_errors }))
        }
        _ => failure,
    }
}

pub(crate) fn classify_failure(error: &anyhow::Error) -> automation::Failure {
    let review_code = if error.is::<crate::editor::sync::SlowImportRequired>() {
        Some("slow_import_required")
    } else if error.is::<automation::reconcile::SkippedPushReview>() {
        Some("review_skipped")
    } else {
        None
    };
    if let Some(code) = review_code {
        return automation::Failure::new(code, format!("{error:#}"), false, "context")
            .detail(json!({"code":code}));
    }
    if error.is::<crate::snapshot::export::IncompleteRollback>() {
        return automation::Failure::new(
            "recovery_required",
            format!("{error:#}"),
            false,
            "context",
        );
    }
    if let Some(verification) =
        error.downcast_ref::<crate::editor::sync::EditorSourceVerificationError>()
    {
        return automation::Failure::new("conflict", verification.to_string(), false, "context")
            .detail(json!({ "sourceVerifyErrors": verification.details }));
    }
    let message = crate::snapshot::export::without_stage(&format!("{error:#}"));
    if crate::studio::bridge::is_response_timeout(error) {
        return automation::Failure::new("timeout", message, false, "studios");
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("rollback also failed")
        || lower.contains("did not roll the transaction back")
        || lower.contains("rollback remains pending")
        || lower.contains("do not retry the mutation")
    {
        return automation::Failure::new("recovery_required", message, false, "context");
    }
    // Live Sync goes on by itself once there is room.
    if (error.chain())
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| cause.kind() == std::io::ErrorKind::StorageFull)
    {
        return automation::Failure::new("disk_full", message, true, "retry");
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        let waiting_for_connection = (lower.contains("waiting for")
            && lower.contains("bridge channel"))
            || lower.contains("plugin bridge did not connect");
        return automation::Failure::new("timeout", message, waiting_for_connection, "studios");
    }
    if message.contains(crate::studio::bridge::BUSY)
        || message.contains(crate::studio::bridge::SEND_AGAIN)
    {
        return automation::Failure::new("busy", message, true, "retry");
    }
    if lower.contains("connection reset")
        || lower.contains("connection refused")
        || lower.contains("broken pipe")
        || lower.contains("transport closed")
        || lower.contains("bridge channel closed")
    {
        return automation::Failure::new("bridge_off", message, true, "studios");
    }
    if message.contains(crate::studio::diagnosis::NOT_CONNECTED)
        || lower.contains("no studio runtime")
        || lower.contains("no connected")
        || lower.contains("no plugin bridge")
        || lower.contains("pinned studio runtime disconnected")
        || message.contains(crate::studio::bridge::ENDED)
    {
        return automation::Failure::new("no_studio", message, false, "studios");
    }
    if message.contains(crate::studio::bridge::NOT_YET)
        || lower.contains("only ") && lower.contains("bridge channel")
    {
        return automation::Failure::new("bridge_off", message, true, "studios");
    }
    if lower.contains("multiple studio") || lower.contains("ambiguous") {
        return automation::Failure::new("ambiguous_place", message, false, "studios");
    }
    if lower.contains("unsupported") || lower.contains("does not support") {
        return automation::Failure::new("unsupported", message, false, "cap");
    }
    if lower.contains("studio changed ") && lower.contains("retry the sync") {
        return automation::Failure::new("conflict", message, true, "context");
    }
    if lower.contains("conflict")
        || lower.contains("changed while")
        || lower.contains("no editor revert history")
        || lower.starts_with("stop play before ")
    {
        return automation::Failure::new("conflict", message, false, "context");
    }
    if lower.contains("need a close choice") {
        return automation::Failure::new("rejected", message, false, "update-studios");
    }
    if lower.contains("invalid")
        || lower.contains("requires")
        || lower.contains("expected")
        || lower.starts_with("provide ")
        || lower.contains("cannot be combined")
    {
        return automation::Failure::new("bad_req", message, false, "context");
    }
    automation::Failure::new("internal", message, false, "context")
}

pub(super) fn automation_pull_args(
    context: &automation::BoundContext,
    parameters: &Value,
) -> Result<PullArgs> {
    let object = parameters.as_object().context("p must be an object")?;
    Ok(PullArgs {
        project_root: PathBuf::from(&context.root),
        src_dir: automation_string(object, "srcDir")
            .map(PathBuf::from)
            .map_or_else(|| bound_context::source_dir(context), Ok)?,
        services: automation_strings(object, "services"),
        bridge: automation_bridge(object, 2.0)?,
        quiet_timings: std::env::var_os("RENIUM_PROFILE_PULL").is_none(),
        replace_local: automation_bool(object, "replaceLocal", false)?,
        guard: None,
        last_sync: None,
        pair_state: None,
        layout_src_root: None,
    })
}

/// Says of an edit that Studio changed itself what it removes, or that no sync
/// tells what it names there: only a merge tells whether that may go.
pub(crate) const TAKEN_BY_A_MERGE: &str = "takenByAMerge";

/// The command whose edit a request has Studio take.
fn sent_edit(parameters: &Value) -> Result<Option<SentEdit>> {
    let edit = parameters.get("sentEdit").unwrap_or(&Value::Null);
    Option::deserialize(edit).context("sentEdit must name the history entry of a command")
}

/// Whether Studio took all of the edit that a chunk made there too.
fn took_edit(answer: &Value) -> bool {
    let outcome = &answer["results"][0];
    outcome["missing"].as_array().is_none_or(Vec::is_empty)
        && outcome["refused"].is_null()
        && outcome[TAKEN_BY_A_MERGE] != true
}

fn answer_by_merge() -> Value {
    json!({ "results": [{ TAKEN_BY_A_MERGE: true }] })
}

/// The edit that a chunk makes in Studio too beside a Live Sync of the files,
/// which would send it again.
fn edit_beside_live_sync(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    live_sync: &automation::live::Manager,
) -> Result<Option<SentEdit>> {
    if operation != op::LUAU || !live_sync.has_session(context.id) {
        return Ok(None);
    }
    sent_edit(parameters)
}

/// The files that a request has Studio take, those of its `edit` or of a push,
/// as they are now: Live Sync has not to send them after it.
fn capture_sent(
    edit: Option<&SentEdit>,
    context: &automation::BoundContext,
    parameters: &Value,
    live_sync: &automation::live::Manager,
) -> Result<Option<automation::live::CapturedState>> {
    let paths = if let Some(edit) = edit {
        Some(edit.files(Path::new(&context.root))?)
    } else {
        push_is_filtered(parameters).then(|| {
            let lists = parameters.as_object().into_iter().flat_map(|object| {
                ["changedPaths", "movedPaths"]
                    .into_iter()
                    .flat_map(|key| automation_strings(object, key))
            });
            lists.map(PathBuf::from).collect::<Vec<_>>()
        })
    };
    if paths.as_ref().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    live_sync.capture(context, paths.as_deref())
}

pub(super) fn automation_push_args(
    context: &automation::BoundContext,
    parameters: &Value,
    reviewed: bool,
) -> Result<PushEditorChangesArgs> {
    let object = parameters.as_object().context("p must be an object")?;
    let mut args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: PathBuf::from(&context.root),
            src_root: automation_string(object, "srcDir")
                .map(PathBuf::from)
                .map_or_else(|| bound_context::source_dir(context), Ok)?,
        },
        automation_bridge(object, 2.0)?,
    );
    args.changed_paths = automation_strings(object, "changedPaths")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    args.services = automation_strings(object, "services");
    args.moved_paths = automation_strings(object, "movedPaths")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    args.changed_paths_files = automation_strings(object, "changedPathsFiles")
        .into_iter()
        .map(PathBuf::from)
        .map(|path| bound_context::path(context, path))
        .collect();
    args.target_settings_ids = automation_strings(object, "targetSettingsIds");
    args.exact_target_ids = automation_bool(object, "exactTargetIds", false)?;
    if let Some(previous) = object.get("previousClassNames").filter(|v| !v.is_null()) {
        args.previous_class_names = serde_json::from_value(previous.clone())
            .context("previousClassNames must map settingsId to a class")?;
    }
    args.target_properties = automation_strings(object, "targetProperties");
    if let Some(edited) = object.get("editedValues").filter(|v| !v.is_null()) {
        args.edited_values = serde_json::from_value(edited.clone())
            .context("editedValues must list the names and ids of edited values")?;
    }
    args.sent_edit = sent_edit(parameters)?;
    args.read_back = automation_string(object, "readBackLuau");
    args.verify_sources = automation_bool(object, "verifySources", false)?;
    args.verify = automation_bool(object, "verify", false)?;
    args.slow_import = automation_bool(object, "slowImport", false)?;
    args.replace_studio = automation_bool(object, "replaceStudio", false)?;
    args.disable_service_reader = automation_bool(object, "disableServiceReader", false)?;
    args.upsert_instances_only = automation_bool(object, "upsertInstancesOnly", false)?;
    args.override_packages = automation_bool(object, "overridePackages", false)?;
    args.link_cache_dir = automation_string(object, "linkCacheDir")
        .map(PathBuf::from)
        .map(|path| bound_context::path(context, path));
    args.no_review = !reviewed || !automation_bool(object, "allowProtectedWrites", true)?;
    // A reviewed request carried the caller's approval; an unreviewed push
    // above the plugin's change threshold opens the Studio review unless the
    // caller (the Live Sync worker, a startup reconcile) says yes itself.
    args.yes = !reviewed || automation_bool(object, "yes", false)?;
    args.review_report = automation_bool(object, "reviewReport", false)?;
    Ok(args)
}

fn automation_editor_property_args(
    context: &automation::BoundContext,
    parameters: &Value,
    reviewed: bool,
) -> Result<ApplyEditorPropertyArgs> {
    let object = parameters.as_object().context("p must be an object")?;
    let source_dir = automation_string(object, "srcDir")
        .map(PathBuf::from)
        .map_or_else(|| bound_context::source_dir(context), Ok)?;
    Ok(ApplyEditorPropertyArgs {
        target: automation_editor_mutation_args(context, source_dir, object, "set-property")?,
        scope: automation_string(object, "scope").unwrap_or_else(|| "property".to_string()),
        property: automation_string(object, "property")
            .context("set-property requires p.property")?,
        value_json: Some(serde_json::to_string(
            object.get("value").unwrap_or(&Value::Null),
        )?),
        source_file: None,
        no_review: !reviewed,
        yes: !reviewed || automation_bool(object, "yes", false)?,
        review_report: automation_bool(object, "reviewReport", false)?,
    })
}

fn automation_editor_delete_args(
    context: &automation::BoundContext,
    parameters: &Value,
    reviewed: bool,
) -> Result<ApplyEditorDeleteArgs> {
    let object = parameters.as_object().context("p must be an object")?;
    let source_dir = automation_string(object, "srcDir")
        .map(PathBuf::from)
        .map_or_else(|| bound_context::source_dir(context), Ok)?;
    Ok(ApplyEditorDeleteArgs {
        target: automation_editor_mutation_args(context, source_dir, object, "remove")?,
        no_review: !reviewed,
        yes: !reviewed || automation_bool(object, "yes", false)?,
        review_report: automation_bool(object, "reviewReport", false)?,
    })
}

fn automation_editor_mutation_args(
    context: &automation::BoundContext,
    source_dir: PathBuf,
    object: &Map<String, Value>,
    operation: &str,
) -> Result<EditorMutationArgs> {
    let service = automation_string(object, "service")
        .with_context(|| format!("{operation} requires p.service"))?;
    let settings_id = automation_string(object, "settingsId");
    let mut path_segments: Vec<String> = serde_json::from_value(
        object
            .get("pathSegments")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .context("p.pathSegments must be a string array")?;
    let mut path_ordinals: Vec<usize> = serde_json::from_value(
        object
            .get("pathOrdinals")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .context("p.pathOrdinals must be an integer array")?;
    let mut class_name = automation_string(object, "className").unwrap_or_default();
    if path_segments.is_empty()
        && let Some(settings_id) = settings_id.as_deref()
    {
        let resolved = automation_batch(
            context,
            &json!({
                "service": service,
                "ops": [{ "type": "instance", "id": settings_id, "fields": "brief,ords" }]
            }),
        )?;
        let instance = resolved
            .get("rs")
            .and_then(Value::as_array)
            .and_then(|results| results.first())
            .with_context(|| format!("No project instance has settings ID {settings_id}"))?;
        (path_segments, path_ordinals) = resolved_instance_path(instance)
            .with_context(|| format!("Settings ID {settings_id} resolved without a path"))?;
        if class_name.is_empty() {
            class_name = instance
                .get("c")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
        }
    }
    Ok(EditorMutationArgs {
        project: ProjectSourceArgs {
            project_root: PathBuf::from(&context.root),
            src_root: source_dir,
        },
        bridge: automation_bridge(object, 2.0)?,
        words: Vec::new(),
        service,
        settings_id,
        class_name,
        path_segments_json: serde_json::to_string(&path_segments)?,
        path_ordinals_json: serde_json::to_string(&path_ordinals)?,
        override_packages: object
            .get("overridePackages")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// The path of a resolved batch `instance` row: the explorer prints it inline
/// (`Workspace.Props.Sign[2]`) unless a segment carries a path character, when
/// the segment and ordinal arrays stand on their own.
fn resolved_instance_path(instance: &Value) -> Result<(Vec<String>, Vec<usize>)> {
    match instance.get("path") {
        Some(Value::String(path)) => {
            let mut segments = Vec::new();
            let mut ordinals = Vec::new();
            for segment in path.split('.') {
                let (name, ordinal) = match segment.strip_suffix(']').and_then(|rest| {
                    rest.rsplit_once('[').and_then(|(name, ordinal)| {
                        ordinal.parse::<usize>().ok().map(|ordinal| (name, ordinal))
                    })
                }) {
                    Some((name, ordinal)) => (name, ordinal),
                    None => (segment, 1),
                };
                segments.push(name.to_string());
                ordinals.push(ordinal);
            }
            Ok((segments, ordinals))
        }
        Some(Value::Array(_)) => {
            let segments = serde_json::from_value(instance["path"].clone())?;
            let ordinals = match instance.get("ords") {
                Some(ords @ Value::Array(_)) => serde_json::from_value(ords.clone())?,
                _ => Vec::new(),
            };
            Ok((segments, ordinals))
        }
        _ => bail!("the resolved instance has no path"),
    }
}

/// A play session of the Edit window a direct edit targets: the server runtime
/// Studio launched from it.
fn edit_runtime_in_play(bridge: &BridgeServer, edit_runtime_id: Option<&str>) -> bool {
    bridge.list_bridge_clients().iter().any(|client| {
        client.get("role").and_then(Value::as_str)
            == Some(crate::studio::bridge::BRIDGE_ROLE_PLAY_SERVER)
            && edit_runtime_id.is_none_or(|edit| {
                client
                    .get("launchEditRuntimeId")
                    .and_then(Value::as_str)
                    .is_none_or(|launched| launched.is_empty() || launched == edit)
            })
    })
}

fn refuse_direct_edit_during_play(
    bridge: &BridgeServer,
    context: &automation::BoundContext,
    command: &str,
) -> Result<()> {
    if edit_runtime_in_play(bridge, context.runtime_id.as_deref()) {
        bail!(
            "Studio is in Play, so `rbx {command}` cannot change the Edit place now. Edit the saved data (`rbx bs`, `rbx br`) and push it afterwards, or stop the session if it is yours (`rbx play -x`). When another agent plays, `-w 300` waits for its end"
        );
    }
    Ok(())
}

fn automation_batch(context: &automation::BoundContext, parameters: &Value) -> Result<Value> {
    let object = parameters.as_object().context("p must be an object")?;
    let service = automation_string(object, "service").context("batch requires p.service")?;
    let ops = object.get("ops").cloned().context("batch requires p.ops")?;
    let ops = if ops.is_array() {
        json!({ "ops": ops })
    } else {
        ops
    };
    bytecode_explorer_batch_result(BytecodeExplorerBatchArgs {
        input: BytecodeFileArgs::default(),
        target: None,
        service,
        project_root: Some(PathBuf::from(&context.root)),
        ops: serde_json::to_string(&ops)?.into(),
        output: automation_string(object, "output"),
        fields: automation_strings(object, "fields"),
        pretty: false,
    })
}

/// Whether a request saves or closes the Studio its pid names, whichever one
/// is selected.
pub(crate) fn names_studio_pid(operation: u16, parameters: &Value) -> bool {
    matches!(operation, op::STUDIO_SAVE | op::STUDIO_CLOSE)
        && parameters.get("pid").and_then(Value::as_u64).is_some()
}

fn studio_pid_request(request: &automation::Request, state: &automation::State) -> bool {
    match request.op {
        op::REVIEW_PREPARE if request.p["op"] == op::STUDIO_CLOSE => {
            names_studio_pid(op::STUDIO_CLOSE, &request.p["p"])
        }
        op::REVIEW_APPLY => request.p["reviewId"]
            .as_str()
            .is_some_and(|id| state.review_is_pid_close(id)),
        _ => names_studio_pid(request.op, &request.p),
    }
}

pub(crate) fn automation_requires_runtime(operation: u16, parameters: &Value) -> bool {
    if names_studio_pid(operation, parameters) {
        return false;
    }
    automation::opcode_by_id(operation).is_ok_and(|operation| operation.runtime)
        || matches!(operation, op::SET_PROPERTY | op::REMOVE)
            && parameters.get("editor").and_then(Value::as_bool) == Some(true)
}

/// What Studio changed in the services of a pull before the pull reads them,
/// which it acknowledges once the files have it.
pub(crate) struct PendingChanges<'a> {
    services: &'a [String],
    state: Option<Value>,
    /// What Studio's switches hold back, once the state told it.
    held_back: ToldSwitches,
}

impl PendingChanges<'_> {
    /// Asks Studio's change state by `params`, and for the pending changes in
    /// the same request where they are not known yet.
    pub(crate) fn beside(
        &mut self,
        bridge: &BridgeServer,
        runtime: &str,
        params: Value,
    ) -> Result<Value> {
        let pending = json!({ "services": self.services, "start": false });
        let steps = match self.state {
            Some(_) => Vec::new(),
            None => vec![("getStudioChangeState", pending)],
        };
        let (mut before, answer) =
            super::reconcile::studio_change_state_after(bridge, runtime, steps, params)?;
        if let Some(state) = before.pop() {
            self.told(state);
        }
        Ok(answer)
    }

    /// Takes them from `state`, Studio's of every synced service.
    pub(crate) fn told(&mut self, state: Value) {
        self.held_back.get_or_init(|| HeldBack::told(&state));
        self.state.get_or_insert(state);
    }

    fn seen(&mut self, bridge: &BridgeServer) -> Result<()> {
        if self.state.is_none() {
            let pending = json!({ "services": self.services, "start": false });
            self.told(bridge.call("getStudioChangeState", pending)?);
        }
        Ok(())
    }

    /// The last of them and the runtime that has them, where there are any.
    fn last(self) -> Result<Option<(u64, String)>> {
        self.state.as_ref().map_or(Ok(None), last_pending_change)
    }
}

fn last_pending_change(state: &Value) -> Result<Option<(u64, String)>> {
    ensure_plugin_api_ok(state)?;
    let has_pending = ["dirtyServices", "propertyChanges", "changes"]
        .iter()
        .any(|key| {
            state[*key]
                .as_array()
                .is_some_and(|values| !values.is_empty())
        });
    if !has_pending {
        return Ok(None);
    }
    let seq = state["seq"]
        .as_u64()
        .context("Studio change state did not include seq")?;
    let runtime_id = state["runtimeId"]
        .as_str()
        .context("Studio change state did not include runtimeId")?
        .to_string();
    Ok(Some((seq, runtime_id)))
}

pub(crate) fn acknowledge_pulled_changes(
    bridge: &BridgeServer,
    services: &[String],
    seq: u64,
    runtime_id: &str,
) -> Result<Value> {
    let result = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "services": services,
            "start": false,
            "ackSeq": seq,
            "runtimeId": runtime_id,
            "includeGenerations": true,
            "includeAllState": true,
        }),
        BridgeTarget::Edit,
        runtime_id,
        None,
    )?;
    ensure_plugin_api_ok(&result)?;
    Ok(result)
}

const PUSH_COUNTS: [(&str, Option<&str>, &str); 8] = [
    ("instances", Some("created"), "instanceCreated"),
    ("instances", Some("replaced"), "instanceReplaced"),
    ("instances", Some("deleted"), "instanceDeleted"),
    ("scripts", Some("created"), "sourceCreated"),
    ("scripts", Some("updated"), "sourceUpdated"),
    ("scripts", Some("deleted"), "sourceDeleted"),
    ("properties", None, "propertyUpdated"),
    ("attributes", None, "attributeUpdated"),
];

fn push_counts(summary: &Map<String, Value>) -> Map<String, Value> {
    let mut counts = Map::new();
    for (group, label, key) in PUSH_COUNTS {
        let Some(count) = summary
            .get(key)
            .and_then(Value::as_f64)
            .filter(|count| *count > 0.0)
        else {
            continue;
        };
        let count = json!(count as u64);
        match label {
            Some(label) => counts.entry(group).or_insert_with(|| json!({}))[label] = count,
            None => {
                counts.insert(group.to_string(), count);
            }
        }
    }
    counts
}

/// Whether the push that `summary` tells of changed something in Studio, or
/// still has to.
pub(crate) fn changed_studio(summary: &Map<String, Value>) -> bool {
    let others = [
        "protectedApplied",
        "protectedPending",
        "savedFieldsApplied",
        "supplementalImportPendingWrites",
        "packageModified",
    ];
    !push_counts(summary).is_empty()
        || (others.iter().filter_map(|key| summary.get(*key))).any(automation_value_is_non_empty)
}

/// How many of the values that a push could not write its answer names.
const NAMED_UNWRITTEN: usize = 20;

fn compact_push_summary(
    summary: &Map<String, Value>,
    parameters: &Value,
    read_back: bool,
) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert(
        "ok".to_string(),
        summary.get("ok").cloned().unwrap_or(Value::Bool(true)),
    );
    if parameters["confirmImportOptions"] == true {
        result.insert("confirmedImportOptions".into(), json!(true));
    }
    if summary.get("verifyOnly") == Some(&Value::Bool(true)) {
        result.insert("verifyOnly".to_string(), Value::Bool(true));
        for key in [
            "sourceVerified",
            "sourceVerifyFailed",
            "sourceVerifyErrors",
            "sourceVerification",
        ] {
            if let Some(value) = summary.get(key) {
                result.insert(key.to_string(), value.clone());
            }
        }
        return result;
    }
    for key in [
        "historyId",
        "skippedByReview",
        "heldForReview",
        "effectiveChanges",
        "reviewInstances",
        "reviewThreshold",
        "review",
        "moreReviewRows",
        "error",
        "conflicts",
        "conflictCount",
        "next",
        "note",
        "movedAlong",
        "changedAlong",
        "collisionGroups",
        "sourceVerified",
        "sourceVerifyFailed",
        "sourceVerifyErrors",
        "protectedWrites",
        "protectedApplied",
        "protectedPending",
        "protectedOfflineApply",
        "supplementalImportPendingWrites",
        "supplementalImportWrites",
        "supplementalImportOfflineWrites",
        "unsupportedProperties",
        "savedFieldsApplied",
        "packageModified",
        "autoDesyncedPackages",
        "readBack",
    ] {
        let value = parameters.get(key).or_else(|| summary.get(key));
        if let Some(value) = value.filter(|value| automation_value_is_non_empty(value)) {
            result.insert(key.to_string(), value.clone());
        }
    }
    if let Some(Value::Array(names)) = result.get_mut("unsupportedProperties")
        && names.len() > NAMED_UNWRITTEN
    {
        let more = names.split_off(NAMED_UNWRITTEN).len();
        names.push(json!(format!("and {more} more")));
    }
    if result.get("packageModified").and_then(Value::as_bool) == Some(true)
        && let Some(value) = summary.get("packageDialogAccepted")
    {
        result.insert("packageDialogAccepted".to_string(), value.clone());
    }
    if result.contains_key("skippedByReview") || result.contains_key("heldForReview") {
        return result;
    }
    let counts = push_counts(summary);
    if crate::automation::reconcile::awaits_recovery(summary)
        || ["protectedPending", "supplementalImportPendingWrites"]
            .iter()
            .any(|key| {
                summary
                    .get(*key)
                    .and_then(Value::as_u64)
                    .is_some_and(|count| count > 0)
            })
    {
        result.extend(counts);
        result.insert("verified".into(), Value::Bool(false));
        return result;
    }
    let changed = changed_studio(summary);
    let nothing_sent = summary.get("unchanged") == Some(&Value::Bool(true))
        || summary.keys().all(|key| key == "ok")
        || crate::automation::reconcile::queued_nothing(summary);
    // What was sent and changed nothing was in Studio already, when the
    // read-back agreed with the files or Studio counted the values as held.
    let already_held = read_back
        || summary
            .get("noops")
            .and_then(Value::as_f64)
            .is_some_and(|held| held > 0.0);
    let held = !result.contains_key("unsupportedProperties");
    if held && !changed && (nothing_sent || already_held) {
        let differs = summary.contains_key(NOTHING_SENT);
        let key = if differs { NOTHING_SENT } else { "unchanged" };
        result.insert(key.to_string(), Value::Bool(true));
        return result;
    }
    result.extend(counts);
    let verified = changed
        && (read_back
            || summary.contains_key("sourceVerified")
            || ["nativeVerifiedServices", "fieldVerifiedServices"]
                .iter()
                .any(|key| summary.get(*key).is_some_and(automation_value_is_non_empty)));
    result.insert("verified".to_string(), Value::Bool(verified));
    let unproven = summary.get(crate::studio::native::editor::UNPROVEN);
    if let Some(Value::Array(named)) = unproven.filter(|_| !verified) {
        let mut names = (named.iter().filter_map(Value::as_str))
            .take(NAMED_UNWRITTEN)
            .collect::<Vec<_>>()
            .join(", ");
        if named.len() > NAMED_UNWRITTEN {
            names = format!("{names} and {} more", named.len() - NAMED_UNWRITTEN);
        }
        let note = format!(
            "Not verified: the open place does not show {names}; `rbx cmp studio` compares all of it"
        );
        crate::automation::reconcile::add_note(&mut result, note);
    }
    result
}

fn automation_value_is_non_empty(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_none_or(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

/// Whether the push parameter `name` says which part of the project goes.
fn names_a_part(name: &str) -> bool {
    matches!(
        name,
        "changedPaths"
            | "changedPathsFiles"
            | "movedPaths"
            | "services"
            | "targetSettingsIds"
            | "exactTargetIds"
            | "previousClassNames"
            | "targetProperties"
            | "editedValues"
            | "upsertInstancesOnly"
    )
}

pub(super) fn push_is_filtered(parameters: &Value) -> bool {
    [
        "changedPaths",
        "changedPathsFiles",
        "targetSettingsIds",
        "targetProperties",
    ]
    .into_iter()
    .any(|key| {
        parameters
            .get(key)
            .is_some_and(automation_value_is_non_empty)
    }) || parameters
        .get("upsertInstancesOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// A pull's export and publication, answered from the held baseline where
/// Studio and the files still hold it, and whether that told what Studio did
/// in the services beside.
fn pull_publication(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    mut args: PullArgs,
    pending: &mut PendingChanges<'_>,
    (live, listed): (bool, ListedOnce),
) -> Result<(PublishedProjectChanges, bool)> {
    use crate::automation::reconcile::{PullBaseline, pull_baseline};
    let mut baseline_of = |args: &PullArgs| {
        let _span = crate::app::profile::span("baseline of the pull");
        let baseline = pull_baseline(context, bridge, args, pending);
        let baseline = baseline.unwrap_or_else(|error| {
            log_global(
                5,
                format_args!("[renium] baseline: none for this pull: {error:#}"),
            );
            None
        });
        pending.seen(bridge).map(|()| baseline)
    };
    // Without a last sync on disk every file is read and recorded again.
    let synced = args.last_sync.as_ref();
    let synced = synced.is_some_and(|last| !last.hashes.is_empty());
    let mut baseline = baseline_of(&args)?
        .filter(|baseline| synced || matches!(baseline, PullBaseline::Capture(_)));
    if let Some(PullBaseline::Unchanged(unsent)) = baseline {
        let mut published = PublishedProjectChanges::default();
        published.kept_beside(unsent);
        return Ok((published, true));
    }
    if let Some(PullBaseline::Scoped(scoped)) = baseline {
        if let Some(published) = scoped.run(
            context,
            bridge,
            info,
            &mut args,
            &mut |_: &[PathBuf]| Ok(()),
        )? {
            return Ok((published, true));
        }
        // The held baseline is gone: this one captures the whole place.
        baseline = baseline_of(&args)?;
    }
    drop(listed);
    // Another service's reference follows an instance that moved in Studio.
    let repair = !crate::automation::reconcile::pull_is_whole(&args)?;
    let purpose = ExportPurpose::Pull;
    let mut published =
        export_snapshots_with_warm_bridge(args, bridge, info, 0.0, repair, purpose)?;
    if let Some(PullBaseline::Capture(lease)) = baseline
        && let Err(error) = lease.keep(&mut published, live)
    {
        log_global(
            5,
            format_args!("[renium] baseline: not kept after pull: {error:#}"),
        );
    }
    Ok((published, false))
}

pub(crate) fn automation_pull_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    live: bool,
) -> Result<(Value, PublishedProjectChanges)> {
    bridge.wait_for_all_target(bridge_wait_seconds, BridgeTarget::Main)?;
    pull_into_files(context, parameters, bridge, live)
}

/// Pulls into the files. A `live` session takes what the pull wrote as synced.
/// Where both sides moved the same scripts of a store that the files lost, only
/// that store tells that they are the same: it is put back as the last sync
/// left it, and the pull starts again.
pub(crate) fn pull_into_files(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    live: bool,
) -> Result<(Value, PublishedProjectChanges)> {
    let error = match pull_once(context, parameters, bridge, live) {
        Err(error) => error,
        pulled => return pulled,
    };
    let Some(MovedOnBothSides(stores)) = error.downcast_ref() else {
        return Err(error);
    };
    let synced = crate::automation::reconcile::synced_files(context, bridge)?;
    for store in stores {
        let held = synced.kept(store).context("The last sync kept no store")?;
        let store = Path::new(&context.root).join(store);
        crate::system::files::atomic_write_file(&store, &held)?;
    }
    pull_once(context, parameters, bridge, live)
}

fn pull_once(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    live: bool,
) -> Result<(Value, PublishedProjectChanges)> {
    use crate::automation::reconcile::{
        follow_before_pull, gone_with_their_stores, lost_stores_moved_in, refuse_unmapped,
        remember_mapped, stores_before, told_aside, waiting_for_a_store, with_edited_beside_lost,
    };
    let listed = ListedOnce::begin();
    let reading = crate::app::profile::span("pull arguments read");
    let mut args = automation_pull_args(context, parameters)?;
    drop(reading);
    let mapped = crate::project::config::mapped_places(Path::new(&context.root))?;
    let synced = crate::automation::reconcile::synced_files(context, bridge)?;
    let mut parsed_services = parse_services(&args.services)?;
    let mut followed = Vec::new();
    let held_back = ToldSwitches::default();
    if !args.replace_local {
        parsed_services = with_edited_beside_lost(context, &synced, parsed_services);
        args.services.clone_from(&parsed_services);
        let root = Path::new(&context.root);
        let _span = crate::app::profile::span("moved files followed");
        refuse_unmapped(bridge, (root, &synced.path), &parsed_services)?;
        let apart;
        (followed, apart) = follow_before_pull(context, bridge, &synced)?;
        let gone = gone_with_their_stores(context, &synced, &parsed_services, &followed);
        let waiting = waiting_for_a_store(context, &followed);
        let mut guard = synced.guard().beside_moves(apart).beside_waiting(waiting);
        if gone.is_empty() {
            let moved_in = lost_stores_moved_in(context, &synced, &parsed_services, &followed);
            guard = guard.with_moves_in(moved_in);
        }
        let all = (sync_services().iter()).all(|service| parsed_services.contains(service));
        guard = guard.reading_a_part(!live && !all);
        guard = guard.holding_back(Arc::clone(&held_back), synced.path.clone());
        args.guard = Some(guard.writing_again(gone));
    }
    args.pair_state = Some(crate::automation::reconcile::LastSync::with(
        synced.path.clone(),
        bridge,
    ));
    args.last_sync = Some(synced.clone());
    let informing = crate::app::profile::span("Studio's facts read");
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Main)?;
    drop(informing);
    let mut pending = PendingChanges {
        services: &parsed_services,
        state: None,
        held_back: Arc::clone(&held_back),
    };
    let last = synced.clone();
    let (mut published, told) =
        pull_publication(context, bridge, &info, args, &mut pending, (live, listed))?;
    let pending_ack = pending.last()?;
    let known = |path: &PathBuf| synced.hashes.contains_key(path);
    published.synced = published.conflicts.iter().any(known);
    let _span = crate::app::profile::span("pull recorded");
    crate::automation::reconcile::list_where_moved(context, &followed, &mut published);
    let remembering = crate::app::profile::span("last sync remembered");
    let all = !live && (sync_services().iter()).all(|service| parsed_services.contains(service));
    // Live Sync reads every service that Studio changes, and what Studio moved
    // between services is not `told`.
    let before = match live || told || all && published.took_all() {
        true => Vec::new(),
        false => stores_before(&synced, &published),
    };
    let root = Path::new(&context.root);
    let both = crate::automation::reconcile::settled_by_pull(&synced, root, &published)?;
    synced.remember(
        &published.publish_paths,
        &[&published.preserved[..], &published.gone].concat(),
        &published.settled,
        both,
    )?;
    drop(remembering);
    remember_mapped((root, mapped), &last.path, &parsed_services)?;
    if !live {
        told_aside(&last.path, Path::new(&context.root), &published.unheld)?;
    }
    let learning = crate::app::profile::span("place state learnt");
    let read = [&published.publish_paths[..], &published.held_back].concat();
    forget_told_changes(&last.path, &read)?;
    crate::automation::reconcile::learn_pulled(
        context,
        bridge,
        &last,
        &published,
        (&parsed_services, all, before),
    )?;
    drop(learning);
    let mut result = pull_summary(&parsed_services, &published);
    let mut stays_out = BTreeSet::from_iter(published.held_back.iter().cloned());
    if !live && let Some(runtime) = context.runtime_id.as_deref() {
        let stores = automation::reconcile::stores_held_back(bridge, runtime, &parsed_services);
        stays_out.extend(stores);
    }
    if let (false, Some(Some(held))) = (stays_out.is_empty(), held_back.get()) {
        let note = format!(
            "{} in Studio's Renium panel, so what it holds back stays out of {}; `rbx pl --replace-local` takes all that Studio has.",
            held.switches(),
            automation::reconcile::named_paths(&Vec::from_iter(stays_out))
        );
        let notes = result["note"].as_str().map(str::to_string);
        result["note"] = json!(Vec::from_iter(notes.into_iter().chain([note])).join(" "));
    }
    if let Some((seq, runtime_id)) = pending_ack {
        let confirmed = pulled_services(context, parsed_services, &published.conflicts);
        if !confirmed.is_empty() {
            acknowledge_pulled_changes(bridge, &confirmed, seq, &runtime_id)?;
            result["pendingChangesAcknowledged"] = json!(true);
        }
    }
    Ok((result, published))
}

/// Says that a pull left the files' side in the `conflicts` it met, of a
/// project that differs from Studio since the last sync or never `synced`.
fn note_unpulled(result: &mut Value, conflicts: usize, synced: bool) {
    if conflicts > 0 {
        let why = if synced {
            "both sides changed the same thing since the last sync"
        } else {
            "both sides differ and no sync of these yet tells which one is newer"
        };
        result["ok"] = json!(false);
        result["error"] = json!(format!(
            "The files keep their side where {why}, in {conflicts} of the `keptFiles`"
        ));
    }
}

fn pulled_services(
    context: &automation::BoundContext,
    mut services: Vec<String>,
    conflicts: &[PathBuf],
) -> Vec<String> {
    if !conflicts.is_empty() {
        let dirty = automation::reconcile::services_for_snapshot_paths(
            context,
            &conflicts.iter().cloned().collect(),
        );
        services.retain(|name| !dirty.contains(name));
    }
    services
}

fn kept_files_next(services: &[String], published: &PublishedProjectChanges) -> String {
    let scope = if services.len() == sync_services().len() {
        String::new()
    } else {
        format!(" -s {}", services.join(","))
    };
    let unsent = published
        .preserved
        .iter()
        .filter(|path| !published.conflicts.contains(path))
        .map(|path| match path.to_string_lossy().replace('\\', "/") {
            path if path.contains(' ') => format!("\"{path}\""),
            path => path,
        })
        .collect::<Vec<_>>();
    let mut next = Vec::new();
    if !unsent.is_empty() {
        let more = if unsent.len() > 5 { " ..." } else { "" };
        next.push(format!(
            "`keptFiles` hold local work Studio does not have; `rbx ps {}{more}` sends it.",
            unsent[..unsent.len().min(5)].join(" ")
        ));
    }
    if !published.conflicts.is_empty() {
        next.push(
            "`conflicts` changed in Studio too: `rbx ps` merges them and lists with an ID what needs a decision.".into(),
        );
    }
    next.push(format!(
        "`rbx pl{scope} --replace-local` takes Studio's copy and drops all local work there."
    ));
    next.join(" ")
}

pub(crate) fn pull_summary(services: &[String], published: &PublishedProjectChanges) -> Value {
    let mut result = json!({"ok":true,"services":services.len()});
    let (removed, changed) = published
        .changed_roots
        .iter()
        .filter(|path| !automation::reconcile::derived_project_path(path))
        .cloned()
        .partition::<Vec<_>, _>(|path| published.expected.get(path) == Some(&None));
    for (key, count, paths) in [
        ("changedPaths", "changedPathCount", &changed),
        ("removedPaths", "removedPathCount", &removed),
        ("keptFiles", "keptFileCount", &published.preserved),
        ("conflicts", "conflictCount", &published.conflicts),
    ] {
        if !paths.is_empty() {
            let shown =
                (paths.iter().take(20)).map(|path| path.to_string_lossy().replace('\\', "/"));
            result[key] = json!(shown.collect::<Vec<_>>());
            result[count] = json!(paths.len());
        }
    }
    if let Some(id) = published.history_id.as_deref() {
        result["historyId"] = json!(id);
        result["recovery"] = json!(format!("rbx rev --preview {id}"));
    }
    if !published.preserved.is_empty() {
        result["next"] = json!(kept_files_next(services, published));
    }
    let unheld = crate::project::config::unheld_note(&published.unheld);
    let back = (!published.back.is_empty()).then(|| {
        format!(
            "Back in the files, as each was deleted or moved into a service whose store was gone: {}.",
            automation::reconcile::named_paths(&published.back)
        )
    });
    let mut notes = Vec::from_iter(unheld.as_deref());
    notes.extend(back.as_deref());
    if !published.read_only_links_restored.is_empty() {
        result["readOnlyLinksRestored"] = json!(published.read_only_links_restored);
        notes.push(
            "These read-only mirrors differ from their saved packages; the files keep the package. This does not establish which copy is newer. Push the link path to apply it in Studio, or edit the source and run lk to update the package and its copies",
        );
    }
    if !notes.is_empty() {
        result["note"] = json!(notes.join(" "));
    }
    result
}

#[derive(Clone)]
struct ConnectedStudio {
    pid: u32,
    runtime_id: String,
    local: bool,
    target: automation::StudioReopenTarget,
}

fn connected_edit_studios(bridge: &BridgeServer) -> Vec<ConnectedStudio> {
    let mut studios = Vec::new();
    for client in bridge.list_bridge_clients() {
        if client.get("role").and_then(Value::as_str) != Some("edit") {
            continue;
        }
        let Some(runtime_id) = client.get("runtimeId").and_then(Value::as_str) else {
            continue;
        };
        let Ok(pid) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id) else {
            continue;
        };
        if studios
            .iter()
            .any(|studio: &ConnectedStudio| studio.pid == pid)
        {
            continue;
        }
        let file = local_place_path_for_pid(pid).filter(|path| path.is_file());
        let game_id = client
            .get("gameId")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0);
        let place_id = client
            .get("placeId")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0);
        studios.push(ConnectedStudio {
            pid,
            runtime_id: runtime_id.to_string(),
            local: file.is_some() || game_id.is_none() || place_id.is_none(),
            target: automation::StudioReopenTarget {
                file,
                game_id,
                place_id,
            },
        });
    }
    studios
}

fn studio_clients(bridge: &BridgeServer) -> Vec<Value> {
    let mut clients = bridge.list_bridge_clients();
    for client in &mut clients {
        if client.get("role").and_then(Value::as_str) != Some("edit") {
            continue;
        }
        let Some(runtime_id) = client.get("runtimeId").and_then(Value::as_str) else {
            continue;
        };
        let Ok(pid) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id) else {
            continue;
        };
        let Some(object) = client.as_object_mut() else {
            continue;
        };
        object.insert("pid".to_string(), json!(pid));
        if let Some(file) = local_place_path_for_pid(pid).filter(|path| path.is_file()) {
            object.insert("localFile".to_string(), json!(file));
        }
    }
    clients
}

fn no_place_file(pid: u32) -> String {
    match local_place_path_for_pid(pid) {
        Some(file) => format!(
            "{} was moved or deleted while Studio had it open. Put it back there, then retry",
            file.display()
        ),
        None => "This place has no file yet: `rbx publish --as PLACE_ID` puts it on Roblox, or `rbx pl` brings it into the project files and `rbx bep -o Place.rbxl` makes a place file of them".to_owned(),
    }
}

/// Has Studio save the place to its own file, as its File menu does, so Studio
/// counts it as saved and keeps the undo history.
fn save_local_studio(studio: &ConnectedStudio, bridge: &BridgeServer) -> Result<()> {
    let _save = crate::app::profile::span("save local Studio");
    let file = (studio.target.file.as_deref()).with_context(|| no_place_file(studio.pid))?;
    if let Some(session) = crate::studio::headless::of(studio.pid) {
        return session.save();
    }
    write_place_file(studio, file, bridge)
}

fn write_place_file(studio: &ConnectedStudio, file: &Path, bridge: &BridgeServer) -> Result<()> {
    use crate::studio::native::serializer;

    // Studio answers a file it cannot write with a dialog.
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .with_context(|| format!("{} cannot be written; nothing was saved", file.display()))?;
    let before = written_at(file)?;
    let info = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, &studio.runtime_id)?;
    let title = serializer::target_name(studio.pid, &info.place_name)?;
    let began = std::time::SystemTime::now();
    if let Err(error) =
        serializer::trigger_studio_action(studio.pid, &title, serializer::STUDIO_SAVE_ACTION)
        && !place_written_since(file, before).unwrap_or(false)
        && crate::daemon::is_process_alive(studio.pid)
    {
        return Err(error.context("Studio's own Save command could not be run"));
    }
    wait_until_written(file, before, began, studio.pid)
}

/// Waits for the save that Studio `began`, whose file was written `before`.
fn wait_until_written(
    file: &Path,
    before: std::time::SystemTime,
    began: std::time::SystemTime,
    pid: u32,
) -> Result<()> {
    use crate::studio::native::serializer::STUDIO_SAVE_TIMEOUT;
    const LOG_STEP: Duration = Duration::from_millis(500);

    let deadline = Instant::now() + STUDIO_SAVE_TIMEOUT;
    let mut log_read = Instant::now();
    while !place_written_since(file, before).unwrap_or(false) {
        if !crate::daemon::is_process_alive(pid) {
            let memory = crate::daemon::shortage::before_end(pid);
            let memory = memory.map_or(String::new(), |memory| format!(". {memory}"));
            bail!("{}{memory}", ended_text(BridgeTarget::Edit));
        }
        if log_read.elapsed() >= LOG_STEP {
            if let Some(reason) = crate::studio::diagnosis::failed_save(pid, began) {
                let closed = crate::studio::automation::plugins::close_notice(pid);
                let left = closed.err().map_or_else(String::new, |error| {
                    format!(". Studio's box about it is still open: {error:#}")
                });
                let free = free_megabytes(file).map_or_else(String::new, |free| {
                    format!(". Its disk has {free:.0} MB free")
                });
                let reason = reason.trim_end_matches('.');
                bail!("Studio could not save the place. {reason}{free}{left}");
            }
            log_read = Instant::now();
        }
        if Instant::now() >= deadline {
            bail!(
                "Studio did not write {} within {} s{}",
                file.display(),
                STUDIO_SAVE_TIMEOUT.as_secs(),
                crate::daemon::questions::asked(pid)
                    .map_or_else(String::new, |asks| format!(". {asks}"))
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Whether a place file was written after `before` and to its end, which is
/// the same in both formats.
fn place_written_since(file: &Path, before: std::time::SystemTime) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};

    if written_at(file)? == before {
        return Ok(false);
    }
    let mut place = std::fs::File::open(file)?;
    let length = place.metadata()?.len();
    place.seek(SeekFrom::Start(length.saturating_sub(16)))?;
    let mut end = Vec::new();
    place.read_to_end(&mut end)?;
    Ok(end.trim_ascii_end().ends_with(b"</roblox>"))
}

/// What this user can still write to the disk of a file.
fn free_megabytes(file: &Path) -> Option<f64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let folder: Vec<u16> = (file.parent()?.as_os_str().encode_wide())
            .chain([0])
            .collect();
        let mut free = 0_u64;
        // SAFETY: the name ends with a zero, and only `free` is written.
        let read = unsafe {
            GetDiskFreeSpaceExW(
                folder.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (read != 0).then_some(free as f64 / 1e6)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let name = std::ffi::CString::new(file.as_os_str().as_bytes()).ok()?;
        // SAFETY: the name ends with a zero, and `disk` takes the whole answer.
        let (read, disk) = unsafe {
            let mut disk = std::mem::zeroed::<libc::statvfs>();
            (libc::statvfs(name.as_ptr(), &mut disk), disk)
        };
        (read == 0).then_some(disk.f_bavail as f64 * disk.f_frsize as f64 / 1e6)
    }
}

/// When a file was written, as its folder tells it: Studio cannot replace a
/// file on Windows while anybody has it open, be it only for its date.
#[cfg(windows)]
fn written_at(file: &Path) -> std::io::Result<std::time::SystemTime> {
    const FROM_1601_TO_1970: u64 = 116_444_736_000_000_000;
    let time = crate::system::files::entry_on_disk(file)?.ftLastWriteTime;
    let time = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let since_1970 = Duration::from_nanos(time.saturating_sub(FROM_1601_TO_1970) * 100);
    Ok(std::time::UNIX_EPOCH + since_1970)
}

#[cfg(not(windows))]
fn written_at(file: &Path) -> std::io::Result<std::time::SystemTime> {
    file.metadata()?.modified()
}

/// Takes the window a pid names once its pending import has settled. The
/// requesting context only names a project, never that window.
fn exclusive_window<'a>(
    studio: &ConnectedStudio,
    affected: &[automation::BoundContext],
    bridge: &'a BridgeServer,
    operation: &'static str,
) -> Result<RuntimeGateGuard<'a>> {
    if let Some(target) = affected.first() {
        automation::reconcile::import_settle::yield_to_close(target, false, None)?;
    }
    bridge
        .acquire_runtime_gate_within(
            &studio.runtime_id,
            operation,
            None,
            Some(Duration::from_secs(10)),
        )?
        .with_context(|| {
            format!(
                "Studio (pid {}) is busy. Retry when its current operation finishes.",
                studio.pid
            )
        })
}

fn save_studio(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Result<Value> {
    let pid = parameters.get("pid").and_then(Value::as_u64);
    if pid.is_none() {
        let _selection = select_bridge_context(context, bridge);
        bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
    }
    let studio = connected_edit_studios(bridge)
        .into_iter()
        .find(|studio| match pid {
            Some(pid) => u64::from(studio.pid) == pid,
            None => context.runtime_id.as_ref() == Some(&studio.runtime_id),
        })
        .with_context(|| match pid {
            Some(pid) => format!("No connected Studio has the pid {pid}; `rbx cs` lists them"),
            None => "The selected Studio is not connected; nothing was saved".to_string(),
        })?;
    let _gate = pid
        .map(|_| {
            let affected = state.contexts_for_runtime(&studio.runtime_id);
            exclusive_window(&studio, &affected, bridge, "studio-save")
        })
        .transpose()?;
    // The plugin also learns here of the changes that only leave an undo step.
    let place = studio_state_within(bridge, &studio.runtime_id, bridge_wait_seconds)?;
    let note = parameters["note"].as_str();
    if studio.local && note.is_some() {
        bail!("This place is a file, and only a place on Roblox has a version history for a note");
    }
    if place["teamCreate"] == true && note.is_none() {
        return Ok(json!({
            "ok": true,
            "persistence": "teamCreate",
            "note": "Roblox has every edit already; there is nothing to save",
        }));
    }
    if !studio.local {
        let arguments = note.map_or(json!({}), |note| json!({ "notes": note }));
        let mut saved = crate::studio::automation::roblox_tools::call(
            bridge,
            &studio.runtime_id,
            "save_place",
            &arguments,
        )
        .context("`rbx publish` saves this place on Roblox too, for the players as well")?;
        let mut saved = saved["result"].take();
        let done = matches!(saved["status"].as_str(), Some("Saved" | "NotNeeded"));
        saved["ok"] = json!(done);
        return Ok(saved);
    }
    save_local_studio(&studio, bridge)?;
    Ok(json!({ "ok": true, "file": studio.target.file, "persistence": "saved" }))
}

/// An unattended update closes no Studio and ends no request: it is refused
/// while a Studio is connected or the daemon serves anything but this.
fn update_studios_result(parameters: &Value, bridge: &BridgeServer) -> Result<Value> {
    let action = parameters.get("localAction").and_then(Value::as_str);
    if action == Some(crate::app::update::END_WHEN_SERVED) {
        return Ok(end_when_served(bridge));
    }
    if action != Some(crate::app::update::NO_STUDIO) {
        return prepare_studios_for_update(parameters, bridge);
    }
    let connected = bridge.list_bridge_clients().len();
    if connected > 0 {
        bail!(
            "{connected} Studio runtime(s) are connected; the update waits until Studio is closed"
        );
    }
    let own = automation::opcode_by_id(op::UPDATE_STUDIOS).map_or("unknown", |own| own.name);
    if let Some((operation, _)) = crate::daemon::memory::active_requests()
        .into_iter()
        .find(|(operation, _)| *operation != own)
    {
        bail!("The daemon is running {operation}; the update waits until it has ended");
    }
    Ok(json!({ "reopenTargets": [], "localPlaces": 0, "leftOpen": 0 }))
}

fn end_when_served(bridge: &BridgeServer) -> Value {
    use crate::daemon::{memory, renewal};

    let own = operation_name(op::UPDATE_STUDIOS);
    let works = |operation: &str| operation != own && !automation::does_nothing(operation);
    let ends = !bridge.works() && memory::stop_serving(Duration::ZERO, works);
    if ends {
        renewal::end_soon();
    }
    let active = memory::active_requests().into_iter();
    let active = active.filter(|(operation, _)| works(operation));
    let active =
        active.map(|(operation, ran)| json!({ "op": operation, "seconds": ran.as_secs() }));
    json!({ "ends": ends, "active": active.collect::<Vec<_>>() })
}

fn prepare_studios_for_update(parameters: &Value, bridge: &BridgeServer) -> Result<Value> {
    let local_action = parameters
        .get("localAction")
        .and_then(Value::as_str)
        .unwrap_or("ask");
    if !matches!(
        local_action,
        "ask" | "leaveOpen" | "saveAndClose" | "terminate"
    ) {
        bail!("localAction must be ask, leaveOpen, saveAndClose, or terminate");
    }
    let runtime_ids = parameters
        .get("runtimeIds")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let mut studios = connected_edit_studios(bridge)
        .into_iter()
        .filter(|studio| {
            runtime_ids
                .as_ref()
                .is_none_or(|runtime_ids| runtime_ids.contains(&studio.runtime_id.as_str()))
        })
        .collect::<Vec<_>>();
    let local_count = studios.iter().filter(|studio| studio.local).count();
    if local_action == "ask" && local_count > 0 {
        bail!(crate::app::update::local_places_need_a_choice(local_count));
    }
    // One order for every update, so that two never wait for each other.
    studios.sort_by(|one, other| one.runtime_id.cmp(&other.runtime_id));
    let lease = bridge.active_request_lease();
    let gates = (studios.iter())
        .map(|studio| {
            let operation = operation_name(op::UPDATE_STUDIOS);
            bridge.acquire_runtime_gate_within(
                &studio.runtime_id,
                operation,
                lease.as_deref(),
                None,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    if local_action == "saveAndClose" {
        for studio in studios.iter().filter(|studio| studio.local) {
            if studio.target.file.is_none() {
                bail!(
                    "A connected local Studio place has no saved file path; leave it open or terminate it without saving"
                );
            }
            save_local_studio(studio, bridge)?;
        }
    }
    let mut closed: Vec<automation::OpenStudio> = Vec::new();
    let mut left_open = 0usize;
    for (studio, _gate) in studios.into_iter().zip(gates) {
        let stays_open = if studio.local {
            local_action == "leaveOpen"
        } else {
            local_action != "terminate" && has_unsaved_edits(&studio.runtime_id, bridge)
        };
        if stays_open {
            left_open += 1;
            continue;
        }
        if studio.local && local_action == "ask" {
            unreachable!("local Studio ask mode is rejected above");
        }
        let kind = Kind::of(studio.pid);
        if let Err(error) = crate::studio::automation::end_studio(studio.pid) {
            for studio in &closed {
                let _ = workflows::launch_exact_studio(&studio.target, studio.studio);
            }
            return Err(error);
        }
        bridge.retire_runtime(&studio.runtime_id);
        if studio.target.file.is_some()
            || studio.target.game_id.is_some() && studio.target.place_id.is_some()
        {
            closed.push(automation::OpenStudio {
                target: studio.target,
                studio: kind,
                pid: None,
            });
        }
    }
    Ok(json!({
        "reopenTargets": closed,
        "localPlaces": local_count,
        "leftOpen": left_open,
    }))
}

fn validate_unconnected_close_pid(
    pid: u32,
    local_action: Option<&str>,
    running_studio_pids: &[u32],
) -> Result<()> {
    if !running_studio_pids.contains(&pid) {
        bail!("No running Roblox Studio process with pid {pid}");
    }
    if local_action != Some("terminate") {
        bail!(
            "Studio (pid {pid}) has no connected bridge to save through. Use --terminate only to discard unsaved changes."
        );
    }
    Ok(())
}

/// Whether closing this place would lose edits that its file, or Roblox, does
/// not have yet. The plugin of an older Renium cannot tell.
pub(crate) fn has_unsaved_edits(runtime_id: &str, bridge: &BridgeServer) -> bool {
    let changed_at = studio_state_within(bridge, runtime_id, 0.0)
        .ok()
        .and_then(|state| state["changedAt"].as_u64());
    persistence(bridge, Some(runtime_id), changed_at).is_none_or(|label| label == UNSAVED)
}

/// Refuses a close that says nothing of unsaved work or cannot save it.
fn check_close(
    studio: &ConnectedStudio,
    local_action: Option<&str>,
    bridge: &BridgeServer,
) -> Result<()> {
    if studio.local {
        if !matches!(local_action, Some("saveAndClose" | "terminate")) {
            bail!(
                "Closing a local Studio place requires --save or --terminate so Renium never guesses whether to keep unsaved work"
            );
        }
        if local_action == Some("saveAndClose") && studio.target.file.is_none() {
            bail!(no_place_file(studio.pid));
        }
    } else if local_action == Some("saveAndClose") && has_unsaved_edits(&studio.runtime_id, bridge)
    {
        bail!(
            "This place is on Roblox and has no file to save its edits to, so it stays open. `rbx pl` brings them into the project files, or `rbx publish` saves them on Roblox, for the players too; then `rbx sx` closes it"
        );
    }
    Ok(())
}

/// Records for a project which place closed. One of another project, where
/// its commands went with `--place`, does not become its own.
fn remember_closed(
    context: &automation::BoundContext,
    state: &automation::State,
    open: automation::OpenStudio,
) {
    let own_place = bound_context::own_place(state, context).ok().flatten();
    let own = own_place.or_else(|| state.studio_target(context));
    let is_own = own.is_none_or(|own| crate::studio::headless::same_place(&own, &open.target))
        || (open.target.file.as_deref()).is_some_and(|file| owns_file(context, state, file));
    if is_own {
        state.remember_studio(context, open);
    }
}

fn close_studio_by_pid(
    pid: u32,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Result<Value> {
    let local_action = parameters.get("localAction").and_then(Value::as_str);
    if let Some(studio) = connected_edit_studios(bridge)
        .into_iter()
        .find(|studio| studio.pid == pid)
    {
        check_close(&studio, local_action, bridge)?;
        let affected = state.contexts_for_runtime(&studio.runtime_id);
        // A forced close must still work when a request to this window is
        // stuck. A save, on the other hand, needs exclusive access.
        let _gate = if local_action == Some("terminate") {
            if let Some(target) = affected.first() {
                automation::reconcile::import_settle::yield_to_close(target, true, None)?;
            }
            None
        } else {
            Some(exclusive_window(
                &studio,
                &affected,
                bridge,
                "studio-close",
            )?)
        };
        if !affected.is_empty() {
            let stop = crate::app::profile::span("close Studio: stop Live Sync");
            for affected_context in &affected {
                state.live_sync().stop(affected_context.id);
            }
            drop(stop);
        }
        if studio.local && local_action == Some("saveAndClose") {
            save_local_studio(&studio, bridge)?;
        }
        let open = automation::OpenStudio {
            target: studio.target.clone(),
            studio: Kind::of(studio.pid),
            pid: None,
        };
        for affected_context in &affected {
            remember_closed(affected_context, state, open.clone());
        }
        state.clear_studio_launch(studio.pid);
        let end = crate::app::profile::span("close Studio: end its process");
        crate::studio::automation::end_studio(studio.pid)?;
        drop(end);
        let _retire = crate::app::profile::span("close Studio: retire its runtime");
        bridge.retire_runtime(&studio.runtime_id);
        sessions::closed(&studio.runtime_id);
        for affected_context in &affected {
            state.clear_context_runtime(affected_context.id);
        }
        return Ok(json!({
            "closed": true,
            "pid": studio.pid,
            "reopenTarget": studio.target,
        }));
    }
    validate_unconnected_close_pid(
        pid,
        local_action,
        &crate::studio::diagnosis::studio_process_ids(),
    )?;
    let end = crate::app::profile::span("close Studio: end its process");
    crate::studio::automation::end_studio(pid)?;
    drop(end);
    Ok(json!({ "closed": true, "pid": pid, "connected": false }))
}

fn close_studio(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Result<Value> {
    if let Some(raw_pid) = parameters.get("pid").and_then(Value::as_u64) {
        let pid = u32::try_from(raw_pid).context("Studio pid out of range")?;
        return close_studio_by_pid(pid, parameters, state, bridge);
    }
    let _selection = select_bridge_context(context, bridge);
    let find = crate::app::profile::span("close Studio: find its process and place");
    bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    if context.runtime_id.as_deref() != Some(info.runtime_id.as_str()) {
        bail!("Studio close target does not match the selected runtime; no Studio was closed");
    }
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
    let file = local_place_path_for_pid(pid).filter(|path| path.is_file());
    drop(find);
    let game_id = info.game_id.filter(|id| *id > 0).or(context.game_id);
    let place_id = info.place_id.filter(|id| *id > 0).or(context.place_id);
    let local_action = parameters.get("localAction").and_then(Value::as_str);
    let unpublished = !matches!(
        (game_id, place_id),
        (Some(game), Some(place)) if game > 0 && place > 0
    );
    let studio = ConnectedStudio {
        pid,
        runtime_id: info.runtime_id.clone(),
        local: file.is_some() || unpublished,
        target: automation::StudioReopenTarget {
            file,
            game_id,
            place_id,
        },
    };
    check_close(&studio, local_action, bridge)?;
    let stop = crate::app::profile::span("close Studio: stop Live Sync");
    state.live_sync().stop(context.id);
    drop(stop);
    if studio.local && local_action == Some("saveAndClose") {
        save_local_studio(&studio, bridge)?;
    }
    let open = automation::OpenStudio {
        target: studio.target.clone(),
        studio: Kind::of(pid),
        pid: None,
    };
    remember_closed(context, state, open);
    state.clear_studio_launch(pid);
    let end = crate::app::profile::span("close Studio: end its process");
    crate::studio::automation::end_studio(pid)?;
    drop(end);
    let _retire = crate::app::profile::span("close Studio: retire its runtime");
    bridge.retire_runtime(&studio.runtime_id);
    sessions::closed(&studio.runtime_id);
    state.clear_context_runtime(context.id);
    Ok(json!({ "closed": true, "pid": pid, "reopenTarget": studio.target }))
}

/// What `rbx ro` opens and why, first found: the given file or place, the
/// file or place `--place` pins, Live Sync's place, the project's bound ids,
/// the place last opened or closed, then Live Sync's paired file. `None`
/// leaves the project's place file. `clients` are the Studios connected now.
fn reopen_target_with(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    clients: &[Value],
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Option<(automation::StudioReopenTarget, &'static str, bool)>> {
    let text = |key: &str| parameters.get(key).and_then(Value::as_str);
    let file_target = |file: &str| automation::StudioReopenTarget {
        file: Some(crate::system::files::place_file_path(&bound_context::path(
            context,
            PathBuf::from(file),
        ))),
        game_id: None,
        place_id: None,
    };
    let mut place_target =
        |place: &str, pass: &str| -> Result<Option<(automation::StudioReopenTarget, bool)>> {
            let Some((game_id, place_id)) = automation::published_place(place) else {
                return Ok(None);
            };
            let (game_id, from_lookup) =
                match game_id.or_else(|| known_universe(place_id, context, state, clients)) {
                    Some(game_id) => (game_id, false),
                    None => match lookup(place_id) {
                        Ok(game_id) if game_id > 0 => {
                            state.remember_universe(place_id, game_id);
                            (game_id, true)
                        }
                        Ok(game_id) => {
                            return Err(automation::unknown_universe_error(
                                place_id,
                                pass,
                                &anyhow::anyhow!("Roblox returned invalid universe id {game_id}"),
                            ));
                        }
                        Err(error) => {
                            return Err(automation::unknown_universe_error(place_id, pass, &error));
                        }
                    },
                };
            Ok(Some((
                automation::StudioReopenTarget {
                    file: None,
                    game_id: Some(game_id),
                    place_id: Some(place_id),
                },
                from_lookup,
            )))
        };
    let place_id = context.place_id.filter(|id| *id > 0);
    let bound = match (context.game_id.filter(|id| *id > 0), place_id) {
        (Some(game_id), Some(place_id)) => Some((game_id, place_id)),
        _ => automation::published_selector(&context.selector)
            .filter(|(_, selected)| place_id.is_none_or(|place_id| place_id == *selected)),
    };
    Ok(if let Some(file) = text("file") {
        Some((file_target(file), "given", false))
    } else if let Some(place) = text("place") {
        let (target, from_lookup) =
            place_target(place, "")?.context("Not a PLACE_ID or UNIVERSE_ID:PLACE_ID")?;
        Some((target, "given", from_lookup))
    } else if let Some(pin) = text("pin") {
        let (target, from_lookup) =
            place_target(pin, "--place ")?.unwrap_or_else(|| (file_target(pin), false));
        Some((target, "--place", from_lookup))
    } else if let Some(target) = state.live_sync().saved_studio_target(context)? {
        Some((target, "live sync", false))
    } else if let Some((game_id, place_id)) = bound {
        let target = automation::StudioReopenTarget {
            file: None,
            game_id: Some(game_id),
            place_id: Some(place_id),
        };
        Some((target, "bound", false))
    } else if let Some(target) = state.studio_target(context) {
        Some((target, "remembered", false))
    } else {
        state.live_sync().saved_local_file(context)?.map(|file| {
            let target = automation::StudioReopenTarget {
                file: Some(file),
                game_id: None,
                place_id: None,
            };
            (target, "paired file", false)
        })
    })
}

/// What `ro --check` answers: the target `ro` would open and why, checked as
/// an open checks it, with nothing opened.
fn check_open(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    clients: &[Value],
) -> Result<Value> {
    check_open_with(
        context,
        parameters,
        state,
        clients,
        &mut automation::lookup_universe_for_place,
    )
}

/// The place `rbx ro` would open for this context, with nothing asked of
/// Roblox.
fn context_place(
    context: &automation::BoundContext,
    state: &automation::State,
    clients: &[Value],
) -> Option<automation::StudioReopenTarget> {
    let selector = context.selector.as_str();
    let pins = automation::published_place(selector).is_some()
        || Path::new(selector).is_absolute() && Path::new(selector).is_file();
    let parameters = json!({ "pin": pins.then_some(selector) });
    let lookup = &mut |_| bail!("The universe is not known");
    let check = check_open_with(context, &parameters, state, clients, lookup).ok()?;
    serde_json::from_value(check["target"].clone())
        .ok()
        .filter(|target| crate::studio::target::selects(selector, target, Path::new(&context.root)))
}

fn diagnose_context(context_id: u64, state: &automation::State, bridge: &BridgeServer) -> Value {
    let clients = bridge.list_bridge_clients();
    let Some(context) = state.context(context_id) else {
        return crate::studio::diagnosis::diagnose(&clients, None, Path::new("."), "");
    };
    diagnose_place(&context, Some(state), &clients)
}

fn diagnose_place(
    context: &automation::BoundContext,
    state: Option<&automation::State>,
    clients: &[Value],
) -> Value {
    let place = state.and_then(|state| context_place(context, state, clients));
    let root = Path::new(&context.root);
    let mut diagnosis =
        crate::studio::diagnosis::diagnose(clients, place.as_ref(), root, &context.selector);
    if crate::studio::diagnosis::is_closed(&diagnosis)
        && let Some(lost) = crate::daemon::shortage::lost(root)
        && let Some(verdict) = diagnosis["verdict"].as_str()
    {
        diagnosis["verdict"] = json!(format!("{verdict} {lost}"));
    }
    diagnosis
}

fn check_open_with(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    clients: &[Value],
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Value> {
    let Some((target, reason, _)) =
        reopen_target_with(context, parameters, state, clients, lookup)?
    else {
        let project = Path::new(&context.project);
        let _selection =
            crate::app::context::select_automation_for_thread(None, project.to_path_buf(), None);
        let target = workflows::resolve_studio_file(None, Some(project), false)?.map(|file| {
            automation::StudioReopenTarget {
                file: Some(file),
                game_id: None,
                place_id: None,
            }
        });
        return Ok(open_status(target, "project file", clients));
    };
    if let Some(file) = target.file.as_deref() {
        workflows::resolve_studio_file(Some(file), None, false)?;
    }
    Ok(open_status(Some(target), reason, clients))
}

fn open_status(
    target: Option<automation::StudioReopenTarget>,
    reason: &str,
    clients: &[Value],
) -> Value {
    let mut result =
        json!({"ok":true,"target":target,"reason":reason,"alreadyOpen":false,"connected":false});
    let Some(target) = target else { return result };
    let pid = if let Some(file) = &target.file {
        workflows::studio_pid_with_file_open(file)
    } else {
        target
            .game_id
            .zip(target.place_id)
            .and_then(|(game, place)| workflows::starting_published_studio(game, place, clients))
            .and_then(|v| v["pid"].as_u64())
            .and_then(|pid| u32::try_from(pid).ok())
    };
    if let Some(pid) = pid {
        result["pid"] = json!(pid);
        result["alreadyOpen"] = json!(true);
    }
    let matched = clients.iter().find(|c| {
        c["role"] == "edit"
            && if target.file.is_some() {
                pid.is_some_and(|p| c["pid"] == p)
            } else {
                target.place_id.is_some_and(|p| c["placeId"] == p)
                    && target.game_id.is_none_or(|g| c["gameId"] == g)
            }
    });
    if let Some(client) = matched {
        result["alreadyOpen"] = json!(true);
        result["connected"] = json!(true);
        result["pid"] = client["pid"].clone();
        result["runtimeId"] = client["runtimeId"].clone();
    }
    result
}

/// What `ro --check` answers when no daemon runs: what `ro` would open with
/// no Studio connected, read from the project's files without writing any.
/// Without the daemon only a matching process can be detected.
pub(crate) fn offline_open_check_with(
    project: Option<&Path>,
    parameters: &Value,
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Value> {
    let state = automation::State::default();
    let scope = crate::daemon::bind_scope(op::STUDIO_OPEN, parameters);
    let request = crate::daemon::bind_request(crate::daemon::daemon_project_root(project), &scope)?;
    let bound = bound_context::bind_offline(&state, &request)
        .map_err(|failure| automation::DaemonFailure::from(failure.0))?;
    let context = bound["id"]
        .as_u64()
        .and_then(|id| state.context(id))
        .context("The project bound without a context")?;
    let mut answer = check_open_with(&context, parameters, &state, &[], lookup)?;
    answer["daemon"] = json!(false);
    Ok(answer)
}

fn open_studio(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Result<Value> {
    open_studio_with(
        context,
        parameters,
        state,
        bridge,
        &mut automation::lookup_universe_for_place,
    )
}

fn open_studio_with(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Value> {
    let clients = bridge.list_bridge_clients();
    if parameters.get("check").and_then(Value::as_bool) == Some(true) {
        return check_open_with(context, parameters, state, &clients, lookup);
    }
    let asked = Kind::named(parameters);
    let Some((target, reason, from_lookup)) =
        reopen_target_with(context, parameters, state, &clients, lookup)?
    else {
        let project = Path::new(&context.project);
        let _selection =
            crate::app::context::select_automation_for_thread(None, project.to_path_buf(), None);
        return workflows::launch_studio(None, Some(project), asked.unwrap_or_default(), true);
    };
    if let Some(file) = target.file.as_deref() {
        workflows::resolve_studio_file(Some(file), None, false)?;
    }
    let own_place = bound_context::own_place(state, context)?;
    let own = match (reason, target.file.as_deref()) {
        ("given" | "--place", None) => own_place.as_ref().map_or(reason == "given", |own| {
            own.file.is_none()
                && own.place_id == target.place_id
                && own.game_id.is_none_or(|game| target.game_id == Some(game))
        }),
        ("--place", Some(file)) => owns_file(context, state, file),
        _ => true,
    };
    let studio = asked.unwrap_or_else(|| match reason {
        "given" => Kind::Usual,
        _ => automation::last_studio(Path::new(&context.root), &target),
    });
    let mut result = reuse_or_launch(context, target.clone(), state, bridge, own, studio)?;
    // Only the Studio with the place of the turn ends with it.
    if let (Some(caller), Some(file)) = (crate::daemon::request_caller(), &target.file)
        && copies::is_place(Path::new(&caller.copy), file)
        && let Some(pid) = result["pid"].as_u64()
    {
        line::opened(&caller.copy, u32::try_from(pid)?);
    }
    if own && (from_lookup || universe_confirmed(&target, reason, own_place.as_ref(), &result)) {
        let open = automation::OpenStudio::that_opened(target.clone(), &result);
        state.remember_studio(context, open);
    }
    if let (false, "given", Some(game), Some(place)) =
        (own, reason, target.game_id, target.place_id)
    {
        let note = open_note(parameters, (game, place));
        automation::commands::add_note(&mut result, &note);
    }
    Ok(result)
}

/// Whether a file `--place` pins is the project's own: a file anywhere under
/// the project, or the file it remembers, Live Syncs or is paired with.
fn owns_file(context: &automation::BoundContext, state: &automation::State, file: &Path) -> bool {
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let file = canonical(file);
    if file.starts_with(canonical(Path::new(&context.root))) {
        return true;
    }
    let stored = [
        state.studio_target(context),
        state
            .live_sync()
            .saved_studio_target(context)
            .ok()
            .flatten(),
    ];
    let paired = state.live_sync().saved_local_file(context).ok().flatten();
    stored
        .into_iter()
        .flatten()
        .filter_map(|target| target.file)
        .chain(paired)
        .any(|own| canonical(&own) == file)
}

/// Whether the universe of an opened target is known to be right: a file, a
/// place the project stores, a universe its own place names, or a place a
/// connected Studio has open. A universe typed or bound from `--place` alone
/// is not stored before a Studio confirms it.
fn universe_confirmed(
    target: &automation::StudioReopenTarget,
    reason: &str,
    own_place: Option<&automation::StudioReopenTarget>,
    result: &Value,
) -> bool {
    target.file.is_some()
        || !matches!(reason, "given" | "--place" | "bound")
        || result["alreadyOpen"] == true && result["runtimeId"].is_string()
        || own_place.is_some_and(|own| own.game_id.is_some() && own.game_id == target.game_id)
}

/// The note on a given place that is not the project's: what the project's
/// next commands target instead.
fn open_note(parameters: &Value, (game, place): (i64, i64)) -> String {
    let target = match parameters.get("persistentPin").and_then(Value::as_str) {
        Some(pin) => {
            format!("commands run with the place pin {pin} keep targeting the pinned place")
        }
        None => format!(
            "the project's commands keep targeting its own place, and `--place {place}` before one, as in `rbx --place {place} ps`, takes it there"
        ),
    };
    format!("Place {place} of universe {game} is not this project's; {target}.")
}

/// Reuses a Studio that has the target open or is still starting on it, or
/// launches one. Every launch is recorded by its target; only the project's
/// own place also takes the project's launch slot.
fn reuse_or_launch(
    context: &automation::BoundContext,
    target: automation::StudioReopenTarget,
    state: &automation::State,
    bridge: &BridgeServer,
    own: bool,
    kind: Kind,
) -> Result<Value> {
    // A place file has its turn in `launch_studio`.
    let _turn = (target.file.is_none())
        .then(|| workflows::place_turn(&target))
        .transpose()?;
    let connected = connected_edit_studios(bridge);
    let opened = automation::opened_studio(Path::new(&context.root))
        .filter(|(place, _)| crate::studio::headless::same_place(place, &target))
        .map(|(_, pid)| pid);
    // One that was just killed counts as connected until its memory is gone.
    let mut open = (connected.iter())
        .filter(|studio| studio.target == target && crate::daemon::is_process_alive(studio.pid))
        .map(|studio| (studio.pid, target.clone()))
        .collect::<Vec<_>>();
    if let Some(target_file) = target.file.as_deref()
        && !open.iter().any(|(pid, _)| Some(*pid) == opened)
    {
        let target_file =
            fs::canonicalize(target_file).unwrap_or_else(|_| target_file.to_path_buf());
        // Only Edit windows have a place open: the server and clients of an
        // orphaned test show the same file and must not pass for it.
        let windows = crate::studio::automation::test_processes::edit_window_pids(
            &crate::studio::automation::test_processes::studio_process_table(),
        );
        open.extend(
            (windows.into_iter())
                .filter_map(|pid| local_place_path_for_pid(pid).map(|file| (pid, file)))
                .filter(|(_, file)| {
                    fs::canonicalize(file).unwrap_or_else(|_| file.clone()) == target_file
                })
                .map(|(pid, file)| (pid, workflows::file_target(&file))),
        );
    }
    let is_other = |(pid, _): &(u32, _)| (Some(*pid) != opened, Kind::of(*pid) != kind);
    if let Some((pid, target)) = open.into_iter().min_by_key(is_other) {
        let mut result = json!({
            "ok": true,
            "alreadyOpen": true,
            "pid": pid,
            "target": target,
        });
        if let Some(studio) = connected.iter().find(|studio| studio.pid == pid) {
            result["runtimeId"] = json!(studio.runtime_id);
        }
        return Ok(result);
    }
    if let Some(result) = state.recent_studio_launch(context, &target) {
        return Ok(result);
    }
    if let (None, Some(game_id), Some(place_id)) = (&target.file, target.game_id, target.place_id)
        && let Some(mut starting) =
            workflows::starting_published_studio(game_id, place_id, &bridge.list_bridge_clients())
    {
        starting["target"] = json!(target);
        return Ok(starting);
    }
    let result = launch_target(&target, bridge, kind)?;
    if own {
        state.remember_studio_launch(context, target, result.clone());
    } else {
        state.remember_place_launch(target, result.clone());
    }
    Ok(result)
}

/// A test's stand-in for launching an open target: its answer is the
/// launch's result.
#[cfg(test)]
type TestLaunch = fn(&automation::StudioReopenTarget, Kind) -> Value;

#[cfg(test)]
thread_local! {
    /// The launch stand-in of this test thread. Without one a test's launch
    /// is refused.
    static TEST_LAUNCH: std::cell::Cell<Option<TestLaunch>> = const { std::cell::Cell::new(None) };
}

/// Launches Studio on the target, after the macOS test windows of a local
/// place are closed.
fn launch_target(
    target: &automation::StudioReopenTarget,
    bridge: &BridgeServer,
    studio: Kind,
) -> Result<Value> {
    #[cfg(test)]
    if let Some(launch) = TEST_LAUNCH.get() {
        return Ok(launch(target, studio));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = bridge;
    workflows::refuse_test_launch()?;
    // Studio on macOS opens a window launched beside a running test server as
    // a client of that test, so the place's orphaned test windows go first.
    #[cfg(target_os = "macos")]
    let closed_orphans = target
        .file
        .as_deref()
        .map(|file| {
            let closed = crate::studio::automation::kill_orphans_result(
                bridge,
                Some(&file.to_string_lossy()),
            )["closed"]
                .as_array()
                .map(|closed| {
                    closed
                        .iter()
                        .filter_map(|pid| pid.as_u64().and_then(|pid| u32::try_from(pid).ok()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            workflows::wait_for_studio_processes_to_exit(&closed);
            closed
        })
        .unwrap_or_default();
    #[allow(unused_mut)]
    let mut result = workflows::launch_exact_studio(target, studio)?;
    #[cfg(target_os = "macos")]
    if !closed_orphans.is_empty() {
        result["closedOrphans"] = json!(closed_orphans);
    }
    Ok(result)
}

/// The universe of a published place, from a source that names both for that
/// place: a connected Studio, Live Sync's or the remembered target, the
/// bound project, or the experience's configured places.
fn known_universe(
    place_id: i64,
    context: &automation::BoundContext,
    state: &automation::State,
    clients: &[Value],
) -> Option<i64> {
    let connected = clients
        .iter()
        .map(|client| (client["gameId"].as_i64(), client["placeId"].as_i64()));
    let saved = [
        state
            .live_sync()
            .saved_studio_target(context)
            .ok()
            .flatten(),
        state.studio_target(context),
    ]
    .into_iter()
    .flatten()
    .map(|target| (target.game_id, target.place_id));
    connected
        .chain(saved)
        .chain([(context.game_id, context.place_id)])
        .find_map(|(game, place)| game.filter(|game| *game > 0 && place == Some(place_id)))
        .or_else(|| state.remembered_universe(place_id))
        .or_else(|| {
            crate::project::experience::configured_universe(Path::new(&context.root), place_id)
                .ok()
                .flatten()
        })
}

/// The part of the Live Sync status a reader of `rbx status` acts on:
/// whether it runs, what is pending, what stopped it and some of the files
/// Studio lacks for that.
fn live_sync_summary(status: &Value) -> Option<Value> {
    let object = status.as_object()?;
    if object.get("running").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let mut summary = json!({
        "running": true,
        "pending": object
            .get("pendingPaths")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
    });
    for key in ["syncing", "paused", "resolutionRequired"] {
        if object.get(key).and_then(Value::as_bool) == Some(true) {
            summary[key] = json!(true);
        }
    }
    if object.get("mode").and_then(Value::as_str) == Some("verify") {
        summary["mode"] = json!("verify");
        summary["pushesPaused"] = json!(true);
    }
    for key in ["error", "lastError", "lastErrorAt"] {
        if let Some(value) = object.get(key).filter(|value| !value.is_null()) {
            summary[key] = value.clone();
        }
    }
    let stopped = ["error", "resolutionRequired", "mode"];
    if stopped.iter().any(|key| summary.get(key).is_some())
        && let Some(paths) = object.get("pendingPaths").and_then(Value::as_array)
        && !paths.is_empty()
    {
        summary["notInStudio"] = json!(paths[..paths.len().min(5)]);
    }
    if summary["resolutionRequired"] == json!(true) {
        summary["see"] = json!("rbx lst");
    } else if summary["pending"].as_u64() > Some(0) {
        summary["see"] = json!("rbx lst --details");
    }
    Some(summary)
}

/// The context was bound before its Studio connected; a Studio that matches
/// the project now is attached, as the next command's bind would attach it.
/// False when the match could not be decided: a window name that could not be
/// read, or several Studios that fit.
fn attach_matching_studio(
    context: &mut automation::BoundContext,
    state: Option<&automation::State>,
    bridge: &BridgeServer,
) -> bool {
    if context.runtime_id.is_some() {
        return true;
    }
    let Some(state) = state else {
        return true;
    };
    match bound_context::resolve(state, bridge, context.id) {
        Ok(resolved) => {
            *context = resolved;
            true
        }
        Err(_) => false,
    }
}

/// A status answers within one poll of its wait; a slower one writes the part
/// that held it to the daemon log. `polling` is the number of polls and the
/// slowest bind with selection and inventory with diagnosis among them.
fn log_status_overrun(
    entered: Instant,
    wait: Duration,
    before_wait: Duration,
    waited: Duration,
    polling: (u32, Duration, Duration),
) {
    let total = entered.elapsed();
    if total <= wait + Duration::from_secs(2) {
        return;
    }
    let (polls, slowest_bind, slowest_diagnosis) = polling;
    log_global(
        3,
        format_args!(
            "[renium] status took {} ms with a {} ms wait for a Studio: {} ms before the wait, {} ms in {polls} polls (slowest bind and selection {} ms, slowest inventory and diagnosis {} ms), {} ms after it",
            total.as_millis(),
            wait.as_millis(),
            before_wait.as_millis(),
            waited.as_millis(),
            slowest_bind.as_millis(),
            slowest_diagnosis.as_millis(),
            total.saturating_sub(before_wait + waited).as_millis(),
        ),
    );
}

/// How long an inventory waits for a plugin to connect: one of an open Studio
/// comes back within a second or two of the daemon starting.
fn reconnect_wait(bridge: &BridgeServer) -> Duration {
    let started = crate::daemon::memory::uptime() < Duration::from_secs(3)
        && bridge.list_bridge_clients().is_empty()
        && workflows::a_studio_may_connect();
    Duration::from_secs(if started { 2 } else { 0 })
}

/// Looks whether a Studio has connected until it has or `wait` is over, so
/// that the command which needs it does not ask again and again.
fn poll_connection(wait: Duration, mut connected: impl FnMut() -> bool) {
    let started = Instant::now();
    while !connected() && started.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Says of each client which command has kept it busy for a second or more.
fn note_busy(bridge: &BridgeServer, clients: &mut [Value]) {
    for client in clients {
        let runtime_id = client["runtimeId"].as_str().unwrap_or_default();
        let holder = bridge.runtime_gate_holder(runtime_id);
        if holder.is_some_and(|(_, age)| age >= Duration::from_secs(1)) {
            client["busy"] = json!(bridge.busy_with(runtime_id));
        }
    }
}

/// The state Studio tells, asked again until the wait is over where the caller
/// waits for its turn.
fn studio_state_within(bridge: &BridgeServer, runtime_id: &str, seconds: f64) -> Result<Value> {
    let wait = if presence::waits_for_turn(seconds) {
        Duration::from_secs_f64(seconds.max(0.0))
    } else {
        Duration::ZERO
    };
    let deadline = Instant::now() + wait;
    loop {
        let answer = bridge.call_for_runtime_with_timeout(
            "getStudioState",
            json!({}),
            BridgeTarget::Edit,
            runtime_id,
            Some(Duration::from_secs(2)),
        );
        match &answer {
            Err(error)
                if crate::studio::bridge::is_response_timeout(error)
                    && Instant::now() < deadline => {}
            _ => return answer,
        }
    }
}

/// Studio tells every Edit window that the test ended when that of any Studio
/// did. One whose windows still run goes on.
fn keep_running(bridge: &BridgeServer, runtime_id: &str, clients: &[Value], state: &mut Value) {
    let has_test_window = clients.iter().any(|client| {
        client["role"] == "play-server" && client["launchEditRuntimeId"] == runtime_id
    });
    if state["playRunning"] == false
        && has_test_window
        && crate::studio::automation::test_goes_on(bridge, runtime_id)
    {
        state["playRunning"] = json!(true);
    }
}

/// What the processes of a project's Studios hold, and what of them Renium can
/// use natively.
/// `pids` are the Edit windows, `windows` also those of their Plays.
fn note_processes(result: &mut Value, pids: Vec<u32>, windows: &[u32]) {
    if let Some(memory) = crate::daemon::shortage::known(windows) {
        result["memory"] = json!(memory);
    }
    if pids.len() == 1 {
        result["nativeOperations"] = crate::studio::native::serializer::probes::cached(pids[0]);
    } else if !pids.is_empty() {
        result["nativeSessions"] = json!(
            pids.into_iter()
                .map(crate::studio::native::serializer::probes::cached)
                .collect::<Vec<_>>()
        );
    }
}

fn studio_status_result(
    context: &automation::BoundContext,
    parameters: &Value,
    state: Option<&automation::State>,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Value {
    let entered = Instant::now();
    let bridge_wait_seconds = parameters["bridgeWaitSeconds"]
        .as_f64()
        .unwrap_or(bridge_wait_seconds)
        .min(automation::client::MAX_BRIDGE_WAIT_SECONDS);
    let wait = Duration::from_secs_f64(bridge_wait_seconds.max(0.0));
    let (mut before_wait, mut waited) = (Duration::ZERO, Duration::ZERO);
    let (mut polls, mut slowest_bind, mut slowest_diagnosis) =
        (0u32, Duration::ZERO, Duration::ZERO);
    let all = parameters.get("all").and_then(Value::as_bool) == Some(true);
    let mut context = context.clone();
    let attach =
        |context: &mut automation::BoundContext| attach_matching_studio(context, state, bridge);
    let select_clients = |context: &automation::BoundContext| {
        let clients = bridge.list_bridge_clients();
        if all {
            clients
        } else {
            bound_context::context_clients(clients, context)
        }
    };
    let has_edit_client = |clients: &[Value]| clients.iter().any(|client| client["role"] == "edit");
    let mut clients = select_clients(&context);
    let mut diagnosis = None;
    let mut note = presence::WaitNote::new();
    let mut window = crate::daemon::questions::AtStart::new();
    if !has_edit_client(&clients) {
        let reconnect = reconnect_wait(bridge);
        if !reconnect.is_zero()
            && !crate::studio::diagnosis::is_closed(&diagnose_place(&context, state, &[]))
        {
            bridge.wait_for_ready_channels_for_target(1, reconnect, BridgeTarget::Edit);
        }
        before_wait = entered.elapsed();
        let deadline = Instant::now() + wait;
        loop {
            polls += 1;
            let poll_started = Instant::now();
            let decided = attach(&mut context);
            clients = select_clients(&context);
            slowest_bind = slowest_bind.max(poll_started.elapsed());
            if has_edit_client(&clients) {
                break;
            }
            let diagnosis_started = Instant::now();
            let connected = bridge.list_bridge_clients();
            let current = diagnose_place(&context, state, &connected);
            slowest_diagnosis = slowest_diagnosis.max(diagnosis_started.elapsed());
            // An undecided match says nothing about the connected Studios, so
            // none of them counts as belonging elsewhere.
            let elsewhere: &[Value] = if decided { &connected } else { &[] };
            let waiting = crate::studio::diagnosis::worth_waiting(
                &current,
                elsewhere,
                context.runtime_id.is_none(),
            );
            if waiting && Instant::now() < deadline {
                note.tell(|| crate::studio::diagnosis::awaited(&current, bridge_wait_seconds));
                window.tell_of(&current);
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            // A Studio that connected after this poll's bind is in the
            // inventory the answer was decided on; it is matched first.
            attach(&mut context);
            clients = select_clients(&context);
            if !has_edit_client(&clients) {
                diagnosis = Some(current);
            }
            break;
        }
        waited = entered.elapsed().saturating_sub(before_wait);
    }
    let context = &context;
    let mut result = json!({
        "studios": bound_context::studio_candidates_from(&clients, ""),
        "clients": clients,
        "selected": context.runtime_id,
    });
    if let Some(diagnosis) = diagnosis {
        result["diagnosis"] = diagnosis;
    }
    let mut clients = result["clients"].as_array().cloned().unwrap_or_default();
    let has_edit = has_edit_client(&clients);
    let studio_state = if let Some(runtime_id) = context.runtime_id.as_deref().filter(|_| has_edit)
    {
        match studio_state_within(bridge, runtime_id, bridge_wait_seconds) {
            Ok(mut state) => {
                keep_running(bridge, runtime_id, &clients, &mut state);
                Some(state)
            }
            Err(error) => {
                result["stateError"] = json!(format!("{error:#}"));
                None
            }
        }
    } else {
        None
    };
    let controller_play_running = studio_state
        .as_ref()
        .and_then(|state| state.get("playRunning"))
        .and_then(Value::as_bool);
    let controller_play_starting = studio_state
        .as_ref()
        .and_then(|state| state.get("playStarting"))
        .and_then(Value::as_bool);
    // The observation can identify a newer session than the initial inventory.
    bridge.retain_current_clients(&mut clients);
    if controller_play_running == Some(false) && controller_play_starting == Some(false) {
        clients.retain(|client| client["role"] == "edit");
    }
    let pids = |edit_only: bool| {
        let clients = clients.iter();
        let clients = clients.filter(|client| !edit_only || client["role"] == "edit");
        let mut pids = clients
            .filter_map(|client| u32::try_from(client["pid"].as_u64()?).ok())
            .collect::<Vec<_>>();
        pids.sort_unstable();
        pids.dedup();
        pids
    };
    note_processes(&mut result, pids(true), &pids(false));
    note_busy(bridge, &mut clients);
    crate::studio::diagnosis::note_outdated(&mut clients);
    result["clients"] = json!(clients);
    let mut available = Vec::new();
    if has_edit {
        available.push("Edit");
    }
    if clients.iter().any(|client| client["role"] == "play-server") {
        available.push("Server");
    }
    if clients.iter().any(|client| client["role"] == "play-client") {
        available.push("Client");
    }
    result["availableDataModels"] = json!(available);
    // The Edit DataModel remains stopped during a separate server test. Once its
    // current server connects, the launch is running even if the controller still reports starting.
    let has_server = clients.iter().any(|client| client["role"] == "play-server");
    result["playState"] = json!(if controller_play_starting == Some(true) && !has_server {
        "starting"
    } else if controller_play_running == Some(true) {
        "running"
    } else if controller_play_running == Some(false) && controller_play_starting == Some(false) {
        "stopped"
    } else {
        "unknown"
    });
    let mut changed_at = None;
    if let Some(state) = studio_state {
        for key in ["teamCreate", "placeVersion", "graphics"] {
            if let Some(value) = state.get(key).filter(|value| !value.is_null()) {
                result[key] = value.clone();
            }
        }
        if let Some(runtime_id) = context.runtime_id.as_deref() {
            bridge.status_of_runtime(runtime_id, &state, &mut result);
            if let Some(publish) = crate::project::publish::progress(runtime_id) {
                result["publish"] = json!(publish);
            } else if let Some(asks) = asked_of_a_command(bridge, runtime_id) {
                result["window"] = json!(asks);
            }
        }
        changed_at = state["changedAt"].as_u64();
        result["studioState"] = state;
    }
    if has_edit && let Some(label) = persistence(bridge, context.runtime_id.as_deref(), changed_at)
    {
        result["persistence"] = json!(label);
    }
    let orphans = orphan_summaries(&bridge.list_bridge_clients(), context.runtime_id.as_deref());
    if !orphans.is_empty() {
        result["orphans"] = json!(orphans);
    }
    log_status_overrun(
        entered,
        wait,
        before_wait,
        waited,
        (polls, slowest_bind, slowest_diagnosis),
    );
    result
}

fn creator_operation_result(
    operation: u16,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Result<Value> {
    bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
    let method = match operation {
        op::ASSET_INSERT => "insertAsset",
        op::GENERATE_MODEL => "generateModel",
        op::JOB_STATUS => "creatorJob",
        _ => unreachable!(),
    };
    if matches!(operation, op::ASSET_INSERT | op::GENERATE_MODEL) {
        keeps_out_of_undo(bridge);
    }
    let wait_seconds = if operation == op::JOB_STATUS {
        parameters
            .get("waitSeconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    } else {
        0.0
    };
    if !wait_seconds.is_finite() || !(0.0..=120.0).contains(&wait_seconds) {
        bail!("job-status waitSeconds must be from 0 through 120")
    }
    let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds);
    loop {
        let result = bridge.call_for_target(method, parameters.clone(), BridgeTarget::Edit)?;
        ensure_plugin_api_ok(&result)?;
        let status = result.get("status").and_then(Value::as_str);
        if operation != op::JOB_STATUS || status != Some("running") || Instant::now() >= deadline {
            return Ok(result);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn select_bridge_context(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
) -> bound_context::Selection {
    select_bridge_context_for_request(context, bridge, false)
}

/// A request that works inside one play runtime holds only that runtime's
/// gate, so it runs beside Live Sync and other requests of its Studio;
/// clearing the pins they share would reroute their calls mid-flight.
pub(crate) fn select_bridge_context_for_request(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    keep_pins: bool,
) -> bound_context::Selection {
    let selection = bound_context::select_for_thread(context);
    if !keep_pins {
        bridge.clear_runtime_pins();
        if let Some(runtime_id) = context.runtime_id.as_deref() {
            bridge.pin_runtime(BridgeTarget::Edit, runtime_id);
        }
    }
    selection
}

/// Whether only a merge can have Studio take `edit`.
fn needs_a_merge(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    edit: &SentEdit,
    leased: Option<&reconcile::LeasedBaseline<'_>>,
) -> Result<bool> {
    let goes = leased.map(|leased| leased.studio_changed_what_goes(context, edit));
    let synced = synced_files(context, bridge)?;
    let reordered = |path: &Path| leased?.reordered(path);
    let root = Path::new(&context.root);
    Ok(goes.transpose()? == Some(true)
        || edit.names_untold(root, &synced, reordered)?
        || edit.moved_from_elsewhere(root, &synced)?.is_some())
}

/// Has `run` make an edit in Studio, under a lease where a baseline is held.
/// `None` where only a merge can have Studio take the edit.
fn run_edit<'a>(
    context: &automation::BoundContext,
    bridge: &'a BridgeServer,
    (edit, leased): (
        Option<&SentEdit>,
        Option<&mut reconcile::LeasedBaseline<'a>>,
    ),
    run: &dyn Fn(Option<Value>) -> Result<Value>,
) -> Result<Option<Value>> {
    if let Some((edit, leased)) = edit.zip(leased) {
        let answer = leased.run(context, bridge, run)?;
        if answer.is_some() {
            return Ok(answer);
        }
        if needs_a_merge(context, bridge, edit, Some(&*leased))? {
            return Ok(None);
        }
    }
    run(None).map(Some)
}

fn luau_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Result<Value> {
    if let Some(expected) = parameters.get("editRuntimeId").and_then(Value::as_str)
        && context.runtime_id.as_deref() != Some(expected)
    {
        bail!("The session changed. Check `rbx cs` before running the fixture again.");
    }
    let parsed = studio_args::luau(Path::new(&context.root), parameters)?;
    if parsed.player.is_none() || parsed.server {
        let target = if parsed.server {
            BridgeTarget::Server
        } else if parsed.edit {
            BridgeTarget::Edit
        } else {
            BridgeTarget::main_or_client(parsed.client)
        };
        wait_for_play_target(bridge, bridge_wait_seconds, target)?;
    }
    if let Some(owned) = parameters["ownedLaunch"].as_str() {
        let server = bridge.cached_bridge_info_for_target(BridgeTarget::Server)?;
        anyhow::ensure!(
            !owned.is_empty() && server.launch_nonce == owned,
            "Play changed. Check `rbx cs` before running the fixture on another session"
        );
    }
    let edit = sent_edit(parameters)?;
    let by_merge = |leased: Option<reconcile::LeasedBaseline<'_>>| {
        if let Some(leased) = leased {
            leased.follow(context, bridge, (None, &Map::new()), None);
        }
        Ok(answer_by_merge())
    };
    let mut leased = None;
    if let Some(edit) = &edit {
        edit.read_ahead(Path::new(&context.root), synced_files(context, bridge)?);
        let args = automation_push_args(context, &json!({}), false)?;
        leased = reconcile::LeasedBaseline::unasked(context, bridge, &args)?;
        if needs_a_merge(context, bridge, edit, leased.as_ref())? {
            return by_merge(leased);
        }
    }
    let mut chunk = StudioChunk::of(parameters);
    if let Some(chunk) = chunk.as_mut().filter(|_| edit.is_some()) {
        let synced = synced_files(context, bridge)?;
        reconcile::place_targets(&mut chunk.given, &synced, &Default::default())?;
        chunk.placed = Standing::All;
    }
    let step = parsed.runner.keep_alive.is_some()
        && (parsed.server || parsed.client || parsed.player.is_some());
    let run = |chunk: Option<&StudioChunk>, tracking: Option<Value>| {
        let parsed = studio_args::luau(Path::new(&context.root), parameters)?;
        let code = chunk.map_or(parsed.code, |chunk| Some(chunk.text()));
        let parsed = crate::cli::ExecuteLuauArgs {
            tracking,
            code,
            ..parsed
        };
        execute_luau_result(parsed, bridge)
    };
    let sent = (edit.as_ref(), leased.as_mut());
    let ran = run_edit(context, bridge, sent, &|tracking| {
        run(chunk.as_ref(), tracking)
    });
    let Some(mut answer) = ran? else {
        return by_merge(leased);
    };
    if let Some(chunk) = &mut chunk
        && let Some(lost) = answer["results"][0]["lost"].as_array()
    {
        // The files have them elsewhere than Studio since an edit that nobody
        // sent, or Studio placed them itself.
        let services = lost.iter().filter_map(|lost| lost[0].as_str());
        let services = services.map(str::to_owned).collect();
        let synced = synced_files(context, bridge)?;
        let known = reconcile::place_targets(&mut chunk.given, &synced, &services)?;
        chunk.placed = Standing::Of(known);
        let sent = (edit.as_ref(), leased.as_mut());
        let ran = run_edit(context, bridge, sent, &|tracking| {
            run(Some(&*chunk), tracking)
        });
        match ran?.filter(|answer| !answer["results"][0]["lost"].is_array()) {
            Some(ran) => answer = ran,
            None => return by_merge(leased),
        }
    }
    let outcome = answer.pointer_mut("/results/0");
    let took = reconcile::Took::told(true, outcome.and_then(Value::as_object_mut));
    let refused = !answer["results"][0]["refused"].is_null();
    if let Some(edit) = edit
        && took_edit(&answer)
    {
        let synced = synced_files(context, bridge)?;
        let taken = reconcile::TakenFiles::by_edit(context, synced, (edit, took));
        if let Some(leased) = leased.take() {
            let proof = leased.proof_left();
            leased.follow(context, bridge, (proof, &Map::new()), Some(taken));
        }
    }
    if let Some(leased) = leased.filter(|_| refused) {
        leased.follow(context, bridge, (None, &Map::new()), None);
    }
    if step {
        crate::studio::automation::attach_script_notes(&mut answer, Path::new(&context.root));
    }
    Ok(answer)
}

/// The service whose edits a running Play shows.
const INTERFACE: &str = "StarterGui";

fn push_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    reviewed: bool,
) -> Result<Value> {
    IMPORT_REPLY_PARAMETERS.with(|slot| *slot.borrow_mut() = Some(parameters.clone()));
    let _reply = crate::system::files::OnDrop::new(|| {
        IMPORT_REPLY_PARAMETERS.with(|slot| slot.borrow_mut().take());
    });
    bridge.wait_for_all_target(bridge_wait_seconds, BridgeTarget::Main)?;
    let mut args = {
        let _span = crate::app::profile::span("push arguments");
        automation_push_args(context, parameters, reviewed)?
    };
    let edited = args.edited_values.clone();
    let named = edited.iter().flat_map(|edit| &edit.ids);
    let named = named.collect::<HashSet<_>>();
    let added = args
        .target_settings_ids
        .iter()
        .filter(|id| !named.contains(id));
    let added = added.cloned().collect::<Vec<_>>();
    let of_interface = !args.target_settings_ids.is_empty()
        && automation::reconcile::services_named(context, &args)? == [INTERFACE];
    let root = Path::new(&context.root);
    let mut by_id = None;
    if let Some(edit) = &args.sent_edit {
        edit.read_ahead(root, synced_files(context, bridge)?);
        by_id = edit.moved_from_elsewhere(root, &synced_files(context, bridge)?)?;
    }
    let is_by_id = by_id.is_some();
    if let Some(NamesakesNotPlaced { files, ids }) = by_id {
        (args.changed_paths, args.target_settings_ids) = (files, ids);
        (args.only_named, args.exact_target_ids) = (true, false);
        args.edited_values.clear();
        args.sent_edit = None;
    }
    let undone = args.sent_edit.as_ref().map(|edit| edit.merged_from(root));
    args.merged_from = undone.transpose()?.flatten().map(Arc::new);
    let _listed = ListedOnce::begin();
    let nowhere =
        crate::automation::reconcile::follow_before_push(context, bridge, &mut args, false)?;
    if args.verify {
        let summary = push_editor_changes_with_warm_bridge(args, bridge)?;
        return Ok(Value::Object(compact_push_summary(
            &summary, parameters, false,
        )));
    }
    let whole = !is_by_id && !push_is_filtered(parameters);
    let delta_services = if whole {
        None
    } else if is_by_id {
        Some(automation::reconcile::services_named(context, &args)?)
    } else {
        let _span = crate::app::profile::span("push delta services");
        selected_push_delta_services(context, &args)?
    };
    let mut read_back = whole || delta_services.is_some();
    let sent = crate::automation::reconcile::retry_where_studio_changed(|| {
        let args = args.clone();
        if whole {
            push_project_replacement(context, bridge, &sync_services(), args)
        } else if let Some(services) = &delta_services {
            push_project_delta(context, bridge, services, args, None)
        } else {
            let mut merged = args.clone();
            let has_entry = args.sent_edit.is_some();
            let is_compared = |error: &anyhow::Error| {
                error.is::<StudioChangedScripts>()
                    || error.is::<ScriptLeft>()
                    || !has_entry
                        && (error.is::<NamesakesNotPlaced>() || error.is::<EditedAreMissing>())
            };
            match crate::automation::reconcile::push_targeted(context, bridge, args) {
                Err(error) if is_compared(&error) => {
                    if error.is::<ScriptLeft>() {
                        automation::reconcile::follow_before_push(
                            context,
                            bridge,
                            &mut merged,
                            true,
                        )?;
                    }
                    if let Ok(left) = error.downcast::<NamesakesNotPlaced>() {
                        merged.changed_paths.extend(left.files);
                        merged.target_settings_ids.extend(left.ids);
                    }
                    let services = automation::reconcile::services_named(context, &merged)?;
                    (merged.only_named, read_back) = (true, true);
                    merged.edited_values.clear();
                    push_project_delta(context, bridge, &services, merged, None)
                }
                sent => sent,
            }
        }
    });
    let mut summary = match sent {
        Err(error) if error.is::<EditedAreMissing>() || error.is::<NamesakesNotPlaced>() => {
            let mut merged = parameters.clone();
            merged["sentEdit"]["merged"] = json!(true);
            if let Some(merged) = merged.as_object_mut() {
                merged.retain(|name, _| !names_a_part(name));
            }
            return push_operation(context, &merged, bridge, bridge_wait_seconds, reviewed);
        }
        sent => sent?,
    };
    let reopened = match crate::automation::reconcile::awaits_recovery(&summary) {
        true => None,
        false => crate::automation::reconcile::reopened_push_context(context, &summary)?,
    };
    let context = reopened.as_ref().unwrap_or(context);
    crate::automation::reconcile::settle_unkept(context, bridge, &mut summary, Vec::new())?;
    if summary.contains_key("unsupportedProperties") {
        crate::automation::reconcile::add_note(
            &mut summary,
            "Studio does not hold what unsupportedProperties names; the files keep it.".into(),
        );
    }
    crate::automation::reconcile::note_sent_again(context, bridge, &mut summary)?;
    let mut result = compact_push_summary(&summary, parameters, read_back);
    if !nowhere.is_empty() {
        let named = crate::automation::reconcile::named_paths(&nowhere);
        crate::automation::reconcile::add_note(
            &mut result,
            format!("Not sent, as neither the files nor the last sync have it: {named}."),
        );
        result.insert(
            "notFound".into(),
            nowhere
                .iter()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .collect(),
        );
    }
    if of_interface
        && result.get("ok") == Some(&Value::Bool(true))
        && let Some(edit) = context.runtime_id.as_deref()
        && let Some(shown) =
            crate::studio::automation::play_edits::show(bridge, edit, &edited, &added)
    {
        result.insert("play".into(), json!(shown));
    }
    Ok(Value::Object(result))
}

fn automation_dispatch_operation(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    reviewed: bool,
) -> Result<Value> {
    if automation_requires_runtime(operation, parameters) && context.runtime_id.is_none() {
        bail!("No Studio runtime is bound to this context");
    }
    // Status is deliberately unqueued. It must not clear the pins of a mutation
    // that runs in the same Studio (or of another simultaneous status request).
    if operation == op::STUDIO_STATUS {
        return Ok(studio_status_result(
            context,
            parameters,
            None,
            bridge,
            bridge_wait_seconds,
        ));
    }
    if matches!(
        operation,
        op::LIVE_START | op::LIVE_STOP | op::LIVE_STATUS | op::RETRY_PENDING | op::DISCARD_PENDING
    ) {
        let _selection = (operation == op::LIVE_START)
            .then(|| select_bridge_context_for_request(context, bridge, false));
        return studio_change_state_result(
            studio_args::live(operation, parameters)?,
            bridge,
            context
                .runtime_id
                .as_deref()
                .context("No bound Edit runtime")?,
        );
    }
    if operation == op::PERFORMANCE_MONITOR
        && crate::studio::automation::monitor::is_edit_request(parameters)
    {
        let _selection = bound_context::select_for_thread(context);
        return crate::studio::automation::monitor::result(
            parameters,
            bridge,
            bridge_wait_seconds,
            Some(
                context
                    .runtime_id
                    .as_deref()
                    .context("No bound Edit runtime")?,
            ),
        );
    }
    let keep_pins =
        play_target_selector(operation, parameters).is_some() || request_edit_runtime().is_some();
    let _selection = select_bridge_context_for_request(context, bridge, keep_pins);
    match operation {
        op::STUDIO_AUDIO => {
            let player = match parameters.get("player") {
                None | Some(Value::Null) => None,
                Some(Value::String(player)) if !player.trim().is_empty() => Some(player.as_str()),
                _ => bail!("Audio player must be a non-empty client name or index"),
            };
            let target = if player.is_some() {
                BridgeTarget::Client
            } else {
                BridgeTarget::Edit
            };
            let pid = bridge.studio_pid_for_selector(target, player)?;
            let action = serde_json::from_value(
                parameters.get("action").cloned().unwrap_or(json!("status")),
            )?;
            crate::studio::audio::command(pid, action)
        }
        op::STUDIO_FPS => {
            let server = parameters
                .get("server")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let player = match parameters.get("player") {
                None | Some(Value::Null) => None,
                Some(Value::String(player)) if !player.trim().is_empty() => Some(player.as_str()),
                _ => bail!("FPS player must be a non-empty client name or index"),
            };
            anyhow::ensure!(
                !(server && player.is_some()),
                "FPS cannot target both --server and --player"
            );
            let target = if server {
                BridgeTarget::Server
            } else if player.is_some() {
                BridgeTarget::Client
            } else {
                BridgeTarget::Edit
            };
            let pid = bridge.studio_pid_for_selector(target, player)?;
            let action: crate::studio::fps::Action = serde_json::from_value(
                parameters.get("action").cloned().unwrap_or(json!("status")),
            )?;
            if target != BridgeTarget::Edit && action.most() > 0 {
                let runtime = bridge.runtime_pin_for_selector(target, player)?.runtime_id;
                return crate::studio::fps::cap_in_test(bridge, runtime, pid, action);
            }
            crate::studio::fps::command(pid, action)
        }
        op::PULL => {
            automation_pull_operation(context, parameters, bridge, bridge_wait_seconds, false)
                .map(|(result, _)| result)
        }
        op::PUSH => push_operation(context, parameters, bridge, bridge_wait_seconds, reviewed),
        op::SET_PROPERTY if parameters.get("editor").and_then(Value::as_bool) == Some(true) => {
            bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
            refuse_direct_edit_during_play(bridge, context, "prop")?;
            Ok(Value::Object(apply_editor_property_with_warm_bridge(
                automation_editor_property_args(context, parameters, reviewed)?,
                bridge,
            )?))
        }
        op::REMOVE if parameters.get("editor").and_then(Value::as_bool) == Some(true) => {
            bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
            refuse_direct_edit_during_play(bridge, context, "del")?;
            Ok(Value::Object(apply_editor_delete_with_warm_bridge(
                automation_editor_delete_args(context, parameters, reviewed)?,
                bridge,
            )?))
        }
        op::MULTI_EDIT => {
            bridge.wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)?;
            keeps_out_of_undo(bridge);
            let result =
                bridge.call_for_target("multiEdit", parameters.clone(), BridgeTarget::Edit)?;
            ensure_plugin_api_ok(&result)?;
            Ok(result)
        }
        op::PLACE_PUBLISH => crate::project::publish::studio_result(context, parameters, bridge),
        op::PLACE_SNAPSHOT => crate::project::publish::snapshot_result(context, parameters, bridge),
        op::LUAU => luau_operation(context, parameters, bridge, bridge_wait_seconds),
        op::CONSOLE => {
            let parsed = studio_args::console(parameters)?;
            if parsed.player.is_none() {
                let target = if parsed.server {
                    BridgeTarget::Server
                } else {
                    BridgeTarget::main_or_client(parsed.client)
                };
                wait_for_play_target(bridge, bridge_wait_seconds, target)?;
            }
            get_console_output_result(&parsed, bridge)
        }
        op::PLAY_START | op::PLAY_STOP => {
            let parsed = studio_args::play(operation, parameters)?;
            #[cfg(windows)]
            let old = parsed.start.then(|| restaged(context, bridge));
            let result = start_stop_play_result(parsed, bridge, &std::thread::sleep);
            #[cfg(windows)]
            let result = result.map(|mut result| {
                if let Some(old) = old.filter(|old| !old.is_empty()) {
                    result["staged"] = json!(old);
                }
                result
            });
            result
        }
        op::SHOT => {
            let parsed = studio_args::shot(Path::new(&context.root), parameters)?;
            if parsed.player.is_none() {
                let target = if parsed.studio {
                    BridgeTarget::Edit
                } else {
                    BridgeTarget::main_or_client(parsed.client)
                };
                wait_for_play_target(bridge, bridge_wait_seconds, target)?;
            }
            let mut answer = shot_result(&parsed, bridge)?;
            crate::studio::automation::attach_script_notes(&mut answer, Path::new(&context.root));
            Ok(answer)
        }
        op::GROUND_MOVES => {
            wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Edit)?;
            let measured = bridge.call_for_selector_with_timeout(
                "groundMoves",
                parameters.clone(),
                BridgeTarget::Edit,
                None,
                Some(Duration::from_secs(20)),
            )?;
            ensure_plugin_api_ok(&measured)?;
            Ok(measured)
        }
        op::PLAY_MODEL => crate::studio::automation::play_model(parameters, bridge),
        op::DEVICE => {
            wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Edit)?;
            crate::studio::automation::device::result(&studio_args::device(parameters)?, bridge)
        }
        op::NETWORK_SIMULATION => {
            crate::studio::automation::network::result(parameters, bridge, bridge_wait_seconds)
        }
        op::RENDER_QUALITY => crate::studio::automation::render_quality::result(
            parameters,
            bridge,
            bridge_wait_seconds,
        ),
        op::PERFORMANCE_MONITOR => crate::studio::automation::monitor::result(
            parameters,
            bridge,
            bridge_wait_seconds,
            None,
        ),
        op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE => {
            package_action_result(operation, parameters, bridge, bridge_wait_seconds)
        }
        op::UI => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            let parsed = studio_args::ui(parameters)?;
            if parameters["read"].is_array() {
                return screen_result(parameters, &parsed, bridge);
            }
            ui_result(&parsed, bridge)
        }
        op::STUDIO_PLUGINS => {
            crate::studio::automation::plugins::plugins_result(parameters, bridge)
        }
        op::PRESS => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            press_result(&studio_args::press(parameters)?, bridge)
        }
        op::TYPE => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            type_result(&studio_args::type_text(parameters)?, bridge)
        }
        op::WAIT => {
            let parsed = studio_args::wait(Path::new(&context.root), parameters)?;
            if let Some(seconds) = fixed_wait_seconds(&parsed.condition) {
                return Ok(json!({ "waitedSeconds": pass_time(bridge, seconds) }));
            }
            if let Some(expected) = parameters.get("editRuntimeId").and_then(Value::as_str)
                && context.runtime_id.as_deref() != Some(expected)
            {
                bail!(
                    "The bound Studio changed after the Play launch (runtime {expected} is no longer selected); the condition was not evaluated"
                );
            }
            if parsed.player.is_none() {
                let target = if parsed.server {
                    BridgeTarget::Server
                } else {
                    BridgeTarget::main_or_client(parsed.client)
                };
                wait_for_play_target(bridge, bridge_wait_seconds, target)?;
            }
            if parsed.shot.is_some() {
                load_view(bridge, parsed.player.as_deref(), parsed.timeout);
            }
            let mut answer = wait_until_result(&parsed, bridge)?;
            if let Some(ran_on) = parameters.get("ranOn") {
                answer["ranOn"] = ran_on.clone();
            }
            Ok(answer)
        }
        op::GOTO => {
            let args = studio_args::goto(parameters)?;
            // Without Play the way over a course is looked for in Edit.
            let walks = args.player.is_some() || args.tp || plays(bridge);
            if walks && args.player.is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            goto_result(&args, bridge, walks)
        }
        op::INPUT => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            let run = |code: &Value| luau_operation(context, code, bridge, bridge_wait_seconds);
            input_result(parameters, bridge, &run)
        }
        op::RECORD_START => {
            let target = if parameters.get("studio").and_then(Value::as_bool) == Some(true) {
                BridgeTarget::Edit
            } else {
                BridgeTarget::main_or_client(
                    parameters.get("client").and_then(Value::as_bool) == Some(true)
                        || parameters.get("player").is_some(),
                )
            };
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, target)?;
            }
            record_start_result(
                parameters,
                bridge,
                Path::new(&context.root),
                bridge_wait_seconds,
            )
        }
        op::RECORD_END => record_end_result(parameters, bridge, Path::new(&context.root)),
        op::ASSET_INSERT | op::GENERATE_MODEL | op::JOB_STATUS => {
            creator_operation_result(operation, parameters, bridge, bridge_wait_seconds)
        }
        op::PLACE_ADD => places::add(context, parameters),
        op::PLACE_RENAME => places::rename(context, parameters),
        op::PLACE_REORDER => places::reorder(context, parameters),
        _ => bail!("Unsupported automation opcode {operation}"),
    }
}

fn automation_retry_is_safe(
    operation: u16,
    parameters: &Value,
    failure: &automation::Failure,
) -> bool {
    failure.0.rt == 1
        && (operation != op::CONSOLE
            || parameters.get("clear").and_then(Value::as_bool) != Some(true))
        && (matches!(
            operation,
            op::STUDIO_STATUS | op::CONSOLE | op::UI | op::JOB_STATUS
        ) || (operation == op::PUSH
            && parameters.get("verify").and_then(Value::as_bool) == Some(true)))
}

fn operation_failure(
    operation: u16,
    parameters: &Value,
    error: anyhow::Error,
) -> automation::Failure {
    // It replaced nothing yet, and a second pull keeps the edit that came
    // between, unless it was told to replace local work.
    let starts_over = operation == op::PULL
        && error.is::<crate::snapshot::export::ProjectFilesChanged>()
        && parameters.get("replaceLocal").and_then(Value::as_bool) != Some(true);
    let mut failure = automation_failure(error);
    if starts_over {
        failure.0.rt = 1;
    }
    if operation == op::PUSH && failure.0.c == "conflict" {
        // Successful rollback preserves the outside edit. Replaying a full
        // replacement against that new baseline would overwrite it again.
        failure.0.rt = 0;
    }
    failure
}

/// What a request answers where it fails. Whatever fails once Studio has
/// closed only follows from that.
fn failure_with(
    operation: u16,
    parameters: &Value,
    context: &automation::BoundContext,
    bridge: &BridgeServer,
) -> impl Fn(anyhow::Error) -> automation::Failure + Copy {
    move |error| {
        let runtime = context.runtime_id.as_deref();
        let closed = runtime.filter(|runtime| {
            operation != op::STUDIO_CLOSE
                && !error.is::<crate::snapshot::export::IncompleteRollback>()
                && bridge.studio_ended(runtime)
        });
        let error = match closed {
            Some(runtime) => {
                log_global(4, format_args!("[renium] Studio closed before: {error:#}"));
                anyhow::anyhow!(bridge.ended_text(runtime, BridgeTarget::Edit))
            }
            None => error,
        };
        operation_failure(operation, parameters, error)
    }
}

fn automation_dispatch_with_retry(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    reviewed: bool,
) -> std::result::Result<Value, automation::Failure> {
    let check_result = |result: Value| {
        let protected_count = result
            .get("protectedWrites")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if !reviewed && matches!(operation, op::PUSH | op::SET_PROPERTY) && protected_count > 0 {
            return Err(automation::Failure::new(
                "rejected",
                "Protected property fallback requires a review receipt",
                false,
                "review-prepare",
            )
            .detail(json!({ "protectedWrites": protected_count })));
        }
        Ok(result)
    };
    let failed = failure_with(operation, parameters, context, bridge);
    let first = automation_dispatch_operation(
        operation,
        context,
        parameters,
        bridge,
        bridge_wait_seconds,
        reviewed,
    )
    .map_err(failed)
    .and_then(check_result);
    match first {
        Err(failure) if automation_retry_is_safe(operation, parameters, &failure) => {
            log_global(
                4,
                format_args!(
                    "[renium] retrying automation op={operation}: {}: {}",
                    failure.0.c, failure.0.m,
                ),
            );
            automation_dispatch_operation(
                operation,
                context,
                parameters,
                bridge,
                bridge_wait_seconds,
                reviewed,
            )
            .map_err(failed)
            .and_then(check_result)
        }
        result => result,
    }
}

/// Sends a place that just opened the files it had taken and was not saved
/// with, or `only_as_synced` those nobody changed since. The answer's note
/// names them, or what a push that did not go through left missing.
pub(super) fn push_lost_work(
    context: &automation::BoundContext,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    only_as_synced: bool,
) -> std::result::Result<Value, automation::Failure> {
    let find = || automation::reconcile::lost_work(context, bridge).map_err(automation_failure);
    let lost = find()?;
    if lost.paths.is_empty() || only_as_synced && !lost.as_synced {
        return Ok(json!({ "ok": true, "unchanged": true }));
    }
    let root = Path::new(&context.root);
    let paths = lost.paths.iter().map(|path| root.join(path));
    let paths = json!(paths.collect::<Vec<_>>());
    let send = |whole: bool| {
        let mut push = json!({ "yes": lost.as_synced, "reviewReport": true });
        if !whole {
            push["changedPaths"] = paths.clone();
        }
        automation_dispatch_managed(
            op::PUSH,
            context,
            &push,
            state,
            bridge,
            bridge_wait_seconds,
            true,
        )
    };
    let alone = automation::reconcile::waits_alone(context, bridge, &lost);
    let whole = alone.map_err(automation_failure)? && lost.as_synced;
    let whole = whole.then(|| send(true));
    // What refuses all of the project may have nothing to do with these files.
    let sent = whole
        .filter(|sent| sent.is_ok())
        .unwrap_or_else(|| send(false));
    let sent = sent.unwrap_or_else(|failure| {
        log_global(
            2,
            format_args!("[renium] lost work was not sent again: {}", failure.0.m),
        );
        Value::Null
    });
    let left = find()?;
    Ok(match left.paths.is_empty() {
        true => json!({ "ok": true, "note": sent["note"] }),
        false => {
            state.first_told_lost(context);
            json!({ "ok": false, "note": left.told() })
        }
    })
}

/// `automation_dispatch_managed`, for a push of everything after what Studio
/// held before and lost: that is no change to review.
fn dispatch_after_lost_work(
    operation: &automation::Opcode,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let pushes_all = operation.id == op::PUSH
        && !push_is_filtered(parameters)
        && !operation.read_only_request(parameters)
        && parameters["yes"] != true;
    let sent = match pushes_all {
        true => push_lost_work(context, state, bridge, bridge_wait_seconds, true)?,
        false => Value::Null,
    };
    let mut result = automation_dispatch_managed(
        operation.id,
        context,
        parameters,
        state,
        bridge,
        bridge_wait_seconds,
        false,
    )?;
    if sent["ok"] == true
        && let (Some(note), Some(result)) = (sent["note"].as_str(), result.as_object_mut())
    {
        crate::automation::reconcile::add_note(result, note.to_string());
        result.remove("unchanged");
        result.remove(NOTHING_SENT);
    }
    Ok(result)
}

pub(super) fn automation_dispatch_managed(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    reviewed: bool,
) -> std::result::Result<Value, automation::Failure> {
    let _listed = ListedOnce::of_request();
    if !names_studio_pid(operation, parameters)
        && let Some(result) = automation::reconcile::import_settle::before_request(
            context, bridge, operation, parameters,
        )
        .map_err(automation_failure)?
    {
        return Ok(result);
    }
    // A source comparison must neither capture/acknowledge a push baseline nor
    // settle file changes that it did not send to Studio.
    if operation == op::PUSH
        && automation::opcode_by_id(operation)
            .is_ok_and(|opcode| opcode.read_only_request(parameters))
    {
        return automation_dispatch_with_retry(
            operation,
            context,
            parameters,
            bridge,
            bridge_wait_seconds,
            false,
        );
    }
    if operation == op::PUSH_LOST {
        // The built stores name the meshes as they stand before this push.
        let built = automation::reconcile::built_stores(context, bridge);
        let unloaded = built.and_then(|stores| load_unsized_meshes(bridge, stores));
        let unloaded = unloaded.map_err(automation_failure)?;
        let mut sent = push_lost_work(context, state, bridge, bridge_wait_seconds, false)?;
        if let (Some(unloaded), Some(sent)) = (unloaded.first(), sent.as_object_mut()) {
            crate::automation::reconcile::add_note(sent, format!("Not loaded: {unloaded}"));
        }
        return Ok(sent);
    }
    if operation == op::STUDIO_SAVE {
        return save_studio(context, parameters, state, bridge, bridge_wait_seconds)
            .map_err(automation_failure);
    }
    if operation == op::STUDIO_CLOSE {
        return close_studio(context, parameters, state, bridge, bridge_wait_seconds)
            .map_err(automation_failure);
    }
    if operation == op::STUDIO_OPEN {
        return open_studio(context, parameters, state, bridge).map_err(automation_failure);
    }
    if operation == op::STUDIO_STATUS {
        let mut result = studio_status_result(
            context,
            parameters,
            Some(state),
            bridge,
            bridge_wait_seconds,
        );
        if let Some(summary) = live_sync_summary(&state.live_sync().status(context.id)) {
            result["liveSync"] = summary;
        }
        if let Some(turn) = in_its_studio(context, bridge, line::told) {
            result["turn"] = json!(turn);
        }
        return Ok(result);
    }
    if operation == op::PLACE_PUBLISH
        && parameters.get("allowPending").and_then(Value::as_bool) != Some(true)
        && let Some(reason) =
            automation::live::unsettled_reason(&state.live_sync().status(context.id), &Value::Null)
    {
        return Err(automation::Failure::new(
            "conflict",
            format!(
                "Live Sync is not settled: {reason}. Let it finish (rbx lst --wait) or pass --allow-pending to publish Studio as it is"
            ),
            false,
            "live-status",
        ));
    }
    if operation == op::PROPERTY_ACCESS {
        let _selection = select_bridge_context(context, bridge);
        return crate::studio::automation::property_access::result(
            parameters,
            context,
            state,
            bridge,
            bridge_wait_seconds,
        )
        .map_err(automation_failure);
    }
    if operation == op::PUSH
        && let Some(result) = left_to_live_sync(context, parameters, state, bridge)
    {
        return Ok(result);
    }
    let edit = edit_beside_live_sync(operation, context, parameters, state.live_sync())
        .map_err(automation_failure)?;
    if edit.as_ref().is_some_and(SentEdit::goes_in_parts) {
        return Ok(answer_by_merge());
    }
    let approved = (operation == op::PUSH)
        .then(|| approved_by_live_sync(context, parameters, state))
        .flatten();
    let parameters = approved.as_ref().unwrap_or(parameters);
    let writes_project = matches!(
        operation,
        op::PULL | op::PLACE_ADD | op::PLACE_RENAME | op::PLACE_REORDER
    );
    let writes_studio_directly = matches!(operation, op::SET_PROPERTY | op::REMOVE)
        && parameters.get("editor").and_then(Value::as_bool) == Some(true);
    let sends = operation == op::PUSH || edit.is_some();
    let pauses_file_watcher = writes_project || writes_studio_directly || sends;
    // A direct edit arrives on a context of its own; only a context attached
    // to the running session can pause it and pull the edit into the files.
    if writes_studio_directly {
        let _ = state.live_sync().attach(context);
    }
    if pauses_file_watcher {
        let _span = crate::app::profile::span("file watcher paused");
        state.live_sync().pause(context.id);
    }
    let push_capture = if sends {
        match capture_sent(edit.as_ref(), context, parameters, state.live_sync()) {
            Ok(captured) => captured,
            Err(error) => {
                state
                    .live_sync()
                    .resume(context.id, std::iter::empty::<PathBuf>());
                return Err(automation_failure(error));
            }
        }
    } else {
        None
    };
    let mut published = None;
    let _running = match operation {
        op::PULL => Some("pl"),
        op::PUSH => Some("ps"),
        _ => None,
    }
    .map(crate::app::context::run_as);
    let selecting = crate::app::profile::span("project selected");
    let _pull_selection = (operation == op::PULL).then(|| select_bridge_context(context, bridge));
    drop(selecting);
    let result = if operation == op::PULL {
        let failed = failure_with(operation, parameters, context, bridge);
        let live = state.live_sync().has_session(context.id);
        let pull = || {
            automation_pull_operation(context, parameters, bridge, bridge_wait_seconds, live)
                .map_err(failed)
        };
        let first = pull();
        let pulled = match first {
            Err(failure) if failure.0.rt == 1 => {
                log_global(
                    4,
                    format_args!(
                        "[renium] retrying pull after {}: {}",
                        failure.0.c, failure.0.m
                    ),
                );
                pull()
            }
            result => result,
        };
        pulled.map(|(result, changes)| {
            published = Some(changes);
            result
        })
    } else {
        automation_dispatch_with_retry(
            operation,
            context,
            parameters,
            bridge,
            bridge_wait_seconds,
            reviewed,
        )
    };
    let mut result = match result {
        Ok(result) => result,
        Err(error) => {
            if pauses_file_watcher {
                state
                    .live_sync()
                    .resume(context.id, std::iter::empty::<PathBuf>());
            }
            return Err(error);
        }
    };
    let _finishing = crate::app::profile::span("file watcher resumed and the answer finished");
    if result.get("ok").and_then(Value::as_bool) != Some(false) {
        let paths = result
            .get("changedPaths")
            .or_else(|| parameters.get("changedPaths"))
            .map(|value| match value {
                Value::Array(values) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                Value::String(value) => value.split(',').map(str::to_string).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        if writes_project {
            if operation == op::PULL {
                let published = published
                    .context("Pull did not return published project changes")
                    .map_err(automation_failure)?;
                let conflicts = published.conflicts.len();
                let synced = published.synced;
                state
                    .live_sync()
                    .reconcile_then_resume(context, bridge, published)
                    .map_err(automation_failure)?;
                note_unpulled(&mut result, conflicts, synced);
            } else {
                state.live_sync().resume(context.id, std::iter::empty());
            }
        } else if sends {
            let sent = push_capture.filter(|_| took_edit(&result));
            if let Some(captured) = sent.and_then(|captured| captured.sent_by(&result)) {
                state
                    .live_sync()
                    .acknowledge_then_resume_with_gate_held(
                        context,
                        bridge,
                        captured,
                        BaselineSide::Pushed,
                    )
                    .map_err(automation_failure)?;
            } else {
                state.live_sync().resume(context.id, std::iter::empty());
            }
        } else if writes_studio_directly {
            pull_direct_edit_into_files(
                context,
                parameters,
                state,
                bridge,
                bridge_wait_seconds,
                &mut result,
            );
        } else if !paths.is_empty() {
            state.live_sync().settle(context.id, paths);
        }
    } else if pauses_file_watcher {
        state
            .live_sync()
            .resume(context.id, std::iter::empty::<PathBuf>());
    }
    tell_persistence(
        operation,
        writes_studio_directly,
        &mut result,
        bridge,
        context.runtime_id.as_deref(),
        parameters,
    );
    note_what_live_sync_wrote(operation, &mut result, || {
        state.live_sync().wrote_lately(context.id)
    });
    if operation == op::PLAY_START && result["outdated"] == false {
        let sync = live_sync_summary(&state.live_sync().status(context.id));
        result["outdated"] = json!(sync.is_some_and(|sync| sync["pending"] != 0));
    }
    Ok(result)
}

/// A pull that brought nothing names the files Live Sync wrote before it.
fn note_what_live_sync_wrote(
    operation: u16,
    result: &mut Value,
    wrote: impl FnOnce() -> Option<String>,
) {
    if operation == op::PULL
        && ["changedPaths", "removedPaths", "keptFiles", "error"]
            .iter()
            .all(|key| result[*key].is_null())
        && let Some(told) = wrote()
        && let Some(result) = result.as_object_mut()
    {
        crate::automation::reconcile::add_note(result, told);
    }
}

/// Puts the staged files of the project where the Studio of `context` looks
/// for them and names those that are old. Only Studio on Windows takes them.
#[cfg(windows)]
fn restaged(context: &automation::BoundContext, bridge: &BridgeServer) -> Vec<String> {
    let program = || {
        let runtime = context.runtime_id.as_deref().unwrap_or_default();
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
        crate::studio::input::process_executable_path(pid)
    };
    crate::cloud::assets::restage(Path::new(&context.root), program)
        .unwrap_or_else(|error| vec![format!("{error:#}")])
}

/// A `prop` or `del` changes Studio without touching the files, and the
/// plugin's change journal is suppressed while the editor transaction runs, so
/// Live Sync's own worker would never see the edit. A session that pulls
/// Studio changes pulls the touched service here, leaving the file edits it
/// has not pushed yet in place as the worker's pulls do.
fn pull_direct_edit_into_files(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    result: &mut Value,
) {
    let service = parameters.get("service").and_then(Value::as_str);
    let changed = result
        .as_object()
        .is_some_and(crate::editor::sync::direct_editor_summary_changed);
    let Some(service) =
        service.filter(|_| changed && state.live_sync().pulls_studio_changes(context.id))
    else {
        state.live_sync().resume(context.id, std::iter::empty());
        return;
    };
    let _selection = select_bridge_context(context, bridge);
    let mut pull_parameters = parameters.clone();
    pull_parameters["services"] = json!([service]);
    let wait = bridge_wait_seconds;
    let pulled = match automation_pull_operation(context, &pull_parameters, bridge, wait, true) {
        Ok((_, published)) => {
            state.live_sync().note_pull(context.id);
            state
                .live_sync()
                .reconcile_then_resume(context, bridge, published)
                .map(|_| ())
        }
        Err(error) => {
            state.live_sync().resume(context.id, std::iter::empty());
            Err(error)
        }
    };
    let Some(object) = result.as_object_mut() else {
        return;
    };
    match pulled {
        Ok(()) => {
            object.insert("filesPulled".to_string(), Value::Bool(true));
        }
        Err(error) => {
            log_global(
                2,
                format_args!(
                    "[renium] warning: Studio applied the edit, but {service} could not be pulled into the files: {error:#}"
                ),
            );
            object.insert("filesPulled".to_string(), Value::Bool(false));
            object.insert("filesError".to_string(), json!(format!("{error:#}")));
        }
    }
}

const UNSAVED: &str = "unsaved";

/// Where an edit the command made in the Edit window now lives: `teamCreate`
/// means Team Create syncs it to Roblox by itself, `unsaved` that it stays in
/// the Studio session until the place is saved or published.
fn persistence_label(team_create: bool) -> &'static str {
    if team_create { "teamCreate" } else { UNSAVED }
}

/// Where everything in the Edit window lives, by when its plugin saw the last
/// change: as for an edit, or `saved` when a save or publish came after it.
fn persistence(
    bridge: &BridgeServer,
    runtime_id: Option<&str>,
    changed_at: Option<u64>,
) -> Option<&'static str> {
    let runtime = bridge.edit_runtime(runtime_id)?;
    let team_create = bridge.edit_team_create(Some(&runtime))?;
    if team_create {
        return Some(persistence_label(team_create));
    }
    let saved = is_saved(bridge, &runtime, changed_at?)
        && crate::studio::headless::of_edit(bridge, &runtime).is_none_or(|engine| {
            // It may have opened with changes that its file lacks.
            let opened = engine.opened_with();
            opened.is_none_or(|(at, _)| saved_since(bridge, &runtime, at))
                && is_saved(bridge, &runtime, engine.changed_at().unwrap_or_default())
        });
    Some(if saved { "saved" } else { UNSAVED })
}

/// Whether a place that was changed then, in Unix milliseconds and 0 for never,
/// was saved since.
fn is_saved(bridge: &BridgeServer, runtime: &str, changed_at: u64) -> bool {
    let changed = std::time::UNIX_EPOCH + Duration::from_millis(changed_at);
    changed_at == 0 || saved_since(bridge, runtime, changed)
}

fn saved_since(bridge: &BridgeServer, runtime: &str, changed: std::time::SystemTime) -> bool {
    let pid = bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, runtime)
        .ok();
    match pid.and_then(local_place_path_for_pid) {
        Some(place) => modified(&place) >= Some(changed),
        None => {
            bridge.published_at(runtime) >= Some(changed)
                || pid.is_some_and(|pid| crate::project::publish::published_since(pid, changed))
        }
    }
}

fn modified(place: &Path) -> Option<std::time::SystemTime> {
    place.metadata().ok()?.modified().ok()
}

/// Team Create state of the Edit place a command wrote to: what its plugin
/// registered or Studio reported since, else one state query for a plugin that
/// predates the registration field.
fn edit_persistence(bridge: &BridgeServer, runtime_id: Option<&str>) -> Option<bool> {
    let runtime = bridge.edit_runtime(runtime_id)?;
    if let Some(known) = bridge.edit_team_create(Some(&runtime)) {
        return Some(known);
    }
    let state = bridge
        .call_for_runtime_with_timeout(
            "getStudioState",
            json!({}),
            BridgeTarget::Edit,
            &runtime,
            Some(Duration::from_secs(2)),
        )
        .ok()?;
    let team_create = state.get("teamCreate").and_then(Value::as_bool)?;
    bridge.remember_team_create(&runtime, team_create);
    Some(team_create)
}

/// Says in the answer of a command where the place's edits live, when it made
/// one or ended a Play over some that are not saved.
fn tell_persistence(
    operation: u16,
    writes_studio_directly: bool,
    result: &mut Value,
    bridge: &BridgeServer,
    runtime_id: Option<&str>,
    parameters: &Value,
) {
    // The plugin misses attributes, tags and terrain where Studio keeps no steps
    // to undo.
    let unseen = operation == op::LUAU
        && result["changed"] == false
        && (parameters["code"].as_str()).is_none_or(crate::app::mcp::replay::builds)
        && persistence(bridge, runtime_id, Some(0)) == Some(UNSAVED);
    if unseen || studio_edit_persists(operation, writes_studio_directly, result) {
        report_persistence(result, bridge, runtime_id, parameters);
    }
    if operation == op::PLAY_STOP && parameters["restart"] != true {
        let changed_at = [&result["status"], &*result]
            .iter()
            .find_map(|status| status["changedAt"].as_u64());
        if persistence(bridge, runtime_id, changed_at) == Some(UNSAVED) {
            result["persistence"] = json!(UNSAVED);
        }
    }
    if operation == op::LUAU
        && let Some(result) = result.as_object_mut()
    {
        result.remove("changed");
    }
}

fn automation_texts(list: &Value) -> Vec<String> {
    let texts = list.as_array().into_iter().flatten();
    texts.filter_map(Value::as_str).map(str::to_owned).collect()
}

fn report_persistence(
    result: &mut Value,
    bridge: &BridgeServer,
    runtime_id: Option<&str>,
    parameters: &Value,
) {
    let _span = crate::app::profile::span("what is saved told");
    let team_create = edit_persistence(bridge, runtime_id);
    attach_persistence(result, team_create);
    let Some(runtime) = bridge.edit_runtime(runtime_id) else {
        return;
    };
    let changed = if parameters["destructive"] == true {
        vec!["the project".to_string()]
    } else {
        let nowhere = automation_texts(&result["notFound"]);
        let mut files = automation_texts(&parameters["changedPaths"]);
        files.retain(|file| !nowhere.iter().any(|gone| Path::new(file).ends_with(gone)));
        sessions::scripts(files)
    };
    sessions::outdate(&runtime, changed);
    if team_create != Some(false) || !crate::daemon::request_takes_notices() {
        return;
    }
    let saved = crate::editor::review::local_place_path_for_runtime(bridge, &runtime)
        .and_then(|place| modified(&place));
    if bridge.first_edit_since(&runtime, saved) {
        crate::daemon::emit_request_notice(automation::PLACE_NOT_SAVED);
    }
}

fn attach_persistence(result: &mut Value, team_create: Option<bool>) {
    if let (Some(object), Some(team_create)) = (result.as_object_mut(), team_create) {
        object.insert(
            "persistence".to_string(),
            json!(persistence_label(team_create)),
        );
    }
}

/// True for a successful result of an operation that changed the Edit window
/// itself in this command: Luau that changed the place, a push, a multi-edit, an asset insert,
/// or a direct property write or delete. Reads, play-time Luau, pushes that sent
/// nothing and edits the push review declined carry no persistence note.
fn studio_edit_persists(operation: u16, writes_studio_directly: bool, result: &Value) -> bool {
    let Some(object) = result.as_object() else {
        return false;
    };
    if object.get("ok").and_then(Value::as_bool) == Some(false)
        || object.contains_key("skippedByReview")
        || object.contains_key("heldForReview")
    {
        return false;
    }
    match operation {
        op::LUAU => object.get("changed") == Some(&Value::Bool(true)),
        op::PUSH => !["verifyOnly", "unchanged", NOTHING_SENT]
            .iter()
            .any(|key| object.contains_key(*key)),
        op::MULTI_EDIT | op::ASSET_INSERT => true,
        op::SET_PROPERTY | op::REMOVE => writes_studio_directly,
        _ => false,
    }
}

struct LiveOperationOptions {
    compact: bool,
    manage_files: bool,
    files_only: bool,
    files_paused: bool,
    reset_files_paused: bool,
    settle_wait_seconds: f64,
    pull_changes: Option<bool>,
    settle_paths: Vec<PathBuf>,
    notify_paths: Vec<PathBuf>,
    queue_paths: Vec<PathBuf>,
    acknowledged_side: Option<BaselineSide>,
    file_writes: Option<String>,
    event_wait_seconds: Option<f64>,
}

impl LiveOperationOptions {
    fn parse(object: &Map<String, Value>) -> std::result::Result<Self, automation::Failure> {
        let settle_wait_seconds =
            automation_number(object, "settleWaitSeconds", 0.0_f64).map_err(automation_failure)?;
        if !settle_wait_seconds.is_finite() || !(0.0..=120.0).contains(&settle_wait_seconds) {
            return Err(automation::Failure::new(
                "bad_req",
                "p.settleWaitSeconds must be between 0 and 120",
                false,
                "live-status",
            ));
        }
        let acknowledged_side = match object.get("acknowledgedSide").and_then(Value::as_str) {
            None => None,
            Some("editor") => Some(BaselineSide::Editor),
            Some("studio") => Some(BaselineSide::Studio),
            Some(_) => {
                return Err(automation::Failure::new(
                    "bad_req",
                    "p.acknowledgedSide must be editor or studio",
                    false,
                    "live-status",
                ));
            }
        };
        let paths = |key| {
            automation_strings(object, key)
                .into_iter()
                .map(PathBuf::from)
                .collect()
        };
        Ok(Self {
            compact: automation_bool(object, "compact", false).map_err(automation_failure)?,
            manage_files: automation_bool(object, "manageFiles", true)
                .map_err(automation_failure)?,
            files_only: automation_bool(object, "filesOnly", false).map_err(automation_failure)?,
            files_paused: automation_bool(object, "filesPaused", false)
                .map_err(automation_failure)?,
            reset_files_paused: automation_bool(object, "resetFilesPaused", false)
                .map_err(automation_failure)?,
            settle_wait_seconds,
            pull_changes: object
                .get("pullChanges")
                .map(|_| automation_bool(object, "pullChanges", true).map_err(automation_failure))
                .transpose()?,
            settle_paths: paths("settlePaths"),
            notify_paths: paths("notifyPaths"),
            queue_paths: paths("queuePaths"),
            acknowledged_side,
            file_writes: object
                .get("fileWrites")
                .and_then(Value::as_str)
                .map(str::to_owned),
            event_wait_seconds: object
                .get("eventWaitSeconds")
                .and_then(Value::as_f64)
                .filter(|seconds| *seconds > 0.0),
        })
    }

    fn settle_requested(&self, operation: u16) -> bool {
        self.manage_files
            && matches!(operation, op::LIVE_START | op::LIVE_STATUS)
            && self.settle_wait_seconds > 0.0
    }
}

fn handle_managed_live_status_command(
    context: &automation::BoundContext,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    options: &LiveOperationOptions,
) -> std::result::Result<Option<Value>, automation::Failure> {
    if !options.manage_files {
        return Ok(None);
    }
    if let Some(file_writes) = options.file_writes.as_deref() {
        let daemon = match file_writes {
            "pause" => state.live_sync().pause(context.id),
            "resume" if options.settle_paths.is_empty() => {
                state.live_sync().resume(context.id, std::iter::empty())
            }
            "resume" => {
                let captured = match state
                    .live_sync()
                    .capture(context, Some(&options.settle_paths))
                {
                    Ok(Some(captured)) => captured,
                    Ok(None) => {
                        return Ok(Some(
                            json!({ "daemon": state.live_sync().status(context.id) }),
                        ));
                    }
                    Err(error) => {
                        state
                            .live_sync()
                            .resume(context.id, std::iter::empty::<PathBuf>());
                        return Err(automation_failure(error));
                    }
                };
                if let Some(side) = options.acknowledged_side {
                    state
                        .live_sync()
                        .acknowledge_then_resume(context, bridge, captured, side)
                        .map_err(automation_failure)?
                } else {
                    state
                        .live_sync()
                        .rebase_then_resume(context.id, captured)
                        .map_err(automation_failure)?
                }
            }
            _ => {
                return Err(automation::Failure::new(
                    "bad_req",
                    "p.fileWrites must be pause or resume",
                    false,
                    "live-status",
                ));
            }
        };
        return Ok(Some(json!({ "daemon": daemon })));
    }
    if !options.settle_paths.is_empty() {
        if let Some(side) = options.acknowledged_side {
            state.live_sync().pause(context.id);
            let captured = match state
                .live_sync()
                .capture(context, Some(&options.settle_paths))
            {
                Ok(captured) => captured,
                Err(error) => {
                    state
                        .live_sync()
                        .resume(context.id, std::iter::empty::<PathBuf>());
                    return Err(automation_failure(error));
                }
            };
            if let Some(captured) = captured {
                state
                    .live_sync()
                    .acknowledge_then_resume(context, bridge, captured, side)
                    .map_err(automation_failure)?;
            } else {
                state
                    .live_sync()
                    .resume(context.id, std::iter::empty::<PathBuf>());
            }
        } else {
            state
                .live_sync()
                .settle(context.id, options.settle_paths.iter().cloned());
        }
        return Ok(Some(
            json!({ "daemon": state.live_sync().status(context.id) }),
        ));
    }
    if !options.queue_paths.is_empty() {
        return Ok(Some(json!({
            "daemon": state.live_sync().queue(context.id, options.queue_paths.iter().cloned())
        })));
    }
    if !options.notify_paths.is_empty() {
        return Ok(Some(json!({
            "daemon": state.live_sync().notify_files(
                context.id,
                options.notify_paths.iter().cloned(),
            )
        })));
    }
    Ok(None)
}

/// Claims Live Sync of the Edit window's Team Create place for this session,
/// without a word where the place is not in Team Create, and has Studio track
/// its changes from now on: Studio's status, and all it said to the claim. A
/// place that a collaborator's Renium holds is left as it is. A session that
/// `runs` still has to pull what Studio changed before.
fn begin_live_tracking(
    context: &automation::BoundContext,
    parameters: &Value,
    runs: bool,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<(Value, Value), automation::Failure> {
    let phase = Instant::now();
    let mut parameters = parameters.clone();
    parameters["reset"] = json!(!runs);
    parameters["replaceServices"] = json!(true);
    parameters["sharesWithRojo"] = json!(shares_with_rojo(context));
    let mut plugin = {
        let _gate = acquire_context_gate(bridge, context, op::LIVE_START);
        automation_dispatch_with_retry(
            op::LIVE_START,
            context,
            &parameters,
            bridge,
            bridge_wait_seconds,
            false,
        )
        .inspect_err(|_| {
            if !runs {
                release_live_sync_claim(context, bridge);
            }
        })?
    };
    automation::live::log_live_timing("startup Studio tracking", phase);
    let begun = plugin["begun"].take();
    match automation::live::live_sync_refusal(&begun["liveSyncLock"]) {
        Some(refusal) => Err(automation_failure(anyhow!(refusal))),
        None => Ok((plugin, begun)),
    }
}

/// The status of Studio and of the session that starts, and when Studio was
/// asked for its own.
fn start_managed_live_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    object: &Map<String, Value>,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    options: &LiveOperationOptions,
) -> std::result::Result<(Value, Value, Instant), automation::Failure> {
    state.live_sync().clear_restore_failure(context);
    let runs = || state.live_sync().runs(context);
    let (initial_plugin, begun) =
        begin_live_tracking(context, parameters, runs(), bridge, bridge_wait_seconds)?;
    let older = automation::live::older_sessions(&begun["liveSyncLock"]);
    let cleanup_failed_start = |mut failure: automation::Failure| {
        if runs() {
            return failure;
        }
        let cleanup = {
            let _gate = acquire_context_gate(bridge, context, op::LIVE_STOP);
            automation_dispatch_with_retry(
                op::LIVE_STOP,
                context,
                parameters,
                bridge,
                bridge_wait_seconds,
                false,
            )
        };
        if let Err(cleanup) = cleanup {
            failure
                .0
                .m
                .push_str("; Studio live mode also failed to stop: ");
            failure.0.m.push_str(&cleanup.0.m);
        }
        release_live_sync_claim(context, bridge);
        failure
    };
    let started = pair_configuration(&initial_plugin, object)
        .and_then(|configuration| {
            state.live_sync().start(
                context.clone(),
                Arc::clone(bridge),
                options.pull_changes,
                (options.files_paused, options.reset_files_paused),
                configuration,
                begun,
            )
        })
        .map_err(|error| cleanup_failed_start(automation_failure(error)))?;
    let phase = Instant::now();
    let mut plugin = match live_plugin_status(context, parameters, bridge, bridge_wait_seconds) {
        Ok(plugin) => plugin,
        Err(failure) => {
            state.live_sync().rollback_start(&started);
            return Err(cleanup_failed_start(failure));
        }
    };
    automation::live::log_live_timing("startup final Studio status", phase);
    if let Err(error) = state.live_sync().set_enabled(context, bridge, true) {
        state.live_sync().rollback_start(&started);
        return Err(cleanup_failed_start(automation_failure(error)));
    }
    state
        .live_sync()
        .set_plugin_status(context.id, plugin.clone());
    if !older.is_empty() {
        plugin["olderReniums"] = json!(format!(
            "{} work in this Team Create place through a Renium older than 0.7.1, which cannot say whether its Live Sync runs; if it does, both sessions sync the place.",
            older.join(", ")
        ));
    }
    Ok((plugin, started.status, phase))
}

/// The status of Studio and of the session once it has nothing left to sync,
/// or the wait for that ends. `plugin` is Studio's as it stood when it was
/// `asked`, which stays true where nothing moved since.
fn settle_live_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    (bridge, bridge_wait_seconds): (&BridgeServer, f64),
    options: &LiveOperationOptions,
    (mut plugin, asked): (Value, Instant),
) -> std::result::Result<(Value, Value), automation::Failure> {
    let live = state.live_sync();
    let settle_started = Instant::now();
    let settled = live.wait_settled(
        context.id,
        asked,
        Duration::from_secs_f64(options.settle_wait_seconds),
    );
    log_global(
        5,
        format_args!(
            "[renium] live operation settle wait: {:.1}ms settled={settled}",
            settle_started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    if live.studio_moved_since(context.id, &plugin) {
        let refresh_started = Instant::now();
        let older = plugin["olderReniums"].take();
        plugin = live_plugin_status(context, parameters, bridge, bridge_wait_seconds)?;
        live.set_plugin_status(context.id, plugin.clone());
        if !older.is_null() {
            plugin["olderReniums"] = older;
        }
        log_global(
            5,
            format_args!(
                "[renium] live operation settled status refresh: {:.1}ms",
                refresh_started.elapsed().as_secs_f64() * 1000.0
            ),
        );
    }
    let mut daemon = live.status(context.id);
    let unsettled = if settled {
        None
    } else {
        automation::live::unsettled_reason(&daemon, &plugin)
    };
    if let Some(daemon) = daemon.as_object_mut() {
        daemon.insert("settled".to_string(), Value::Bool(unsettled.is_none()));
        if let Some(reason) = unsettled {
            daemon.insert("unsettled".to_string(), Value::String(reason));
        }
    }
    Ok((plugin, daemon))
}

/// Where Studio is closed Live Sync is only the mark that starts it again.
fn stop_live_sync_of_closed_studio(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
) -> std::result::Result<Value, automation::Failure> {
    (state.live_sync().set_enabled(context, bridge, false)).map_err(automation_failure)?;
    let daemon = state
        .live_sync()
        .stop_ended(Path::new(&context.root), bridge);
    let compact = parameters["compact"] != false;
    Ok(merge_live_status(json!({}), daemon, compact))
}

/// Live Sync results say when Team Create keeps the edits it pushes, from what
/// is already known about the Edit window; a status call never queries Studio
/// for it, and `rbx status` tells saved from unsaved.
fn automation_live_operation(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    if operation == op::LIVE_STOP && context.runtime_id.is_none() {
        return stop_live_sync_of_closed_studio(context, parameters, state, bridge);
    }
    let _selection = bound_context::select_for_thread(context);
    automation::reconcile::import_settle::before_request(context, bridge, operation, parameters)
        .map_err(automation_failure)?;
    let mut result = automation_live_operation_result(
        operation,
        context,
        parameters,
        state,
        bridge,
        bridge_wait_seconds,
    )?;
    if matches!(operation, op::LIVE_START | op::LIVE_STATUS)
        && result.get("ok").and_then(Value::as_bool) != Some(false)
    {
        attach_persistence(
            &mut result,
            bridge
                .edit_team_create(context.runtime_id.as_deref())
                .filter(|team_create| *team_create),
        );
    }
    if operation == op::LIVE_STOP {
        let mut served = state.served.lock_recover();
        served.retain(|served| served.context.root != context.root);
    } else if let Some(pid) = parameters["servedBy"].as_u64() {
        serve_for(state, context, pid as u32);
    }
    Ok(result)
}

/// Has the Live Sync of `context` end with the process `pid`.
fn serve_for(state: &automation::State, context: &automation::BoundContext, pid: u32) {
    let Some(started) = crate::app::update::process_start_identity(pid) else {
        return;
    };
    let mut served = state.served.lock_recover();
    served.retain(|served| served.context.root != context.root || served.pid != pid);
    served.push(automation::Served {
        context: context.clone(),
        pid,
        started,
    });
}

/// Ends each Live Sync whose `rbx serve` ended, by itself or by force.
pub(crate) fn stop_unserved(state: &Arc<automation::State>, bridge: &Arc<BridgeServer>) {
    let mut served = state.served.lock_recover();
    if served.is_empty() {
        return;
    }
    let (left, ended) = std::mem::take(&mut *served)
        .into_iter()
        .partition::<Vec<_>, _>(|served| {
            crate::daemon::is_recorded_process(served.pid, &served.started)
        });
    *served = left;
    for ended in ended {
        if (served.iter()).any(|other| other.context.root == ended.context.root) {
            continue;
        }
        let (state, bridge) = (Arc::clone(state), Arc::clone(bridge));
        std::thread::spawn(move || {
            let stopped = automation_live_operation(
                op::LIVE_STOP,
                &ended.context,
                &json!({ "manageFiles": true, "compact": true }),
                &state,
                &bridge,
                1.0,
            );
            if let Err(failure) = stopped {
                log_global(
                    3,
                    format_args!("[renium] the Live Sync of an ended serve: {}", failure.0.m),
                );
            }
        });
    }
}

fn automation_live_operation_result(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let operation_started = Instant::now();
    let object = automation_object(parameters)?;
    let options = LiveOperationOptions::parse(object)?;
    let attached_session = if options.manage_files {
        state
            .live_sync()
            .attach(context)
            .map_err(automation_failure)?
    } else {
        false
    };
    if operation == op::LIVE_STATUS
        && let Some(response) =
            handle_managed_live_status_command(context, state, bridge, &options)?
    {
        return Ok(response);
    }

    if options.manage_files && matches!(operation, op::RETRY_PENDING | op::DISCARD_PENDING) {
        state.live_sync().clear_restore_failure(context);
        let plugin = {
            let _gate = acquire_context_gate(bridge, context, operation);
            automation_dispatch_with_retry(
                operation,
                context,
                parameters,
                bridge,
                bridge_wait_seconds,
                false,
            )?
        };
        let daemon = if operation == op::RETRY_PENDING {
            state.live_sync().retry(context.id)
        } else {
            state
                .live_sync()
                .discard(context, bridge)
                .map_err(automation_failure)?
        };
        return Ok(merge_live_status(plugin, daemon, options.compact));
    }

    if options.manage_files && options.files_only && operation == op::LIVE_STATUS {
        state.live_sync().note_editor(context.id);
        return Ok(merge_live_status(
            state.live_sync().plugin_status(context.id),
            state.live_sync().status(context.id),
            options.compact,
        ));
    }

    if options.manage_files && operation == op::LIVE_STOP {
        state.live_sync().clear_restore_failure(context);
        let transition = state.live_sync().transition_lock(Path::new(&context.root));
        let _transition = transition.lock_recover();
        // A sync that still runs ends first, while the plugin tracks Studio: what
        // it leaves is the last sync, whose proof must cover the stop.
        let key = state.live_sync().session_key(context.id);
        let persisted = state.live_sync().set_enabled(context, bridge, false);
        let daemon = state.live_sync().stop(context.id);
        let mut plugin = {
            let _gate = acquire_context_gate(bridge, context, operation);
            let stop = || {
                automation_dispatch_with_retry(
                    operation,
                    context,
                    parameters,
                    bridge,
                    bridge_wait_seconds,
                    false,
                )
            };
            let mut stopped = None;
            if let Some(key) = &key {
                (state.live_sync()).hold_last_sync(context, key, bridge, &mut || {
                    let answer = stopped.insert(stop()).as_ref();
                    answer
                        .cloned()
                        .map_err(|failure| anyhow!(failure.0.m.clone()))
                });
            }
            stopped.unwrap_or_else(stop)?
        };
        persisted.map_err(automation_failure)?;
        if let Some(answer) = plugin.as_object_mut() {
            answer.remove("retainedPushProof");
            answer.remove("retainedPushProofLocal");
        }
        return Ok(merge_live_status(plugin, daemon, options.compact));
    }

    let settle_requested = options.settle_requested(operation);
    if options.manage_files && operation == op::LIVE_START {
        let (mut plugin, mut daemon, asked) = {
            let transition = state.live_sync().transition_lock(Path::new(&context.root));
            let _transition = transition.lock_recover();
            state
                .live_sync()
                .ensure_target_available(context, bridge)
                .map_err(automation_failure)?;
            start_managed_live_operation(
                context,
                parameters,
                object,
                state,
                bridge,
                bridge_wait_seconds,
                &options,
            )?
        };
        if settle_requested && daemon["error"].is_null() {
            let moot = daemon["mootDecisions"].take();
            (plugin, daemon) = settle_live_operation(
                context,
                parameters,
                state,
                (bridge, bridge_wait_seconds),
                &options,
                (plugin, asked),
            )?;
            if !moot.is_null() {
                daemon["mootDecisions"] = moot;
            }
        }
        return Ok(merge_live_status(plugin, daemon, options.compact));
    }
    let daemon = state.live_sync().status(context.id);
    if operation == op::LIVE_STATUS
        && options.compact
        && !settle_requested
        && options.event_wait_seconds.is_none()
        && (daemon["paused"].as_bool() == Some(true) || daemon["syncing"].as_bool() == Some(true))
    {
        return Ok(compact_live_status(json!({
            "ok": true,
            "busy": true,
            "runtimeId": context.runtime_id,
            "daemon": daemon,
        })));
    }
    let waits_for_change = matches!(operation, op::LIVE_START | op::LIVE_STATUS)
        && options.event_wait_seconds.is_some()
        && bridge.channel_count_for_target(BridgeTarget::Main) > 1;
    let limited_parameters = options
        .event_wait_seconds
        .filter(|_| !waits_for_change)
        .map(|_| {
            let mut parameters = parameters.clone();
            parameters["eventWaitSeconds"] = json!(0.15);
            parameters
        });
    let dispatch_parameters = limited_parameters.as_ref().unwrap_or(parameters);
    let mut plugin = if waits_for_change || operation == op::LIVE_STATUS {
        automation_dispatch_with_retry(
            operation,
            context,
            dispatch_parameters,
            bridge,
            bridge_wait_seconds,
            false,
        )?
    } else {
        let _gate = acquire_context_gate(bridge, context, operation);
        automation_dispatch_with_retry(
            operation,
            context,
            dispatch_parameters,
            bridge,
            bridge_wait_seconds,
            false,
        )?
    };
    log_global(
        5,
        format_args!(
            "[renium] live operation plugin status: {:.1}ms",
            operation_started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    let restore_files = if options.manage_files && operation == op::LIVE_STATUS {
        let enabled = state
            .live_sync()
            .enabled(context, bridge)
            .map_err(automation_failure)?;
        let suppressed = state.live_sync().restore_failure(context).is_some();
        let restore = !attached_session && enabled && !suppressed;
        log_global(
            5,
            format_args!(
                "[renium] live status restore check: cx={} session={} enabled={} suppressed={} restore={}",
                context.id, attached_session, enabled, suppressed, restore
            ),
        );
        restore
    } else {
        false
    };
    let transition =
        restore_files.then(|| state.live_sync().transition_lock(Path::new(&context.root)));
    let _transition = transition
        .as_ref()
        .map(|transition| transition.lock_recover());
    let restore_failed = |mut failure: automation::Failure| {
        failure.0.m = format!(
            "Live Sync is off, `rbx lon` starts it again: {}",
            failure.0.m
        );
        state
            .live_sync()
            .note_restore_failure(context, failure.0.m.clone());
        failure
    };
    let restored_daemon = if restore_files {
        state
            .live_sync()
            .ensure_target_available(context, bridge)
            .map_err(automation_failure)
            .map_err(restore_failed)?;
        let begun = if plugin["tracking"] == true {
            claim_live_sync(context, bridge)
        } else {
            let runs = state.live_sync().runs(context);
            begin_live_tracking(context, parameters, runs, bridge, bridge_wait_seconds).map(
                |(started, begun)| {
                    plugin = started;
                    begun
                },
            )
        }
        .map_err(restore_failed)?;
        let configuration = pair_configuration(&plugin, object)
            .map_err(automation_failure)
            .map_err(restore_failed)?;
        let started = state
            .live_sync()
            .start(
                context.clone(),
                Arc::clone(bridge),
                options.pull_changes,
                (false, false),
                configuration,
                begun,
            )
            .map_err(automation_failure)
            .map_err(restore_failed)?;
        if let Err(error) = state.live_sync().set_enabled(context, bridge, true) {
            state.live_sync().rollback_start(&started);
            return Err(restore_failed(automation_failure(error)));
        }
        Some(started.status)
    } else {
        None
    };
    let settings_update = if restored_daemon.is_none()
        && options.manage_files
        && operation == op::LIVE_STATUS
        && plugin
            .get("runtimeSettingChanges")
            .and_then(Value::as_object)
            .is_some_and(|changes| !changes.is_empty())
    {
        let configuration = pair_configuration(&plugin, object).map_err(automation_failure)?;
        state
            .live_sync()
            .update_runtime_settings(context.clone(), Arc::clone(bridge), configuration)
            .map_err(automation_failure)
            .map_err(restore_failed)?
    } else {
        None
    };
    let refresh_plugin = restored_daemon.is_some() || settings_update.is_some();
    let mut daemon = restored_daemon.or(settings_update).unwrap_or(daemon);
    if refresh_plugin {
        plugin = live_plugin_status(context, parameters, bridge, bridge_wait_seconds)?;
    }
    state
        .live_sync()
        .set_plugin_status(context.id, plugin.clone());
    if settle_requested {
        (plugin, daemon) = settle_live_operation(
            context,
            parameters,
            state,
            (bridge, bridge_wait_seconds),
            &options,
            (plugin, operation_started),
        )?;
    }
    if operation == op::LIVE_STATUS
        && let Some(message) = state.live_sync().restore_failure(context)
    {
        daemon["error"] = json!(message);
    }
    Ok(merge_live_status(plugin, daemon, options.compact))
}

fn restore_persisted_live_sync(
    context: &automation::BoundContext,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<(), automation::Failure> {
    // Do not let restoring a persisted watcher reconcile an import whose
    // accepted file state has not yet been published (including after restart).
    if automation::reconcile::import_settle::pending(context) {
        return Ok(());
    }
    if context.runtime_id.is_none()
        || !state
            .live_sync()
            .enabled(context, bridge)
            .map_err(automation_failure)?
        || state
            .live_sync()
            .attach(context)
            .map_err(automation_failure)?
    {
        return Ok(());
    }
    let _serving = crate::daemon::memory::begin_request(operation_name(op::LIVE_START));
    // The restore reconciles the place; a collaborator editing during that
    // pass is ordinary activity, so try again briefly before giving up.
    let mut attempts = 0;
    loop {
        match automation_live_operation(
            op::LIVE_STATUS,
            context,
            &json!({ "compact": true }),
            state,
            bridge,
            bridge_wait_seconds,
        ) {
            Ok(_) => return Ok(()),
            Err(failure)
                if attempts < 3 && automation::live::is_concurrent_edit_reply(&failure) =>
            {
                attempts += 1;
                state.live_sync().clear_restore_failure(context);
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(failure) => return Err(failure),
        }
    }
}

/// A Studio that opened since the last request starts from its place file: the
/// Play that ran in the one before it is gone, and so is what was not saved.
fn restore_studio_for_request(
    request: &automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<(), automation::Failure> {
    let Ok(operation) = request.validate() else {
        return Ok(());
    };
    if operation.read_only_request(&request.p) {
        return Ok(());
    }
    if matches!(
        operation.id,
        op::BIND
            | op::STUDIO_STATUS
            | op::PROPERTY_ACCESS
            | op::PERFORMANCE_MONITOR
            | op::STUDIOS
            | op::CONTEXT
            | op::LIVE_START
            | op::LIVE_STOP
            | op::LIVE_STATUS
            | op::RETRY_PENDING
            | op::DISCARD_PENDING
            | op::STUDIO_OPEN
            | op::STUDIO_SAVE
            | op::STUDIO_CLOSE
            | op::PLACE_PUBLISH
            | op::PUSH_LOST
            | op::REVIEW_PREPARE
            | op::REVIEW_APPLY
    ) {
        return Ok(());
    }
    let Some(context_id) = request.cx else {
        return Ok(());
    };
    let context = match bound_context::resolve(state, bridge, context_id) {
        Err(failure) if failure.0.c == "no_studio" => {
            let diagnosis = diagnose_context(context_id, state, bridge);
            let verdict = diagnosis["verdict"].as_str().unwrap_or_default();
            return Err(automation::Failure::new(
                "no_studio",
                verdict,
                true,
                "studios",
            ));
        }
        context => context?,
    };
    let Some(runtime_id) = context.runtime_id.as_deref() else {
        return Ok(());
    };
    if let Some(ended) = sessions::lost_with_studio(bridge, runtime_id, Path::new(&context.project))
    {
        if shows_edit_without_play(operation.id, &request.p) {
            return Err(automation_failure(anyhow::anyhow!(
                "{ended}. `rbx play -s` starts it again; repeat this command to use the Edit window"
            )));
        }
        crate::daemon::emit_request_notice(&ended);
    }
    restore_persisted_live_sync(&context, state, bridge, bridge_wait_seconds)?;
    if !state.first_request_to(runtime_id) {
        return Ok(());
    }
    let clients = bridge.clients_of(runtime_id);
    let studio = clients.iter().find(|c| c["runtimeId"] == runtime_id);
    if let Some(outdated) = studio.and_then(crate::studio::diagnosis::outdated_studio) {
        crate::daemon::emit_request_notice(&outdated);
    }
    tell_lost_work(&context, state, bridge).map_err(automation_failure)
}

/// Says what the place of a Studio lost, where Live Sync does not send it again
/// and nothing said it before.
pub(super) fn tell_lost_work(
    context: &automation::BoundContext,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Result<()> {
    if state.live_sync().enabled(context, bridge)? {
        return Ok(());
    }
    let lost = automation::reconcile::lost_work(context, bridge)?;
    if !lost.paths.is_empty() && state.first_told_lost(context) {
        crate::daemon::emit_request_notice(&lost.told());
    }
    Ok(())
}

/// Whether a request that works in the running game answers from the Edit
/// window where none runs.
fn shows_edit_without_play(operation: u16, parameters: &Value) -> bool {
    match operation {
        op::DEVICE => parameters["action"] == "set",
        op::RECORD_START => {
            parameters["studio"] != true
                && parameters["client"] != true
                && parameters["player"].is_null()
        }
        _ => play_target_selector(operation, parameters)
            .is_some_and(|(target, _)| target == BridgeTarget::Main),
    }
}

pub(super) fn shares_with_rojo(context: &automation::BoundContext) -> bool {
    crate::project::config::load_project(Some(Path::new(&context.project)), None)
        .is_ok_and(|project| project.shares_with_rojo())
}

/// Claims Live Sync of the Edit window's Team Create place for this session;
/// a place outside Team Create has nothing to claim.
fn claim_live_sync(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
) -> std::result::Result<Value, automation::Failure> {
    let claimed = (context.runtime_id.as_deref())
        .context("No bound Edit runtime")
        .and_then(|runtime_id| {
            let shared = shares_with_rojo(context);
            automation::live::claim_live_sync(bridge, runtime_id, shared)
        })
        .map_err(automation_failure)?;
    match automation::live::live_sync_refusal(&claimed["liveSyncLock"]) {
        Some(refusal) => Err(automation_failure(anyhow!(refusal))),
        None => Ok(claimed),
    }
}

fn release_live_sync_claim(context: &automation::BoundContext, bridge: &BridgeServer) {
    if let Some(runtime_id) = context.runtime_id.as_deref() {
        automation::live::release_live_sync(bridge, runtime_id);
    }
}

fn live_plugin_status(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let _gate = acquire_context_gate(bridge, context, op::LIVE_STATUS);
    // Studio's changes since the start are still to be pulled.
    let mut parameters = parameters.clone();
    parameters["reset"] = json!(false);
    automation_dispatch_with_retry(
        op::LIVE_STATUS,
        context,
        &parameters,
        bridge,
        bridge_wait_seconds,
        false,
    )
}

fn merge_live_status(plugin: Value, daemon: Value, compact: bool) -> Value {
    let mut result = plugin
        .as_object()
        .cloned()
        .unwrap_or_else(|| Map::from_iter([("plugin".to_string(), plugin)]));
    result.insert("daemon".to_string(), daemon);
    let result = Value::Object(result);
    if compact {
        compact_live_status(result)
    } else {
        crate::studio::automation::normalize_live_status(result)
    }
}

fn pair_configuration(
    plugin: &Value,
    request: &Map<String, Value>,
) -> Result<automation::reconcile::PairConfiguration> {
    let runtime_settings = plugin
        .get("runtimeSettingChanges")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let raw_mode = runtime_settings
        .get("initialSyncPriority")
        .and_then(Value::as_str)
        .or_else(|| request.get("initialSyncPriority").and_then(Value::as_str));
    if raw_mode.is_some_and(|value| !matches!(value, "reconcile" | "verify" | "none")) {
        bail!("p.initialSyncPriority must be reconcile or verify");
    }
    let resolution = request
        .get("resolveConflictPreference")
        .and_then(Value::as_str);
    if resolution.is_some_and(|value| !matches!(value, "studio" | "editor")) {
        bail!("p.resolveConflictPreference must be studio or editor");
    }
    let decisions = match request.get("resolveConflicts") {
        None | Some(Value::Null) => Default::default(),
        Some(Value::Array(items)) => automation::reconcile::parse_conflict_decisions(
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .context("p.resolveConflicts holds ID=side strings")
                })
                .collect::<Result<Vec<_>>>()?,
        )?,
        Some(_) => bail!("p.resolveConflicts must be a list of ID=studio|editor"),
    };
    let raw_preference = runtime_settings
        .get("initialConflictPreference")
        .and_then(Value::as_str)
        .or_else(|| {
            request
                .get("initialConflictPreference")
                .and_then(Value::as_str)
        });
    let mode = if resolution.is_some() || !decisions.is_empty() {
        automation::reconcile::PairMode::Reconcile
    } else {
        automation::reconcile::PairMode::parse(raw_mode)
    };
    Ok(automation::reconcile::PairConfiguration {
        mode,
        conflict_preference: automation::reconcile::ConflictPreference::parse(raw_preference),
        resolution_preference: resolution
            .map(|value| automation::reconcile::ConflictPreference::parse(Some(value))),
        decisions,
        runtime_settings,
    })
}

/// Has the sourcemap of the project that was `bound` follow its files.
fn keep_sourcemap(bound: &Value) {
    let [project, root] = ["project", "root"].map(|key| bound[key].as_str().map(PathBuf::from));
    let (Some(project), Some(root), true) = (project, root, bound["initialized"] == true) else {
        return;
    };
    let made_anew = automation::reconcile::sourcemap_made_anew;
    crate::project::sourcemap::keep_project_sourcemap(project, root, made_anew);
}

fn collab_operation(
    operation: u16,
    state: &automation::State,
    parameters: &Value,
) -> Result<Value> {
    let root = parameters
        .get("root")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .context("Collaboration requests name the project root")?;
    let root = Path::new(root);
    let _project = crate::system::project_access::acquire(root, || Ok(()))?;
    let manager = state.collab();
    let name = parameters
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string);
    match operation {
        op::COLLAB_START => manager.start(
            root,
            crate::collab::StartOptions {
                name,
                relay: parameters
                    .get("relay")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                tunnel: parameters
                    .get("tunnel")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            },
        ),
        op::COLLAB_JOIN => manager.join(
            root,
            parameters
                .get("invite")
                .and_then(Value::as_str)
                .context("A join request needs an invite")?,
            name,
        ),
        op::COLLAB_STOP => manager.stop(root),
        op::COLLAB_STATUS => {
            if let Some(restored) = manager.restore(root)? {
                return Ok(restored);
            }
            manager.status(root)
        }
        _ => manager.set_awareness(
            root,
            parameters
                .get("state")
                .and_then(Value::as_object)
                .context("Awareness updates carry a state object")?,
        ),
    }
}

fn should_extend_wait_for_starting(
    diagnosis: &Value,
    current_wait_seconds: f64,
    already_extended: bool,
) -> bool {
    !already_extended
        && current_wait_seconds < RECENT_STUDIO_LAUNCH_WAIT_SECONDS
        && diagnosis["starting"]
            .as_array()
            .is_some_and(|pids| !pids.is_empty())
}

fn resolve_connected_context(
    state: &automation::State,
    bridge: &BridgeServer,
    context_id: u64,
    wait_seconds: f64,
) -> std::result::Result<automation::BoundContext, automation::Failure> {
    let mut wait_seconds = connected_runtime_wait_seconds(state, context_id, wait_seconds);
    let started = Instant::now();
    let mut deadline = started + Duration::from_secs_f64(wait_seconds);
    let mut extended_for_starting = false;
    let mut note = presence::WaitNote::new();
    let mut next_process_check = Instant::now();
    let mut empty_probes = 0;
    loop {
        match bound_context::resolve(state, bridge, context_id) {
            Ok(context) if context.runtime_id.is_some() => return Ok(context),
            Ok(_) => {}
            Err(failure) if failure.0.rt == 1 => {}
            Err(failure) => return Err(failure),
        }
        // Where nothing can connect and no launch is under way, two such probes
        // a second apart answer before the deadline.
        let mut no_studio = false;
        if Instant::now() >= next_process_check {
            next_process_check = Instant::now() + Duration::from_secs(1);
            let launch_in_progress = state
                .context(context_id)
                .is_some_and(|context| state.studio_launch_in_progress(&context));
            let diagnosis = diagnose_context(context_id, state, bridge);
            let clients = bridge.list_bridge_clients();
            if crate::studio::diagnosis::is_hopeless(&diagnosis, &clients)
                && !(launch_in_progress && crate::studio::diagnosis::is_closed(&diagnosis))
            {
                empty_probes += 1;
                no_studio = empty_probes >= 2;
            } else {
                empty_probes = 0;
            }
        }
        if no_studio || Instant::now() >= deadline {
            let diagnosis = diagnose_context(context_id, state, bridge);
            if !no_studio
                && should_extend_wait_for_starting(&diagnosis, wait_seconds, extended_for_starting)
            {
                extended_for_starting = true;
                wait_seconds = RECENT_STUDIO_LAUNCH_WAIT_SECONDS;
                deadline = started + Duration::from_secs_f64(wait_seconds);
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            return Err(automation::Failure::new(
                "no_studio",
                crate::studio::diagnosis::refusal(&diagnosis, started.elapsed()),
                true,
                "studios",
            ));
        }
        note.tell(|| {
            format!("Waiting up to {wait_seconds:.0} s for the project's Studio to connect")
        });
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn package_action_result(
    operation: u16,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Result<Value> {
    let started = Instant::now();
    let object = parameters
        .as_object()
        .context("Package parameters must be an object")?;
    let raw_target = automation_string(object, "target").context("Package target is required")?;
    let path_segments = if raw_target.trim_start().starts_with('[') {
        serde_json::from_str::<Vec<String>>(&raw_target)
            .context("Package target JSON must be a string array")?
    } else {
        raw_target
            .split('.')
            .map(str::trim)
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    if path_segments.iter().any(String::is_empty) {
        bail!("Package target contains an empty path segment");
    }
    let path_ordinals = object
        .get("ords")
        .cloned()
        .map(serde_json::from_value::<Vec<usize>>)
        .transpose()
        .context("Package ordinals must be positive integers")?
        .unwrap_or_default();
    if path_ordinals.contains(&0) {
        bail!("Package ordinals must be positive integers");
    }
    let timeout_seconds = object
        .get("timeout")
        .and_then(Value::as_f64)
        .unwrap_or(120.0);
    if !timeout_seconds.is_finite() || timeout_seconds <= 0.0 || timeout_seconds > 600.0 {
        bail!("Package timeout must be >0 and <=600s");
    }
    let timeout = Duration::from_secs_f64(timeout_seconds);
    let requested_pid = object.get("pid").and_then(Value::as_u64);
    let (runtime_id, pid) = if let Some(pid) = requested_pid {
        let pid = u32::try_from(pid).context("Studio process ID is out of range")?;
        let remaining = timeout
            .checked_sub(started.elapsed())
            .context("Package action exceeded its deadline")?;
        let deadline = Instant::now()
            + Duration::from_secs_f64(bridge_wait_seconds.min(remaining.as_secs_f64()));
        let runtime_id = loop {
            match bridge.runtime_id_for_studio_pid(BridgeTarget::Edit, pid) {
                Ok(runtime_id) => break runtime_id,
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        };
        (runtime_id, pid)
    } else {
        let remaining = timeout
            .checked_sub(started.elapsed())
            .context("Package action exceeded its deadline")?;
        bridge.wait_for_target(
            bridge_wait_seconds.min(remaining.as_secs_f64()),
            BridgeTarget::Edit,
        )?;
        let runtime = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)?;
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &runtime.runtime_id)?;
        (runtime.runtime_id, pid)
    };
    let info = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, &runtime_id)?;
    let title = crate::studio::native::serializer::target_name(pid, &info.place_name)?;
    let action = match operation {
        op::PACKAGE_DESYNC => crate::studio::native::serializer::PackageAction::Desync,
        op::PACKAGE_PUBLISH => crate::studio::native::serializer::PackageAction::Publish,
        op::PACKAGE_UPDATE => crate::studio::native::serializer::PackageAction::Update,
        _ => unreachable!("package action opcode was validated"),
    };
    let remaining = timeout
        .checked_sub(started.elapsed())
        .context("Package action exceeded its deadline")?;
    let target = resolve_editor_package_target(
        bridge,
        &path_segments,
        &path_ordinals,
        action,
        &runtime_id,
        remaining,
    )?;
    let remaining = timeout
        .checked_sub(started.elapsed())
        .context("Package action exceeded its deadline")?;
    let result = crate::studio::native::serializer::run_package_action(
        pid,
        &title,
        &crate::studio::native::serializer::PackageTarget {
            path_segments: target.path_segments,
            path_ordinals: target.path_ordinals,
            expected_version: target.expected_version,
        },
        action,
        remaining,
    )?;
    serde_json::to_value(result).context("Could not encode package result")
}

/// How long a request made to look at Studio waits for its turn before it
/// answers that Studio is busy: 20 s, or a longer `-w`; pushes, syncs and
/// waits keep queuing. The client waits `RUN_QUEUE_MARGIN` longer than the
/// run itself takes.
fn admission_limit(operation: u16, wait_seconds: f64) -> Option<Duration> {
    matches!(operation, op::LUAU | op::CONSOLE | op::SHOT | op::UI)
        .then(|| Duration::from_secs_f64(wait_seconds.max(20.0)))
}

/// A probe waits behind a holder that just started, such as a Live Sync
/// pass. A holder that has already run past the limit is answered at once,
/// unless the request asked for its turn. What an edit asks for its push
/// queues as other pushes do.
fn runtime_admission_limit(
    operation: u16,
    parameters: &Value,
    held: Option<Duration>,
) -> Option<Duration> {
    if parameters["changesPlace"] == true || parameters["queues"] == true {
        return None;
    }
    let wait_seconds = parameters["bridgeWaitSeconds"]
        .as_f64()
        .unwrap_or(DEFAULT_WAIT_SECONDS)
        .min(automation::client::MAX_BRIDGE_WAIT_SECONDS);
    admission_limit(operation, wait_seconds).map(|limit| {
        if !waits_for_turn(wait_seconds) && held.is_some_and(|age| age >= limit) {
            Duration::ZERO
        } else {
            limit
        }
    })
}

fn request_runtime_gate<'a>(
    bridge: &'a BridgeServer,
    runtime_id: &str,
    operation: u16,
    parameters: &Value,
    lease: Option<&BridgeRequestLease>,
) -> std::result::Result<RuntimeGateGuard<'a>, automation::Failure> {
    bridge
        .acquire_runtime_gate_within(
            runtime_id,
            operation_name(operation),
            lease,
            runtime_admission_limit(
                operation,
                parameters,
                bridge.runtime_gate_holder(runtime_id).map(|(_, age)| age),
            ),
        )
        .map_err(|error| automation::Failure::new("cancelled", error.to_string(), false, "retry"))?
        .ok_or_else(|| busy_failure(operation, bridge, runtime_id))
}

/// A play request queues behind the request that holds its server or client:
/// a `wait` there is followed by the next request, not answered as busy. One
/// from a shell runs beside a long chunk, which may wait for what it does; the
/// steps of an agent stay in their order.
fn play_runtime_gate<'a>(
    bridge: &'a BridgeServer,
    runtime_id: &str,
    operation: u16,
    lease: Option<&BridgeRequestLease>,
) -> std::result::Result<RuntimeGateGuard<'a>, automation::Failure> {
    bridge
        .acquire_play_gate(
            runtime_id,
            crate::daemon::request_caller().is_some_and(|caller| !caller.is_step),
            operation_name(operation),
            lease,
        )
        .map_err(|error| automation::Failure::new("cancelled", error.to_string(), false, "retry"))?
        .ok_or_else(|| busy_failure(operation, bridge, runtime_id))
}

fn busy_failure(operation: u16, bridge: &BridgeServer, runtime_id: &str) -> automation::Failure {
    let name = crate::cli::command_of(operation_name(operation));
    let holder = bridge.runtime_gate_holder(runtime_id);
    let state = bridge
        .busy_with(runtime_id)
        .unwrap_or_else(|| "another request holds this target".to_string());
    automation::Failure::new(
        "busy",
        format!(
            "Studio is busy: {state}. `rbx {name}` did not run. `-w 60` waits up to 60 s for its turn; steps run in order."
        ),
        true,
        "studios",
    )
    .detail(json!({
        "operation": holder.map(|(running, _)| running),
        "elapsedSeconds": holder.map(|(_, age)| age.as_secs()),
        "retryAfterMs": 1000,
    }))
}

/// Whether a request looks at Studio briefly (`l`, `co`, `sc`, `ui` and a
/// `wait` slice). Its Edit calls are bound to the runtime whose gate it holds.
fn looks_at_studio(operation: u16) -> bool {
    matches!(
        operation,
        op::LUAU | op::CONSOLE | op::SHOT | op::UI | op::WAIT
    )
}

/// Whether a request works in Studio alone. Any other works on the files of
/// its project too, and follows the others of that project whichever Studio
/// they are for.
fn works_in_studio_alone(operation: u16) -> bool {
    looks_at_studio(operation)
        || matches!(
            operation,
            op::PLAY_START
                | op::PLAY_STOP
                | op::DEVICE
                | op::PRESS
                | op::TYPE
                | op::GOTO
                | op::INPUT
                | op::RECORD_START
                | op::MULTI_EDIT
                | op::ASSET_INSERT
                | op::GENERATE_MODEL
                | op::JOB_STATUS
                | op::NETWORK_SIMULATION
                | op::RENDER_QUALITY
                | op::PERFORMANCE_MONITOR
                | op::STUDIO_AUDIO
                | op::STUDIO_FPS
                | op::STUDIO_PLUGINS
                | op::GROUND_MOVES
                | op::PLAY_MODEL
                | op::PACKAGE_DESYNC
                | op::PACKAGE_PUBLISH
                | op::PACKAGE_UPDATE
        )
}

/// The Edit runtime whose gate a request queues on, resolved before any gate
/// is held so the request waits for its own Studio, not behind another's.
fn edit_gate_runtime(
    request: &automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<Option<String>, automation::Failure> {
    if matches!(
        request.op,
        op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE
    ) && let Some(pid) = request.p["pid"].as_u64()
    {
        let pid = u32::try_from(pid).ok();
        return Ok(pid.and_then(|pid| {
            bridge
                .runtime_id_for_studio_pid(BridgeTarget::Edit, pid)
                .ok()
        }));
    }
    let Some(context_id) = request.cx else {
        return Ok(None);
    };
    if automation_requires_runtime(request.op, &request.p) {
        return Ok(
            resolve_connected_context(state, bridge, context_id, bridge_wait_seconds)?.runtime_id,
        );
    }
    Ok(bound_context::resolve(state, bridge, context_id)
        .ok()
        .and_then(|context| context.runtime_id))
}

fn connected_runtime_wait_seconds(
    state: &automation::State,
    context_id: u64,
    requested: f64,
) -> f64 {
    let requested = requested.max(1.0);
    if state
        .context(context_id)
        .is_some_and(|context| state.studio_launch_in_progress(&context))
    {
        requested.max(RECENT_STUDIO_LAUNCH_WAIT_SECONDS)
    } else {
        requested
    }
}

fn automation_execute_request(
    request: &automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let started = Instant::now();
    let _profile_request = crate::app::profile::request(started);
    let request_guard = crate::daemon::memory::begin_request(served_name(request, state));
    if crate::daemon::memory::ends() && request.op != op::CAP {
        return Err(automation::Failure::handed_over());
    }
    if request.cx.is_some_and(|id| state.context(id).is_none()) {
        return Err(automation::Failure::of_another_daemon());
    }
    crate::daemon::memory::request_phase(
        "executing",
        request
            .cx
            .and_then(|id| state.context(id))
            .map(|c| c.project.clone()),
    );
    let result = automation_execute_request_inner(request, state, bridge, bridge_wait_seconds);
    drop(request_guard);
    let name = request.validate().map_or_else(
        |_| format!("op{}", request.op),
        |operation| operation.name.to_string(),
    );
    let elapsed = started.elapsed().as_millis();
    let level = if matches!(request.op, op::BIND | op::TURN) {
        4
    } else {
        3
    };
    if let Some(profile) = crate::app::profile::report(&name, started) {
        log_global(4, format_args!("{}", profile.trim_end()));
    }
    match &result {
        Ok(_) => log_global(level, format_args!("[renium] {name} ok in {elapsed} ms")),
        Err(failure) => log_global(
            3,
            format_args!(
                "[renium] {name} failed in {elapsed} ms: {} {}",
                failure.0.c,
                failure.0.m.chars().take(300).collect::<String>()
            ),
        ),
    }
    result
}

/// Keeps what a reviewed request asks for until it is applied.
fn prepare_review(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
) -> std::result::Result<Value, automation::Failure> {
    let object = automation_object(parameters)?;
    let target = object
        .get("op")
        .and_then(Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())
        .ok_or_else(|| {
            automation::Failure::new(
                "bad_req",
                "review-prepare requires numeric p.op",
                false,
                "cap",
            )
        })?;
    let target_operation = automation::opcode_by_id(target).map_err(|_| {
        automation::Failure::new("bad_op", format!("Unknown opcode {target}"), false, "cap")
    })?;
    if !target_operation.review {
        return Err(automation::Failure::new(
            "bad_req",
            format!("{} does not require review", target_operation.name),
            false,
            "cap",
        ));
    }
    let mut asked = object.get("p").cloned().unwrap_or_else(|| json!({}));
    if !asked.is_object() {
        return Err(automation::Failure::new(
            "bad_req",
            "review-prepare p.p must be an object",
            false,
            "review-prepare",
        ));
    }
    if target_operation.read_only_request(&asked) {
        return Err(automation::Failure::new(
            "bad_req",
            "Read-only requests run directly without review",
            false,
            target_operation.name,
        ));
    }
    if target == op::PLACE_PUBLISH {
        asked["runtimeId"] = json!(context.runtime_id);
    }
    let review_id = state.prepare_review(context, target, asked);
    Ok(json!({ "reviewId": review_id, "op": target, "name": target_operation.name }))
}

fn automation_execute_request_inner(
    request: &automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let operation = request.validate()?;
    // Unbound PID/bulk operations must not bypass workflow ownership.
    if matches!(operation.id, op::UPDATE_STUDIOS | op::PERFORMANCE_PROFILE)
        || matches!(
            operation.id,
            op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE
        ) && request.p.get("pid").and_then(Value::as_u64).is_some()
    {
        let pid = request.p.get("pid").and_then(Value::as_u64);
        for client in studio_clients(bridge) {
            if pid.is_none() || client.get("pid").and_then(Value::as_u64) == pid {
                crate::plugins::verify_place_lease(
                    client.get("placeId").and_then(Value::as_i64),
                    None,
                )
                .map_err(automation_failure)?;
            }
        }
    }
    log_global(
        5,
        format_args!(
            "[renium] automation request: id={} op={} cx={:?}",
            request.id, operation.name, request.cx
        ),
    );
    match operation.id {
        op::CAP => automation::capabilities()
            .map(|mut capabilities| {
                capabilities["active"] = crate::daemon::memory::request_status(operation.name);
                capabilities["uptimeSeconds"] =
                    json!(crate::daemon::memory::uptime().as_secs_f64());
                capabilities["gates"] = bridge
                    .runtime_gate_holders()
                    .into_iter()
                    .map(|(runtime_id, name, held)| {
                        json!({ "runtimeId": runtime_id, "op": name, "seconds": held.as_secs() })
                    })
                    .collect();
                capabilities
            })
            .map_err(automation_failure),
        op::STUDIO_AUDIO if request.p.get("global").and_then(Value::as_bool) == Some(true) => {
            (|| -> Result<Value> {
                anyhow::ensure!(
                    request.p.get("player").is_none_or(Value::is_null)
                        && request.p.get("pid").is_none_or(Value::is_null),
                    "Global audio cannot be combined with a PID or player target"
                );
                let action = serde_json::from_value(
                    request.p.get("action").cloned().unwrap_or(json!("status")),
                )?;
                crate::studio::audio::global::command(action)
            })()
            .map_err(automation_failure)
        }
        op::STUDIO_FPS if request.p.get("global").and_then(Value::as_bool) == Some(true) => {
            (|| -> Result<Value> {
                anyhow::ensure!(
                    request.p.get("player").is_none_or(Value::is_null)
                        && request.p.get("pid").is_none_or(Value::is_null)
                        && request.p.get("server").and_then(Value::as_bool) != Some(true),
                    "Global FPS cannot be combined with a PID, player, or server target"
                );
                let action = serde_json::from_value(
                    request.p.get("action").cloned().unwrap_or(json!("status")),
                )?;
                crate::studio::fps::global::command(action)
            })()
            .map_err(automation_failure)
        }
        op::BIND => {
            let wait = request.p["waitSeconds"].as_f64().unwrap_or_default();
            let mut bound = None;
            poll_connection(
                Duration::try_from_secs_f64(wait).unwrap_or_default(),
                || {
                    let bound = bound.insert(bound_context::bind(state, bridge, &request.p));
                    !matches!(bound, Ok(context) if context["runtimeId"].is_null())
                },
            );
            bound.expect("the first look binds").inspect(keep_sourcemap)
        }
        op::COLLAB_START
        | op::COLLAB_JOIN
        | op::COLLAB_STOP
        | op::COLLAB_STATUS
        | op::COLLAB_AWARENESS => {
            collab_operation(operation.id, state, &request.p).map_err(automation_failure)
        }
        op::STUDIOS if request.p.get("killOrphans").and_then(Value::as_bool) == Some(true) => Ok(
            kill_orphans_result(bridge, request.p.get("place").and_then(Value::as_str)),
        ),
        op::STUDIOS => {
            if let Some(pid) = request
                .p
                .get("launched")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
            {
                workflows::expect_launched_studio(pid);
            }
            let wait = match request.p["waitSeconds"].as_f64() {
                Some(asked) => Duration::try_from_secs_f64(asked.min(bridge_wait_seconds)),
                None => Ok(reconnect_wait(bridge)),
            };
            let wait = wait.unwrap_or_default();
            let launched = request.p["connects"].as_u64();
            let none_comes = !wait.is_zero()
                && launched.is_none()
                && bridge.list_bridge_clients().is_empty()
                && !workflows::a_studio_may_connect();
            if let Some(pid) = launched.and_then(|pid| u32::try_from(pid).ok()) {
                poll_connection(wait, || {
                    let edit = bridge.runtime_id_for_studio_pid(BridgeTarget::Edit, pid);
                    edit.is_ok()
                });
            } else if !none_comes {
                bridge.wait_for_ready_channels_for_target(1, wait, BridgeTarget::Edit);
            }
            let mut clients = studio_clients(bridge);
            let is_launched = |client: &&Value| {
                client["role"] == "edit" && launched.is_some() && client["pid"].as_u64() == launched
            };
            if let Some(client) = clients.iter().find(is_launched) {
                state.confirm_studio_launch(client);
            }
            if let Some(pid) = request.p["answers"].as_u64()
                && let Some(client) = clients
                    .iter()
                    .find(|client| client["role"] == "edit" && client["pid"] == pid)
                && let Some(runtime_id) = client["runtimeId"].as_str()
            {
                bridge
                    .check_answers(runtime_id)
                    .map_err(automation_failure)?;
            }
            note_busy(bridge, &mut clients);
            let orphans = orphan_summaries(&clients, None);
            let mut result = json!({
                "studios": bound_context::studio_candidates_from(&clients, ""),
                "clients": clients,
                "selected": Value::Null,
            });
            if !orphans.is_empty() {
                result["orphans"] = json!(orphans);
            }
            if none_comes {
                result["mayConnect"] = json!(false);
            }
            Ok(result)
        }
        op::UPDATE_STUDIOS => update_studios_result(&request.p, bridge).map_err(automation_failure),
        // Ending a recording stops a capture thread and at most gives a camera
        // back, so it neither queues behind Studio work nor selects a context.
        op::RECORD_END => {
            let project = request.cx.and_then(|id| state.context(id));
            let root = project.map_or_else(String::new, |project| project.root);
            record_end_result(&request.p, bridge, Path::new(&root)).map_err(automation_failure)
        }
        op::PERFORMANCE_PROFILE => bridge
            .performance_profile_command(&request.p)
            .map_err(automation_failure),
        op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE
            if request.p.get("pid").and_then(Value::as_u64).is_some() =>
        {
            package_action_result(operation.id, &request.p, bridge, bridge_wait_seconds)
                .map_err(automation_failure)
        }
        _ => {
            let context_id = request
                .cx
                .expect("validated requests after bind require cx");
            // Place registration/order edits belong to the experience manifest,
            // including when no place is selected or Studio is connected.
            if matches!(
                operation.id,
                op::PLACE_ADD | op::PLACE_RENAME | op::PLACE_REORDER
            ) {
                let project_context = bound_context::resolve_project(state, context_id)?;
                return automation_dispatch_managed(
                    operation.id,
                    &project_context,
                    &request.p,
                    state,
                    bridge,
                    bridge_wait_seconds,
                    false,
                );
            }
            let context = state.context(context_id);
            if context.is_some_and(|context| !context.initialized)
                && !studio_pid_request(request, state)
            {
                return Err(automation::Failure::new(
                    "no_project",
                    "Select a place for this operation with --place <alias|placeId>",
                    false,
                    "bind",
                ));
            }
            let requires_review = operation.requires_review(&request.p, false);
            if requires_review {
                return Err(automation::Failure::new(
                    "rejected",
                    "This operation requires a review receipt",
                    false,
                    "review-prepare",
                ));
            }
            if operation.id == op::LIVE_STATUS
                && request.p.get("filesOnly").and_then(Value::as_bool) == Some(true)
            {
                let context = bound_context::resolve(state, bridge, context_id)?;
                return automation_live_operation(
                    operation.id,
                    &context,
                    &request.p,
                    state,
                    bridge,
                    bridge_wait_seconds,
                );
            }
            if operation.id == op::TURN {
                let context = bound_context::resolve(state, bridge, context_id)?;
                return in_its_studio(&context, bridge, |studio| line::serve(studio, &request.p));
            }
            let disconnected_open = operation.id == op::STUDIO_OPEN
                || studio_pid_request(request, state)
                || operation.id == op::REVIEW_PREPARE && request.p["op"] == op::STUDIO_OPEN
                || operation.id == op::REVIEW_APPLY
                    && request.p["reviewId"]
                        .as_str()
                        .is_some_and(|id| state.review_operation(id) == Some(op::STUDIO_OPEN));
            let requires_connected_runtime = automation_requires_runtime(operation.id, &request.p)
                || operation.id == op::REVIEW_APPLY
                    && state
                        .context(context_id)
                        .is_some_and(|context| context.runtime_id.is_some());
            let resolving = crate::app::profile::span("place resolved");
            let context = if disconnected_open {
                bound_context::resolve_project(state, context_id)?
            } else if requires_connected_runtime {
                resolve_connected_context(state, bridge, context_id, bridge_wait_seconds)?
            } else {
                bound_context::resolve(state, bridge, context_id)?
            };
            if !is_studio_review_decision(request) && !studio_pid_request(request, state) {
                automation::reconcile::import_settle::wait(&context, bridge)
                    .map_err(automation_failure)?;
            }
            drop(resolving);
            if operation.id == op::CONTEXT {
                return serde_json::to_value(context).map_err(|error| {
                    automation::Failure::new("internal", error.to_string(), false, "bind")
                });
            }
            if matches!(
                operation.id,
                op::LIVE_START
                    | op::LIVE_STOP
                    | op::LIVE_STATUS
                    | op::RETRY_PENDING
                    | op::DISCARD_PENDING
            ) {
                return automation_live_operation(
                    operation.id,
                    &context,
                    &request.p,
                    state,
                    bridge,
                    bridge_wait_seconds,
                );
            }
            if operation.id == op::STUDIO_TOOL {
                let _selection = bound_context::select_for_thread(&context);
                return bridge
                    .wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)
                    .and_then(|()| {
                        crate::studio::automation::roblox_tools::request(&request.p, bridge)
                    })
                    .map_err(automation_failure);
            }
            if operation.id == op::IMAGE_UPLOAD {
                let _selection = bound_context::select_for_thread(&context);
                bridge.clear_runtime_pins();
                // A web image is fetched here and uploaded as a file is, with a
                // key or under the Studio login, which macOS leaves to Studio.
                return if cfg!(target_os = "macos")
                    && crate::cloud::assets::studio_upload(&request.p)
                {
                    bridge
                        .wait_for_target(bridge_wait_seconds, BridgeTarget::Edit)
                        .map_err(automation_failure)?;
                    let result = bridge
                        .call_for_target("uploadImages", request.p.clone(), BridgeTarget::Edit)
                        .map_err(automation_failure)?;
                    ensure_plugin_api_ok(&result).map_err(automation_failure)?;
                    Ok(result)
                } else {
                    crate::cloud::assets::upload(
                        std::path::Path::new(&context.root),
                        &request.p,
                        Some(bridge),
                    )
                };
            }
            if operation.id == op::REVIEW_PREPARE {
                return prepare_review(&context, &request.p, state);
            }
            if operation.id == op::REVIEW_APPLY {
                if request.p.get("studioDecision").and_then(Value::as_bool) == Some(true) {
                    if context.runtime_id.is_none() {
                        return Err(automation::Failure::new(
                            "no_studio",
                            "No Studio runtime is bound to this context",
                            false,
                            "studios",
                        ));
                    }
                    let _selection = bound_context::select_for_thread(&context);
                    bridge.clear_runtime_pins();
                    bridge
                        .wait_for_target(bridge_wait_seconds, BridgeTarget::Main)
                        .map_err(automation_failure)?;
                    let args = studio_args::review(&request.p).map_err(automation_failure)?;
                    return editor_review_decision_result(&args, bridge)
                        .map_err(automation_failure);
                }
                let object = automation_object(&request.p)?;
                let review_id = automation_string(object, "reviewId").ok_or_else(|| {
                    automation::Failure::new(
                        "bad_req",
                        "review-apply requires p.reviewId",
                        false,
                        "review-prepare",
                    )
                })?;
                let review = state.take_review(&review_id).ok_or_else(|| {
                    automation::Failure::new(
                        "rejected",
                        "Review receipt is invalid or expired",
                        false,
                        "review-prepare",
                    )
                })?;
                if review.context_id != context.id {
                    return Err(automation::Failure::new(
                        "rejected",
                        "Review receipt does not match this context",
                        false,
                        "review-prepare",
                    ));
                }
                return automation_dispatch_managed(
                    review.operation,
                    &context,
                    &review.parameters,
                    state,
                    bridge,
                    bridge_wait_seconds,
                    true,
                );
            }
            dispatch_after_lost_work(
                operation,
                &context,
                &request.p,
                state,
                bridge,
                bridge_wait_seconds,
            )
        }
    }
}

fn is_studio_review_decision(request: &automation::Request) -> bool {
    request.op == op::REVIEW_APPLY && request.p.get("studioDecision") == Some(&Value::Bool(true))
}

/// A collaboration request names its project itself and runs outside the
/// request queue, so it holds the project's lock while it runs and waits out
/// an import settlement that way. Every other request meets an unsettled
/// import in `import_settle::before_request` and holds no lock of its own:
/// requests of one project run beside each other as their gates allow.
fn request_project_access(
    request: &automation::Request,
    lease: Option<&BridgeRequestLease>,
) -> Result<Option<crate::system::project_access::ProjectAccess>> {
    if !matches!(
        request.op,
        op::COLLAB_START
            | op::COLLAB_JOIN
            | op::COLLAB_STOP
            | op::COLLAB_STATUS
            | op::COLLAB_AWARENESS
    ) {
        return Ok(None);
    }
    request
        .p
        .get("root")
        .and_then(Value::as_str)
        .map(|root| {
            crate::system::project_access::acquire(Path::new(root), || {
                lease.map_or(Ok(()), BridgeRequestLease::ensure_active)
            })
        })
        .transpose()
}

/// The answer of a push that leaves its files to a Live Sync that is writing: it
/// sends them itself, and a push beside it would pause it.
fn left_to_live_sync(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Option<Value> {
    let leaves =
        parameters["deferToLiveSync"] == true && state.live_sync().delivers_file_edits(context.id);
    leaves.then(|| {
        let mut result = json!({ "ok": true, "pushed": false, "liveSync": true });
        report_persistence(
            &mut result,
            bridge,
            context.runtime_id.as_deref(),
            parameters,
        );
        result
    })
}

/// A push of file edits beside a Live Sync that is writing asks for no approval:
/// it sends the same edits by itself, whatever the answer is.
fn approved_by_live_sync(
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
) -> Option<Value> {
    let sends =
        parameters["replaceStudio"] != true && state.live_sync().delivers_file_edits(context.id);
    sends.then(|| {
        let mut approved = parameters.clone();
        approved["yes"] = json!(true);
        approved
    })
}

fn automation_response(
    mut request: automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    request_lease: Option<Arc<BridgeRequestLease>>,
) -> automation::Response {
    let started = Instant::now();
    let operation = automation::opcode_by_id(request.op).ok();
    // A Studio review decision answers a push that holds the Edit gate while
    // it waits; queuing the decision behind that push would deadlock until
    // the review times out.
    let unqueued_exception = match request.op {
        op::REVIEW_APPLY => is_studio_review_decision(&request),
        op::STUDIO_AUDIO | op::STUDIO_FPS => {
            request.p.get("global").and_then(Value::as_bool) == Some(true)
        }
        op::PERFORMANCE_MONITOR => crate::studio::automation::monitor::is_edit_request(&request.p),
        _ => false,
    };
    let result = (|| {
        if automation::authorization::required(request.op) {
            state
                .authority
                .get()
                .context("Privileged authentication is not initialized")
                .and_then(|authority| authority.verify(&mut request))
                .map_err(|error| {
                    automation::Failure::new(
                        "unauthorized",
                        error.to_string(),
                        false,
                        "use-local-cli",
                    )
                })?;
        }
        strip_request_notices(&mut request.p);
        if let Some(answer) = open_check(&request, state, bridge) {
            return answer;
        }
        name_studio_to_end(&mut request, state, bridge, bridge_wait_seconds)?;
        // A PID is independent of the current selection. Its close takes the
        // target window's own gate if it needs to save through that window.
        let queued = operation.is_some_and(|operation| operation.queued)
            && !unqueued_exception
            && !studio_pid_request(&request, state);
        // A destructive request without a review receipt is refused here,
        // before anything resolves or waits for a Studio window: the refusal
        // is the same whether or not a Studio is connected.
        if let Some(operation) = operation
            && request.cx.is_some()
            && operation.requires_review(&request.p, false)
        {
            return Err(automation::Failure::new(
                "rejected",
                "This operation requires a review receipt",
                false,
                "review-prepare",
            ));
        }
        {
            restore_studio_for_request(&request, state, bridge, bridge_wait_seconds)?;
        }
        // Such a push need not wait behind what Live Sync sends now.
        if request.op == op::REVIEW_APPLY
            && let Some(id) = request.p["reviewId"].as_str()
            && let Some((op::PUSH, push)) = state.reviewed(id)
            && let Some(context) = request.cx.and_then(|id| state.context(id))
            && let Some(result) = left_to_live_sync(&context, &push, state, bridge)
        {
            state.reject_review(id);
            return Ok(result);
        }
        let lease = request_lease.as_deref();
        if let Some(answer) = answered_beside(&request, state, bridge, lease) {
            return answer;
        }
        if request.op == op::WAIT {
            send_wait_to_its_client(&mut request.p);
        }
        let run = |request: &automation::Request| {
            let play_gate = if queued {
                play_request_gate(
                    state,
                    bridge,
                    request,
                    bridge_wait_seconds,
                    request_lease.as_ref(),
                )?
            } else {
                None
            };
            if queued && request.op == op::WAIT && play_gate.is_none() {
                return edit_wait_in_slices(
                    request,
                    state,
                    bridge,
                    bridge_wait_seconds,
                    request_lease.as_ref(),
                );
            }
            execute_gated(
                request,
                queued.then_some(play_gate),
                state,
                bridge,
                bridge_wait_seconds,
                request_lease.as_ref(),
            )
        };
        let answer = run(&request)?;
        let Some(moved) = answer["runWith"].as_object() else {
            return Ok(answer);
        };
        for (name, value) in moved {
            request.p[name] = value.clone();
        }
        run(&request)
    })();
    let response = match result {
        Ok(mut result) => {
            if let Some(context_id) = request.cx
                && sync_review_pending(request.op, &state.live_sync().status(context_id), &result)
            {
                result["syncReview"] = json!(SYNC_REVIEW_NOTICE);
            }
            automation::Response::success(request.id, started, result)
        }
        Err(failure) => {
            let response = automation::Response::failure(request.id, started, failure);
            if let Some(error) = response.e.as_ref() {
                eprintln!(
                    "[renium] daemon request failed: id={}  op={}  elapsed_ms={:.1}  error={}",
                    request.id, request.op, response.ms, error.m
                );
            }
            response
        }
    };
    response.with_update(state.available_update())
}

/// The answer to `ro --check`, given before the request queues: it reads the
/// project's files and the connected Studios and changes nothing, so it waits
/// for no gate, import or other project's push.
fn open_check(
    request: &automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Option<std::result::Result<Value, automation::Failure>> {
    let check = request.p.get("check").and_then(Value::as_bool) == Some(true);
    let id = request
        .cx
        .filter(|_| check && request.op == op::STUDIO_OPEN)?;
    Some(
        bound_context::resolve_project(state, id).and_then(|context| {
            let clients = bridge.list_bridge_clients();
            check_open(&context, &request.p, state, &clients)
                .and_then(|answer| {
                    if let Some(runtime_id) = answer["runtimeId"].as_str() {
                        bridge.check_answers(runtime_id)?;
                    }
                    Ok(answer)
                })
                .map_err(automation_failure)
        }),
    )
}

/// A close that discards the place names the pid of the selected Studio, so
/// that it waits for no request that Studio still works on.
fn name_studio_to_end(
    request: &mut automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<(), automation::Failure> {
    let ends = request.op == op::REVIEW_PREPARE
        && request.p["op"] == op::STUDIO_CLOSE
        && request.p["p"]["localAction"] == "terminate"
        && !studio_pid_request(request, state);
    let Some(id) = request.cx.filter(|_| ends) else {
        return Ok(());
    };
    let context = resolve_connected_context(state, bridge, id, bridge_wait_seconds)?;
    if let Some(runtime_id) = &context.runtime_id {
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id);
        request.p["p"]["pid"] = json!(pid.map_err(automation_failure)?);
    }
    Ok(())
}

/// Whether an operation that takes no gate of a Play still films, draws or
/// measures it.
fn acts_in_play(operation: u16) -> bool {
    matches!(
        operation,
        op::RECORD_START
            | op::RECORD_END
            | op::RENDER_QUALITY
            | op::PERFORMANCE_MONITOR
            | op::NETWORK_SIMULATION
            | op::PLAY_START
            | op::PLAY_STOP
    )
}

/// The Edit window of the Play that a request may work in.
fn play_window(
    request: &automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
) -> Option<String> {
    crate::studio::bridge::request_edit_runtime().or_else(|| {
        let context = request.cx.filter(|_| acts_in_play(request.op))?;
        let context = bound_context::resolve(state, bridge, context).ok()?;
        context.runtime_id
    })
}

/// Does `act` with the Studio that a request of this context works in.
fn in_its_studio<T>(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    act: impl FnOnce(&line::Studio) -> T,
) -> T {
    let window = context.runtime_id.as_deref();
    let copy = crate::daemon::request_caller().map(|caller| caller.copy);
    let copy = copy.filter(|copy| !copy.is_empty());
    // The Studio of a copy has no line of its own.
    let of_copy = (copy.as_ref()).and_then(|_| copies::project_of(Path::new(&context.root)));
    let of_copy = of_copy.map(|project| project.display().to_string());
    act(&line::Studio {
        root: of_copy.as_ref().unwrap_or(&context.root),
        window: window.filter(|_| of_copy.is_none()),
        is_open: &|window| bridge.is_connected(window),
        playing: &|| sessions::playing(bridge, window?),
        copy: copy.as_deref(),
    })
}

/// Lets a request that works in Studio in when it is its agent's turn there.
fn enter_studio(
    request: &automation::Request,
    context: &automation::BoundContext,
    state: &automation::State,
    bridge: &BridgeServer,
    lease: Option<&BridgeRequestLease>,
) -> std::result::Result<Option<line::Inside>, automation::Failure> {
    let reviewed = (request.op == op::REVIEW_APPLY)
        .then(|| state.reviewed(request.p["reviewId"].as_str()?))
        .flatten();
    let (operation, parameters) = match &reviewed {
        Some((operation, parameters)) => (*operation, parameters),
        None => (request.op, &request.p),
    };
    if operation != op::STUDIO_OPEN && !automation_requires_runtime(operation, parameters) {
        return Ok(None);
    }
    let starts = match operation {
        op::PLAY_START
            if parameters["probe"] != true
                && parameters["leave"] != true
                && parameters["addPlayers"].is_null() =>
        {
            Starts::Play
        }
        op::PLAY_STOP if parameters["restart"] == true => Starts::PlayAgain,
        _ => Starts::Nothing,
    };
    let seconds = parameters["bridgeWaitSeconds"]
        .as_f64()
        .unwrap_or(DEFAULT_WAIT_SECONDS)
        .clamp(20.0, automation::client::MAX_BRIDGE_WAIT_SECONDS);
    let command = || crate::cli::command_of(operation_name(operation));
    let limit = Duration::from_secs_f64(seconds);
    let measures = match parameters["action"].as_str() {
        _ if operation != op::PERFORMANCE_MONITOR => Measures::Nothing,
        Some("start") => {
            let seconds = parameters["seconds"].as_f64().unwrap_or(10.0);
            Measures::Begins(Duration::from_secs_f64(seconds.clamp(0.0, 120.0)))
        }
        Some("stop") => Measures::Ends,
        _ => Measures::Nothing,
    };
    in_its_studio(context, bridge, |studio| {
        line::enter(studio, &command, (starts, measures), limit, lease).map(Some)
    })
}

/// What the window of a Studio asks while a command works there.
fn asked_of_a_command(bridge: &BridgeServer, runtime_id: &str) -> Option<String> {
    bridge.runtime_gate_holder(runtime_id)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id);
    crate::daemon::questions::seen(pid.ok()?)
}

/// The answer to an `sp` that can answer Studio's window: the command that
/// works there may wait for it, and an `sp` behind that would never have its
/// turn.
fn answered_beside(
    request: &automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
    lease: Option<&BridgeRequestLease>,
) -> Option<std::result::Result<Value, automation::Failure>> {
    use crate::studio::automation::plugins;

    if request.op != op::STUDIO_PLUGINS || !plugins::is_an_answer(&request.p) {
        return None;
    }
    let context = bound_context::resolve(state, bridge, request.cx?).ok()?;
    let runtime_id = context.runtime_id.as_deref()?;
    bridge.runtime_gate_holder(runtime_id)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id);
    let pid = pid
        .ok()
        .filter(|pid| crate::studio::headless::of(*pid).is_none())?;
    let _inside = match enter_studio(request, &context, state, bridge, lease) {
        Ok(inside) => inside,
        Err(busy) => return Some(Err(busy)),
    };
    let answer = plugins::answer_beside(pid, request.p["name"].as_str());
    answer
        .transpose()
        .map(|answer| answer.map_err(automation_failure))
}

/// Has the caller of this request hear when the window of its Studio waits for
/// an answer, which `sp` gives.
fn hears_of_windows(
    request: &automation::Request,
    state: &automation::State,
    pid: impl FnOnce() -> Option<u32>,
) {
    let reviewed = (request.op == op::REVIEW_APPLY)
        .then(|| state.review_operation(request.p["reviewId"].as_str()?))
        .flatten();
    let operation = reviewed.unwrap_or(request.op);
    if operation != op::STUDIO_PLUGINS
        && let Some(pid) = pid()
    {
        crate::daemon::questions::serves(pid, operation == op::PLACE_PUBLISH);
    }
}

/// A request that waited longer for its turn had another command before it.
const BEHIND_ANOTHER: Duration = Duration::from_millis(20);

/// Runs one request behind its gate: `None` runs unqueued, `Some(None)`
/// behind the Edit gate and `Some(Some(gate))` behind that play gate.
fn execute_gated(
    request: &automation::Request,
    gate: Option<Option<PlayGate>>,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    request_lease: Option<&Arc<BridgeRequestLease>>,
) -> std::result::Result<Value, automation::Failure> {
    if !is_studio_review_decision(request)
        && !studio_pid_request(request, state)
        && let Some(context) = request.cx.and_then(|id| state.context(id))
    {
        let _settle = crate::app::profile::span("wait for an import to settle");
        if request.op == op::STUDIO_CLOSE {
            let discards_place =
                request.p.get("localAction").and_then(Value::as_str) == Some("terminate");
            automation::reconcile::import_settle::yield_to_close(
                &context,
                discards_place,
                request_lease.map(Arc::as_ref),
            )
            .map_err(automation_failure)?;
        }
        automation::reconcile::import_settle::wait_for_request(
            &context,
            request_lease.map(Arc::as_ref),
        )
        .map_err(automation_failure)?;
    }
    let cancelled = |error: anyhow::Error| {
        automation::Failure::new("cancelled", error.to_string(), false, "retry")
    };
    let context = request.cx.and_then(|id| state.context(id));
    hears_of_windows(request, state, || {
        let window = context.as_ref()?.runtime_id.as_deref()?;
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, window);
        pid.ok()
    });
    let _inside = match context.filter(|_| gate.is_some()) {
        Some(context) => {
            match enter_studio(
                request,
                &context,
                state,
                bridge,
                request_lease.map(Arc::as_ref),
            ) {
                // Live Sync sends these files whosever turn it is.
                Err(busy) if request.op == op::PUSH => {
                    return left_to_live_sync(&context, &request.p, state, bridge).ok_or(busy);
                }
                inside => inside?,
            }
        }
        None => None,
    };
    let finds_files =
        matches!(gate, Some(None)) && matches!(request.op, op::LUAU | op::WAIT | op::SHOT);
    if finds_files && let Some(context) = request.cx {
        let _files = crate::app::profile::span("wait for the files saved before");
        state.live_sync().wait_for_saved_files(context, None);
    }
    let queued = crate::daemon::memory::queue_request(
        served_name(request, state),
        request
            .cx
            .and_then(|id| state.context(id))
            .map(|c| c.project.clone()),
    );
    let gate_wait = crate::app::profile::span("wait for the request gate");
    // A console read changes nothing in its play runtime, so it runs beside
    // the request that holds that runtime's gate: `play -x` reads the errors
    // of a server that an `l` is still holding. A wait takes a turn for each
    // of its checks, so other commands run between and beside them.
    let runs_beside = request.op == op::WAIT
        || request.op == op::CONSOLE && request.p["clear"].as_bool() != Some(true);
    let play = match &gate {
        Some(Some(PlayGate::Runtime {
            runtime_id, owner, ..
        })) => Some((runtime_id.clone(), owner.clone())),
        _ => None,
    };
    let in_play = matches!(gate, Some(Some(_)));
    let _request_guard = match gate {
        None => None,
        // A play request holds the gate of its play runtime, so it runs beside
        // the requests of its Edit window, which is bound to its thread.
        Some(Some(PlayGate::Selector { gate, owner })) => Some(RequestGuard {
            _runtime_gate: Some(play_runtime_gate(
                bridge,
                &gate,
                request.op,
                request_lease.map(Arc::as_ref),
            )?),
            _edit: owner.as_deref().map(bind_request_edit_runtime),
            ..RequestGuard::default()
        }),
        Some(Some(PlayGate::Runtime {
            target,
            player,
            runtime_id,
            owner,
        })) => Some(RequestGuard {
            _runtime_gate: if runs_beside {
                None
            } else {
                Some(play_runtime_gate(
                    bridge,
                    &runtime_id,
                    request.op,
                    request_lease.map(Arc::as_ref),
                )?)
            },
            _play: Some(crate::studio::bridge::bind_request_play_runtime(
                target,
                player.as_deref(),
                &runtime_id,
            )),
            _edit: Some(bind_request_edit_runtime(&owner)),
            ..RequestGuard::default()
        }),
        Some(None) => {
            let lease = request_lease.map(Arc::as_ref);
            let turn = || edit_request_guard(request, state, bridge, bridge_wait_seconds, lease);
            let asked = Instant::now();
            let mut guard = turn()?;
            if finds_files
                && asked.elapsed() > BEHIND_ANOTHER
                && let Some(context) = request.cx
                && state.live_sync().delivers_file_edits(context)
            {
                // Live Sync waited behind the other command as well.
                drop(guard);
                (state.live_sync()).wait_for_saved_files(context, Some(Instant::now()));
                guard = turn()?;
            }
            Some(guard)
        }
    };
    drop(gate_wait);
    let window = play_window(request, state, bridge);
    let studio = window.as_deref().and_then(|window| {
        bridge
            .studio_pid_for_runtime(BridgeTarget::Edit, window)
            .ok()
    });
    if let Some(pid) = studio
        && let Some(context) = request.cx.and_then(|id| state.context(id))
    {
        crate::daemon::shortage::serves(pid, Path::new(&context.root));
    }
    hears_of_windows(request, state, || studio);
    if let Some((_, owner)) = &play {
        for news in sessions::news(owner, false) {
            crate::daemon::emit_request_notice(&news);
        }
    }
    let plays = in_play || acts_in_play(request.op);
    // The Play that a restart starts begins without the errors of the last.
    let restarts = request.op == op::PLAY_STOP && request.p["restart"] == true;
    let failing = || {
        let window = window.as_deref().filter(|_| plays && !restarts)?;
        sessions::failing_on_errors(window)
    };
    let fails = failing();
    crate::daemon::memory::request_phase("queued for project", None);
    let _project_access = request_project_access(request, request_lease.map(Arc::as_ref))
        .map_err(automation_failure)?;
    let _lease_guard = match request_lease {
        Some(lease) => Some(
            bridge
                .activate_request_lease(Arc::clone(lease))
                .map_err(cancelled)?,
        ),
        None => None,
    };
    let _settlement_cleanup = automation::reconcile::import_settle::RequestCleanup;
    drop(queued);
    let mut result = automation_execute_request(request, state, bridge, bridge_wait_seconds);
    if let (Err(failure), Some((runtime_id, owner))) = (&mut result, &play)
        && !bridge.is_connected(runtime_id)
        && let Some(ended) = sessions::how_it_ended(bridge, owner)
    {
        failure.0.m = format!("{ended}, and what this command ran there ended with it");
    }
    if let Some(window) = &window {
        if let Some(servers) = failing().or(fails)
            && let Some(why) = play_news::why_it_fails(bridge, window, &servers)
        {
            crate::daemon::emit_failure(&why);
        }
        let project = request.cx.and_then(|id| state.context(id));
        let project = project.as_ref().map(|context| Path::new(&context.root));
        play_news::tell(bridge, window, plays, project, &result);
    }
    if let Some(pid) = studio {
        crate::daemon::shortage::tell(pid);
    }
    if automation::reconcile::import_settle::active() {
        automation::reconcile::import_settle::finish_gated_request(
            result.as_ref().err().map(|failure| failure.0.m.as_str()),
            || drop(_request_guard),
        )
        .map_err(automation_failure)?;
    }
    if result.is_ok()
        && let Some(lease) = request_lease
    {
        lease.ensure_active().map_err(cancelled)?;
    }
    result
}

/// A wait that no selector sends to a client runs on the client that sees what
/// its condition reads, and its answer says so.
fn send_wait_to_its_client(parameters: &mut Value) {
    if parameters["client"] == true || !parameters["player"].is_null() {
        return;
    }
    let Some(client) = parameters["condition"].as_str().and_then(condition_client) else {
        return;
    };
    if !screen_condition(parameters["condition"].as_str().unwrap_or_default()) {
        parameters["ranOn"] = json!(format!(
            "client {client}: only a client has LocalPlayer and what its scripts change in PlayerGui"
        ));
    }
    parameters["player"] = json!(client);
    parameters["clientChosen"] = json!(true);
    parameters["server"] = json!(false);
}

/// How long one Edit-window wait holds the Edit gate before letting queued
/// requests through; the pause after a slice is what lets them in.
const EDIT_WAIT_SLICE_SECONDS: f64 = 2.0;
const EDIT_WAIT_SLICE_PAUSE: Duration = Duration::from_millis(50);

/// An Edit-window wait runs as short slices that each take the Edit gate,
/// so an `rbx l --edit` run between them can satisfy the condition.
fn edit_wait_in_slices(
    request: &automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    request_lease: Option<&Arc<BridgeRequestLease>>,
) -> std::result::Result<Value, automation::Failure> {
    let started = Instant::now();
    loop {
        let mut parameters = request.p.clone();
        parameters["waited"] = json!(started.elapsed().as_secs_f64());
        parameters["slice"] = json!(EDIT_WAIT_SLICE_SECONDS);
        let slice = automation::Request {
            v: request.v,
            id: request.id,
            op: request.op,
            cx: request.cx,
            p: parameters,
        };
        let result = execute_gated(
            &slice,
            Some(None),
            state,
            bridge,
            bridge_wait_seconds,
            request_lease,
        )?;
        if result["polling"] != true {
            return Ok(result);
        }
        std::thread::sleep(EDIT_WAIT_SLICE_PAUSE);
    }
}

const SYNC_REVIEW_NOTICE: &str = "Live Sync is paused by conflicts and syncs nothing until each is decided: `rbx lst --details` shows both sides of them and how to decide.";

/// A Live Sync review used to show only in the Studio widget. Every successful
/// command on that place reports it until the review is resolved; the Live
/// Sync and status operations already carry the state.
fn sync_review_pending(operation: u16, live_status: &Value, result: &Value) -> bool {
    if matches!(
        operation,
        op::LIVE_START
            | op::LIVE_STOP
            | op::LIVE_STATUS
            | op::STUDIO_STATUS
            | op::BIND
            | op::CONTEXT
            | op::STUDIOS
    ) {
        return false;
    }
    let Some(object) = result.as_object() else {
        return false;
    };
    object.get("ok").and_then(Value::as_bool) != Some(false)
        && !object.contains_key("syncReview")
        && live_status["resolutionRequired"].as_bool() == Some(true)
}

/// What a request holds and has bound to its thread while it runs.
#[derive(Default)]
struct RequestGuard<'a> {
    _edit_gates: Vec<EditGateGuard<'a>>,
    _runtime_gate: Option<RuntimeGateGuard<'a>>,
    _play: Option<crate::studio::bridge::RequestPlayRuntime>,
    _edit: Option<RequestEditRuntime>,
}

fn operation_name(operation: u16) -> &'static str {
    automation::opcode_by_id(operation).map_or("request", |opcode| opcode.name)
}

/// What a request runs, which for a step of a review is what it reviews.
fn served_operation(request: &automation::Request, state: &automation::State) -> u16 {
    let reviewed = match request.op {
        op::REVIEW_PREPARE => request.p["op"].as_u64().and_then(|op| op.try_into().ok()),
        op::REVIEW_APPLY => {
            (request.p["reviewId"].as_str()).and_then(|id| state.review_operation(id))
        }
        _ => None,
    };
    reviewed.unwrap_or(request.op)
}

fn served_name(request: &automation::Request, state: &automation::State) -> &'static str {
    operation_name(served_operation(request, state))
}

/// The Edit gate of one request: the gate of the Edit runtime the request
/// resolved first, and that of its project where it works on files, so a
/// request never waits behind the work of another Studio on another project.
/// One that looks at Studio answers busy when its own window is held past the
/// admission limit.
fn edit_request_guard<'a>(
    request: &automation::Request,
    state: &automation::State,
    bridge: &'a BridgeServer,
    bridge_wait_seconds: f64,
    lease: Option<&BridgeRequestLease>,
) -> std::result::Result<RequestGuard<'a>, automation::Failure> {
    let operation = served_operation(request, state);
    // It takes the gate of each Studio it ends.
    if operation == op::UPDATE_STUDIOS {
        return Ok(RequestGuard::default());
    }
    let runtime_id = edit_gate_runtime(request, state, bridge, bridge_wait_seconds)?;
    let context = request.cx.and_then(|id| state.context(id));
    if let Some(mut context) = context.clone() {
        context.runtime_id.clone_from(&runtime_id);
        automation::reconcile::import_settle::wait_for_request(&context, lease)
            .map_err(automation_failure)?;
    }
    if let Some(context) = context.filter(|_| !works_in_studio_alone(operation)) {
        let changes_places = matches!(
            operation,
            op::PLACE_ADD | op::PLACE_RENAME | op::PLACE_REORDER
        );
        let (roots, runtime_id) = if changes_places {
            (places::projects(&context), None)
        } else {
            (vec![context.root], runtime_id.as_deref())
        };
        let operation = operation_name(operation);
        let gates = (roots.iter())
            .map(|root| bridge.acquire_edit_gate_for_lease(runtime_id, root, operation, lease))
            .collect::<Result<Vec<_>>>();
        let gates = gates.map_err(|error| {
            automation::Failure::new("cancelled", error.to_string(), false, "retry")
        })?;
        return Ok(RequestGuard {
            _edit_gates: gates,
            ..RequestGuard::default()
        });
    }
    let Some(runtime_id) = runtime_id else {
        return Ok(RequestGuard::default());
    };
    let mut guard = RequestGuard::default();
    // creatorJob only reads the plugin's job table, so nothing is held
    // between its polls for up to 120s.
    if operation != op::JOB_STATUS {
        guard._runtime_gate = Some(request_runtime_gate(
            bridge,
            &runtime_id,
            operation,
            &request.p,
            lease,
        )?);
    }
    if looks_at_studio(operation) || operation == op::JOB_STATUS {
        guard._edit = Some(bind_request_edit_runtime(&runtime_id));
    }
    Ok(guard)
}

fn acquire_context_gate<'a>(
    bridge: &'a BridgeServer,
    context: &automation::BoundContext,
    operation: u16,
) -> EditGateGuard<'a> {
    bridge.acquire_edit_gate(
        context.runtime_id.as_deref(),
        &context.root,
        operation_name(operation),
    )
}

/// The gate a play request runs behind: the runtime its selector resolved
/// to, carried into its dispatch, or a selector gate of its Edit window while
/// nothing answers that selector.
#[derive(Debug, PartialEq, Eq)]
enum PlayGate {
    Runtime {
        target: BridgeTarget,
        player: Option<String>,
        runtime_id: String,
        owner: String,
    },
    Selector {
        gate: String,
        owner: Option<String>,
    },
}

/// How often an explicit server or client selector that resolves to nothing
/// yet is resolved again while its connection wait runs.
const PLAY_GATE_POLL: Duration = Duration::from_millis(50);

/// Whether the request's Edit window has a play server or client connected.
fn plays(bridge: &BridgeServer) -> bool {
    let owner = request_edit_runtime();
    let runs = |target| !bridge.play_runtimes(target, owner.as_deref()).is_empty();
    runs(BridgeTarget::Server) || runs(BridgeTarget::Client)
}

/// Waits for the plugin channel of a request's target. A Play target of a
/// window with no Play runtime connected any more fails at once: the wait could
/// only end in the same error.
pub(crate) fn wait_for_play_target(
    bridge: &BridgeServer,
    wait_seconds: f64,
    target: BridgeTarget,
) -> Result<()> {
    let (side, instead) = match target {
        BridgeTarget::Server => ("server", ", or drop --server to run in the Edit window"),
        BridgeTarget::Client => ("client", ""),
        _ => return bridge.wait_for_target(wait_seconds, target),
    };
    let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.max(1.0));
    while plays(bridge) {
        let connected = bridge.wait_for_target(1.0, target);
        if connected.is_ok() || Instant::now() >= deadline {
            return connected;
        }
    }
    let owner = request_edit_runtime();
    let ended = owner.and_then(|owner| sessions::how_it_ended(bridge, &owner));
    let why = ended.unwrap_or_else(|| "Play is stopped or still starting".to_string());
    bail!("No play {side} is connected: {why}. Start it with rbx play -s{instead}")
}

/// The gate a request that works inside one play runtime queues on: that
/// runtime's id, resolved among the runtimes the request's bound Edit window
/// launched once that window is connected, so the request waits for its own
/// Studio before any gate is held and never through the process-wide
/// selection. An explicit server or client selector that resolves to nothing
/// yet is given the connection wait, then queues on a selector gate of its
/// Edit window, never on the Edit gate, so a play request can never hold up
/// Edit requests or other Studios. A bare selector with no play server is an
/// Edit request.
fn play_request_gate(
    state: &automation::State,
    bridge: &BridgeServer,
    request: &automation::Request,
    bridge_wait_seconds: f64,
    request_lease: Option<&Arc<BridgeRequestLease>>,
) -> std::result::Result<Option<PlayGate>, automation::Failure> {
    let Some((target, player)) = play_target_selector(request.op, &request.p) else {
        return Ok(None);
    };
    let owner = match request.cx {
        Some(context_id) if automation_requires_runtime(request.op, &request.p) => {
            resolve_connected_context(state, bridge, context_id, bridge_wait_seconds)?.runtime_id
        }
        Some(context_id) => bound_context::resolve(state, bridge, context_id)?.runtime_id,
        None => None,
    };
    play_gate_for_owner(
        bridge,
        target,
        player.as_deref(),
        owner.as_deref(),
        Instant::now() + Duration::from_secs_f64(bridge_wait_seconds),
        request_lease,
    )
}

fn play_gate_for_owner(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    owner: Option<&str>,
    deadline: Instant,
    request_lease: Option<&Arc<BridgeRequestLease>>,
) -> std::result::Result<Option<PlayGate>, automation::Failure> {
    let Some(owner) = owner else {
        return Ok(play_selector_gate(target, player, "unbound")
            .map(|gate| PlayGate::Selector { gate, owner: None }));
    };
    loop {
        if let Some(runtime_id) = bridge.play_runtime_for_request(target, player, owner) {
            return Ok(Some(PlayGate::Runtime {
                target,
                player: player.map(str::to_string),
                runtime_id,
                owner: owner.to_string(),
            }));
        }
        if matches!(target, BridgeTarget::Main | BridgeTarget::Edit)
            || Instant::now() >= deadline
            || play_selector_cannot_match(bridge, target, owner)
        {
            return Ok(
                play_selector_gate(target, player, owner).map(|gate| PlayGate::Selector {
                    gate,
                    owner: Some(owner.to_string()),
                }),
            );
        }
        if let Some(lease) = request_lease {
            lease.ensure_active().map_err(|error| {
                automation::Failure::new("cancelled", error.to_string(), false, "retry")
            })?;
        }
        std::thread::sleep(PLAY_GATE_POLL);
    }
}

/// Whether no wait can satisfy a Play selector that matched nothing: the owner
/// has no Play runtime at all (no session), or clients that are all known. The
/// request then fails at once with the operation's own message instead of
/// after the bridge wait.
fn play_selector_cannot_match(bridge: &BridgeServer, target: BridgeTarget, owner: &str) -> bool {
    let clients = bridge.play_runtimes(BridgeTarget::Client, Some(owner));
    if clients.is_empty() {
        return sessions::has_no_clients(owner)
            || bridge
                .play_runtimes(BridgeTarget::Server, Some(owner))
                .is_empty();
    }
    target == BridgeTarget::Client && !BridgeServer::client_may_join(&clients)
}

fn play_selector_gate(target: BridgeTarget, player: Option<&str>, owner: &str) -> Option<String> {
    match (target, player) {
        (BridgeTarget::Client, Some(player)) => Some(format!(
            "{owner}/client/{}",
            player.trim().to_ascii_lowercase()
        )),
        (BridgeTarget::Client, None) => Some(format!("{owner}/client")),
        (BridgeTarget::Server, _) => Some(format!("{owner}/server")),
        (BridgeTarget::Main | BridgeTarget::Edit, _) => None,
    }
}

fn play_target_selector(
    operation: u16,
    parameters: &Value,
) -> Option<(BridgeTarget, Option<String>)> {
    if !matches!(
        operation,
        op::LUAU
            | op::CONSOLE
            | op::SHOT
            | op::UI
            | op::PRESS
            | op::TYPE
            | op::WAIT
            | op::GOTO
            | op::INPUT
    ) {
        return None;
    }
    let object = parameters.as_object()?;
    let flag = |key: &str| object.get(key).and_then(Value::as_bool) == Some(true);
    if flag("studio") || flag("edit") {
        return None;
    }
    let player = object.get("player").and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    });
    if flag("server") || flag("all") {
        Some((BridgeTarget::Server, None))
    } else if player.is_some() || flag("client") {
        Some((BridgeTarget::Client, player))
    } else {
        Some((BridgeTarget::Main, None))
    }
}

pub(crate) fn automation_parse_response_with_lease(
    text: &str,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    request_lease: Option<Arc<BridgeRequestLease>>,
) -> automation::Response {
    let started = Instant::now();
    match serde_json::from_str::<automation::Request>(text) {
        Ok(request) => {
            automation_response(request, state, bridge, bridge_wait_seconds, request_lease)
        }
        Err(error) => automation::Response::failure(
            0,
            started,
            automation::Failure::new(
                "bad_req",
                format!("Invalid request JSON: {error}"),
                false,
                "cap",
            ),
        ),
    }
}

/// The connection reader has already taken the `notices` flag; every
/// operation's own parameter parser must not see it.
fn strip_request_notices(parameters: &mut Value) {
    if let Some(object) = parameters.as_object_mut() {
        object.remove("notices");
    }
}

pub(crate) fn oversized_automation_request_response() -> automation::Response {
    automation::Response::failure(
        0,
        Instant::now(),
        automation::Failure::new(
            "bad_req",
            format!("Request exceeds {MAX_DAEMON_LINE_BYTES} bytes"),
            false,
            "cap",
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn a_command_without_a_studio_says_so() {
        for message in [
            "No Studio runtime is bound to this context",
            "Live Sync has no Studio runtime",
            crate::studio::diagnosis::NOT_CONNECTED,
        ] {
            let failure = classify_failure(&anyhow!(message)).0;
            assert_eq!((failure.c.as_str(), failure.rt), ("no_studio", 0));
        }
    }

    #[test]
    fn a_play_is_old_by_the_scripts_that_studio_has_taken() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let bridge = fixture();
        let _edit = connect(&bridge, 0, edit_info("old-play", 20));
        bridge.remember_team_create("old-play", true);
        sessions::plain_play_began("old-play");
        let files = json!({ "changedPaths": ["src/Shop.luau", "src/Gone.luau", "src/Map.renium"] });
        let mut result = json!({ "ok": true, "notFound": ["Gone.luau"] });
        report_persistence(&mut result, &bridge, Some("old-play"), &files);
        let told = sessions::news("old-play", true);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains(" from before Shop.luau changed;"),
            "{told:?}"
        );
    }

    #[test]
    fn a_request_goes_to_the_side_of_the_play_it_names() {
        use BridgeTarget::{Client, Main, Server};
        let side = |parameters: Value| play_target_selector(op::LUAU, &parameters);
        for (parameters, goes) in [
            (json!({}), Some((Main, None))),
            (json!({ "server": true }), Some((Server, None))),
            (json!({ "all": true, "player": "1" }), Some((Server, None))),
            (json!({ "client": true }), Some((Client, None))),
            (json!({ "player": 2 }), Some((Client, Some("2".into())))),
            (
                json!({ "player": "Ann" }),
                Some((Client, Some("Ann".into()))),
            ),
            (json!({ "edit": true, "server": true }), None),
            (json!({ "studio": true, "player": 1 }), None),
        ] {
            assert_eq!(side(parameters.clone()), goes, "{parameters}");
        }
        assert_eq!(play_target_selector(op::PUSH, &json!({})), None);
    }

    #[test]
    fn a_settings_id_leads_to_the_path_of_its_instance() {
        let path = |instance: Value| resolved_instance_path(&instance).ok();
        let segments = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect();
        let inline = path(json!({ "path": "Workspace.Props.Sign[2].A[b]" }));
        let names = segments(&["Workspace", "Props", "Sign", "A[b]"]);
        assert_eq!(inline, Some((names, vec![1, 1, 2, 1])));
        let apart = json!({ "path": ["Workspace", "A.B"], "ords": [1, 3] });
        assert_eq!(
            path(apart),
            Some((segments(&["Workspace", "A.B"]), vec![1, 3]))
        );
        let first = json!({ "path": ["Workspace", "A.B"] });
        assert_eq!(path(first), Some((segments(&["Workspace", "A.B"]), vec![])));
        assert_eq!(path(json!({})), None);
    }

    #[test]
    fn a_request_that_is_too_long_or_meets_a_busy_studio_says_so() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let long = oversized_automation_request_response();
        let why = long.e.unwrap();
        assert_eq!((long.ok, why.c.as_str(), why.rt), (0, "bad_req", 0));
        assert!(why.m.contains(&MAX_DAEMON_LINE_BYTES.to_string()));

        let bridge = fixture();
        let _studio = connect(&bridge, 0, edit_info("one", 5));
        let held = bridge.try_acquire_runtime_gate("one", "screenshot");
        assert!(held.is_some());
        let busy = busy_failure(op::LUAU, &bridge, "one").0;
        assert_eq!((busy.c.as_str(), busy.rt), ("busy", 1));
        assert!(busy.m.contains("`rbx l` did not run"), "{}", busy.m);
        assert_eq!(busy.d.unwrap()["operation"], "screenshot");
    }

    #[test]
    fn what_a_place_lost_is_told_once_for_each_studio() {
        use crate::studio::bridge::routing_tests::fixture;
        let root = reopen_project("told-once", None);
        let (bridge, state) = (fixture(), automation::State::default());
        let mut context = bind_as_command(&state, &bridge, &root, op::PUSH, &json!({}));
        for (studio, first) in [("one", true), ("one", false), ("two", true)] {
            context.runtime_id = Some(studio.into());
            assert_eq!(state.first_told_lost(&context), first, "{studio}");
        }
    }

    #[test]
    fn a_place_file_that_cannot_be_written_is_told_before_studio_saves() {
        use crate::studio::bridge::routing_tests::fixture;
        let file = crate::tests::support::temp_dir("unwritable").join("Gone.rbxl");
        let studio = ConnectedStudio {
            pid: 0,
            runtime_id: "one".into(),
            local: true,
            target: published(10, 5),
        };
        let refused = write_place_file(&studio, &file, &fixture()).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!("{} cannot be written; nothing was saved", file.display())
        );
        assert!(!file.exists());
    }

    #[test]
    fn a_studio_that_is_starting_is_waited_for_once_more() {
        let starting = json!({ "starting": [5] });
        for (diagnosis, seconds, extended, waits) in [
            (&starting, 8.0, false, true),
            (&starting, 8.0, true, false),
            (&starting, RECENT_STUDIO_LAUNCH_WAIT_SECONDS, false, false),
            (&json!({ "starting": [] }), 8.0, false, false),
            (&json!({}), 8.0, false, false),
        ] {
            let asked = should_extend_wait_for_starting(diagnosis, seconds, extended);
            assert_eq!(asked, waits, "{diagnosis} {seconds} {extended}");
        }
    }

    #[test]
    fn the_universe_of_a_place_is_looked_up_once() {
        use crate::studio::bridge::routing_tests::fixture;
        let root = reopen_project("universe-once", None);
        let (bridge, state) = (fixture(), automation::State::default());
        let asked =
            automation::commands::reopen_parameters(Some(Path::new("5")), Some(&root), false)
                .unwrap();
        let context = bind_as_command(&state, &bridge, &root, op::STUDIO_OPEN, &asked);
        let mut lookups = 0;
        for looked_up in [true, false] {
            let mut lookup = |place| {
                assert_eq!(place, 5);
                lookups += 1;
                Ok(10)
            };
            let found = reopen_target_with(&context, &asked, &state, &[], &mut lookup);
            let (target, _, from_lookup) = found.unwrap().unwrap();
            assert!(target == published(10, 5));
            assert_eq!(from_lookup, looked_up);
        }
        assert_eq!(lookups, 1);
    }

    #[test]
    fn a_project_that_became_another_one_is_bound_anew() {
        use crate::studio::bridge::routing_tests::fixture;
        let root = reopen_project("became-another", None);
        let (bridge, state) = (fixture(), automation::State::default());
        let id = bind_as_command(&state, &bridge, &root, op::PUSH, &json!({})).id;
        assert!(bound_context::resolve_project(&state, id).is_ok());
        let other = r#"{"schemaVersion":1,"sourceRoot":"other","tree":{}}"#;
        std::fs::write(root.join("renium.project.jsonc"), other).unwrap();
        let stale = bound_context::resolve_project(&state, id).err().unwrap();
        assert_eq!(stale.0.c, "stale_cx");
        assert!(state.context(id).is_none());
    }

    #[test]
    fn an_update_by_itself_waits_for_studios_and_requests() {
        use crate::app::update::{END_WHEN_SERVED, NO_STUDIO};
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        if !runs_in_its_own_process("an_update_by_itself_waits_for_studios_and_requests") {
            return;
        }
        let asked = |action: &str, bridge: &BridgeServer| {
            let answer = update_studios_result(&json!({ "localAction": action }), bridge);
            answer.map_err(|error| error.to_string())
        };
        let (open, none) = (fixture(), fixture());
        let _studio = connect(&open, 0, edit_info("one", 5));
        let waits = asked(NO_STUDIO, &open).unwrap_err();
        assert!(
            waits.contains("1 Studio runtime(s) are connected"),
            "{waits}"
        );
        assert_eq!(asked(NO_STUDIO, &none).unwrap()["leftOpen"], 0);
        let push = crate::daemon::memory::begin_request("push");
        let waits = asked(NO_STUDIO, &none).unwrap_err();
        assert!(waits.contains("running push"), "{waits}");
        assert_eq!(
            asked(END_WHEN_SERVED, &none).unwrap(),
            json!({ "ends": false, "active": [{ "op": "push", "seconds": 0 }] })
        );
        drop(push);
    }

    /// Beside Live Sync a command whose edit goes to Studio in several requests
    /// has a merge take all of it: the first request alone would have Live Sync
    /// send the rest.
    #[test]
    fn an_edit_in_parts_beside_live_sync_goes_by_a_merge() {
        use crate::studio::bridge::routing_tests::fixture;
        let root = reopen_project("edit-in-parts", None);
        let (bridge, state) = (fixture(), automation::State::default());
        let context = bind_as_command(&state, &bridge, &root, op::PUSH, &json!({}));
        let sent = |later: Value| {
            let edit = json!({ "entry": "none", "later": later, "taken_in": [] });
            let asked = json!({ "code": "return 1", "edit": true, "sentEdit": edit });
            let (operation, state) = (op::LUAU, &state);
            automation_dispatch_managed(operation, &context, &asked, state, &bridge, 0.0, false)
        };
        let store = json!(["instances/ServerStorage.renium"]);
        assert!(sent(store.clone()).is_err());
        state.live_sync().fixture_writing(context.id, &root, None);
        let merged = sent(store).unwrap_or_else(|failure| panic!("{}", failure.0.m));
        assert_eq!(merged["results"][0][TAKEN_BY_A_MERGE], true);
        assert!(sent(json!([])).is_err());
    }

    #[test]
    fn a_place_without_a_file_is_told_what_makes_one() {
        let told = no_place_file(0);
        assert!(told.contains("rbx publish --as") && told.contains("rbx bep"));
    }

    #[test]
    fn a_play_that_is_not_ready_can_be_asked_again() {
        use crate::studio::bridge::{NOT_YET, SEND_AGAIN};
        for (message, code) in [
            (format!("The server of this Play {NOT_YET}"), "bridge_off"),
            (format!("Player1 {SEND_AGAIN}"), "busy"),
        ] {
            let failure = classify_failure(&anyhow!(message)).0;
            assert_eq!((failure.c.as_str(), failure.rt), (code, 1));
        }
    }

    #[test]
    fn a_push_says_unchanged_only_where_studio_holds_every_value() {
        let named = json!(["Workspace.StreamingEnabled (Studio holds false)"]);
        for (unlike, says) in [
            (None, ("unchanged", true)),
            (Some(named), ("verified", false)),
        ] {
            let mut summary = Map::from_iter([("unchanged".to_string(), json!(true))]);
            summary.extend(unlike.map(|named| ("unsupportedProperties".to_string(), named)));
            let answer = compact_push_summary(&summary, &json!({}), true);
            let said =
                ["unchanged", "verified"].map(|key| answer.get(key).map(|value| (key, value)));
            let said = said.into_iter().flatten().collect::<Vec<_>>();
            assert_eq!(said, [(says.0, &json!(says.1))]);
        }
        let sent = Map::from_iter([("timing".to_string(), json!(1))]);
        for read_back in [true, false] {
            let answer = compact_push_summary(&sent, &json!({}), read_back);
            assert_eq!(answer.contains_key("unchanged"), read_back);
        }
        let names = (1..=25).map(|at| format!("Workspace.Part.Value{at}"));
        let names = json!(names.collect::<Vec<_>>());
        let summary = Map::from_iter([("unsupportedProperties".to_string(), names)]);
        let answer = compact_push_summary(&summary, &json!({}), true);
        let named = answer["unsupportedProperties"].as_array().unwrap();
        assert_eq!((named.len(), &named[20]), (21, &json!("and 5 more")));
    }

    #[test]
    fn the_first_edit_of_a_place_that_is_not_saved_says_so() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let bridge = fixture();
        let _local = connect(&bridge, 0, edit_info("local", 0));
        let _shared = connect(&bridge, 1, edit_info("shared", 20));
        bridge.remember_team_create("local", false);
        bridge.remember_team_create("shared", true);
        let reported = |runtime: &str| {
            let mut result = json!({ "ok": true });
            report_persistence(&mut result, &bridge, Some(runtime), &json!({}));
            result["persistence"].clone()
        };
        let told = |runtime: &str| {
            let notices = crate::daemon::fixture_request_notices(Default::default());
            (reported(runtime), notices())
        };
        let said = vec!["place not saved".to_string()];
        let nothing = Vec::<String>::new();
        assert_eq!(reported("local"), json!("unsaved"));
        let listed = studio_clients(&bridge);
        let pids = listed.iter().map(|client| client["pid"].as_u64());
        assert_eq!(
            Vec::from_iter(pids),
            [Some(u64::from(std::process::id())); 2],
            "{listed:?}"
        );
        assert_eq!(told("local"), (json!("unsaved"), said));
        assert_eq!(told("local"), (json!("unsaved"), nothing.clone()));
        assert_eq!(told("shared"), (json!("teamCreate"), nothing));
        let saved = Some(std::time::UNIX_EPOCH);
        assert!(bridge.first_edit_since("local", saved));
        assert!(!bridge.first_edit_since("local", saved));
        let left_alone = ["ok", "unchanged", NOTHING_SENT].map(|key| (key.into(), json!(true)));
        let told = compact_push_summary(&Map::from_iter(left_alone), &json!({}), false);
        let told = Value::Object(told);
        assert_eq!(told, json!({ "ok": true, "nothingSent": true }));
        assert!(!studio_edit_persists(op::PUSH, false, &told));
        let edited = |result: Value| studio_edit_persists(op::LUAU, false, &result);
        assert!(edited(json!({ "context": "edit", "changed": true })));
        assert!(!edited(json!({ "context": "edit", "changed": false })));
        assert!(!edited(json!({ "context": "server" })));
    }

    #[test]
    fn a_place_counts_as_saved_once_a_save_or_publish_follows_its_last_change() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let bridge = fixture();
        let _published = connect(&bridge, 0, edit_info("published", 20));
        let _shared = connect(&bridge, 1, edit_info("shared", 30));
        bridge.remember_team_create("published", false);
        bridge.remember_team_create("shared", true);
        let told = |runtime: &str, changed_at| persistence(&bridge, Some(runtime), changed_at);
        assert_eq!(told("shared", Some(5)), Some("teamCreate"));
        assert_eq!(told("published", None), None, "an older plugin");
        assert_eq!(told("published", Some(0)), Some("saved"));
        assert_eq!(told("published", Some(5)), Some("unsaved"));
        bridge.remember_publish(
            "published",
            0,
            std::time::UNIX_EPOCH + Duration::from_millis(7),
        );
        assert_eq!(told("published", Some(5)), Some("saved"));
        assert_eq!(told("published", Some(9)), Some("unsaved"));
    }

    #[test]
    fn a_place_on_roblox_stays_open_over_edits_roblox_does_not_have() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, respond};
        use tungstenite::{WebSocket, protocol::Role};
        for (team_create, answer, stays_open) in [
            (false, json!({ "changedAt": 5 }), true),
            (false, json!({}), true),
            (false, json!({ "changedAt": 0 }), false),
            (true, json!({ "changedAt": 5 }), false),
        ] {
            let bridge = fixture();
            let peer = connect(&bridge, 0, edit_info("published", 20));
            respond(
                WebSocket::from_raw_socket(peer, Role::Client, None),
                answer.clone(),
            );
            bridge.remember_team_create("published", team_create);
            let studio = connected_edit_studios(&bridge).remove(0);
            let refused = check_close(&studio, Some("saveAndClose"), &bridge).err();
            assert_eq!(refused.is_some(), stays_open, "{answer} {refused:?}");
            assert!(check_close(&studio, None, &bridge).is_ok());
            if stays_open {
                for action in ["ask", "leaveOpen", "saveAndClose"] {
                    assert_eq!(
                        prepare_studios_for_update(&json!({ "localAction": action }), &bridge)
                            .unwrap(),
                        json!({ "reopenTargets": [], "localPlaces": 0, "leftOpen": 1 })
                    );
                }
            }
        }
    }

    /// Two Studios, one with a place on Roblox, which has every edit or not, and
    /// one with a place nobody has saved.
    #[test]
    fn an_update_asks_about_places_of_this_computer_and_closes_what_it_may() {
        use crate::studio::bridge::routing_tests::{connect_from, edit_info, fixture, respond};
        use tungstenite::{WebSocket, protocol::Role};
        for (action, changed_at, refused, closes, left_open) in [
            ("ask", 0, Some("1 "), [false, false], 0),
            (
                "saveAndClose",
                0,
                Some("no saved file path"),
                [false, false],
                0,
            ),
            ("leaveOpen", 0, None, [true, false], 1),
            ("leaveOpen", 1, None, [false, false], 2),
            ("terminate", 1, None, [true, true], 0),
        ] {
            let bridge = fixture();
            let mut processes = [("published", Some(10)), ("unsaved", None)].map(|(name, game)| {
                let process = crate::tests::support::sleeper();
                let mut info = edit_info(name, 20);
                info.game_id = game;
                let peer = connect_from(process.id(), &bridge, 0, info);
                respond(
                    WebSocket::from_raw_socket(peer, Role::Client, None),
                    json!({ "changedAt": changed_at }),
                );
                bridge.remember_team_create(name, false);
                process
            });
            let told = prepare_studios_for_update(&json!({ "localAction": action }), &bridge);
            for (process, closes) in processes.iter_mut().zip(closes) {
                let began = Instant::now();
                while closes && process.try_wait().unwrap().is_none() {
                    assert!(
                        began.elapsed() < Duration::from_secs(10),
                        "{action}: {told:?}"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                let closed = process.try_wait().unwrap().is_some();
                let _ = process.kill();
                process.wait().unwrap();
                assert_eq!(closed, closes, "{action}: {told:?}");
            }
            match (told, refused) {
                (Err(error), Some(refused)) => {
                    assert!(
                        format!("{error:#}").contains(refused),
                        "{action}: {error:#}"
                    );
                }
                (Ok(told), None) => {
                    assert_eq!(told["localPlaces"], 1);
                    assert_eq!(told["leftOpen"], left_open);
                    let opens = told["reopenTargets"].as_array().unwrap();
                    let opens = opens.iter().map(|open| [&open["gameId"], &open["placeId"]]);
                    let opens = opens.collect::<Vec<_>>();
                    let again = if closes[0] { &[[10, 20]][..] } else { &[] };
                    assert_eq!(opens, again, "{told}");
                }
                (told, _) => panic!("{action}: {told:?}"),
            }
        }
    }

    /// Studio's own tool saves a place that is open from Roblox; the notes it
    /// gets are the title in the version history.
    #[test]
    fn a_place_from_roblox_is_saved_there_under_the_title_it_was_given() {
        use crate::studio::automation::roblox_tools::tests::studio_with_tools;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, respond};
        use tungstenite::{WebSocket, protocol::Role};
        let root = reopen_project("save-title", Some("published:10:5"));
        let state = automation::State::default();
        let mut processes = [(); 2].map(|()| crate::tests::support::sleeper());
        let [first, second] = processes.each_ref().map(std::process::Child::id);
        let alone = studio_with_tools(first, false);
        let context = bind_as_command(&state, &alone, &root, op::STUDIO_SAVE, &json!({}));
        let save = |bridge: &BridgeServer, pid: u32, note: Option<&str>| {
            let parameters = json!({ "pid": pid, "note": note });
            save_studio(&context, &parameters, &state, bridge, 5.)
        };
        let saved = save(&alone, first, Some("New shop")).unwrap();
        let took = json!({ "studio_id": "mine", "notes": "New shop" });
        assert_eq!(
            saved,
            json!({ "ok": true, "status": "Saved", "took": took })
        );
        let saved = save(&alone, first, None).unwrap();
        assert_eq!(saved["took"], json!({ "studio_id": "mine" }));
        let busy = save(&alone, first, Some("busy")).unwrap();
        assert_eq!(busy["ok"], false, "{busy}");

        let shared = studio_with_tools(second, true);
        let saved = save(&shared, second, None).unwrap();
        assert_eq!(saved["persistence"], "teamCreate", "{saved}");
        let saved = save(&shared, second, Some("New shop")).unwrap();
        assert_eq!(saved["took"], took);
        for process in &mut processes {
            process.kill().unwrap();
            process.wait().unwrap();
        }

        let local = fixture();
        let mut info = edit_info("file", 0);
        info.game_id = None;
        let peer = connect(&local, 0, info);
        respond(
            WebSocket::from_raw_socket(peer, Role::Client, None),
            json!({}),
        );
        let told = save(&local, std::process::id(), Some("New shop"));
        let told = told.unwrap_err().to_string();
        assert!(told.contains("This place is a file"), "{told}");
    }

    #[test]
    fn a_status_tells_of_live_sync_what_a_reader_acts_on() {
        assert_eq!(live_sync_summary(&json!({ "running": false })), None);
        assert_eq!(live_sync_summary(&Value::Null), None);
        let told = |mut status: Value| {
            status["running"] = json!(true);
            live_sync_summary(&status).unwrap()
        };
        let quiet =
            json!({ "pendingPaths": [], "syncing": false, "mode": "two-way", "error": null });
        assert_eq!(told(quiet), json!({ "running": true, "pending": 0 }));
        let busy = json!({ "pendingPaths": ["a", "b"], "syncing": true, "paused": true });
        let busy_told = json!({
            "running": true, "pending": 2, "syncing": true, "paused": true,
            "see": "rbx lst --details",
        });
        assert_eq!(told(busy), busy_told);

        let files = json!(["1", "2", "3", "4", "5", "6"]);
        let stopped = json!({
            "pendingPaths": files, "error": "Studio is gone", "lastError": "no answer",
            "lastErrorAt": 7,
        });
        let stopped_told = json!({
            "running": true, "pending": 6, "error": "Studio is gone", "lastError": "no answer",
            "lastErrorAt": 7, "notInStudio": ["1", "2", "3", "4", "5"],
            "see": "rbx lst --details",
        });
        assert_eq!(told(stopped), stopped_told);
        let asks = told(json!({ "pendingPaths": ["a"], "resolutionRequired": true }));
        assert_eq!(asks["see"], "rbx lst");
        assert_eq!(asks["notInStudio"], json!(["a"]));
        let verify = told(json!({ "pendingPaths": ["a"], "mode": "verify" }));
        assert_eq!(verify["pushesPaused"], true);
        assert_eq!(verify["mode"], "verify");
        assert_eq!(verify["notInStudio"], json!(["a"]));
    }

    #[test]
    fn a_place_file_counts_as_written_once_its_end_is_there() {
        let file =
            std::env::temp_dir().join(format!("renium-place-written-{}.rbxl", std::process::id()));
        let long_ago = std::time::UNIX_EPOCH;
        for (content, written) in [
            (&b"<roblox!\x89\xff binary END\0\0\0\0\0</roblox>"[..], true),
            (b"<roblox version=\"4\">\n</roblox>\r\n", true),
            (b"<roblox!\x89\xff half of it", false),
            (b"", false),
        ] {
            std::fs::write(&file, content).unwrap();
            assert_eq!(place_written_since(&file, long_ago).unwrap(), written);
        }
        std::fs::write(&file, "</roblox>").unwrap();
        let now = file.metadata().unwrap().modified().unwrap();
        assert!(!place_written_since(&file, now).unwrap());
        let closed = wait_until_written(&file, now, now, u32::MAX - 1).unwrap_err();
        assert!(closed.to_string().contains("`rbx ro`"), "{closed}");
        std::fs::remove_file(&file).unwrap();
    }

    /// Stands in for a Studio that logs why it could not save.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_save_that_studio_gave_up_is_not_waited_for() {
        let folder =
            crate::system::files::create_unique_directory(&std::env::temp_dir(), "renium-save-")
                .unwrap();
        let [file, log] = ["Place.rbxl", "0.751_Studio_1_last.log"].map(|name| folder.join(name));
        std::fs::write(&file, "0").unwrap();
        let before = written_at(&file).unwrap();
        let began = std::time::SystemTime::now();
        let stamp = crate::app::report::utc_stamp(began + Duration::from_secs(1));
        let stamp = stamp.replace('Z', ".000Z");
        std::fs::write(
            &log,
            format!(
                "{stamp},9.1,0a7c,6,Error [FLog::CreatorError] Error: Error saving file 'Z:/Place.rbxl' - Failed to save it.\n\
                 {stamp},9.2,5a4c,6,Info [FLog::DataModelLocalFileSaver] displayLocalSaveResult - local save failure '' for Z:/Place.rbxl\n"
            ),
        )
        .unwrap();
        let mut studio = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::fs::File::open(&log).unwrap())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let failed = wait_until_written(&file, before, began, studio.id()).unwrap_err();
        let took = started.elapsed();
        studio.kill().unwrap();
        studio.wait().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let said = "Studio could not save the place. Failed to save it. Its disk has ";
        assert!(failed.to_string().starts_with(said), "{failed}");
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    /// Studio writes a place beside its file, then moves it over the file.
    #[test]
    #[cfg(windows)]
    fn a_place_file_can_be_replaced_while_its_save_is_waited_for() {
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

        let folder =
            crate::system::files::create_unique_directory(&std::env::temp_dir(), "renium-save-")
                .unwrap();
        let [new, file] = ["New.rbxl", "Place.rbxl"].map(|name| folder.join(name));
        let [from, to] = [&new, &file]
            .map(|path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() });
        std::fs::write(&file, "0").unwrap();
        let saved = AtomicBool::new(false);
        let refused = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !saved.load(Ordering::Relaxed) {
                    let _ = written_at(&file);
                }
            });
            let moved = |_: &i32| {
                std::fs::write(&new, "1").unwrap();
                unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING) != 0 }
            };
            let refused = 300 - (0..300).filter(moved).count();
            saved.store(true, Ordering::Relaxed);
            refused
        });
        let told = written_at(&file).unwrap();
        assert_eq!(told, file.metadata().unwrap().modified().unwrap());
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(refused, 0);
    }

    #[test]
    fn a_wait_on_a_players_gui_goes_to_that_client() {
        let sent = |mut parameters: Value| {
            send_wait_to_its_client(&mut parameters);
            parameters
        };
        let gui = "game.Players.Ann.PlayerGui.Main.Visible";
        let moved = sent(json!({ "condition": gui, "server": true }));
        assert_eq!(moved["player"], "Ann");
        assert_eq!(moved["server"], false);
        assert!(moved["ranOn"].as_str().unwrap().starts_with("client Ann"));
        for kept in [
            json!({ "condition": gui, "player": 2 }),
            json!({ "condition": gui, "client": true }),
            json!({ "condition": "workspace.Door.Open", "server": true }),
        ] {
            assert_eq!(sent(kept.clone()), kept);
        }
    }

    #[test]
    fn only_services_without_pull_conflicts_are_acknowledged() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let root = reopen_project("pull-ack", Some("published:10:5"));
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let bridge = fixture();
        let _own = connect(&bridge, 0, edit_info("own", 5));
        let context = bind_as_command(
            &automation::State::default(),
            &bridge,
            &root,
            op::PULL,
            &json!({}),
        );
        let conflicted = [PathBuf::from("instances/Workspace.renium")];
        assert_eq!(
            pulled_services(
                &context,
                vec!["Workspace".into(), "Lighting".into()],
                &conflicted
            ),
            ["Lighting"]
        );
        assert!(pulled_services(&context, vec!["Workspace".into()], &conflicted).is_empty());
    }

    #[test]
    fn pull_summary_tells_removed_kept_and_changed_files_apart() {
        let path = |name: &str| PathBuf::from(format!("src/Workspace/{name}.luau"));
        let paths = (0..35).map(|i| path(&i.to_string())).collect::<Vec<_>>();
        let generated = ["sourcemap.json", ".renium/sync/files.json"].map(PathBuf::from);
        let mut published = PublishedProjectChanges {
            changed_roots: [&generated[..], &paths[..], &[path("gone")]].concat(),
            expected: [(path("gone"), None)].into(),
            preserved: paths.clone(),
            conflicts: paths,
            history_id: Some("20".into()),
            ..Default::default()
        };
        let services = ["Workspace".into()];
        let result = pull_summary(&services, &published);
        for (key, count) in [
            ("changedPaths", "changedPathCount"),
            ("keptFiles", "keptFileCount"),
            ("conflicts", "conflictCount"),
        ] {
            assert_eq!(result[key].as_array().unwrap().len(), 20);
            assert_eq!(result[count], 35);
        }
        assert_eq!(result["removedPaths"], json!([path("gone")]));
        assert_eq!(
            result["next"],
            "`conflicts` changed in Studio too: `rbx ps` merges them and lists with an ID what needs a decision. `rbx pl -s Workspace --replace-local` takes Studio's copy and drops all local work there."
        );
        published.preserved = vec![path("0"), path("My Shop")];
        published.conflicts.clear();
        assert_eq!(
            pull_summary(&services, &published)["next"],
            "`keptFiles` hold local work Studio does not have; `rbx ps src/Workspace/0.luau \"src/Workspace/My Shop.luau\"` sends it. `rbx pl -s Workspace --replace-local` takes Studio's copy and drops all local work there."
        );
    }

    #[test]
    fn a_pull_that_kept_conflicts_says_whether_a_sync_came_before() {
        let told = |conflicts, synced| {
            let mut result = json!({"ok": true});
            note_unpulled(&mut result, conflicts, synced);
            result
        };
        assert_eq!(told(0, true), json!({"ok": true}));
        for (synced, reason) in [
            (true, "since the last sync"),
            (false, "no sync of these yet"),
        ] {
            let result = told(2, synced);
            assert_eq!(result["ok"], false);
            assert!(result["error"].as_str().unwrap().contains(reason));
        }
    }

    /// A project folder with a place file, Live Synced with `live_sync` (a
    /// marker target) when one is given.
    fn reopen_project(name: &str, live_sync: Option<&str>) -> PathBuf {
        let root = crate::tests::support::temp_dir(name);
        std::fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".renium")).unwrap();
        std::fs::write(root.join("name.rbxl"), []).unwrap();
        if let Some(target) = live_sync {
            std::fs::write(
                root.join(".renium/live-watch-state.enabled"),
                json!({"version": 1, "target": target}).to_string(),
            )
            .unwrap();
        }
        root
    }

    /// Binds as the client binds a request of `operation` from `root`.
    fn try_bind_as_command(
        state: &automation::State,
        bridge: &BridgeServer,
        root: &Path,
        operation: u16,
        request: &Value,
    ) -> std::result::Result<automation::BoundContext, String> {
        let mut parameters = crate::daemon::bind_scope(operation, request);
        parameters["root"] = json!(root);
        let bound = bound_context::bind(state, bridge, &parameters).map_err(|error| error.0.m)?;
        Ok(state.context(bound["id"].as_u64().unwrap()).unwrap())
    }

    fn bind_as_command(
        state: &automation::State,
        bridge: &BridgeServer,
        root: &Path,
        operation: u16,
        request: &Value,
    ) -> automation::BoundContext {
        try_bind_as_command(state, bridge, root, operation, request)
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// Runs `ro [target]` from `root` as the client asks and binds it, under
    /// the place pin `pin`; `persistent` gives the pin as RENIUM_PLACE does.
    fn ro(
        (state, bridge): (&automation::State, &BridgeServer),
        root: &Path,
        (pin, persistent): (Option<&str>, bool),
        target: Option<&str>,
    ) -> (automation::BoundContext, Value) {
        let _pin = crate::app::context::select_automation_for_thread(
            None,
            root.join("renium.project.jsonc"),
            pin.map(str::to_string),
        );
        let mut request =
            automation::commands::reopen_parameters(target.map(Path::new), Some(root), false)
                .unwrap();
        if persistent {
            request["persistentPin"] = json!(pin);
        }
        let context = bind_as_command(state, bridge, root, op::STUDIO_OPEN, &request);
        let answer = open_studio(&context, &request, state, bridge)
            .unwrap_or_else(|error| panic!("{error:#}"));
        (context, answer)
    }

    /// Binds a push from `root` under the place pin `pin`.
    fn push(
        (state, bridge): (&automation::State, &BridgeServer),
        root: &Path,
        pin: Option<&str>,
    ) -> std::result::Result<automation::BoundContext, String> {
        let _pin = crate::app::context::select_automation_for_thread(
            None,
            root.join("renium.project.jsonc"),
            pin.map(str::to_string),
        );
        try_bind_as_command(state, bridge, root, op::PUSH, &json!({}))
    }

    thread_local! {
        static LAUNCHED: std::cell::RefCell<Vec<automation::StudioReopenTarget>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for Studio on this thread: each launch is recorded and
    /// answers with a live pid.
    fn record_launches() {
        TEST_LAUNCH.set(Some(|target, studio| {
            LAUNCHED.with_borrow_mut(|launched| launched.push(target.clone()));
            json!({ "ok": true, "pid": std::process::id(), "target": target, "studio": studio })
        }));
    }

    fn published(game_id: i64, place_id: i64) -> automation::StudioReopenTarget {
        automation::StudioReopenTarget {
            file: None,
            game_id: Some(game_id),
            place_id: Some(place_id),
        }
    }

    #[test]
    fn commands_stay_in_the_studio_the_project_opened_when_a_person_opens_the_place_too() {
        use crate::project::workflows::{StudioWindow, TEST_STUDIO_WINDOWS};
        use crate::studio::bridge::routing_tests::{connect, connect_from, edit_info, fixture};
        fn window_on(place: i64) -> Vec<StudioWindow> {
            let line = format!("RobloxStudioBeta.exe --placeId {place} --universeId 10");
            let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
            vec![(std::process::id(), line, Some(now))]
        }
        let root = reopen_project("person-opens-too", Some("published:10:5"));
        let bridge = fixture();
        let state = automation::State::default();
        let bound = || {
            let bound = try_bind_as_command(&state, &bridge, &root, op::PUSH, &json!({}));
            bound.map(|context| context.runtime_id)
        };
        let runtime = |name: &str| Ok(Some(name.to_string()));
        let mut persons = crate::tests::support::sleeper();
        let _person = connect_from(persons.id(), &bridge, 0, edit_info("person", 5));
        assert_eq!(bound(), runtime("person"));
        let opened = |pid| {
            let open = automation::OpenStudio {
                target: published(10, 5),
                studio: Kind::Headless,
                pid,
            };
            automation::write_studio_target_for_root(&root, &open).unwrap();
        };
        opened(Some(std::process::id()));
        TEST_STUDIO_WINDOWS.set(Some(|| window_on(5)));
        assert_eq!(bound(), Ok(None), "its own is not connected yet");
        TEST_STUDIO_WINDOWS.set(Some(|| window_on(6)));
        assert_eq!(bound(), runtime("person"), "its own shows another place");
        TEST_STUDIO_WINDOWS.set(None);
        let _own = connect(&bridge, 0, edit_info("own", 5));
        assert_eq!(bound(), runtime("own"));
        let (_, answer) = ro((&state, &bridge), &root, (None, false), None);
        assert_eq!(answer["runtimeId"], "own");
        opened(None);
        let several = bound().unwrap_err();
        assert!(
            several.ends_with(
                "`rbx so <file|placeId>` takes one of them for the commands that follow"
            )
        );
        ro((&state, &bridge), &root, (None, false), Some("10:5"));
        assert!(matches!(bound(), Ok(Some(_))));
        persons.kill().unwrap();
        persons.wait().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn roblox_is_asked_once_for_the_experience_of_a_place() {
        let root = reopen_project("asked-once", None);
        let state = automation::State::default();
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let wanted = Some(Path::new("5"));
        let request = automation::commands::reopen_parameters(wanted, Some(&root), false).unwrap();
        let context = bind_as_command(&state, &bridge, &root, op::STUDIO_OPEN, &request);
        let mut asked = Vec::new();
        for first in [true, false] {
            let mut lookup = |place| {
                asked.push(place);
                Ok(10)
            };
            let opens = reopen_target_with(&context, &request, &state, &[], &mut lookup);
            let (target, _, from_lookup) = opens.unwrap().unwrap();
            assert_eq!((target, from_lookup), (published(10, 5), first));
        }
        assert_eq!(asked, [5]);
    }

    #[test]
    fn a_place_that_two_commands_ask_for_together_opens_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static LAUNCHES: AtomicUsize = AtomicUsize::new(0);
        if !crate::tests::support::runs_for_a_new_user(
            "automation::runtime::tests::a_place_that_two_commands_ask_for_together_opens_once",
        ) {
            return;
        }
        let root = reopen_project("opened-together", None);
        let (bridge, state) = (
            crate::studio::bridge::routing_tests::fixture(),
            automation::State::default(),
        );
        let context = bind_as_command(&state, &bridge, &root, op::STUDIO_OPEN, &json!({}));
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    TEST_LAUNCH.set(Some(|target, _| {
                        LAUNCHES.fetch_add(1, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(300));
                        json!({ "ok": true, "pid": std::process::id(), "target": target })
                    }));
                    let place = published(10, 5);
                    reuse_or_launch(&context, place, &state, &bridge, true, Kind::Headless)
                        .unwrap();
                });
            }
        });
        assert_eq!(LAUNCHES.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_project_goes_on_with_its_open_place_under_another_name() {
        use crate::automation::reconcile::synced_files;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, name_places};
        let root = reopen_project("renamed-place", Some("published:10:5"));
        let (bridge, state) = (fixture(), automation::State::default());
        let bound = || bind_as_command(&state, &bridge, &root, op::PUSH, &json!({}));
        let open = automation::OpenStudio {
            target: published(10, 5),
            studio: Kind::Headless,
            pid: None,
        };
        automation::write_studio_target_for_root(&root, &open).unwrap();
        let _own = connect(&bridge, 0, edit_info("own", 5));
        let last = synced_files(&bound(), &bridge).unwrap();
        let file = PathBuf::from("src/Main.luau");
        let synced = [(file.clone(), "what both sides held".to_owned())];
        let folder = [PathBuf::from("src")];
        (last.advance(&folder, &[], synced.into_iter(), Default::default())).unwrap();
        name_places(&bridge, 7);
        let told = crate::daemon::fixture_request_notices(Default::default());
        let now = bound();
        assert!(told()[0].contains("open as place 7 of universe 10 now"));
        assert_eq!(
            (now.runtime_id.as_deref(), now.place_id),
            (Some("own"), Some(7))
        );
        let last = synced_files(&now, &bridge).unwrap();
        assert_eq!(last.digest(&file), Some("what both sides held"));
        assert!(state.live_sync().enabled(&now, &bridge).unwrap());
        assert_eq!(
            automation::studio_target_for_root(&root),
            Some(published(10, 7))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_is_for_one_player_waits_for_that_player_alone() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let root = reopen_project("one-player", None);
        let (bridge, state) = (fixture(), automation::State::default());
        let _edit = connect(&bridge, 0, edit_info("own", 5));
        let keys = json!([{ "action": "key-press", "key": "E" }]);
        for (operation, mut asked) in [
            (op::INPUT, json!({ "actions": keys })),
            (
                op::RECORD_START,
                json!({ "fps": 30, "quality": 80, "client": true }),
            ),
        ] {
            let context = bind_as_command(&state, &bridge, &root, operation, &asked);
            let refused = |asked: &Value| {
                automation_dispatch_operation(operation, &context, asked, &bridge, 1.0, false)
                    .unwrap_err()
                    .to_string()
            };
            assert_eq!(
                refused(&asked),
                "No play client is connected: Play is stopped or still starting. Start it with rbx play -s"
            );
            asked["player"] = json!("Ann");
            assert_eq!(
                refused(&asked),
                "No Play session is running. `rbx play -s` starts one"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_studio_that_kept_its_older_plugin_over_an_update_says_so() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let root = reopen_project("older-plugin", None);
        let (bridge, state) = (Arc::new(fixture()), automation::State::default());
        let mut info = edit_info("old", 5);
        info.bridge_version = "0.6.4".into();
        let old = connect(&bridge, 0, info);
        let context = bind_as_command(&state, &bridge, &root, op::INPUT, &json!({}));
        assert_eq!(context.runtime_id.as_deref(), Some("old"));
        let request = json!({ "v": 1, "id": 1, "op": op::INPUT, "cx": context.id, "p": {} });
        let request = serde_json::from_value(request).unwrap();
        let told = || {
            let notices = crate::daemon::fixture_request_notices(Default::default());
            let restored = restore_studio_for_request(&request, &state, &bridge, 0.1);
            assert!(restored.is_ok());
            notices()
        };
        let first = told();
        let hint = "This Studio still runs the plugin of Renium 0.6.4: ";
        assert!(first[0].starts_with(hint), "{first:?}");
        assert!(first[0].ends_with("restart Studio with `rbx sx --save` and `rbx ro`"));
        assert_eq!(told(), [""; 0]);
        let status = studio_status_result(&context, &json!({}), None, &bridge, 0.1);
        assert_eq!(status["clients"][0]["outdated"], first[0]);

        // What ends or opens a Studio goes on without one.
        drop(old);
        let refused_with = |operation: u16, asked: Value| {
            let request = json!({ "v": 1, "id": 1, "op": operation, "cx": context.id, "p": asked });
            let request = serde_json::from_value(request).unwrap();
            let restored = restore_studio_for_request(&request, &state, &bridge, 0.1);
            restored.err().map(|failure| failure.0.c)
        };
        let refused = |operation: u16| refused_with(operation, json!({}));
        let closed = Instant::now();
        while refused(op::INPUT).is_none() {
            assert!(closed.elapsed() < Duration::from_secs(10), "it stays open");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(refused(op::INPUT).as_deref(), Some("no_studio"));
        for goes_on in [
            op::STUDIO_OPEN,
            op::STUDIO_CLOSE,
            op::LIVE_STOP,
            op::DISCARD_PENDING,
        ] {
            assert_eq!(refused(goes_on), None, "{goes_on}");
        }
        // So does a push that only compares.
        assert_eq!(refused(op::PUSH).as_deref(), Some("no_studio"));
        assert_eq!(refused_with(op::PUSH, json!({ "verify": true })), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_push_that_only_compares_restores_nothing_first() {
        let bridge = Arc::new(crate::studio::bridge::routing_tests::fixture());
        let state = automation::State::default();
        let restores = |parameters: Value| {
            let request = json!({ "v": 1, "id": 1, "op": op::PUSH, "cx": 99, "p": parameters });
            let request = serde_json::from_value(request).unwrap();
            restore_studio_for_request(&request, &state, &bridge, 0.1)
        };
        assert!(restores(json!({ "verify": true })).is_ok());
        assert!(restores(json!({})).is_err(), "no such context is there");
    }

    #[test]
    fn a_given_or_pinned_place_is_never_saved_as_the_project_place() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let root = reopen_project("given-pinned-place", Some("published:10:5"));
        let state = automation::State::default();
        let bridge = fixture();
        let daemon = (&state, &bridge);
        let _own = connect(&bridge, 0, edit_info("own", 5));
        let _cloud = connect(&bridge, 0, edit_info("cloud", 123));
        let not_ours = "Place 123 of universe 10 is not this project's";
        for (persistent, target, note) in [
            (
                false,
                Some("10:123"),
                json!(format!(
                    "{not_ours}; the project's commands keep targeting its own place, and `--place 123` before one, as in `rbx --place 123 ps`, takes it there."
                )),
            ),
            (
                false,
                Some("123"),
                json!(format!(
                    "{not_ours}; the project's commands keep targeting its own place, and `--place 123` before one, as in `rbx --place 123 ps`, takes it there."
                )),
            ),
            (false, None, Value::Null),
            (
                true,
                Some("10:123"),
                json!(format!(
                    "{not_ours}; commands run with the place pin 10:123 keep targeting the pinned place."
                )),
            ),
        ] {
            let (_, answer) = ro(daemon, &root, (Some("10:123"), persistent), target);
            assert_eq!(
                (
                    &answer["alreadyOpen"],
                    &answer["runtimeId"],
                    &answer["note"]
                ),
                (&json!(true), &json!("cloud"), &note),
                "{target:?}"
            );
            assert_eq!(
                automation::studio_target_for_root(&root),
                None,
                "{target:?}"
            );
        }
        let unpinned = push(daemon, &root, None).unwrap();
        assert_eq!(
            (
                unpinned.game_id,
                unpinned.place_id,
                unpinned.runtime_id.as_deref()
            ),
            (Some(10), Some(5), Some("own"))
        );
        let pinned = push(daemon, &root, Some("10:123")).unwrap();
        assert_eq!(
            (
                pinned.game_id,
                pinned.place_id,
                pinned.runtime_id.as_deref()
            ),
            (Some(10), Some(123), Some("cloud")),
            "a push that still carries the pin pushes into the pinned place"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_project_without_a_place_goes_on_with_the_one_that_was_opened_last() {
        use crate::studio::bridge::routing_tests::fixture;
        record_launches();
        let root = reopen_project("given-place-first", None);
        let state = automation::State::default();
        let bridge = fixture();
        let ro = |target: Option<&str>| ro((&state, &bridge), &root, (None, false), target).1;
        let mut before = None;
        for place in [5, 6] {
            let opened = ro(Some(&format!("10:{place}")));
            assert_eq!(opened["note"], Value::Null);
            for (universe, now) in [(11, before), (10, Some(published(10, place)))] {
                let client =
                    json!({ "pid": std::process::id(), "placeId": place, "gameId": universe });
                state.confirm_studio_launch(&client);
                assert_eq!(automation::studio_target_for_root(&root), now);
            }
            before = Some(published(10, place));
            assert_eq!(ro(None)["target"], json!(before));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_closed_place_of_another_project_does_not_become_the_projects_own() {
        let file = |path: PathBuf| {
            std::fs::write(&path, []).unwrap();
            automation::StudioReopenTarget {
                file: Some(path),
                game_id: None,
                place_id: None,
            }
        };
        let others = crate::tests::support::temp_dir("closes-others");
        for published_place in [false, true] {
            let root = reopen_project("closes-another", None);
            let own = match published_place {
                true => published(10, 5),
                false => file(root.join("name.rbxl")),
            };
            let state = automation::State::default();
            let bridge = crate::studio::bridge::routing_tests::fixture();
            let context = bind_as_command(&state, &bridge, &root, op::PUSH, &json!({}));
            let closed = |target: &automation::StudioReopenTarget| {
                let open = automation::OpenStudio {
                    target: target.clone(),
                    studio: Kind::Headless,
                    pid: None,
                };
                remember_closed(&context, &state, open);
                automation::studio_target_for_root(&root)
            };
            // Without a place of its own the project goes on with this one.
            assert_eq!(closed(&own), Some(own.clone()));
            for other in [file(others.join("other.rbxl")), published(10, 6)] {
                assert_eq!(closed(&other), Some(own.clone()), "{other:?}");
            }
            let second = file(root.join("second.rbxl"));
            assert_eq!(closed(&second), Some(second.clone()));
        }
    }

    #[test]
    fn ro_opens_a_place_in_the_studio_it_was_last_open_in() {
        use crate::studio::bridge::routing_tests::fixture;
        record_launches();
        let root = reopen_project("opens-as-before", Some("published:10:5"));
        let file = root.join("name.rbxl").display().to_string();
        // As `sx` and `so` note a file.
        let closed = serde_json::from_value(json!({ "file": file, "gameId": 0, "placeId": 0 }));
        for (last, pin, given, opened) in [
            (published(10, 6), None, None, "usual"),
            (published(10, 5), None, None, "headless"),
            // The project opened another place since.
            (published(10, 6), None, None, "headless"),
            (published(10, 5), None, Some("10:5"), "usual"),
            (closed.unwrap(), Some(file.as_str()), None, "headless"),
        ] {
            let open = automation::OpenStudio {
                target: last,
                studio: Kind::Headless,
                pid: None,
            };
            automation::write_studio_target_for_root(&root, &open).unwrap();
            let state = automation::State::default();
            let (context, answer) = ro((&state, &fixture()), &root, (pin, true), given);
            assert_eq!(answer["studio"], opened, "{given:?} {:?}", open.target);
            if opened == "headless" {
                let noted = automation::last_studio(&root, &open.target);
                assert_eq!(noted, Kind::Headless);
            }
            let launched = serde_json::from_value(answer["target"].clone()).unwrap();
            let opens = || state.recent_studio_launch(&context, &launched);
            assert!(opens().is_some());
            state.clear_studio_launch(std::process::id());
            assert!(opens().is_none(), "it was closed");
            let unsaved = automation::OpenStudio {
                target: serde_json::from_value(json!({})).unwrap(),
                studio: Kind::Usual,
                pid: None,
            };
            let before = state.studio_target(&context);
            state.remember_studio(&context, unsaved);
            assert!(before.is_some() && state.studio_target(&context) == before);
            let other = automation::OpenStudio {
                target: published(10, 9),
                ..open
            };
            automation::write_studio_target_for_root(&root, &other).unwrap();
            assert_eq!(state.studio_target(&context), Some(other.target));
        }
        // As versions before noted a new place that was closed unsaved.
        std::fs::write(root.join(".renium/studio-target.json"), "{}").unwrap();
        assert_eq!(automation::studio_target_for_root(&root), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_place_that_ended_without_a_window_comes_back_so_for_another_project() {
        use crate::studio::bridge::routing_tests::fixture;
        let name = "automation::runtime::tests::a_place_that_ended_without_a_window_comes_back_so_for_another_project";
        if !crate::tests::support::runs_for_a_new_user(name) {
            return;
        }
        record_launches();
        let root = reopen_project("asks-for-it", Some("published:10:5"));
        let opens_in = || {
            let state = automation::State::default();
            ro((&state, &fixture()), &root, (None, false), None).1["studio"].clone()
        };
        assert_eq!(opens_in(), "usual");
        let sessions = crate::app::update::user_data_dir()
            .unwrap()
            .join("headless");
        std::fs::create_dir_all(&sessions).unwrap();
        for (place, studio) in [(6, "usual"), (5, "headless")] {
            let ended = json!(published(10, place)).to_string();
            std::fs::write(sessions.join("1-1.place"), ended).unwrap();
            assert_eq!(opens_in(), studio, "place {place} ended without a window");
        }
    }

    #[test]
    fn a_place_leased_to_another_task_is_refused_and_its_holder_opens_it() {
        use crate::studio::bridge::routing_tests::fixture;
        use renium_plugin_sdk::lease;
        record_launches();
        let leases = crate::tests::support::temp_dir("place-leases");
        crate::plugins::TEST_LEASES.set(Some(leases.clone()));
        let claim = lease::Registry::new(leases.clone())
            .acquire("studio-place-4321", "example", "task", &leases)
            .unwrap()
            .claim;
        let state = automation::State::default();
        let bridge = fixture();
        let synced = reopen_project("lease-synced", Some("published:10:5"));
        let placeless = reopen_project("lease-placeless", None);
        let asked = |root: &Path, (pin, target, check): (Option<&str>, Option<&str>, bool)| {
            let _pin = crate::app::context::select_automation_for_thread(
                None,
                root.join("renium.project.jsonc"),
                pin.map(str::to_string),
            );
            automation::commands::reopen_parameters(target.map(Path::new), Some(root), check)
                .unwrap()
        };
        let bind = |root: &Path, request: &Value, claim: Option<&lease::Claim>| {
            let mut parameters = crate::daemon::bind_scope(op::STUDIO_OPEN, request);
            parameters["root"] = json!(root);
            parameters["resourceLease"] = json!(claim);
            bound_context::bind(&state, &bridge, &parameters)
                .map(|bound| {
                    crate::plugins::verify_lease_ack(claim.is_some(), &bound).unwrap();
                    state.context(bound["id"].as_u64().unwrap()).unwrap()
                })
                .map_err(|failure| failure.0.c)
        };
        for root in [synced.as_path(), placeless.as_path()] {
            for (pin, target, check) in [
                (Some("10:4321"), None, false),
                (None, Some("10:4321"), false),
                (Some("10:4321"), None, true),
                (None, Some("4321"), true),
            ] {
                let request = asked(root, (pin, target, check));
                assert_eq!(
                    bind(root, &request, None).err().as_deref(),
                    Some("resource_owned"),
                    "{root:?} {pin:?} {target:?}"
                );
            }
            let offline = offline_open_check_with(
                Some(root),
                &asked(root, (None, Some("10:4321"), true)),
                &mut automation::lookup_universe_for_place,
            );
            assert!(
                offline.is_err_and(|error| error.to_string().contains("is owned by task task")),
                "{root:?}"
            );
        }
        for (pin, target) in [(None, Some("10:4321")), (Some("10:4321"), None)] {
            let request = asked(placeless.as_path(), (pin, target, false));
            let context = bind(placeless.as_path(), &request, Some(&claim)).unwrap();
            assert_eq!(context.place_id, Some(4321));
            bound_context::resolve_project(&state, context.id)
                .map_err(|failure| failure.0.m)
                .unwrap();
            let opened = open_studio(&context, &request, &state, &bridge).unwrap();
            assert_eq!(opened["target"], json!(published(10, 4321)));
        }
        let copy = placeless.join("Copy.rbxl");
        std::fs::write(&copy, []).unwrap();
        let copy = copy.display().to_string();
        let beside = asked(placeless.as_path(), (Some("10:4321"), Some(&copy), false));
        let pinned = crate::app::context::select_automation_for_thread(
            None,
            placeless.join("renium.project.jsonc"),
            Some("10:4321".into()),
        );
        assert_eq!(
            bind(placeless.as_path(), &beside, Some(&claim)).map(|context| context.place_id),
            Ok(Some(4321)),
            "the holder opens a file beside the place it pins"
        );
        drop(pinned);
        crate::plugins::TEST_LEASES.set(None);
        for folder in [synced, placeless, leases] {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    const GATE_TEST_WAIT: Duration = Duration::from_secs(10);
    #[test]
    fn reopen_check_reports_only_the_matching_edit_window() {
        let clients = [
            json!({"pid":101,"role":"edit","placeId":2,"gameId":10}),
            json!({"role":"client","placeId":3,"gameId":10}),
        ];
        assert_eq!(
            open_status(Some(published(10, 2)), "given", &clients)["connected"],
            true
        );
        assert_eq!(
            open_status(Some(published(10, 3)), "given", &clients)["connected"],
            false
        );
    }

    const PLAY_START_ENDED: &str = "play start ended";

    type Answer = std::sync::mpsc::Receiver<std::result::Result<Value, String>>;

    /// Runs the calling test alone in a child process: its requests select
    /// their contexts for the whole process, which every other test shares.
    fn runs_in_its_own_process(test: &str) -> bool {
        let test = format!("automation::runtime::tests::{test}");
        crate::tests::support::runs_in_its_own_process(&test)
    }

    /// A fixture Studio window: it answers every plugin call, a Luau run with
    /// the limit it was given, reports a test as begun once it was asked to
    /// start one, tells when it was asked to start or stop one, and records
    /// each call as (window, method, the window the request named).
    fn fixture_window(
        peer: std::net::TcpStream,
        window: &'static str,
        calls: Arc<Mutex<Vec<(String, String, String)>>>,
        play_requested: std::sync::mpsc::Sender<()>,
    ) {
        use tungstenite::{Message, WebSocket};
        std::thread::spawn(move || {
            let mut peer =
                WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None);
            let mut nonce = Value::Null;
            while let Ok(message) = peer.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let params = &request["params"];
                calls.lock_recover().push((
                    window.to_string(),
                    request["method"].as_str().unwrap_or_default().to_string(),
                    params["window"].as_str().unwrap_or(window).to_string(),
                ));
                if params["start"] == true {
                    nonce = params["launchNonce"].clone();
                } else if params["stop"] == true {
                    nonce = Value::Null;
                }
                if params["start"] == true || params["stop"] == true {
                    let _ = play_requested.send(());
                }
                let result = json!({
                    "ok": true,
                    "accepted": true,
                    "decision": params["decision"],
                    "window": window,
                    "running": !nonce.is_null(),
                    "starting": false,
                    "executing": !nonce.is_null(),
                    "engineStarted": !nonce.is_null(),
                    "launchNonce": nonce,
                    "results": [true, params["timeoutSeconds"], true, params["timeoutSeconds"]],
                });
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if peer.send(Message::Text(answer.to_string().into())).is_err() {
                    break;
                }
            }
        });
    }

    /// Two fixture Edit windows, `gate-a` and `gate-b`, each with a bound
    /// context of its own.
    struct TwoStudios {
        root: PathBuf,
        bridge: Arc<BridgeServer>,
        state: automation::State,
        a: u64,
        b: u64,
        calls: Arc<Mutex<Vec<(String, String, String)>>>,
        play_requested: Mutex<std::sync::mpsc::Receiver<()>>,
        next_request: std::sync::atomic::AtomicU64,
    }

    impl TwoStudios {
        fn open() -> Arc<Self> {
            use crate::automation::authorization::signed_fixture_request;
            use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
            let root = crate::tests::support::temp_dir("play-start-gates");
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(
                root.join("renium.project.jsonc"),
                r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
            )
            .unwrap();
            let bridge = Arc::new(fixture());
            let state = automation::State::default();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let (play_request, play_requested) = std::sync::mpsc::channel();
            let mut contexts = Vec::new();
            for (window, place) in [("gate-a", 21), ("gate-b", 22)] {
                fixture_window(
                    connect(&bridge, 0, edit_info(window, place)),
                    window,
                    Arc::clone(&calls),
                    play_request.clone(),
                );
                let bound = automation_parse_response_with_lease(
                    &signed_fixture_request(
                        &state,
                        json!({
                            "v": 1, "id": place, "op": op::BIND,
                            "p": { "root": root, "place": format!("10:{place}") }
                        }),
                    ),
                    &state,
                    &bridge,
                    0.1,
                    None,
                );
                assert_eq!(bound.ok, 1, "{}", serde_json::to_string(&bound).unwrap());
                contexts.push(bound.r.unwrap()["id"].as_u64().unwrap());
            }
            Arc::new(Self {
                root,
                bridge,
                state,
                a: contexts[0],
                b: contexts[1],
                calls,
                play_requested: Mutex::new(play_requested),
                next_request: std::sync::atomic::AtomicU64::new(100),
            })
        }

        /// Begins `play` and returns once the window of `gate-a` was asked to
        /// start or stop a test: the request then waits, poll after poll, for
        /// the test server to connect or to close.
        fn begin(
            self: &Arc<Self>,
            play: fn(&Self) -> std::result::Result<Value, String>,
        ) -> Answer {
            let (done, ended) = std::sync::mpsc::channel();
            let studios = Arc::clone(self);
            std::thread::spawn(move || {
                let _ = done.send(play(&studios));
            });
            self.play_requested
                .lock_recover()
                .recv_timeout(GATE_TEST_WAIT)
                .expect("gate-a was not asked to start or stop a test");
            ended
        }

        /// Runs `play` behind the gates and the selection of a play request of
        /// `gate-a`.
        fn behind_play_gates(
            &self,
            operation: u16,
            play: impl FnOnce() -> Result<Value>,
        ) -> std::result::Result<Value, String> {
            let request = |operation: u16| -> automation::Request {
                serde_json::from_value(json!({
                    "v": 1, "id": 90, "op": operation, "cx": self.a, "p": {}
                }))
                .unwrap()
            };
            let window = |operation| play_window(&request(operation), &self.state, &self.bridge);
            assert_eq!(window(op::RECORD_END).as_deref(), Some("gate-a"));
            assert_eq!(window(op::PUSH), None);
            let request = request(operation);
            let _gates = edit_request_guard(&request, &self.state, &self.bridge, 0.1, None)
                .map_err(|failure| failure.0.m)?;
            let context = resolve_connected_context(&self.state, &self.bridge, self.a, 0.1)
                .map_err(|failure| failure.0.m)?;
            let _selection = select_bridge_context(&context, &self.bridge);
            let result = play();
            let selected = crate::app::context::automation_runtime();
            let pinned = self
                .bridge
                .runtime_pin_for_selector(BridgeTarget::Edit, None)
                .map(|pin| pin.runtime_id);
            self.calls.lock_recover().push((
                "gate-a".into(),
                PLAY_START_ENDED.into(),
                "gate-a".into(),
            ));
            if selected.as_deref() != Some("gate-a") || pinned.as_deref().ok() != Some("gate-a") {
                return Err(format!(
                    "after its waits the play request had selected {selected:?} and pinned {pinned:?}"
                ));
            }
            result.map_err(|error| format!("{error:#}"))
        }

        fn play_start(&self) -> std::result::Result<Value, String> {
            self.behind_play_gates(op::PLAY_START, || {
                let launch = crate::studio::automation::TestLaunch {
                    nonce: "gate-launch".into(),
                    edit_runtime_id: "gate-a".into(),
                    every: Default::default(),
                    first: true,
                    lent: false,
                };
                crate::studio::automation::start_fixture_launch(
                    &self.bridge,
                    &launch,
                    &std::thread::sleep,
                )
            })
        }

        fn play_stop(&self) -> std::result::Result<Value, String> {
            self.behind_play_gates(op::PLAY_STOP, || {
                crate::studio::automation::stop_play_session(
                    &self.bridge,
                    "gate-a",
                    crate::studio::automation::Ends::Any,
                    &std::thread::sleep,
                )
            })
        }

        /// Connects the test server of `gate-a`'s launch, which is what the
        /// play start waits for, and returns its connection.
        fn connect_test_server(&self) -> std::net::TcpStream {
            use crate::studio::bridge::BRIDGE_ROLE_PLAY_SERVER;
            use crate::studio::bridge::routing_tests::{connect, play_info};
            let mut info = play_info("gate-a-server", "gate-a", BRIDGE_ROLE_PLAY_SERVER, "", 21);
            info.launch_nonce = "gate-launch".into();
            let server = connect(&self.bridge, 0, info);
            let connection = server.try_clone().unwrap();
            fixture_window(
                server,
                "gate-a-server",
                Arc::clone(&self.calls),
                std::sync::mpsc::channel().0,
            );
            connection
        }

        /// A gated Edit request of `context` that names the window it is for.
        fn edit_request(
            &self,
            context: u64,
            window: &'static str,
        ) -> std::result::Result<Value, String> {
            use crate::automation::authorization::signed_fixture_request;
            let id = self
                .next_request
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let response = automation_parse_response_with_lease(
                &signed_fixture_request(
                    &self.state,
                    json!({
                        "v": 1, "id": id, "op": op::MULTI_EDIT, "cx": context,
                        "p": { "window": window }
                    }),
                ),
                &self.state,
                &self.bridge,
                0.1,
                None,
            );
            if response.ok == 1 {
                let answer = response.r.unwrap_or_default();
                assert_eq!(answer.get("syncReview"), None, "nothing is to review");
                Ok(answer)
            } else {
                Err(serde_json::to_string(&response).unwrap())
            }
        }

        fn send_edit_request(self: &Arc<Self>, context: u64, window: &'static str) -> Answer {
            let (done, answer) = std::sync::mpsc::channel();
            let studios = Arc::clone(self);
            std::thread::spawn(move || {
                let _ = done.send(studios.edit_request(context, window));
            });
            answer
        }

        fn play_start_ended(&self) -> bool {
            self.calls
                .lock_recover()
                .iter()
                .any(|(_, method, _)| method == PLAY_START_ENDED)
        }

        /// Every request reached the window it named, and `gate-b` was never
        /// asked about the test `gate-a` started.
        fn assert_calls_stayed_in_their_studios(&self) {
            for (window, method, named) in self.calls.lock_recover().iter() {
                assert_eq!(window, named, "{method} reached another Studio's window");
                assert!(
                    window != "gate-b"
                        || !matches!(method.as_str(), "startStopPlay" | "deviceSimulator"),
                    "gate-b was asked {method}"
                );
            }
        }
    }

    #[test]
    fn a_restarted_session_cannot_receive_fixture_luau() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("a_restarted_session_cannot_receive_fixture_luau") {
            return;
        }
        let studios = TwoStudios::open();
        studios.connect_test_server();
        let reply = automation_parse_response_with_lease(
            &signed_fixture_request(
                &studios.state,
                json!({
                    "v":1, "id":90, "op":op::LUAU, "cx":studios.a,
                    "p":{"server":true,"ownedLaunch":"previous-launch","code":"return true"}
                }),
            ),
            &studios.state,
            &studios.bridge,
            0.1,
            None,
        );
        let error = reply.e.expect("fixture should have been refused").m;
        assert!(error.contains("Play changed"), "{error}");
        assert!(
            !studios
                .calls
                .lock_recover()
                .iter()
                .any(|(_, method, _)| method == "executeLuau")
        );
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_start_under_a_running_live_sync_keeps_what_studio_changed() {
        use crate::studio::bridge::routing_tests::{connect, edit_info};
        use tungstenite::{Message, WebSocket, protocol::Role};
        let name = "a_start_under_a_running_live_sync_keeps_what_studio_changed";
        if !runs_in_its_own_process(name) {
            return;
        }
        let studios = TwoStudios::open();
        let peer = connect(&studios.bridge, 0, edit_info("live", 21));
        let (asked, resets) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut peer = WebSocket::from_raw_socket(peer, Role::Client, None);
            while let Ok(message) = peer.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                if request["method"] == "getStudioChangeState" {
                    let _ = asked.send(request["params"]["reset"] == true);
                }
                let answer = json!({ "id": request["id"], "ok": true, "result": { "ok": true } });
                if peer.send(Message::Text(answer.to_string().into())).is_err() {
                    break;
                }
            }
        });
        let context = (studios.state)
            .attach_context_runtime(studios.a, "live".into(), None)
            .unwrap();
        let live = studios.state.live_sync();
        for runs in [false, true] {
            if runs {
                live.fixture_writing(context.id, Path::new(&context.root), Some("live"));
            }
            assert_eq!(live.runs(&context), runs);
            let begun = begin_live_tracking(
                &context,
                &json!({}),
                live.runs(&context),
                &studios.bridge,
                1.,
            );
            assert!(begun.is_ok(), "{}", begun.unwrap_err().0.m);
            assert_eq!(resets.try_iter().collect::<Vec<_>>(), [!runs]);
        }
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_push_after_its_studio_closed_names_the_way_on() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("a_push_after_its_studio_closed_names_the_way_on") {
            return;
        }
        let studios = TwoStudios::open();
        let ask = |request: Value| {
            automation_parse_response_with_lease(
                &signed_fixture_request(&studios.state, request),
                &studios.state,
                &studios.bridge,
                0.1,
                None,
            )
        };
        let bound = ask(json!({
            "v": 1, "id": 90, "op": op::BIND, "p": { "root": studios.root, "place": "10:23" }
        }));
        let context = bound.r.unwrap()["id"].as_u64().unwrap();

        let mark = studios.root.join(".renium/live-watch-state.enabled");
        std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
        std::fs::write(&mark, r#"{"version":1,"target":"published:10:23"}"#).unwrap();
        let stopped = ask(json!({ "v": 1, "id": 92, "op": op::LIVE_STOP, "cx": context, "p": {} }));
        assert_eq!(
            stopped.ok,
            1,
            "{}",
            serde_json::to_string(&stopped).unwrap()
        );
        // The watcher of the project may look at the file just then: Wine keeps
        // its name until that is done.
        let removed = Instant::now();
        while mark.exists() {
            assert!(removed.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }

        studios
            .state
            .attach_context_runtime(context, "closed-window".into(), None);
        let failure = ask(json!({ "v": 1, "id": 91, "op": op::PUSH, "cx": context, "p": {} }))
            .e
            .unwrap();
        assert_eq!(failure.c, "no_studio");
        assert!(!failure.m.contains("runtime"), "{}", failure.m);

        let bound = (studios.state)
            .attach_context_runtime(context, "gate-a".into(), None)
            .unwrap();
        let run = || {
            let (none, bridge) = (json!({}), &studios.bridge);
            automation_dispatch_with_retry(u16::MAX, &bound, &none, bridge, 0.1, false)
                .unwrap_err()
                .0
                .m
        };
        assert!(run().starts_with("Unsupported"), "{}", run());
        studios.bridge.retire_runtime("gate-a");
        assert_eq!(run(), ended_text(BridgeTarget::Edit));
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_wait_in_play_leaves_its_runtime_to_other_commands() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("a_wait_in_play_leaves_its_runtime_to_other_commands") {
            return;
        }
        let studios = TwoStudios::open();
        studios.connect_test_server();
        let running = studios
            .bridge
            .try_acquire_runtime_gate("gate-a-server", "luau");
        assert!(running.is_some());
        let waited = automation_parse_response_with_lease(
            &signed_fixture_request(
                &studios.state,
                json!({
                    "v": 1, "id": 90, "op": op::WAIT, "cx": studios.a,
                    "p": { "server": true, "condition": "shared.ready", "timeout": 5 }
                }),
            ),
            &studios.state,
            &studios.bridge,
            0.1,
            None,
        );
        assert_eq!(waited.r.unwrap()["ok"], true);
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_review_is_prepared_of_what_needs_one() {
        let state = automation::State::default();
        let mut context = automation::tests::context_in("root", "project", "1");
        context.runtime_id = Some("edit".into());
        let prepare = |operation: u16, asked: Value| {
            let asked = json!({ "op": operation, "p": asked });
            prepare_review(&context, &asked, &state).map_err(|failure| failure.0.m)
        };
        for (operation, asked, refusal) in [
            (op::LUAU, json!({}), "luau does not require review"),
            (op::PUSH, json!([]), "review-prepare p.p must be an object"),
            (
                op::PUSH,
                json!({ "verify": true }),
                "Read-only requests run directly without review",
            ),
        ] {
            assert_eq!(prepare(operation, asked).unwrap_err(), refusal);
        }
        for (operation, runtime) in [(op::PLACE_PUBLISH, json!("edit")), (op::PUSH, Value::Null)] {
            let review = prepare(operation, json!({})).unwrap();
            let asked = state.reviewed(review["reviewId"].as_str().unwrap());
            assert_eq!(asked.unwrap().1["runtimeId"], runtime);
        }
    }

    /// A Studio that is named by its process needs no place.
    #[test]
    fn an_experience_without_a_selected_place_takes_only_requests_for_a_process() {
        use crate::automation::authorization::signed_fixture_request;
        let root = crate::tests::support::temp_dir("no-place-selected");
        let experience = r#"{"schemaVersion":1,"places":{}}"#;
        std::fs::write(root.join("renium.experience.json"), experience).unwrap();
        let bridge = Arc::new(crate::studio::bridge::routing_tests::fixture());
        let state = automation::State::default();
        let asked = json!({ "root": root, "experienceOnly": true });
        let bound = bound_context::bind(&state, &bridge, &asked).map_err(|failure| failure.0.m);
        let context = bound.unwrap()["id"].clone();
        let close = |asked: Value| {
            let request = json!({
                "v": 1, "id": 1, "op": op::REVIEW_PREPARE, "cx": context,
                "p": { "op": op::STUDIO_CLOSE, "p": asked },
            });
            let request = signed_fixture_request(&state, request);
            automation_parse_response_with_lease(&request, &state, &bridge, 0.1, None)
        };
        let refused = close(json!({})).e.unwrap();
        assert_eq!(refused.c, "no_project", "{}", refused.m);
        let prepared = close(json!({ "pid": u64::MAX })).r.unwrap();
        assert!(prepared["reviewId"].is_string(), "{prepared}");
    }

    #[test]
    fn a_play_session_is_outdated_once_its_place_was_edited() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("a_play_session_is_outdated_once_its_place_was_edited") {
            return;
        }
        let studios = TwoStudios::open();
        let session = |id: u64| {
            let response = automation_parse_response_with_lease(
                &signed_fixture_request(
                    &studios.state,
                    json!({
                        "v": 1, "id": id, "op": op::PLAY_START, "cx": studios.a,
                        "p": { "probe": true }
                    }),
                ),
                &studios.state,
                &studios.bridge,
                0.1,
                None,
            );
            let session = response.r.unwrap_or_default();
            (session["running"].clone(), session["outdated"].clone())
        };
        assert_eq!(session(90).0, false);
        let play = studios.begin(TwoStudios::play_start);
        studios.connect_test_server();
        play.recv_timeout(GATE_TEST_WAIT)
            .expect("the play start did not end")
            .unwrap();
        assert_eq!(session(91), (json!(true), json!(false)));
        // Files that wait to be sent are newer than it too.
        let live = studios.state.live_sync();
        live.fixture_writing(studios.a, &studios.root, Some("gate-a"));
        assert_eq!(session(93), (json!(true), json!(false)));
        live.fixture_waiting(studios.a, "src/Shop.luau");
        assert_eq!(session(94), (json!(true), json!(true)));
        studios.edit_request(studios.a, "gate-a").unwrap();
        assert_eq!(session(92), (json!(true), json!(true)));
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn studio_gets_the_whole_limit_of_a_run_and_of_an_edit_wait() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("studio_gets_the_whole_limit_of_a_run_and_of_an_edit_wait") {
            return;
        }
        let studios = TwoStudios::open();
        let ask = |id: u64, operation: u16, parameters: Value| {
            automation_parse_response_with_lease(
                &signed_fixture_request(
                    &studios.state,
                    json!({ "v": 1, "id": id, "op": operation, "cx": studios.a, "p": parameters }),
                ),
                &studios.state,
                &studios.bridge,
                0.1,
                None,
            )
        };
        let run = ask(90, op::LUAU, json!({ "code": "return 1", "timeout": 200 }));
        assert_eq!(run.r.unwrap()["results"][1], 200.0);
        let wait = ask(
            91,
            op::WAIT,
            json!({ "condition": "true", "result": "return 1", "timeout": 200 }),
        );
        assert!(wait.r.unwrap()["result"].as_f64().unwrap() > 190.0);
        let refused = ask(92, op::LUAU, json!({ "code": "return 1", "timeout": 4000 }));
        assert!(refused.e.unwrap().m.contains("3600"));
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_play_start_its_queued_request_and_another_studio_never_deadlock() {
        if !runs_in_its_own_process(
            "a_play_start_its_queued_request_and_another_studio_never_deadlock",
        ) {
            return;
        }
        let studios = TwoStudios::open();
        let play = studios.begin(TwoStudios::play_start);
        let queued = [
            studios.send_edit_request(studios.a, "gate-a"),
            studios.send_edit_request(studios.a, "gate-a"),
        ];
        let (done, answers) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let studios = Arc::clone(&studios);
            let done = done.clone();
            std::thread::spawn(move || {
                for _ in 0..20 {
                    let _ = done.send(studios.edit_request(studios.b, "gate-b"));
                }
            });
        }
        let live_sync = {
            let studios = Arc::clone(&studios);
            let root = studios.state.context(studios.a).unwrap().root;
            std::thread::spawn(move || {
                while !studios.play_start_ended() {
                    let taken =
                        studios
                            .bridge
                            .try_acquire_edit_gate(Some("gate-a"), &root, "live-sync");
                    assert!(
                        taken.is_none() || studios.play_start_ended(),
                        "gate-a's Live Sync got its Edit gate during gate-a's play start"
                    );
                    drop(taken);
                    drop(
                        studios
                            .bridge
                            .try_acquire_edit_gate(Some("gate-b"), &root, "live-sync"),
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let mut answered = 0;
        let mut next_answer = |waiting_for: &str| {
            let answer = answers
                .recv_timeout(GATE_TEST_WAIT)
                .unwrap_or_else(|_| panic!("gate-b's requests stopped {waiting_for}"))
                .unwrap();
            assert_eq!(answer["window"], "gate-b");
            answered += 1;
        };
        for _ in 0..5 {
            next_answer("during gate-a's play start");
        }
        studios.connect_test_server();
        play.recv_timeout(GATE_TEST_WAIT)
            .expect("the play start did not end")
            .unwrap();
        for answer in queued {
            let answer = answer
                .recv_timeout(GATE_TEST_WAIT)
                .expect("gate-a's queued request never ran")
                .unwrap();
            assert_eq!(answer["window"], "gate-a");
        }
        for _ in 5..40 {
            next_answer("after gate-a's play start");
        }
        assert_eq!(answered, 40);
        live_sync.join().unwrap();
        studios.assert_calls_stayed_in_their_studios();
        assert_eq!(
            crate::app::context::automation_runtime(),
            None,
            "a request left its selection behind"
        );
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_play_stop_waits_for_the_test_to_close_and_leaves_other_studios_free() {
        if !runs_in_its_own_process(
            "a_play_stop_waits_for_the_test_to_close_and_leaves_other_studios_free",
        ) {
            return;
        }
        let studios = TwoStudios::open();
        let play = studios.begin(TwoStudios::play_start);
        let server = studios.connect_test_server();
        play.recv_timeout(GATE_TEST_WAIT)
            .expect("the play start did not end")
            .unwrap();
        let stop = studios.begin(TwoStudios::play_stop);
        let answer = studios
            .send_edit_request(studios.b, "gate-b")
            .recv_timeout(GATE_TEST_WAIT)
            .expect("gate-b waited for gate-a's play stop")
            .unwrap();
        assert_eq!(answer["window"], "gate-b");
        assert!(
            stop.try_recv().is_err(),
            "the stop ended while the test server was still open"
        );
        server.shutdown(std::net::Shutdown::Both).unwrap();
        let stopped = stop
            .recv_timeout(GATE_TEST_WAIT)
            .expect("the play stop did not end")
            .unwrap();
        assert_eq!(stopped["action"], "stop");
        studios.assert_calls_stayed_in_their_studios();
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_direct_edit_is_pulled_from_the_studio_that_took_it() {
        use crate::studio::bridge::routing_tests::{connect, edit_info};
        if !runs_in_its_own_process("a_direct_edit_is_pulled_from_the_studio_that_took_it") {
            return;
        }
        let studios = TwoStudios::open();
        for (window, place) in [("gate-a", 21), ("gate-b", 22)] {
            fixture_window(
                connect(&studios.bridge, 1, edit_info(window, place)),
                window,
                Arc::clone(&studios.calls),
                std::sync::mpsc::channel().0,
            );
        }
        let (state, bridge) = (&studios.state, &studios.bridge);
        for (id, window) in [(studios.b, "gate-b"), (studios.a, "gate-a")] {
            (state.live_sync()).fixture_writing(id, &studios.root, Some(window));
            studios.calls.lock_recover().clear();
            let edit = json!({ "service": "Workspace" });
            let mut result = json!({ "propertyUpdated": 1 });
            let context = state.context(id).unwrap();
            pull_direct_edit_into_files(&context, &edit, state, bridge, 0.1, &mut result);
            let calls = studios.calls.lock_recover().clone();
            assert!(!calls.is_empty(), "{result}");
            for (asked, method, _) in calls {
                assert_eq!(asked, window, "{method}");
            }
        }
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn an_edit_left_to_live_sync_does_not_wait_behind_what_it_sends() {
        if !runs_in_its_own_process("an_edit_left_to_live_sync_does_not_wait_behind_what_it_sends")
        {
            return;
        }
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        let approved = |push: Value| approved_by_live_sync(&context, &push, &studios.state);
        assert!(approved(json!({})).is_none());
        (studios.state.live_sync()).fixture_writing(studios.a, &studios.root, None);
        assert_eq!(approved(json!({ "yes": false })).unwrap()["yes"], true);
        assert!(approved(json!({ "replaceStudio": true })).is_none());
        let gate = acquire_context_gate(&studios.bridge, &context, op::PUSH);
        let (done, answer) = std::sync::mpsc::channel();
        let worker = Arc::clone(&studios);
        std::thread::spawn(move || {
            let push = json!({ "deferToLiveSync": true, "changedPaths": ["src/Shop.luau"] });
            let review = worker.state.prepare_review(&context, op::PUSH, push);
            let apply = json!({ "v": 1, "id": 1, "op": op::REVIEW_APPLY, "cx": worker.a, "p": { "reviewId": review } });
            let response = automation_parse_response_with_lease(
                &crate::automation::authorization::signed_fixture_request(&worker.state, apply),
                &worker.state,
                &worker.bridge,
                0.1,
                None,
            );
            let _ = done.send((response, worker.state.reviewed(&review)));
        });
        let (response, kept) = answer
            .recv_timeout(Duration::from_secs(5))
            .expect("the edit waited behind the push of Live Sync");
        drop(gate);
        let response = response.r.unwrap();
        assert_eq!(
            (&response["liveSync"], &response["pushed"]),
            (&json!(true), &json!(false))
        );
        assert!(kept.is_none(), "a review counts once");
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_comparison_is_not_left_to_live_sync() {
        if !runs_in_its_own_process("a_comparison_is_not_left_to_live_sync") {
            return;
        }
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        (studios.state.live_sync()).fixture_writing(studios.a, &studios.root, None);
        let is_left = |verify: bool| {
            let push = json!({ "deferToLiveSync": true, "verify": verify });
            let (state, bridge) = (&studios.state, &studios.bridge);
            let answer =
                automation_dispatch_managed(op::PUSH, &context, &push, state, bridge, 0.1, false);
            answer.is_ok_and(|answer| answer["liveSync"] == true)
        };
        assert_eq!([is_left(false), is_left(true)], [true, false]);
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_request_stays_out_of_studio_in_the_turn_of_another_agent() {
        if !runs_in_its_own_process("a_request_stays_out_of_studio_in_the_turn_of_another_agent") {
            return;
        }
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        let other = studios.state.context(studios.b).unwrap();
        let ask = json!({ "action": "ask", "name": "lamps", "minutes": 5 });
        let begun = in_its_studio(&context, &studios.bridge, |studio| {
            line::serve(studio, &ask)
        });
        assert!(begun.is_ok_and(|begun| begun["yours"] == true));
        let status = automation_dispatch_managed(
            op::STUDIO_STATUS,
            &context,
            &json!({}),
            &studios.state,
            &studios.bridge,
            0.1,
            true,
        );
        let status = status.unwrap_or_else(|failure| panic!("{}", failure.0.m));
        assert!(status["turn"].as_str().unwrap().contains("lamps"));
        let review = |operation, parameters| json!({ "reviewId": studios.state.prepare_review(&context, operation, parameters) });
        let enters = |turn: &str, context: &automation::BoundContext, op: u16, p: &Value| {
            let request = json!({ "v": 1, "id": 1, "op": op, "cx": context.id, "p": p });
            let request = serde_json::from_value(request).unwrap();
            let done = crate::daemon::fixture_request_notices(crate::daemon::Caller {
                turn: turn.to_string(),
                is_agent: true,
                ..Default::default()
            });
            let entered = enter_studio(&request, context, &studios.state, &studios.bridge, None);
            done();
            entered.is_ok()
        };
        let edited = json!({ "editor": true });
        for (op, parameters, works) in [
            (op::LUAU, json!({}), true),
            (op::SHOT, json!({ "player": "1" }), true),
            (op::PLAY_START, json!({}), true),
            (op::STUDIO_OPEN, json!({}), true),
            (op::REMOVE, edited.clone(), true),
            (op::REVIEW_APPLY, review(op::PUSH, json!({})), true),
            (op::REVIEW_APPLY, review(op::REMOVE, edited), true),
            (op::REVIEW_APPLY, review(op::REMOVE, json!({})), false),
            (op::REMOVE, json!({}), false),
        ] {
            assert_eq!(enters("", &context, op, &parameters), !works, "{op}");
            assert!(enters("lamps", &context, op, &parameters), "{op}");
            assert!(enters("", &other, op, &parameters), "{op}");
        }
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn studio_review_decisions_bypass_a_running_import_and_its_gate() {
        if !runs_in_its_own_process("studio_review_decisions_bypass_a_running_import_and_its_gate")
        {
            return;
        }
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        let gate = acquire_context_gate(&studios.bridge, &context, op::PUSH);
        let (done, answer) = std::sync::mpsc::channel();
        let worker = Arc::clone(&studios);
        let task = std::thread::spawn(move || {
            // The PID is deliberately out of range so no process can be
            // closed. Its refusal must not wait on this project's import.
            let review =
                worker
                    .state
                    .prepare_review(&context, op::STUDIO_CLOSE, json!({"pid":u64::MAX}));
            let apply = json!({"v":1,"id":899,"op":op::REVIEW_APPLY,"cx":worker.a,
                "p":{"reviewId":review}});
            let named = serde_json::from_value(apply.clone()).unwrap();
            assert_eq!(served_name(&named, &worker.state), "studio-close");
            let close = automation_parse_response_with_lease(
                &crate::automation::authorization::signed_fixture_request(&worker.state, apply),
                &worker.state,
                &worker.bridge,
                0.1,
                None,
            );
            assert!(close.e.unwrap().m.contains("Studio pid out of range"));
            // Neither does a forced close of the selected Studio.
            let prepare = json!({"v":1,"id":898,"op":op::REVIEW_PREPARE,"cx":worker.a,
                "p":{"op":op::STUDIO_CLOSE,"p":{"localAction":"terminate"}}});
            let prepared = automation_parse_response_with_lease(
                &crate::automation::authorization::signed_fixture_request(&worker.state, prepare),
                &worker.state,
                &worker.bridge,
                0.1,
                None,
            );
            let review = prepared.r.unwrap();
            assert!((worker.state).review_is_pid_close(review["reviewId"].as_str().unwrap()));
            for decision in ["apply", "skip"] {
                let response = automation_parse_response_with_lease(
                    &crate::automation::authorization::signed_fixture_request(
                        &worker.state,
                        json!({"v":1,"id":900,"op":op::REVIEW_APPLY,"cx":worker.a,
                            "p":{"studioDecision":true,"decision":decision}}),
                    ),
                    &worker.state,
                    &worker.bridge,
                    0.1,
                    None,
                );
                done.send((decision, response)).unwrap();
            }
        });
        let first = answer.recv_timeout(Duration::from_secs(2));
        let second = if first.is_ok() {
            answer.recv_timeout(Duration::from_secs(2)).ok()
        } else {
            None
        };
        import_settle::finish_request(None).unwrap();
        drop(gate);
        task.join().unwrap();
        for (decision, response) in [
            first.expect("review waited for settlement"),
            second.expect("skip waited for settlement"),
        ] {
            assert_eq!(
                response.ok,
                1,
                "{}",
                serde_json::to_string(&response).unwrap()
            );
            assert_eq!(response.r.unwrap()["decision"], decision);
        }
        let _ = fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn close_request_cancels_settlement_before_waiting_for_its_gate() {
        if !runs_in_its_own_process("close_request_cancels_settlement_before_waiting_for_its_gate")
        {
            return;
        }
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        let gate = acquire_context_gate(&studios.bridge, &context, op::PUSH);
        let client = Arc::new(BridgeRequestLease::new("finished-import-client".into()));
        let active = studios.bridge.activate_request_lease(client).unwrap();
        import_settle::continue_request(&context, &studios.bridge).unwrap();
        let continuation = studios.bridge.active_request_lease().unwrap();
        let close_lease = Arc::new(BridgeRequestLease::new("cancelled-close-client".into()));
        let worker_lease = Arc::clone(&close_lease);
        let worker = Arc::clone(&studios);
        let task = std::thread::spawn(move || {
            let request: automation::Request = serde_json::from_value(json!({
                "v":1,"id":902,"op":op::STUDIO_CLOSE,"cx":worker.a,"p":{"localAction":"terminate"}
            }))
            .unwrap();
            execute_gated(
                &request,
                Some(None),
                &worker.state,
                &worker.bridge,
                0.1,
                Some(&worker_lease),
            )
            .map_err(|error| error.0.m)
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !continuation.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancelled = continuation.is_cancelled();
        // Cancel the fixture close before releasing the gate: no native window
        // operation may run against the fake Studio/test process.
        close_lease.cancel();
        import_settle::finish_request(Some("settlement cancelled by close")).unwrap();
        drop(active);
        drop(gate);
        assert!(task.join().unwrap().is_err());
        assert!(
            cancelled,
            "close queued behind the continuation it needed to cancel"
        );
        let _ = fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn failed_recovery_pull_preserves_the_original_settlement_failure() {
        if !runs_in_its_own_process(
            "failed_recovery_pull_preserves_the_original_settlement_failure",
        ) {
            return;
        }
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        import_settle::finish_request(Some("original accepted-state mismatch")).unwrap();
        let directory = fs::read_dir(Path::new(&context.root).join(".renium/import-settlement"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let pending = directory.join("pending.rmp");
        let original = fs::read(&pending).unwrap();
        let request: automation::Request = serde_json::from_value(json!({
            "v":1,"id":903,"op":op::PULL,"cx":studios.a,"p":{}
        }))
        .unwrap();
        // This fixture cannot capture service state, so the real recovery pull
        // fails before publication. Its failure must not rewrite the journal.
        let response = execute_gated(
            &request,
            Some(None),
            &studios.state,
            &studios.bridge,
            0.1,
            None,
        );
        assert!(response.is_err());
        assert_eq!(fs::read(&pending).unwrap(), original);
        let _ = fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn a_lease_is_cancelled_in_the_studio_that_works_under_it() {
        if !runs_in_its_own_process("a_lease_is_cancelled_in_the_studio_that_works_under_it") {
            return;
        }
        let studios = TwoStudios::open();
        let lease = Arc::new(BridgeRequestLease::new("lease-of-gate-a".into()));
        {
            let _active = studios
                .bridge
                .activate_request_lease(Arc::clone(&lease))
                .unwrap();
            studios
                .bridge
                .call_for_selector_runtime_with_timeout(
                    "applyEditorTransaction",
                    json!({ "window": "gate-a" }),
                    BridgeTarget::Edit,
                    None,
                    Some("gate-a"),
                    None,
                )
                .unwrap();
        }
        studios.bridge.clear_runtime_pins();
        studios.bridge.pin_runtime(BridgeTarget::Edit, "gate-b");
        studios.bridge.cancel_request_lease(&lease).unwrap();
        let cancelled_in = studios
            .calls
            .lock_recover()
            .iter()
            .filter(|(_, method, _)| method == "cancelRequestLease")
            .map(|(window, _, _)| window.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            cancelled_in,
            ["gate-a"],
            "the shared pin named gate-b when the lease was cancelled"
        );
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn lost_responses_do_not_replay_mutations_with_new_request_ids() {
        let lost = automation_failure(anyhow::anyhow!(
            "Bridge channel closed after sending the request"
        ));
        for operation in [
            op::LUAU,
            op::MULTI_EDIT,
            op::PUSH,
            op::PACKAGE_PUBLISH,
            op::PLACE_PUBLISH,
            op::INPUT,
            op::PLAY_START,
        ] {
            assert!(!automation_retry_is_safe(operation, &json!({}), &lost));
        }
        assert!(automation_retry_is_safe(
            op::STUDIO_STATUS,
            &json!({}),
            &lost
        ));
        assert!(automation_retry_is_safe(op::CONSOLE, &json!({}), &lost));
        assert!(!automation_retry_is_safe(
            op::CONSOLE,
            &json!({"clear": true}),
            &lost
        ));
        let rolled_back = automation_failure(anyhow::anyhow!(
            "Studio changed ReplicatedStorage while the filesystem transaction was staged; retry the sync"
        ));
        assert!(!automation_retry_is_safe(
            op::PUSH,
            &json!({}),
            &rolled_back
        ));
        assert!(!automation_retry_is_safe(
            op::LUAU,
            &json!({}),
            &rolled_back
        ));
        let helps = "Place ID conflicts with the project. Check `rbx cmp --help`";
        assert_eq!(automation_failure(anyhow::anyhow!(helps)).0.m, helps);
    }

    /// An unqueued Live Sync request and a queued request of one project
    /// both finish: neither holds something the other waits for.
    #[test]
    fn live_stop_and_a_queued_request_of_one_project_never_deadlock() {
        if !runs_in_its_own_process("live_stop_and_a_queued_request_of_one_project_never_deadlock")
        {
            return;
        }
        let studios = TwoStudios::open();
        // An `rbx l` on gate-a holds that runtime's gate alone.
        let running = studios
            .bridge
            .try_acquire_runtime_gate("gate-a", "luau")
            .unwrap();
        let queued_lease = Arc::new(BridgeRequestLease::new("queued-edit".into()));
        let (done, answers) = std::sync::mpsc::channel();
        {
            let worker = Arc::clone(&studios);
            let lease = Arc::clone(&queued_lease);
            let done = done.clone();
            std::thread::spawn(move || {
                let request: automation::Request = serde_json::from_value(json!({
                    "v":1,"id":910,"op":op::MULTI_EDIT,"cx":worker.a,"p":{"window":"gate-a"}
                }))
                .unwrap();
                let result = execute_gated(
                    &request,
                    Some(None),
                    &worker.state,
                    &worker.bridge,
                    0.1,
                    Some(&lease),
                );
                let _ = done.send(("queued edit", result.map_err(|failure| failure.0.m)));
            });
        }
        std::thread::sleep(Duration::from_millis(300));
        {
            let worker = Arc::clone(&studios);
            let done = done.clone();
            std::thread::spawn(move || {
                let request: automation::Request = serde_json::from_value(json!({
                    "v":1,"id":911,"op":op::LIVE_STOP,"cx":worker.a,"p":{}
                }))
                .unwrap();
                let result =
                    execute_gated(&request, None, &worker.state, &worker.bridge, 0.1, None);
                let _ = done.send(("live stop", result.map_err(|failure| failure.0.m)));
            });
        }
        std::thread::sleep(Duration::from_millis(300));
        drop(running);
        let first = answers.recv_timeout(Duration::from_secs(5));
        let second = answers.recv_timeout(Duration::from_secs(5));
        queued_lease.cancel();
        assert!(
            first.is_ok() && second.is_ok(),
            "deadlock: first={first:?} second={second:?}"
        );
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn only_a_pull_that_brought_nothing_names_what_live_sync_wrote() {
        let noted = |operation, mut result: Value, wrote: Option<&str>| {
            note_what_live_sync_wrote(operation, &mut result, || wrote.map(str::to_string));
            result["note"].as_str().map(str::to_string)
        };
        let wrote = Some("Live Sync wrote Door.luau");
        assert_eq!(noted(op::PULL, json!({}), wrote).as_deref(), wrote);
        assert_eq!(noted(op::PULL, json!({}), None), None);
        assert_eq!(noted(op::PUSH, json!({}), wrote), None);
        for brought in ["changedPaths", "removedPaths", "keptFiles", "error"] {
            let result = json!({ brought: ["src/Workspace/Door.luau"] });
            assert_eq!(noted(op::PULL, result, wrote), None, "{brought}");
        }
    }

    fn bound_to(runtime_id: &str) -> automation::BoundContext {
        automation::BoundContext {
            id: 1,
            initialized: true,
            project: "test".into(),
            root: String::new(),
            source: "src".into(),
            experience: String::new(),
            resource_lease: None,
            place_id: Some(20),
            game_id: Some(10),
            selector: String::new(),
            runtime_id: Some(runtime_id.into()),
            plugin_build: None,
            fingerprint: String::new(),
        }
    }

    #[test]
    fn a_status_has_what_studio_tells_of_the_place_it_has_open() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, respond};
        use tungstenite::{WebSocket, protocol::Role};
        let bridge = fixture();
        let peer = connect(&bridge, 0, edit_info("edit", 20));
        respond(
            WebSocket::from_raw_socket(peer, Role::Client, None),
            json!({ "ok": true, "teamCreate": true, "placeVersion": 12, "graphics": null }),
        );
        let status = studio_status_result(&bound_to("edit"), &json!({}), None, &bridge, 0.1);
        assert_eq!(
            [&status["teamCreate"], &status["placeVersion"]],
            [&json!(true), &json!(12)]
        );
        assert!(status.get("graphics").is_none(), "{status}");
    }

    #[test]
    fn a_status_names_the_sides_that_take_code() {
        use crate::studio::bridge::routing_tests::{
            connect, edit_info, fixture, play_info, respond,
        };
        use tungstenite::{WebSocket, protocol::Role};
        let sides = |roles: &[&str]| {
            let bridge = fixture();
            let peer = connect(&bridge, 0, edit_info("edit", 20));
            respond(
                WebSocket::from_raw_socket(peer, Role::Client, None),
                json!({ "ok": true, "playRunning": !roles.is_empty(), "playStarting": false }),
            );
            let playing = roles
                .iter()
                .map(|role| connect(&bridge, 0, play_info(role, "edit", role, "", 20)));
            let _playing = playing.collect::<Vec<_>>();
            let status = studio_status_result(&bound_to("edit"), &json!({}), None, &bridge, 0.1);
            (
                status["availableDataModels"].clone(),
                status["playState"].clone(),
            )
        };
        assert_eq!(sides(&[]), (json!(["Edit"]), json!("stopped")));
        assert_eq!(
            sides(&["play-server"]),
            (json!(["Edit", "Server"]), json!("running"))
        );
        assert_eq!(
            sides(&["play-server", "play-client"]),
            (json!(["Edit", "Server", "Client"]), json!("running"))
        );
    }

    #[test]
    fn a_request_beside_others_leaves_where_their_calls_go() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let bridge = fixture();
        let _edit = connect(&bridge, 0, edit_info("edit", 20));
        let context = bound_to("edit");
        let pins = || {
            let pins = bridge.runtime_pins.lock_recover();
            let mut pins = (pins.values())
                .map(|pin| pin.runtime_id.clone())
                .collect::<Vec<_>>();
            pins.sort();
            pins
        };
        let selected = select_bridge_context_for_request(&context, &bridge, false);
        bridge.pin_runtime(BridgeTarget::Server, "server");
        drop(selected);
        drop(select_bridge_context_for_request(&context, &bridge, true));
        assert_eq!(pins(), ["edit", "server"]);
        drop(select_bridge_context_for_request(&context, &bridge, false));
        assert_eq!(pins(), ["edit"]);
    }

    #[test]
    fn a_status_waits_as_long_as_it_asks_for() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        use tungstenite::{Message, WebSocket};
        let bridge = Arc::new(fixture());
        let peer = connect(&bridge, 0, edit_info("hangs", 51));
        std::thread::spawn(move || {
            let mut peer =
                WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None);
            let mut hung = false;
            while let Ok(message) = peer.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                if request["method"] == "getStudioState" && !std::mem::replace(&mut hung, true) {
                    continue;
                }
                let result = json!({ "ok": true, "teamCreate": true, "placeVersion": null });
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if peer.send(Message::Text(answer.to_string().into())).is_err() {
                    break;
                }
            }
        });
        let context = automation::BoundContext {
            id: 1,
            initialized: true,
            project: "test".into(),
            root: String::new(),
            source: "src".into(),
            experience: String::new(),
            resource_lease: None,
            place_id: Some(51),
            game_id: Some(10),
            selector: String::new(),
            runtime_id: Some("hangs".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let _other = connect(&bridge, 0, edit_info("other", 52));
        let listed = |asked: Value| {
            let status = studio_status_result(&context, &asked, None, &bridge, 0.1);
            assert_eq!(status["stateError"], Value::Null, "{status}");
            let clients = status["clients"].as_array().unwrap().iter();
            let mut ids = clients
                .map(|client| client["runtimeId"].as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            ids.sort();
            ids
        };
        let asked = json!({ "bridgeWaitSeconds": 60.0 });
        assert_eq!(listed(asked.clone()), ["hangs"]);
        let status = studio_status_result(&context, &asked, None, &bridge, 0.1);
        assert_eq!(status["teamCreate"], true);
        assert!(status.get("placeVersion").is_none(), "{status}");
        let of_all = json!({ "bridgeWaitSeconds": 60.0, "all": true });
        assert_eq!(listed(of_all), ["hangs", "other"]);
    }

    /// The output of the play server is not taken from Edit while none runs.
    #[test]
    fn the_console_of_a_server_needs_one() {
        use crate::automation::authorization::signed_fixture_request;
        if !runs_in_its_own_process("the_console_of_a_server_needs_one") {
            return;
        }
        let studios = TwoStudios::open();
        let request = json!({
            "v": 1, "id": 81, "op": op::CONSOLE, "cx": studios.a, "p": { "server": true }
        });
        let request = signed_fixture_request(&studios.state, request);
        let (state, bridge) = (&studios.state, &studios.bridge);
        let answer = automation_parse_response_with_lease(&request, state, bridge, 0.1, None);
        let failure = answer.e.expect("no server runs");
        assert!(failure.m.contains("No play server"), "{}", failure.m);
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    /// A pull reads the Studio of its own project where others are open.
    #[test]
    fn a_pull_asks_its_own_studio_among_several() {
        use crate::automation::authorization::signed_fixture_request;
        use crate::studio::bridge::routing_tests::{connect, edit_info};
        if !runs_in_its_own_process("a_pull_asks_its_own_studio_among_several") {
            return;
        }
        let studios = TwoStudios::open();
        let both = [(studios.a, "gate-a", 21), (studios.b, "gate-b", 22)];
        for (_, window, place) in both {
            let peer = connect(&studios.bridge, 1, edit_info(window, place));
            let none = std::sync::mpsc::channel().0;
            fixture_window(peer, window, Arc::clone(&studios.calls), none);
        }
        for (context, window, _) in both {
            studios.calls.lock_recover().clear();
            let request = json!({ "v": 1, "id": 80, "op": op::PULL, "cx": context, "p": {} });
            let request = signed_fixture_request(&studios.state, request);
            let (state, bridge) = (&studios.state, &studios.bridge);
            let answer = automation_parse_response_with_lease(&request, state, bridge, 0.1, None);
            let calls = studios.calls.lock_recover();
            let asked = calls.iter().map(|(window, ..)| &**window);
            let asked = asked.collect::<std::collections::BTreeSet<_>>();
            let answer = serde_json::to_string(&answer).unwrap();
            assert_eq!(asked, [window].into(), "{answer}");
        }
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    /// What Live Sync does with the files is told without a Studio, how it stands
    /// with Studio is not.
    #[test]
    fn a_status_of_the_files_alone_needs_no_studio() {
        use crate::automation::authorization::signed_fixture_request;
        let root = reopen_project("status-without-a-studio", None);
        let state = automation::State::default();
        let bridge = Arc::new(crate::studio::bridge::routing_tests::fixture());
        let ask = |request: Value| {
            let request = signed_fixture_request(&state, request);
            automation_parse_response_with_lease(&request, &state, &bridge, 0.1, None)
        };
        let place = json!({ "root": root, "place": "10:20" });
        let bound = ask(json!({ "v": 1, "id": 1, "op": op::BIND, "p": place }));
        let context = bound.r.unwrap()["id"].as_u64().unwrap();
        let status = |asked: Value| {
            ask(json!({ "v": 1, "id": 2, "op": op::LIVE_STATUS, "cx": context, "p": asked }))
        };
        let files = status(json!({ "filesOnly": true }));
        assert_eq!(files.ok, 1, "{}", serde_json::to_string(&files).unwrap());
        let failure = status(json!({})).e.expect("no Studio is open");
        assert_eq!(failure.c, "no_studio", "{}", failure.m);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let opening = (Arc::clone(&bridge), Arc::clone(&calls));
        let opening = std::thread::spawn(move || {
            use crate::studio::bridge::routing_tests::{connect, edit_info};
            std::thread::sleep(Duration::from_millis(400));
            let peer = connect(&opening.0, 0, edit_info("late", 20));
            fixture_window(peer, "late", opening.1, std::sync::mpsc::channel().0);
        });
        let late = status(json!({}));
        opening.join().unwrap();
        let late = serde_json::to_string(&late).unwrap();
        assert!(
            !calls.lock_recover().is_empty(),
            "it waits for Studio: {late}"
        );
        let decided = json!({ "reviewId": "long-gone", "approve": true });
        let decided = ask(json!({
            "v": 1, "id": 3, "op": op::REVIEW_APPLY, "cx": context, "p": decided
        }));
        let failure = decided.e.expect("no such review");
        assert_eq!(failure.c, "rejected", "{}", failure.m);
    }

    #[test]
    fn a_review_is_told_with_what_succeeds_and_does_not_tell_of_it() {
        let open = json!({ "resolutionRequired": true });
        let done = json!({ "ok": true });
        for (operation, live, result, told) in [
            (op::MULTI_EDIT, &open, done.clone(), true),
            (op::MULTI_EDIT, &open, json!({}), true),
            (
                op::MULTI_EDIT,
                &json!({ "resolutionRequired": false }),
                done.clone(),
                false,
            ),
            (op::MULTI_EDIT, &json!({}), done.clone(), false),
            (op::MULTI_EDIT, &open, json!({ "ok": false }), false),
            (
                op::MULTI_EDIT,
                &open,
                json!({ "syncReview": "told" }),
                false,
            ),
            (op::MULTI_EDIT, &open, json!([1]), false),
            (op::LIVE_STATUS, &open, done.clone(), false),
            (op::LIVE_START, &open, done.clone(), false),
            (op::STUDIO_STATUS, &open, done.clone(), false),
            (op::BIND, &open, done.clone(), false),
        ] {
            let is_told = sync_review_pending(operation, live, &result);
            assert_eq!(is_told, told, "{operation} {live} {result}");
        }
    }

    /// A slow request on one Studio does not hold requests on another Studio
    /// of the same project.
    #[test]
    fn another_studio_of_the_project_is_not_held_by_a_slow_request() {
        if !runs_in_its_own_process("another_studio_of_the_project_is_not_held_by_a_slow_request") {
            return;
        }
        use crate::automation::authorization::signed_fixture_request;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        use tungstenite::{Message, WebSocket};
        let root = crate::tests::support::temp_dir("review-project-lock");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        let bridge = Arc::new(fixture());
        let state = Arc::new(automation::State::default());
        let mut contexts = Vec::new();
        let (began, asked) = std::sync::mpsc::channel();
        let (release, others_answered) = std::sync::mpsc::channel::<()>();
        let mut slow_side = Some((began, others_answered));
        type Slow = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        let serve = |peer, window: &'static str, slow_side: Option<Slow>| {
            std::thread::spawn(move || {
                let mut peer =
                    WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None);
                let answer = |request: &Value| {
                    let answer = json!({ "id": request["id"], "ok": true,
                        "result": { "ok": true, "window": window, "output": [], "messages": [] } });
                    Message::Text(answer.to_string().into())
                };
                while let Ok(message) = peer.read() {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    if let Some((began, others_answered)) = &slow_side
                        && request["method"] == "multiEdit"
                    {
                        let limit = Duration::from_secs(20);
                        began.send(()).unwrap();
                        let _ = others_answered.recv_timeout(limit);
                    }
                    if peer.send(answer(&request)).is_err() {
                        break;
                    }
                }
            });
        };
        for (window, place) in [("slow-a", 31), ("fast-b", 32)] {
            let peer = connect(&bridge, 0, edit_info(window, place));
            serve(peer, window, slow_side.take());
            let bound = automation_parse_response_with_lease(
                &signed_fixture_request(
                    &state,
                    json!({ "v": 1, "id": place, "op": op::BIND,
                        "p": { "root": root, "place": format!("10:{place}") } }),
                ),
                &state,
                &bridge,
                0.1,
                None,
            );
            assert_eq!(bound.ok, 1, "{}", serde_json::to_string(&bound).unwrap());
            contexts.push(bound.r.unwrap()["id"].as_u64().unwrap());
        }
        let (a, b) = (contexts[0], contexts[1]);
        let limit = admission_limit(op::SHOT, DEFAULT_WAIT_SECONDS).unwrap();
        let runtime_admission_limit =
            |operation, held| runtime_admission_limit(operation, &json!({}), held);
        assert_eq!(runtime_admission_limit(op::SHOT, None), Some(limit));
        assert_eq!(
            runtime_admission_limit(op::LUAU, Some(Duration::from_millis(200))),
            Some(limit)
        );
        assert_eq!(
            runtime_admission_limit(op::SHOT, Some(limit)),
            Some(Duration::ZERO)
        );
        assert_eq!(runtime_admission_limit(op::MULTI_EDIT, Some(limit)), None);
        assert_eq!(
            super::runtime_admission_limit(
                op::SHOT,
                &json!({ "bridgeWaitSeconds": 60.0 }),
                Some(limit)
            ),
            Some(Duration::from_secs(60)),
            "-w 60 waits for its turn"
        );
        for of_an_edit in ["changesPlace", "queues"] {
            let parameters = json!({ of_an_edit: true, "bridgeWaitSeconds": 8.0 });
            let limit = super::runtime_admission_limit(op::LUAU, &parameters, Some(limit));
            assert_eq!(limit, None, "an edit queues for its push");
        }
        let slow = {
            let (bridge, state) = (Arc::clone(&bridge), Arc::clone(&state));
            std::thread::spawn(move || {
                automation_parse_response_with_lease(
                    &signed_fixture_request(
                        &state,
                        json!({ "v": 1, "id": 940, "op": op::MULTI_EDIT, "cx": a, "p": {} }),
                    ),
                    &state,
                    &bridge,
                    0.1,
                    None,
                )
            })
        };
        asked.recv_timeout(Duration::from_secs(20)).unwrap();
        let busy = busy_failure(op::LUAU, &bridge, "slow-a").0;
        let (running, detail) = (operation_name(op::MULTI_EDIT), busy.d.unwrap());
        let by = crate::cli::command_of(running);
        let told = format!("Studio is busy: `{by}` has run for 0 s. `rbx l` did not run.");
        assert!(busy.m.starts_with(&told), "{}", busy.m);
        assert_eq!([&busy.c, &busy.n], ["busy", "studios"]);
        assert_eq!(
            serde_json::to_value(detail).unwrap(),
            json!({ "operation": running, "elapsedSeconds": 0, "retryAfterMs": 1000 })
        );
        // The slow request holds one of the connections that a Studio has.
        serve(connect(&bridge, 1, edit_info("slow-a", 31)), "slow-a", None);
        for (id, operation, studio) in [
            (941, op::STUDIO_STATUS, b),
            (942, op::CONSOLE, b),
            (943, op::JOB_STATUS, b),
            (944, op::JOB_STATUS, a),
        ] {
            let reply = automation_parse_response_with_lease(
                &signed_fixture_request(
                    &state,
                    json!({ "v": 1, "id": id, "op": operation, "cx": studio, "p": {} }),
                ),
                &state,
                &bridge,
                0.1,
                None,
            );
            if operation == op::JOB_STATUS {
                let window = if id == 943 { "fast-b" } else { "slow-a" };
                let told = serde_json::to_value(&reply).unwrap();
                assert_eq!(told["r"]["window"], window, "{told}");
            }
            assert!(
                !slow.is_finished(),
                "op {operation} ({id}) waited behind Studio A's request"
            );
        }
        release.send(()).unwrap();
        let _ = slow.join();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_slow_import_reaches_the_daemon_only_when_requested() {
        use crate::cli::{Cli, Commands};
        use clap::Parser;
        let root = std::env::current_dir().unwrap();
        let context = automation::BoundContext {
            id: 1,
            initialized: true,
            project: "test".into(),
            root: root.to_string_lossy().into_owned(),
            source: "src".into(),
            experience: String::new(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        for (argv, expected) in [
            (vec!["rbx", "ps", "--slow-import"], true),
            (vec!["rbx", "ps"], false),
        ] {
            let Commands::PushEditorChanges(args) = Cli::try_parse_from(argv).unwrap().command
            else {
                panic!("expected push")
            };
            let request = crate::editor::sync::push_request_parameters(&args, false);
            for (setting, disabled) in [(Some("0"), true), (Some("1"), false), (None, false)] {
                let wire = crate::editor::sync::push_request_with_reader_setting(
                    &args,
                    false,
                    setting.map(std::ffi::OsStr::new),
                );
                assert_eq!(
                    automation_push_args(&context, &wire, true)
                        .unwrap()
                        .disable_service_reader,
                    disabled
                );
            }
            let mut parameters: Value =
                serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
            assert_eq!(
                automation_push_args(&context, &parameters, true)
                    .unwrap()
                    .slow_import,
                expected
            );
            parameters.as_object_mut().unwrap().remove("slowImport");
            parameters
                .as_object_mut()
                .unwrap()
                .remove("disableServiceReader");
            assert!(
                !automation_push_args(&context, &parameters, true)
                    .unwrap()
                    .disable_service_reader
            );
            assert!(
                !automation_push_args(&context, &parameters, true)
                    .unwrap()
                    .slow_import
            );
        }
    }

    #[test]
    fn explicit_reconcile_choice_only_overrides_the_current_conflict() {
        let plugin = json!({
            "runtimeSettingChanges": {
                "initialSyncPriority": "reconcile",
                "initialConflictPreference": "none"
            }
        });
        let request = json!({ "resolveConflictPreference": "studio" });
        let configuration = pair_configuration(&plugin, request.as_object().unwrap()).unwrap();
        assert_eq!(
            configuration.mode,
            automation::reconcile::PairMode::Reconcile
        );
        assert_eq!(
            configuration.conflict_preference,
            automation::reconcile::ConflictPreference::None
        );
        assert_eq!(
            configuration.resolution_preference,
            Some(automation::reconcile::ConflictPreference::Studio)
        );
        assert_eq!(
            configuration
                .runtime_settings
                .get("initialConflictPreference"),
            Some(&Value::String("none".to_string()))
        );
    }

    #[test]
    fn studio_snapshot_invalidation_is_retryable_but_project_conflict_is_not() {
        let studio = automation_failure_ref(&anyhow::anyhow!(
            "Studio changed Workspace while native import was staged; retry the sync"
        ));
        assert_eq!(studio.0.c, "conflict");
        assert_eq!(studio.0.rt, 1);

        let project = automation_failure_ref(&anyhow::anyhow!(
            "Project files changed while Studio recovery was being captured; retry the sync"
        ));
        assert_eq!(project.0.c, "conflict");
        assert_eq!(project.0.rt, 0);

        for (told, named) in [
            (
                "Invalid JSON in /p/game/.renium/export-12-34-5/game/src/A.json: EOF",
                "Invalid JSON in /p/game/src/A.json: EOF",
            ),
            (
                r"Failed to read E:\game\.renium\export-12-34-5\game\src\A.csv: no",
                r"Failed to read E:\game\src\A.csv: no",
            ),
            (
                "Failed to create /p/game/.renium/export-12-34-5/game: no",
                "Failed to create /p/game/.renium/export-12-34-5/game: no",
            ),
        ] {
            let failure = automation_failure_ref(&anyhow::anyhow!(told));
            assert_eq!(failure.0.m, named);
        }

        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let full = automation_failure_ref(&anyhow::Error::new(full).context("Failed to create"));
        assert_eq!((full.0.c.as_str(), full.0.rt), ("disk_full", 1));

        let push = operation_failure(
            op::PUSH,
            &json!({}),
            anyhow::anyhow!(
                "Studio rolled the transaction back before its commit response was received: Studio changed ReplicatedStorage while the filesystem transaction was staged; retry the sync"
            ),
        );
        assert_eq!(push.0.c, "conflict");
        assert_eq!(push.0.rt, 0);
        assert!(!automation_retry_is_safe(op::PUSH, &json!({}), &push));

        let edited_meanwhile = |operation, parameters: Value| {
            let edited = crate::snapshot::export::ProjectFilesChanged("src/A.luau".into());
            let error = anyhow::Error::new(edited).context("Failed to publish");
            operation_failure(operation, &parameters, error).0.rt
        };
        assert_eq!(edited_meanwhile(op::PULL, json!({})), 1);
        assert_eq!(
            edited_meanwhile(op::PULL, json!({ "replaceLocal": true })),
            0
        );
        assert_eq!(edited_meanwhile(op::PUSH, json!({})), 0);
    }

    #[test]
    fn unconnected_close_by_pid_requires_terminate_and_studio_pid() {
        let pid = json!({"pid": 35716});
        for operation in [op::STUDIO_CLOSE, op::STUDIO_SAVE] {
            let scope = crate::daemon::bind_scope(operation, &pid);
            assert_eq!(
                (&scope["projectOnly"], &scope["experienceOnly"]),
                (&json!(true), &json!(true))
            );
            assert!(!automation_requires_runtime(operation, &pid));
            assert!(automation_requires_runtime(operation, &json!({})));
        }
        assert!(!automation_requires_runtime(op::LIVE_STOP, &json!({})));
        let no_term = validate_unconnected_close_pid(35716, None, &[35716])
            .unwrap_err()
            .to_string();
        assert!(no_term.contains("--terminate"), "{no_term}");

        let not_studio = validate_unconnected_close_pid(99999, Some("terminate"), &[19776, 35716])
            .unwrap_err()
            .to_string();
        assert!(
            not_studio.contains("No running Roblox Studio process with pid 99999"),
            "{not_studio}"
        );

        assert!(validate_unconnected_close_pid(35716, Some("terminate"), &[19776, 35716]).is_ok());
    }

    #[test]
    fn collaboration_without_context_waits_for_import_settlement() {
        if !runs_in_its_own_process("collaboration_without_context_waits_for_import_settlement") {
            return;
        }
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        let (done, answer) = std::sync::mpsc::channel();
        let worker = Arc::clone(&studios);
        let root = context.root.clone();
        let task = std::thread::spawn(move || {
            let response = automation_parse_response_with_lease(
                &crate::automation::authorization::signed_fixture_request(
                    &worker.state,
                    json!({"v":1,"id":901,"op":op::COLLAB_AWARENESS,"p":{"root":root,"state":{}}}),
                ),
                &worker.state,
                &worker.bridge,
                0.1,
                None,
            );
            done.send(response).unwrap();
        });
        let blocked = answer.recv_timeout(Duration::from_millis(150)).is_err();
        import_settle::finish_request(None).unwrap();
        task.join().unwrap();
        assert!(blocked, "context-free collaboration bypassed settlement");
        answer.recv_timeout(Duration::from_secs(2)).unwrap();
        let _ = fs::remove_dir_all(&studios.root);
    }
}
