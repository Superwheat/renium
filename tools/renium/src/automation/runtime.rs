#[cfg(any(windows, target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::app::output::{ensure_plugin_api_ok, log_global};
use crate::automation::context as bound_context;
use crate::automation::local;
use crate::automation::places;
use crate::automation::reconcile::{
    BaselineSide, push_project_delta, push_project_replacement, selected_push_delta_services,
    sync_services,
};
use crate::automation::studio_args;
use crate::automation::{self, op};
use crate::bytecode::explorer::bytecode_explorer_batch_result;
use crate::cli::{
    ApplyEditorDeleteArgs, ApplyEditorPropertyArgs, BridgeConnectionArgs,
    BytecodeExplorerBatchArgs, BytecodeFileArgs, EditorMutationArgs, ProjectSourceArgs, PullArgs,
    PushEditorChangesArgs,
};
use crate::daemon::transport::MAX_DAEMON_LINE_BYTES;
#[cfg(any(windows, target_os = "macos"))]
use crate::editor::review::local_place_path_for_pid;
#[cfg(any(windows, target_os = "macos"))]
use crate::editor::sync::resolve_editor_package_target;
use crate::editor::sync::{
    apply_editor_delete_with_warm_bridge, apply_editor_property_with_warm_bridge,
    push_editor_changes_with_warm_bridge,
};
use crate::project::workflows;
use crate::snapshot::export::{
    ExportPurpose, PublishedProjectChanges, export_snapshots_with_warm_bridge,
};
use crate::snapshot::import::parse_services;
use crate::studio::automation::{
    compact_live_status, editor_review_decision_result, execute_luau_result,
    get_console_output_result, goto_result, input_result, kill_orphans_result, orphan_summaries,
    press_result, record_end_result, record_start_result, shot_result, start_stop_play_result,
    studio_change_state_result, studio_device_result, type_result, ui_result,
    wait_timed_out_result, wait_until_result,
};
use crate::studio::bridge::{
    BridgeRequestLease, BridgeServer, BridgeTarget, RequestEditRuntime, RequestGateGuard,
    RuntimeGateGuard, bind_request_edit_runtime, request_edit_runtime,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::input as input_inject;
use crate::system::LockRecover;

const RECENT_STUDIO_LAUNCH_WAIT_SECONDS: f64 = 30.0;

thread_local! {
    static IMPORT_REPLY_PARAMETERS: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(windows, target_os = "macos"))]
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
    attach_persistence(
        &mut result,
        edit_persistence(bridge, context.runtime_id.as_deref()),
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

fn classify_failure(error: &anyhow::Error) -> automation::Failure {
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
    let message = format!("{error:#}")
        .lines()
        .filter(|line| !line.contains("--help"))
        .collect::<Vec<_>>()
        .join("\n");
    let lower = message.to_ascii_lowercase();
    if lower.contains("rollback also failed")
        || lower.contains("did not roll the transaction back")
        || lower.contains("rollback remains pending")
        || lower.contains("do not retry the mutation")
    {
        return automation::Failure::new("recovery_required", message, false, "context");
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        let waiting_for_connection = (lower.contains("waiting for")
            && lower.contains("bridge channel"))
            || lower.contains("plugin bridge did not connect");
        return automation::Failure::new("timeout", message, waiting_for_connection, "studios");
    }
    if lower.contains("all compatible bridge channels are busy") {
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
    if lower.contains("no studio runtime")
        || lower.contains("no connected")
        || lower.contains("no plugin bridge")
        || lower.contains("pinned studio runtime disconnected")
        || lower.starts_with("the pinned studio runtime ended:")
    {
        return automation::Failure::new("no_studio", message, false, "studios");
    }
    if lower.contains("only ") && lower.contains("bridge channel") {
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

fn automation_string_list(value: &Value) -> Option<String> {
    value
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
        .or_else(|| value.as_str().map(str::to_string))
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
        services: object
            .get("services")
            .and_then(automation_string_list)
            .unwrap_or_default(),
        bridge: automation_bridge(object, 2.0)?,
        export_all_properties: automation_bool(object, "exportAllProperties", false)?,
        quiet_timings: std::env::var_os("RENIUM_PROFILE_PULL").is_none(),
        preserve_paths: Vec::new(),
        keep_local_only_scripts: automation_bool(object, "keepLocalOnlyScripts", false)?,
        layout_src_root: None,
    })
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
    args.changed_paths_files = automation_strings(object, "changedPathsFiles")
        .into_iter()
        .map(PathBuf::from)
        .map(|path| bound_context::path(context, path))
        .collect();
    args.target_settings_ids = automation_strings(object, "targetSettingsIds");
    args.exact_target_ids = automation_bool(object, "exactTargetIds", false)?;
    if let Some(previous) = object.get("previousInstancePaths").filter(|v| !v.is_null()) {
        args.previous_instance_paths = serde_json::from_value(previous.clone())
            .context("previousInstancePaths must map settingsId to [segments, ordinals]")?;
    }
    args.target_settings_id_files = automation_strings(object, "targetSettingsIdFiles")
        .into_iter()
        .map(PathBuf::from)
        .map(|path| bound_context::path(context, path))
        .collect();
    args.target_properties = automation_strings(object, "targetProperties");
    args.verify_sources = automation_bool(object, "verifySources", false)?;
    args.verify = automation_bool(object, "verify", false)?;
    args.slow_import = automation_bool(object, "slowImport", false)?;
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
            "Studio is in Play, so `rbx {command}` cannot change the Edit place now; stop the session (`rbx play -x`) and run it again, or edit the saved data (`rbx bs`, `rbx rm`) and push it afterwards"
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
        service,
        project_root: Some(PathBuf::from(&context.root)),
        ops_json: Some(serde_json::to_string(&ops)?),
        ops_file: None,
        output: automation_string(object, "output"),
        fields: automation_string(object, "fields"),
        pretty: false,
    })
}

fn is_pid_studio_close(operation: u16, parameters: &Value) -> bool {
    operation == op::STUDIO_CLOSE && parameters.get("pid").and_then(Value::as_u64).is_some()
}

fn automation_requires_runtime(operation: u16, parameters: &Value) -> bool {
    if is_pid_studio_close(operation, parameters) {
        return false;
    }
    automation::opcode_by_id(operation).is_ok_and(|operation| operation.runtime)
        || matches!(operation, op::SET_PROPERTY | op::REMOVE)
            && parameters.get("editor").and_then(Value::as_bool) == Some(true)
}

fn pending_change_ack(bridge: &BridgeServer, services: &[String]) -> Result<Option<(u64, String)>> {
    let state = bridge.call_for_target(
        "getStudioChangeState",
        json!({
            "services": services,
            "start": false,
        }),
        BridgeTarget::Edit,
    )?;
    ensure_plugin_api_ok(&state)?;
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
        "reviewChanges",
        "effectiveChanges",
        "reviewInstances",
        "reviewThreshold",
        "review",
        "moreReviewRows",
        "next",
        "sourceVerified",
        "sourceVerifyFailed",
        "sourceVerifyErrors",
        "protectedWrites",
        "protectedApplied",
        "protectedPending",
        "protectedOfflineApply",
        "supplementalImportPendingWrites",
        "unsupportedProperties",
        "savedFieldsApplied",
        "packageModified",
        "autoDesyncedPackages",
    ] {
        let value = parameters.get(key).or_else(|| summary.get(key));
        if let Some(value) = value.filter(|value| automation_value_is_non_empty(value)) {
            result.insert(key.to_string(), value.clone());
        }
    }
    if result.get("packageModified").and_then(Value::as_bool) == Some(true)
        && let Some(value) = summary.get("packageDialogAccepted")
    {
        result.insert("packageDialogAccepted".to_string(), value.clone());
    }
    if result.contains_key("skippedByReview") || result.contains_key("heldForReview") {
        return result;
    }
    if let Some(count) = summary
        .get("supplementalImportWrites")
        .and_then(Value::as_u64)
    {
        result.insert("supplementalImportWrites".into(), json!(count));
    }
    if let Some(count) = summary
        .get("supplementalImportOfflineWrites")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
    {
        result.insert("supplementalImportOfflineWrites".into(), json!(count));
    }
    let counts = push_counts(summary);
    if summary
        .get("protectedOfflineApply")
        .is_some_and(|receipt| receipt["recoveryPending"] == true)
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
    let changed = !counts.is_empty()
        || ["protectedApplied", "savedFieldsApplied", "packageModified"]
            .iter()
            .any(|key| result.contains_key(*key));
    let nothing_sent = summary.get("unchanged") == Some(&Value::Bool(true))
        || summary.keys().all(|key| key == "ok")
        || ["instanceQueued", "sourceQueued", "propertyQueued"]
            .iter()
            .all(|key| summary.get(*key).and_then(Value::as_f64) == Some(0.0));
    // What was sent and changed nothing was in Studio already, when the
    // read-back agreed with the files or Studio counted the values as held.
    let already_held = read_back
        || summary
            .get("noops")
            .and_then(Value::as_f64)
            .is_some_and(|held| held > 0.0);
    if !changed && (nothing_sent || already_held) {
        result.insert("unchanged".to_string(), Value::Bool(true));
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

#[test]
fn compact_committed_push_keeps_recovery_receipt_and_pending_fields() {
    for pending in [
        json!({"protectedOfflineApply":{"committed":true,"recoveryPending":true,
        "error":"Studio did not reconnect in 90 s","nextStep":"Reconnect the local place"}}),
        json!({"supplementalImportPendingWrites":33}),
        json!({"protectedPending":1}),
    ] {
        let mut summary = pending.as_object().unwrap().clone();
        summary.insert("historyId".into(), json!("retained-undo"));
        summary.insert("sourceVerified".into(), json!(1));
        let result = compact_push_summary(&summary, &json!({}), true);
        assert_eq!(result["verified"], false);
        assert!(!result.contains_key("unchanged"));
        assert_eq!(result["historyId"], "retained-undo");
        for (key, value) in pending.as_object().unwrap() {
            assert_eq!(result[key], *value);
        }
    }
}

pub(super) fn push_is_filtered(parameters: &Value) -> bool {
    [
        "changedPaths",
        "changedPathsFiles",
        "targetSettingsIds",
        "targetSettingsIdFiles",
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
/// Studio and the files still hold it.
#[cfg(any(windows, target_os = "macos"))]
fn pull_publication(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    mut args: PullArgs,
) -> Result<PublishedProjectChanges> {
    use crate::automation::reconcile::{PullBaseline, pull_baseline};
    let baseline_of = |args: &PullArgs| {
        pull_baseline(context, bridge, args).unwrap_or_else(|error| {
            log_global(
                5,
                format_args!("[renium] baseline: none for this pull: {error:#}"),
            );
            None
        })
    };
    let mut baseline = baseline_of(&args);
    if let Some(PullBaseline::Unchanged) = baseline {
        crate::snapshot::export::record_bridge_sync_completion(bridge)?;
        return Ok(PublishedProjectChanges::default());
    }
    if let Some(PullBaseline::Scoped(scoped)) = baseline {
        if let Some(published) = scoped.run(
            context,
            bridge,
            info,
            &mut args,
            &mut |_: &[PathBuf]| Ok(()),
        )? {
            return Ok(published);
        }
        // The held baseline is gone: this one captures the whole place.
        baseline = baseline_of(&args);
    }
    let purpose = if matches!(baseline, Some(PullBaseline::Capture(_))) {
        ExportPurpose::PullKeepingSnapshot
    } else {
        ExportPurpose::Pull
    };
    let published = export_snapshots_with_warm_bridge(args, bridge, info, 0.0, false, purpose)?;
    if let Some(PullBaseline::Capture(lease)) = baseline
        && let Err(error) = lease.keep(&published)
    {
        log_global(
            5,
            format_args!("[renium] baseline: not kept after pull: {error:#}"),
        );
    }
    Ok(published)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn pull_publication(
    _context: &automation::BoundContext,
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    args: PullArgs,
) -> Result<PublishedProjectChanges> {
    export_snapshots_with_warm_bridge(args, bridge, info, 0.0, false, ExportPurpose::Pull)
}

fn automation_pull_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    preserve_paths: Vec<PathBuf>,
) -> Result<(Value, PublishedProjectChanges)> {
    let target = BridgeTarget::Main;
    bridge.wait_for_all_target(bridge_wait_seconds, target)?;
    let mut args = automation_pull_args(context, parameters)?;
    args.preserve_paths = preserve_paths;
    let services = args.services.clone();
    let parsed_services = parse_services(&services)?;
    let info = bridge.cached_bridge_info_for_target(target)?;
    let pending_ack = pending_change_ack(bridge, &parsed_services)?;
    let acknowledged_pending = pending_ack.is_some();
    let published = pull_publication(context, bridge, &info, args)?;
    if let Some((seq, runtime_id)) = pending_ack {
        acknowledge_pulled_changes(bridge, &parsed_services, seq, &runtime_id)?;
    }
    let mut result = json!({
        "ok": true,
        "services": parsed_services.len(),
        "pendingChangesAcknowledged": acknowledged_pending,
    });
    if let Some(id) = published.history_id.as_deref() {
        result["historyId"] = json!(id);
    }
    if !published.preserved.is_empty() {
        result["keptFiles"] = json!(published.preserved);
    }
    if !published.read_only_links_restored.is_empty() {
        result["readOnlyLinksRestored"] = json!(published.read_only_links_restored);
        result["note"] = json!(
            "These read-only mirrors differ from their saved packages; the files keep the package. This does not establish which copy is newer. Push the link path to apply it in Studio, or edit the source and run lk to update the package and its copies"
        );
    }
    crate::app::output::drop_false(&mut result, &["pendingChangesAcknowledged"]);
    Ok((result, published))
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone)]
struct ConnectedStudio {
    pid: u32,
    runtime_id: String,
    local: bool,
    target: automation::StudioReopenTarget,
}

#[cfg(any(windows, target_os = "macos"))]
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

#[cfg(any(windows, target_os = "macos"))]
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

#[cfg(not(any(windows, target_os = "macos")))]
fn studio_clients(bridge: &BridgeServer) -> Vec<Value> {
    bridge.list_bridge_clients()
}

#[cfg(any(windows, target_os = "macos"))]
fn save_local_studio(studio: &ConnectedStudio, bridge: &BridgeServer) -> Result<()> {
    let _save = crate::app::profile::span("save local Studio");
    let file = studio
        .target
        .file
        .as_deref()
        .context("The local Studio place has no saved file path")?;
    let staging = crate::system::files::sibling_temp_path(file);
    let saved = crate::studio::native::editor::write_connected_editor_place_snapshot(
        bridge,
        &studio.runtime_id,
        &staging,
        file,
    )
    .with_context(|| {
        format!(
            "Could not save the local Studio place to {}",
            file.display()
        )
    });
    if let Err(error) = saved {
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    let _replace = crate::app::profile::span("save replace file with backup");
    if let Err(error) =
        crate::system::files::replace_file_with_backup(&staging, file, "saved Studio place")
    {
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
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
    let studios = connected_edit_studios(bridge)
        .into_iter()
        .filter(|studio| {
            runtime_ids
                .as_ref()
                .is_none_or(|runtime_ids| runtime_ids.contains(&studio.runtime_id.as_str()))
        })
        .collect::<Vec<_>>();
    let local_count = studios.iter().filter(|studio| studio.local).count();
    if local_action == "ask" && local_count > 0 {
        bail!(
            "{local_count} connected local Studio place(s) need a close choice before the plugin can be updated"
        );
    }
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
    let mut targets: Vec<automation::StudioReopenTarget> = Vec::new();
    let mut left_open = 0usize;
    for studio in studios {
        if studio.local && local_action == "leaveOpen" {
            left_open += 1;
            continue;
        }
        if studio.local && local_action == "ask" {
            unreachable!("local Studio ask mode is rejected above");
        }
        if let Err(error) = input_inject::terminate_studio_process(studio.pid) {
            for target in &targets {
                let _ = workflows::launch_exact_studio(
                    target.file.as_deref(),
                    target.game_id,
                    target.place_id,
                );
            }
            return Err(error);
        }
        bridge.retire_runtime(&studio.runtime_id);
        if studio.target.file.is_some()
            || studio.target.game_id.is_some() && studio.target.place_id.is_some()
        {
            targets.push(studio.target);
        }
    }
    Ok(json!({
        "reopenTargets": targets,
        "localPlaces": local_count,
        "leftOpen": left_open,
    }))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn prepare_studios_for_update(_parameters: &Value, _bridge: &BridgeServer) -> Result<Value> {
    Ok(json!({ "reopenTargets": [], "localPlaces": 0, "leftOpen": 0 }))
}

#[cfg(any(windows, target_os = "macos"))]
fn validate_unconnected_close_pid(
    pid: u32,
    local_action: Option<&str>,
    running_studio_pids: &[u32],
) -> Result<()> {
    if local_action != Some("terminate") {
        bail!("Studio (pid {pid}) has no connected bridge; pass --terminate to close it");
    }
    if !running_studio_pids.contains(&pid) {
        bail!("No running Roblox Studio process with pid {pid}");
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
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
        if studio.local && studio.target.file.is_none() && local_action != Some("terminate") {
            bail!(
                "Renium could not determine how to reopen this Studio place, so it was not closed"
            );
        }
        if studio.local && !matches!(local_action, Some("saveAndClose" | "terminate")) {
            bail!(
                "Closing a local Studio place requires --save or --terminate so Renium never guesses whether to keep unsaved work"
            );
        }
        let affected = state.contexts_for_runtime(&studio.runtime_id);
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
        for affected_context in &affected {
            state.remember_studio_target(affected_context, studio.target.clone());
            state.clear_studio_launch(affected_context);
        }
        let end = crate::app::profile::span("close Studio: end its process");
        input_inject::terminate_studio_process(studio.pid)?;
        drop(end);
        let _retire = crate::app::profile::span("close Studio: retire its runtime");
        bridge.retire_runtime(&studio.runtime_id);
        for affected_context in &affected {
            state.clear_context_runtime(affected_context.id);
        }
        return Ok(json!({
            "closed": true,
            "pid": studio.pid,
            "reopenTarget": studio.target,
        }));
    }
    let running_pids: Vec<u32> = crate::studio::diagnosis::studio_processes()
        .into_iter()
        .map(|process| process.pid)
        .collect();
    validate_unconnected_close_pid(pid, local_action, &running_pids)?;
    let end = crate::app::profile::span("close Studio: end its process");
    input_inject::terminate_studio_process(pid)?;
    drop(end);
    Ok(json!({ "closed": true, "pid": pid, "connected": false }))
}

#[cfg(any(windows, target_os = "macos"))]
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
    if file.is_none() && unpublished && local_action != Some("terminate") {
        bail!("Renium could not determine how to reopen this Studio place, so it was not closed");
    }
    let target = automation::StudioReopenTarget {
        file,
        game_id,
        place_id,
    };
    if (target.file.is_some() || unpublished)
        && !matches!(local_action, Some("saveAndClose" | "terminate"))
    {
        bail!(
            "Closing a local Studio place requires --save or --terminate so Renium never guesses whether to keep unsaved work"
        );
    }
    let stop = crate::app::profile::span("close Studio: stop Live Sync");
    state.live_sync().stop(context.id);
    drop(stop);
    if target.file.is_some() || unpublished {
        match local_action {
            Some("saveAndClose") => save_local_studio(
                &ConnectedStudio {
                    pid,
                    runtime_id: info.runtime_id.clone(),
                    local: true,
                    target: target.clone(),
                },
                bridge,
            )?,
            Some("terminate") => {}
            _ => unreachable!("local close action was validated before stopping Live Sync"),
        }
    }
    state.remember_studio_target(context, target.clone());
    state.clear_studio_launch(context);
    let end = crate::app::profile::span("close Studio: end its process");
    input_inject::terminate_studio_process(pid)?;
    drop(end);
    let _retire = crate::app::profile::span("close Studio: retire its runtime");
    bridge.retire_runtime(&info.runtime_id);
    state.clear_context_runtime(context.id);
    Ok(json!({ "closed": true, "pid": pid, "reopenTarget": target }))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn close_studio(
    _context: &automation::BoundContext,
    _parameters: &Value,
    _state: &automation::State,
    _bridge: &BridgeServer,
    _bridge_wait_seconds: f64,
) -> Result<Value> {
    bail!("Studio close is unsupported on this platform")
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
        return Ok(json!({ "ok": true, "target": target, "reason": "project file" }));
    };
    if let Some(file) = target.file.as_deref() {
        workflows::resolve_studio_file(Some(file), None, false)?;
    }
    Ok(json!({ "ok": true, "target": target, "reason": reason }))
}

/// What `ro --check` answers when no daemon runs: what `ro` would open with
/// no Studio connected, read from the project's files without writing any.
/// `"daemon": false` says that no open Studio was considered.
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
    let Some((target, reason, from_lookup)) =
        reopen_target_with(context, parameters, state, &clients, lookup)?
    else {
        let project = Path::new(&context.project);
        let _selection =
            crate::app::context::select_automation_for_thread(None, project.to_path_buf(), None);
        return workflows::launch_studio(None, Some(project));
    };
    if let Some(file) = target.file.as_deref() {
        workflows::resolve_studio_file(Some(file), None, false)?;
    }
    let own_place = bound_context::own_place(state, context)?;
    let own = match (reason, target.file.as_deref()) {
        ("given" | "--place", None) => own_place.as_ref().is_some_and(|own| {
            own.file.is_none()
                && own.place_id == target.place_id
                && own.game_id.is_none_or(|game| target.game_id == Some(game))
        }),
        ("--place", Some(file)) => owns_file(context, state, file),
        _ => true,
    };
    let mut result = reuse_or_launch(context, target.clone(), state, bridge, own)?;
    #[cfg(any(windows, target_os = "macos"))]
    if own && (from_lookup || universe_confirmed(&target, reason, own_place.as_ref(), &result)) {
        state.remember_studio_target(context, target.clone());
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = from_lookup;
    if let (false, "given", Some(game), Some(place)) =
        (own, reason, target.game_id, target.place_id)
    {
        result["note"] = json!(open_note(parameters, own_place.is_some(), (game, place)));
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
#[cfg(any(windows, target_os = "macos"))]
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
fn open_note(parameters: &Value, has_own_place: bool, (game, place): (i64, i64)) -> String {
    let first = if has_own_place {
        format!("Place {place} of universe {game} is not this project's")
    } else {
        "This project has no place of its own".to_string()
    };
    if let Some(pin) = parameters.get("persistentPin").and_then(Value::as_str) {
        format!("{first}; commands run with the place pin {pin} keep targeting the pinned place.")
    } else if has_own_place {
        format!("{first}; the project's commands keep targeting its own place.")
    } else {
        format!(
            "{first}; when more than one Studio is open, pass --place to choose the one its commands use."
        )
    }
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
) -> Result<Value> {
    #[cfg(any(windows, target_os = "macos"))]
    let connected = connected_edit_studios(bridge);
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(studio) = connected.iter().find(|studio| studio.target == target) {
        return Ok(json!({
            "ok": true,
            "alreadyOpen": true,
            "pid": studio.pid,
            "runtimeId": studio.runtime_id,
            "target": target,
        }));
    }
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(target_file) = target.file.as_deref() {
        let target_file =
            fs::canonicalize(target_file).unwrap_or_else(|_| target_file.to_path_buf());
        // Only Edit windows have a place open: the server and clients of an
        // orphaned test show the same file and must not pass for it.
        if let Some((pid, file)) = crate::studio::automation::test_processes::edit_window_pids(
            &crate::studio::automation::test_processes::studio_process_table(),
        )
        .into_iter()
        .filter_map(|pid| local_place_path_for_pid(pid).map(|file| (pid, file)))
        .find(|(_, file)| fs::canonicalize(file).unwrap_or_else(|_| file.clone()) == target_file)
        {
            let mut result = json!({
                "ok": true,
                "alreadyOpen": true,
                "pid": pid,
                "target": automation::StudioReopenTarget {
                    file: Some(file),
                    game_id: None,
                    place_id: None,
                },
            });
            if let Some(studio) = connected.iter().find(|studio| studio.pid == pid) {
                result["runtimeId"] = json!(studio.runtime_id);
            }
            return Ok(result);
        }
    }
    if let Some(result) = state.recent_studio_launch(context, &target) {
        return Ok(result);
    }
    #[cfg(any(windows, target_os = "macos"))]
    if let (None, Some(game_id), Some(place_id)) = (&target.file, target.game_id, target.place_id)
        && let Some(mut starting) =
            workflows::starting_published_studio(game_id, place_id, &bridge.list_bridge_clients())
    {
        starting["target"] = json!(target);
        return Ok(starting);
    }
    let result = launch_target(&target, bridge)?;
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
type TestLaunch = fn(&automation::StudioReopenTarget) -> Value;

#[cfg(test)]
thread_local! {
    /// The launch stand-in of this test thread. Without one a test's launch
    /// is refused.
    static TEST_LAUNCH: std::cell::Cell<Option<TestLaunch>> = const { std::cell::Cell::new(None) };
}

/// Launches Studio on the target, after the macOS test windows of a local
/// place are closed.
fn launch_target(target: &automation::StudioReopenTarget, bridge: &BridgeServer) -> Result<Value> {
    #[cfg(test)]
    if let Some(launch) = TEST_LAUNCH.get() {
        return Ok(launch(target));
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
    let mut result =
        workflows::launch_exact_studio(target.file.as_deref(), target.game_id, target.place_id)?;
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
/// whether it runs, what is pending, and the last failure.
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

fn studio_status_result(
    context: &automation::BoundContext,
    parameters: &Value,
    state: Option<&automation::State>,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> Value {
    let entered = Instant::now();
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
    if !has_edit_client(&clients) {
        // A plugin reconnects within a second of the daemon starting; report it
        // rather than a transient gap.
        if bridge.list_bridge_clients().is_empty()
            && crate::daemon::memory::uptime() < Duration::from_secs(3)
        {
            bridge.wait_for_ready_channels_for_target(
                1,
                Duration::from_secs(2),
                BridgeTarget::Edit,
            );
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
            let current =
                crate::studio::diagnosis::diagnose(&connected, Some(Path::new(&context.root)));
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
        match bridge.call_for_runtime_with_timeout(
            "getStudioState",
            json!({}),
            BridgeTarget::Edit,
            runtime_id,
            Some(Duration::from_secs(2)),
        ) {
            Ok(state) => Some(state),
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
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut pids = clients
            .iter()
            .filter(|client| client["role"] == "edit")
            .filter_map(|client| {
                client["pid"]
                    .as_u64()
                    .and_then(|pid| u32::try_from(pid).ok())
            })
            .collect::<Vec<_>>();
        pids.sort_unstable();
        pids.dedup();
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
    if let Some(state) = studio_state {
        for key in ["teamCreate", "placeVersion"] {
            if let Some(value) = state.get(key).filter(|value| !value.is_null()) {
                result[key] = value.clone();
            }
        }
        if let Some(runtime_id) = context.runtime_id.as_deref() {
            bridge.status_of_runtime(runtime_id, &state, &mut result);
        }
        result["studioState"] = state;
    }
    if has_edit && let Some(team_create) = bridge.edit_team_create(context.runtime_id.as_deref()) {
        result["persistence"] = json!(persistence_label(team_create));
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
/// gate, so it runs beside Live Sync and other play requests; clearing the
/// shared pins from it would reroute their calls mid-flight. A request bound
/// to its Edit runtime runs beside requests of other Studios, so its
/// selection stays on its own thread as well.
pub(crate) fn select_bridge_context_for_request(
    context: &automation::BoundContext,
    bridge: &BridgeServer,
    keep_pins: bool,
) -> bound_context::Selection {
    let selection = if request_edit_runtime().is_some() {
        bound_context::select_for_thread(context)
    } else {
        bound_context::select(context)
    };
    if !keep_pins {
        bridge.clear_runtime_pins();
        if let Some(runtime_id) = context.runtime_id.as_deref() {
            bridge.pin_runtime(BridgeTarget::Edit, runtime_id);
        }
    }
    selection
}

/// The selection of a play start request, given up with the process-wide
/// request gate while the start waits for Studio.
struct PlayStartWait<'a> {
    context: &'a automation::BoundContext,
    bridge: &'a BridgeServer,
    keep_pins: bool,
    selection: std::cell::RefCell<Option<bound_context::Selection>>,
}

impl<'a> PlayStartWait<'a> {
    fn new(
        context: &'a automation::BoundContext,
        bridge: &'a BridgeServer,
        keep_pins: bool,
        selection: bound_context::Selection,
    ) -> Self {
        Self {
            context,
            bridge,
            keep_pins,
            selection: std::cell::RefCell::new(Some(selection)),
        }
    }

    /// Sleeps between two polls of a play start. A request that holds the
    /// process-wide request gate restores the selection it replaced, hands
    /// the gate back for the sleep, takes it again and selects its context
    /// again: requests of other Studios run meanwhile, and none of them sees
    /// this request's selection. The gate of the request's own Edit runtime
    /// stays held, so nothing else reaches that Edit window during the start.
    fn sleep(&self, duration: Duration) {
        if !self.bridge.holds_request_gate() {
            std::thread::sleep(duration);
            return;
        }
        drop(self.selection.borrow_mut().take());
        self.bridge.sleep_outside_request_gate(duration);
        *self.selection.borrow_mut() = Some(select_bridge_context_for_request(
            self.context,
            self.bridge,
            self.keep_pins,
        ));
    }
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
    // Status is deliberately unqueued. It must not overwrite the global selection
    // used by a serialized mutation (or another simultaneous status request).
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
    let selection = select_bridge_context_for_request(context, bridge, keep_pins);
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
            let action = serde_json::from_value(
                parameters.get("action").cloned().unwrap_or(json!("status")),
            )?;
            crate::studio::fps::command(pid, action)
        }
        op::PULL => {
            automation_pull_operation(context, parameters, bridge, bridge_wait_seconds, Vec::new())
        }
        .map(|(result, _)| result),
        op::PUSH => {
            IMPORT_REPLY_PARAMETERS.with(|slot| *slot.borrow_mut() = Some(parameters.clone()));
            let _reply = crate::system::files::OnDrop::new(|| {
                IMPORT_REPLY_PARAMETERS.with(|slot| slot.borrow_mut().take());
            });
            bridge.wait_for_all_target(bridge_wait_seconds, BridgeTarget::Main)?;
            let args = {
                let _span = crate::app::profile::span("push arguments");
                automation_push_args(context, parameters, reviewed)?
            };
            if args.verify {
                let summary = push_editor_changes_with_warm_bridge(args, bridge)?;
                return Ok(Value::Object(compact_push_summary(
                    &summary, parameters, false,
                )));
            }
            if !push_is_filtered(parameters) {
                let summary = push_project_replacement(context, bridge, &sync_services(), args)?;
                return Ok(Value::Object(compact_push_summary(
                    &summary, parameters, true,
                )));
            }
            let delta_services = {
                let _span = crate::app::profile::span("push delta services");
                selected_push_delta_services(context, &args)?
            };
            if let Some(services) = delta_services {
                let summary = push_project_delta(context, bridge, &services, args, None)?;
                return Ok(Value::Object(compact_push_summary(
                    &summary, parameters, true,
                )));
            }
            #[cfg(any(windows, target_os = "macos"))]
            let summary = crate::automation::reconcile::push_targeted(context, bridge, args)?;
            #[cfg(not(any(windows, target_os = "macos")))]
            let summary = push_editor_changes_with_warm_bridge(args, bridge)?;
            Ok(Value::Object(compact_push_summary(
                &summary, parameters, false,
            )))
        }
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
            let result =
                bridge.call_for_target("multiEdit", parameters.clone(), BridgeTarget::Edit)?;
            ensure_plugin_api_ok(&result)?;
            Ok(result)
        }
        op::PLACE_PUBLISH => crate::project::publish::studio_result(context, parameters, bridge),
        #[cfg(any(windows, target_os = "macos"))]
        op::PLACE_SNAPSHOT => crate::project::publish::snapshot_result(context, parameters, bridge),
        #[cfg(not(any(windows, target_os = "macos")))]
        op::PLACE_SNAPSHOT => bail!("Snapshots of the open Studio place require Windows or macOS"),
        op::FIND
        | op::TREE
        | op::INSPECT
        | op::GET_PROPERTY
        | op::SET_PROPERTY
        | op::SET_SOURCE
        | op::ADD
        | op::CLONE
        | op::MOVE
        | op::REMOVE
        | op::REVERT
        | op::IMPORT_MODEL
        | op::EXPORT_MODEL
        | op::EXPORT_PLACE
        | op::SOURCEMAP
        | op::PROJECT_INIT
        | op::PROJECT_VALIDATE => local::execute(operation, context, parameters),
        op::BATCH => automation_batch(context, parameters),
        op::LUAU => {
            let parsed = studio_args::luau(Path::new(&context.root), parameters)?;
            if parsed.player.is_none() {
                let target = if parsed.server {
                    BridgeTarget::Server
                } else if parsed.edit {
                    BridgeTarget::Edit
                } else {
                    BridgeTarget::main_or_client(parsed.client)
                };
                let waited = wait_for_play_target(bridge, bridge_wait_seconds, target);
                if parsed.server && waited.is_err() {
                    bail!(
                        "No play server is connected: Play is stopped or still starting. Start it with rbx play -s, or drop --server to run in the Edit window"
                    );
                }
                waited?;
            }
            execute_luau_result(parsed, bridge)
        }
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
            let wait = PlayStartWait::new(context, bridge, keep_pins, selection);
            start_stop_play_result(parsed, bridge, &|duration| wait.sleep(duration))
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
            shot_result(&parsed, bridge)
        }
        op::DEVICE => {
            wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Edit)?;
            studio_device_result(&studio_args::device(parameters)?, bridge)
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
        #[cfg(any(windows, target_os = "macos"))]
        op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE => {
            package_action_result(operation, parameters, bridge, bridge_wait_seconds)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        op::PACKAGE_DESYNC | op::PACKAGE_PUBLISH | op::PACKAGE_UPDATE => {
            bail!("Native Roblox package actions require Windows or macOS")
        }
        op::UI => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            ui_result(&studio_args::ui(parameters)?, bridge)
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
            let parsed = studio_args::wait(parameters)?;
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
            wait_until_result(&parsed, bridge)
        }
        op::GOTO => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            goto_result(&studio_args::goto(parameters)?, bridge)
        }
        op::INPUT => {
            if parameters.get("player").is_none() {
                wait_for_play_target(bridge, bridge_wait_seconds, BridgeTarget::Client)?;
            }
            input_result(parameters, bridge)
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
        op::RECORD_END => record_end_result(parameters),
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
            op::FIND
                | op::TREE
                | op::INSPECT
                | op::GET_PROPERTY
                | op::SCRIPT_SEARCH
                | op::SCRIPT_READ
                | op::SCRIPT_GREP
                | op::STUDIO_STATUS
                | op::CONSOLE
                | op::UI
                | op::JOB_STATUS
        ) || (operation == op::PUSH
            && parameters.get("verify").and_then(Value::as_bool) == Some(true)))
}

fn operation_failure(operation: u16, error: anyhow::Error) -> automation::Failure {
    let mut failure = automation_failure(error);
    if operation == op::PUSH && failure.0.c == "conflict" {
        // Successful rollback preserves the outside edit. Replaying a full
        // replacement against that new baseline would overwrite it again.
        failure.0.rt = 0;
    }
    failure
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
    let first = automation_dispatch_operation(
        operation,
        context,
        parameters,
        bridge,
        bridge_wait_seconds,
        reviewed,
    )
    .map_err(|error| operation_failure(operation, error))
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
            .map_err(|error| operation_failure(operation, error))
            .and_then(check_result)
        }
        result => result,
    }
}

fn automation_dispatch_managed(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
    reviewed: bool,
) -> std::result::Result<Value, automation::Failure> {
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(result) =
        automation::reconcile::import_settle::before_request(context, bridge, operation, parameters)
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
    // A push that defers to Live Sync leaves the files to a session that is
    // writing: it sends them itself, and a push beside it would pause it.
    if operation == op::PUSH
        && parameters.get("deferToLiveSync").and_then(Value::as_bool) == Some(true)
        && state.live_sync().delivers_file_edits(context.id)
    {
        return Ok(json!({ "ok": true, "pushed": false, "liveSync": true }));
    }
    let writes_project = matches!(
        operation,
        op::PULL
            | op::SET_SOURCE
            | op::ADD
            | op::CLONE
            | op::MOVE
            | op::REVERT
            | op::IMPORT_MODEL
            | op::PROJECT_INIT
            | op::PLACE_ADD
            | op::PLACE_RENAME
            | op::PLACE_REORDER
    ) || matches!(operation, op::SET_PROPERTY | op::REMOVE)
        && parameters.get("editor").and_then(Value::as_bool) != Some(true);
    let writes_studio_directly = matches!(operation, op::SET_PROPERTY | op::REMOVE)
        && parameters.get("editor").and_then(Value::as_bool) == Some(true);
    let pauses_file_watcher = writes_project || writes_studio_directly || operation == op::PUSH;
    // A direct edit arrives on a context of its own; only a context attached
    // to the running session can pause it and pull the edit into the files.
    if writes_studio_directly {
        let _ = state.live_sync().attach(context, bridge);
    }
    if pauses_file_watcher {
        state.live_sync().pause(context.id);
    }
    let push_capture = if operation == op::PUSH {
        let changed_paths = parameters
            .get("changedPaths")
            .map(|value| match value {
                Value::Array(values) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect(),
                Value::String(value) => value.split(',').map(PathBuf::from).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        let capture_paths = if push_is_filtered(parameters) {
            (!changed_paths.is_empty()).then_some(changed_paths.as_slice())
        } else {
            None
        };
        if push_is_filtered(parameters) && capture_paths.is_none() {
            None
        } else {
            match state.live_sync().capture(context, capture_paths) {
                Ok(captured) => captured,
                Err(error) => {
                    state
                        .live_sync()
                        .resume(context.id, std::iter::empty::<PathBuf>());
                    return Err(automation_failure(error));
                }
            }
        }
    } else {
        None
    };
    let mut published = None;
    let _pull_selection = (operation == op::PULL).then(|| select_bridge_context(context, bridge));
    let result = if operation == op::PULL {
        let first =
            automation_pull_operation(context, parameters, bridge, bridge_wait_seconds, Vec::new())
                .map_err(automation_failure);
        let pulled = match first {
            Err(failure) if failure.0.rt == 1 => {
                log_global(
                    4,
                    format_args!(
                        "[renium] retrying pull after {}: {}",
                        failure.0.c, failure.0.m
                    ),
                );
                automation_pull_operation(
                    context,
                    parameters,
                    bridge,
                    bridge_wait_seconds,
                    Vec::new(),
                )
                .map_err(automation_failure)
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
                state
                    .live_sync()
                    .reconcile_then_resume(context, published)
                    .map_err(automation_failure)?;
            } else {
                state.live_sync().resume(context.id, std::iter::empty());
            }
        } else if operation == op::PUSH {
            if let Some(captured) = push_capture {
                state
                    .live_sync()
                    .acknowledge_then_resume_with_gate_held(
                        context,
                        bridge,
                        captured,
                        BaselineSide::Editor,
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
    if studio_edit_persists(operation, writes_studio_directly, &result) {
        attach_persistence(
            &mut result,
            edit_persistence(bridge, context.runtime_id.as_deref()),
        );
    }
    Ok(result)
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
    let mut pull_parameters = parameters.clone();
    pull_parameters["services"] = json!([service]);
    let preserved = state.live_sync().pending_relative_paths(context.id);
    let pulled = match automation_pull_operation(
        context,
        &pull_parameters,
        bridge,
        bridge_wait_seconds,
        preserved,
    ) {
        Ok((_, published)) => {
            state.live_sync().note_pull(context.id);
            state
                .live_sync()
                .reconcile_then_resume(context, published)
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

/// Where an edit the command made in the Edit window now lives: `teamCreate`
/// means Team Create syncs it to Roblox by itself, `unsaved` that it stays in
/// the Studio session until the user saves or publishes.
fn persistence_label(team_create: bool) -> &'static str {
    if team_create { "teamCreate" } else { "unsaved" }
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

fn attach_persistence(result: &mut Value, team_create: Option<bool>) {
    if let (Some(object), Some(team_create)) = (result.as_object_mut(), team_create) {
        object.insert(
            "persistence".to_string(),
            json!(persistence_label(team_create)),
        );
    }
}

/// True for a successful result of an operation that changed the Edit window
/// itself in this command: Luau in Edit, a push, a multi-edit, an asset insert,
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
        op::LUAU => object.get("context").and_then(Value::as_str) == Some("edit"),
        op::PUSH => !["verifyOnly", "unchanged"]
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
    baseline_paths: Vec<PathBuf>,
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
            baseline_paths: paths("baselinePaths"),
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
        self.manage_files && operation == op::LIVE_STATUS && self.settle_wait_seconds > 0.0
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
    if !options.baseline_paths.is_empty() {
        let baselines = state
            .live_sync()
            .baseline_files(context, &options.baseline_paths)
            .map_err(automation_failure)?;
        return Ok(Some(json!({
            "daemon": state.live_sync().status(context.id),
            "baselines": baselines,
        })));
    }
    Ok(None)
}

fn start_managed_live_operation(
    context: &automation::BoundContext,
    parameters: &Value,
    object: &Map<String, Value>,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    options: &LiveOperationOptions,
) -> std::result::Result<Value, automation::Failure> {
    state.live_sync().clear_restore_failure(context);
    let mut start_parameters = parameters.clone();
    start_parameters["reset"] = json!(true);
    start_parameters["replaceServices"] = json!(true);
    let phase = Instant::now();
    let initial_plugin = {
        let _gate = bridge.acquire_edit_gate(
            context.runtime_id.as_deref(),
            operation_name(op::LIVE_START),
        );
        automation_dispatch_with_retry(
            op::LIVE_START,
            context,
            &start_parameters,
            bridge,
            bridge_wait_seconds,
            false,
        )?
    };
    automation::live::log_live_timing("startup Studio tracking", phase);
    let cleanup_failed_start = |mut failure: automation::Failure| {
        let cleanup = {
            let _gate = bridge
                .acquire_edit_gate(context.runtime_id.as_deref(), operation_name(op::LIVE_STOP));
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
        failure
    };
    let started = pair_configuration(&initial_plugin, object)
        .and_then(|configuration| {
            state.live_sync().start(
                context.clone(),
                Arc::clone(bridge),
                options.pull_changes,
                options.files_paused,
                options.reset_files_paused,
                configuration,
            )
        })
        .map_err(|error| cleanup_failed_start(automation_failure(error)))?;
    let phase = Instant::now();
    let plugin = match live_plugin_status(context, parameters, bridge, bridge_wait_seconds) {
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
    let daemon = started.status;
    state
        .live_sync()
        .set_plugin_status(context.id, plugin.clone());
    Ok(merge_live_status(plugin, daemon, options.compact))
}

/// Live Sync results say where the edits it pushes live, from what is already
/// known about the Edit window; a status call never queries Studio for it.
fn automation_live_operation(
    operation: u16,
    context: &automation::BoundContext,
    parameters: &Value,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    #[cfg(any(windows, target_os = "macos"))]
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
            bridge.edit_team_create(context.runtime_id.as_deref()),
        );
    }
    Ok(result)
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
            .attach(context, bridge)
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
            let _gate =
                bridge.acquire_edit_gate(context.runtime_id.as_deref(), operation_name(operation));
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
        return Ok(merge_live_status(
            state.live_sync().plugin_status(context.id),
            state.live_sync().status(context.id),
            options.compact,
        ));
    }

    if options.manage_files && operation == op::LIVE_STOP {
        state.live_sync().clear_restore_failure(context);
        let transition = state.live_sync().transition_lock();
        let _transition = transition.lock_recover();
        let plugin = {
            let _gate =
                bridge.acquire_edit_gate(context.runtime_id.as_deref(), operation_name(operation));
            automation_dispatch_with_retry(
                operation,
                context,
                parameters,
                bridge,
                bridge_wait_seconds,
                false,
            )?
        };
        let persisted = state.live_sync().set_enabled(context, bridge, false);
        let daemon = state.live_sync().stop(context.id);
        persisted.map_err(automation_failure)?;
        // The worker's final report can contain its historical error. Publish the
        // explicit stopped state after it has joined, even if no worker survived.
        if let Some(runtime_id) = context.runtime_id.as_deref() {
            super::live::report_plugin_stopped(bridge, runtime_id).map_err(automation_failure)?;
        }
        return Ok(merge_live_status(plugin, daemon, options.compact));
    }

    let settle_requested = options.settle_requested(operation);
    if options.manage_files && operation == op::LIVE_START {
        let transition = state.live_sync().transition_lock();
        let _transition = transition.lock_recover();
        state
            .live_sync()
            .ensure_target_available(context, bridge)
            .map_err(automation_failure)?;
        return start_managed_live_operation(
            context,
            parameters,
            object,
            state,
            bridge,
            bridge_wait_seconds,
            &options,
        );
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
        let _gate =
            bridge.acquire_edit_gate(context.runtime_id.as_deref(), operation_name(operation));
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
    let transition = restore_files.then(|| state.live_sync().transition_lock());
    let _transition = transition
        .as_ref()
        .map(|transition| transition.lock_recover());
    let restore_failed = |failure: automation::Failure| {
        state
            .live_sync()
            .note_restore_failure(context, failure.0.m.clone());
        failure
    };
    if restore_files {
        state
            .live_sync()
            .ensure_target_available(context, bridge)
            .map_err(automation_failure)
            .map_err(restore_failed)?;
    }
    if restore_files && plugin.get("tracking").and_then(Value::as_bool) != Some(true) {
        let mut start_parameters = parameters.clone();
        start_parameters["reset"] = json!(true);
        start_parameters["replaceServices"] = json!(true);
        let _gate = bridge.acquire_edit_gate(
            context.runtime_id.as_deref(),
            operation_name(op::LIVE_START),
        );
        plugin = automation_dispatch_with_retry(
            op::LIVE_START,
            context,
            &start_parameters,
            bridge,
            bridge_wait_seconds,
            false,
        )
        .map_err(restore_failed)?;
    }
    let restored_daemon = if restore_files {
        let configuration = pair_configuration(&plugin, object)
            .map_err(automation_failure)
            .map_err(restore_failed)?;
        let started = state
            .live_sync()
            .start(
                context.clone(),
                Arc::clone(bridge),
                options.pull_changes,
                false,
                false,
                configuration,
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
            .map_err(automation_failure)?
    } else {
        None
    };
    let refresh_plugin = restored_daemon.is_some() || settings_update.is_some();
    let mut daemon = restored_daemon.or(settings_update).unwrap_or(daemon);
    if operation == op::LIVE_STATUS
        && let Some(message) = state.live_sync().restore_failure(context)
    {
        daemon["restoreError"] = json!(message);
    }
    if refresh_plugin {
        plugin = live_plugin_status(context, parameters, bridge, bridge_wait_seconds)?;
    }
    state
        .live_sync()
        .set_plugin_status(context.id, plugin.clone());
    if settle_requested {
        let settle_started = Instant::now();
        let settled = state.live_sync().wait_settled(
            context.id,
            Duration::from_secs_f64(options.settle_wait_seconds),
        );
        log_global(
            5,
            format_args!(
                "[renium] live operation settle wait: {:.1}ms settled={settled}",
                settle_started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        let refresh_started = Instant::now();
        plugin = live_plugin_status(context, parameters, bridge, bridge_wait_seconds)?;
        log_global(
            5,
            format_args!(
                "[renium] live operation settled status refresh: {:.1}ms",
                refresh_started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        state
            .live_sync()
            .set_plugin_status(context.id, plugin.clone());
        daemon = state.live_sync().status(context.id);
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
    #[cfg(any(windows, target_os = "macos"))]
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
            .attach(context, bridge)
            .map_err(automation_failure)?
    {
        return Ok(());
    }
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

fn restore_persisted_live_sync_for_request(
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
            | op::UNBIND
            | op::CONTEXT
            | op::LIVE_START
            | op::LIVE_STOP
            | op::LIVE_STATUS
            | op::RETRY_PENDING
            | op::DISCARD_PENDING
            | op::STUDIO_OPEN
            | op::STUDIO_CLOSE
            | op::PLACE_PUBLISH
            | op::REVIEW_PREPARE
            | op::REVIEW_APPLY
            | op::REVIEW_REJECT
    ) {
        return Ok(());
    }
    let Some(context_id) = request.cx else {
        return Ok(());
    };
    let context = bound_context::resolve(state, bridge, context_id)?;
    restore_persisted_live_sync(&context, state, bridge, bridge_wait_seconds)
}

fn live_plugin_status(
    context: &automation::BoundContext,
    parameters: &Value,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<Value, automation::Failure> {
    let _gate = bridge.acquire_edit_gate(
        context.runtime_id.as_deref(),
        operation_name(op::LIVE_STATUS),
    );
    automation_dispatch_with_retry(
        op::LIVE_STATUS,
        context,
        parameters,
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
    let mut next_process_check = Instant::now();
    let mut empty_probes = 0;
    loop {
        match bound_context::resolve(state, bridge, context_id) {
            Ok(context) if context.runtime_id.is_some() => return Ok(context),
            Ok(_) => {}
            Err(failure) if failure.0.rt == 1 => {}
            Err(failure) => return Err(failure),
        }
        // With no Studio process and no launch under way nothing can connect;
        // two empty probes a second apart answer now instead of at the deadline.
        let mut no_studio = false;
        if Instant::now() >= next_process_check {
            next_process_check = Instant::now() + Duration::from_secs(1);
            let launch_in_progress = state
                .context(context_id)
                .is_some_and(|context| state.studio_launch_in_progress(&context));
            if !launch_in_progress && crate::studio::diagnosis::studio_process_ids().is_empty() {
                empty_probes += 1;
                no_studio = empty_probes >= 2;
            } else {
                empty_probes = 0;
            }
        }
        if no_studio || Instant::now() >= deadline {
            let root = state
                .context(context_id)
                .map(|context| PathBuf::from(&context.root));
            let diagnosis =
                crate::studio::diagnosis::diagnose(&bridge.list_bridge_clients(), root.as_deref());
            if !no_studio
                && should_extend_wait_for_starting(&diagnosis, wait_seconds, extended_for_starting)
            {
                extended_for_starting = true;
                wait_seconds = RECENT_STUDIO_LAUNCH_WAIT_SECONDS;
                deadline = started + Duration::from_secs_f64(wait_seconds);
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let verdict = diagnosis["verdict"].as_str().unwrap_or_default();
            return Err(automation::Failure::new(
                "no_studio",
                format!(
                    "No Studio runtime connected to this project within {wait_seconds:.1}s. {verdict}"
                ),
                true,
                "studios",
            )
            .detail(diagnosis));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(any(windows, target_os = "macos"))]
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
    let title = input_inject::studio_window_title(pid)?;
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

/// How long a request made to look at Studio waits for the Edit gate before
/// it answers that Studio is busy; pushes, syncs and waits keep queuing.
fn admission_limit(operation: u16) -> Option<Duration> {
    matches!(operation, op::LUAU | op::CONSOLE | op::SHOT | op::UI)
        .then_some(Duration::from_secs(5))
}

/// The busy answer of a request that waited for a gate: the holder of its
/// Edit runtime's gate when it waited for that one, else the longest-running
/// request older than the wait on the process-wide gate.
fn busy_failure(
    operation: u16,
    waited: Duration,
    holder: Option<(&'static str, Duration)>,
) -> automation::Failure {
    let name = match operation {
        op::LUAU => "l",
        op::CONSOLE => "co",
        op::SHOT => "sc",
        op::UI => "ui",
        _ => automation::opcode_by_id(operation).map_or("request", |opcode| opcode.name),
    };
    // The blocker started before this request did; the request's own entry is
    // the one that has run for about the waited time.
    let active = crate::daemon::memory::active_requests();
    let serving = holder.or_else(|| {
        active
            .iter()
            .filter(|(_, age)| *age > waited + Duration::from_millis(300))
            .max_by_key(|(_, age)| *age)
            .copied()
    });
    let state = match serving {
        Some((running, age)) => format!("`{running}` has run for {}s", age.as_secs()),
        None => "another request holds the Edit window".to_string(),
    };
    automation::Failure::new(
        "busy",
        format!(
            "Studio is busy: {state}, and `rbx {name}` waited {}s for it. Studio operations run one at a time: retry when it finishes; `rbx status` shows the state",
            waited.as_secs()
        ),
        true,
        "studios",
    )
    .detail(json!({
        "operation": serving.map(|(running, _)| running),
        "elapsedSeconds": serving.map(|(_, age)| age.as_secs()),
        "retryAfterMs": 1000,
    }))
}

/// Whether a request of the kinds that look at Studio briefly (`l`, `co`,
/// `sc`, `ui` and a `wait` slice) runs behind its Edit runtime's own gate
/// alone, beside requests of other Studios. Every other Edit request also
/// holds the process-wide request gate: it selects its context and pins its
/// runtime for the whole process, and its worker threads read that selection.
fn edit_runtime_gate_alone(operation: u16) -> bool {
    admission_limit(operation).is_some() || operation == op::WAIT
}

/// The Edit runtime whose gate a request queues on, resolved before any gate
/// is held so the request waits for its own Studio, not behind another's. A
/// request that resolves no runtime queues on the process-wide gate alone.
fn edit_gate_runtime(
    request: &automation::Request,
    state: &automation::State,
    bridge: &BridgeServer,
    bridge_wait_seconds: f64,
) -> std::result::Result<Option<String>, automation::Failure> {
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
    let request_guard = crate::daemon::memory::begin_request(
        automation::opcode_by_id(request.op).map_or("unknown", |operation| operation.name),
    );
    let result = automation_execute_request_inner(request, state, bridge, bridge_wait_seconds);
    drop(request_guard);
    let name = request.validate().map_or_else(
        |_| format!("op{}", request.op),
        |operation| operation.name.to_string(),
    );
    let elapsed = started.elapsed().as_millis();
    let level = if request.op == op::BIND { 4 } else { 3 };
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
                capabilities["active"] = crate::daemon::memory::active_requests()
                    .into_iter()
                    .filter(|(name, _)| *name != operation.name)
                    .map(|(name, elapsed)| json!({ "op": name, "seconds": elapsed.as_secs() }))
                    .collect();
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
        op::BIND => bound_context::bind(state, bridge, &request.p),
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
            let wait_seconds = request
                .p
                .get("waitSeconds")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if wait_seconds.is_finite() && wait_seconds > 0.0 {
                bridge.wait_for_ready_channels_for_target(
                    1,
                    Duration::from_secs_f64(wait_seconds.min(bridge_wait_seconds)),
                    BridgeTarget::Edit,
                );
            }
            let clients = studio_clients(bridge);
            let orphans = orphan_summaries(&clients, None);
            let mut result = json!({
                "studios": bound_context::studio_candidates_from(&clients, ""),
                "clients": clients,
                "selected": Value::Null,
            });
            if !orphans.is_empty() {
                result["orphans"] = json!(orphans);
            }
            Ok(result)
        }
        op::UPDATE_STUDIOS => {
            prepare_studios_for_update(&request.p, bridge).map_err(automation_failure)
        }
        // Ending a recording stops a capture thread and makes no Studio call,
        // so it neither queues behind Studio work nor selects a context.
        op::RECORD_END => record_end_result(&request.p).map_err(automation_failure),
        op::PERFORMANCE_PROFILE => bridge
            .performance_profile_command(&request.p)
            .map_err(automation_failure),
        #[cfg(any(windows, target_os = "macos"))]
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
            if operation.id == op::UNBIND {
                return Ok(json!({ "removed": state.remove_context(context_id) }));
            }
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
            if state.context(context_id).is_some_and(|context| {
                Path::new(&context.project)
                    .file_name()
                    .is_some_and(|name| name == "renium.experience.json")
            }) {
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
            let disconnected_open = operation.id == op::STUDIO_OPEN
                || is_pid_studio_close(operation.id, &request.p)
                || operation.id == op::REVIEW_PREPARE
                    && request.p.get("op").and_then(Value::as_u64)
                        == Some(u64::from(op::STUDIO_OPEN))
                || operation.id == op::REVIEW_PREPARE
                    && request.p.get("op").and_then(Value::as_u64)
                        == Some(u64::from(op::STUDIO_CLOSE))
                    && request
                        .p
                        .get("p")
                        .and_then(|inner| inner.get("pid"))
                        .and_then(Value::as_u64)
                        .is_some()
                || operation.id == op::REVIEW_APPLY
                    && request
                        .p
                        .get("reviewId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| {
                            state.review_operation(id) == Some(op::STUDIO_OPEN)
                                || state.review_is_pid_close(id)
                        });
            let requires_connected_runtime = automation_requires_runtime(operation.id, &request.p)
                || operation.id == op::REVIEW_APPLY
                    && state
                        .context(context_id)
                        .is_some_and(|context| context.runtime_id.is_some());
            let context = if disconnected_open {
                bound_context::resolve_project(state, context_id)?
            } else if requires_connected_runtime {
                resolve_connected_context(state, bridge, context_id, bridge_wait_seconds)?
            } else {
                bound_context::resolve(state, bridge, context_id)?
            };
            #[cfg(any(windows, target_os = "macos"))]
            if !is_studio_review_decision(request) {
                automation::reconcile::import_settle::wait(&context, bridge)
                    .map_err(automation_failure)?;
            }
            if operation.id == op::CONTEXT {
                return serde_json::to_value(context).map_err(|error| {
                    automation::Failure::new("internal", error.to_string(), false, "bind")
                });
            }
            if !context.initialized
                && !matches!(operation.id, op::PROJECT_INIT | op::PROJECT_VALIDATE)
            {
                return Err(automation::Failure::new(
                    "no_project",
                    "This bootstrap context can only initialize or validate its project",
                    false,
                    "project-init",
                ));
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
            if operation.id == op::ASSET_SEARCH {
                return crate::cloud::assets::search(
                    &request.p,
                    context
                        .runtime_id
                        .as_deref()
                        .map(|runtime| (bridge.as_ref(), runtime)),
                );
            }
            if operation.id == op::IMAGE_UPLOAD {
                let _selection = bound_context::select(&context);
                bridge.clear_runtime_pins();
                // On Windows a web image is fetched here and uploaded as a
                // file is, with a key or under the Studio login.
                return if !cfg!(windows) && crate::cloud::assets::studio_upload(&request.p) {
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
            match operation.id {
                op::SCRIPT_SEARCH => {
                    return crate::automation::tools::script_search(&context, &request.p);
                }
                op::SCRIPT_READ => {
                    return crate::automation::tools::script_read(&context, &request.p);
                }
                op::SCRIPT_GREP => {
                    return crate::automation::tools::script_grep(&context, &request.p);
                }
                _ => {}
            }
            if operation.id == op::REVIEW_PREPARE {
                let object = automation_object(&request.p)?;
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
                    automation::Failure::new(
                        "bad_op",
                        format!("Unknown opcode {target}"),
                        false,
                        "cap",
                    )
                })?;
                if !target_operation.review {
                    return Err(automation::Failure::new(
                        "bad_req",
                        format!("{} does not require review", target_operation.name),
                        false,
                        "cap",
                    ));
                }
                let mut parameters = object.get("p").cloned().unwrap_or_else(|| json!({}));
                if !parameters.is_object() {
                    return Err(automation::Failure::new(
                        "bad_req",
                        "review-prepare p.p must be an object",
                        false,
                        "review-prepare",
                    ));
                }
                if target_operation.read_only_request(&parameters) {
                    return Err(automation::Failure::new(
                        "bad_req",
                        "Read-only requests run directly without review",
                        false,
                        target_operation.name,
                    ));
                }
                if target == op::PLACE_PUBLISH {
                    parameters["runtimeId"] = json!(context.runtime_id);
                }
                let review_id = state.prepare_review(&context, target, parameters);
                return Ok(
                    json!({ "reviewId": review_id, "op": target, "name": target_operation.name }),
                );
            }
            if operation.id == op::REVIEW_REJECT {
                let object = automation_object(&request.p)?;
                let review_id = automation_string(object, "reviewId").ok_or_else(|| {
                    automation::Failure::new(
                        "bad_req",
                        "review-reject requires p.reviewId",
                        false,
                        "review-prepare",
                    )
                })?;
                return Ok(json!({ "rejected": state.reject_review(&review_id) }));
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
                    let _selection = bound_context::select(&context);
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
            automation_dispatch_managed(
                operation.id,
                &context,
                &request.p,
                state,
                bridge,
                bridge_wait_seconds,
                false,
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
    let queued = operation.is_some_and(|operation| operation.queued) && !unqueued_exception;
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
            restore_persisted_live_sync_for_request(&request, state, bridge, bridge_wait_seconds)?;
        }
        let play_gate = if queued {
            play_request_gate(
                state,
                bridge,
                &request,
                bridge_wait_seconds,
                request_lease.as_ref(),
            )?
        } else {
            None
        };
        if queued && request.op == op::WAIT && play_gate.is_none() {
            return edit_wait_in_slices(
                &request,
                state,
                bridge,
                bridge_wait_seconds,
                request_lease.as_ref(),
            );
        }
        execute_gated(
            &request,
            queued.then_some(play_gate),
            state,
            bridge,
            bridge_wait_seconds,
            request_lease.as_ref(),
        )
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
            check_open(&context, &request.p, state, &bridge.list_bridge_clients())
                .map_err(automation_failure)
        }),
    )
}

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
    #[cfg(any(windows, target_os = "macos"))]
    if !is_studio_review_decision(request)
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
    let operation = operation_name(request.op);
    let gate_wait = crate::app::profile::span("wait for the request gate");
    let _request_guard = match gate {
        None => None,
        // A play request holds a runtime gate, not the request gate, so it runs
        // beside requests of other Studios: its Edit window is bound to its
        // thread, which keeps its selection and its play targets its own.
        Some(Some(PlayGate::Selector { gate, owner })) => Some(RequestGuard::Runtime {
            _held: bridge
                .acquire_runtime_gate(&gate, operation, request_lease.map(Arc::as_ref))
                .map_err(cancelled)?,
            _bound: None,
            _edit: owner.as_deref().map(bind_request_edit_runtime),
        }),
        Some(Some(PlayGate::Runtime {
            target,
            player,
            runtime_id,
            owner,
        })) => Some(RequestGuard::Runtime {
            _held: bridge
                .acquire_runtime_gate(&runtime_id, operation, request_lease.map(Arc::as_ref))
                .map_err(cancelled)?,
            _bound: Some(crate::studio::bridge::bind_request_play_runtime(
                target,
                player.as_deref(),
                &runtime_id,
            )),
            _edit: Some(bind_request_edit_runtime(&owner)),
        }),
        Some(None) => Some(edit_request_guard(
            request,
            state,
            bridge,
            bridge_wait_seconds,
            request_lease.map(Arc::as_ref),
        )?),
    };
    drop(gate_wait);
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
    #[cfg(any(windows, target_os = "macos"))]
    let _settlement_cleanup = automation::reconcile::import_settle::RequestCleanup;
    let result = automation_execute_request(request, state, bridge, bridge_wait_seconds);
    #[cfg(any(windows, target_os = "macos"))]
    automation::reconcile::import_settle::finish_request(
        result.as_ref().err().map(|failure| failure.0.m.as_str()),
    )
    .map_err(automation_failure)?;
    if result.is_ok()
        && let Some(lease) = request_lease
    {
        lease.ensure_active().map_err(cancelled)?;
    }
    result
}

/// How long one Edit-window wait holds the Edit gate before letting queued
/// requests through; the pause after a slice is what lets them in.
const EDIT_WAIT_SLICE_SECONDS: f64 = 2.0;
const EDIT_WAIT_SLICE_PAUSE: Duration = Duration::from_millis(50);

/// An Edit-window wait runs as short slices that each take the Edit gate,
/// so an `rbx l --edit` run between them can satisfy the condition; a play
/// wait holds its own runtime's gate for the whole timeout instead.
fn edit_wait_in_slices(
    request: &automation::Request,
    state: &automation::State,
    bridge: &Arc<BridgeServer>,
    bridge_wait_seconds: f64,
    request_lease: Option<&Arc<BridgeRequestLease>>,
) -> std::result::Result<Value, automation::Failure> {
    let parsed = studio_args::wait(&request.p).map_err(automation_failure)?;
    let timeout = parsed.timeout.clamp(0.1, 3600.0);
    let started = Instant::now();
    let mut detail = Value::Null;
    loop {
        let remaining = timeout - started.elapsed().as_secs_f64();
        if remaining <= 0.0 {
            return Ok(wait_timed_out_result(
                &parsed.condition,
                timeout,
                &detail,
                started.elapsed().as_secs_f64(),
            ));
        }
        let mut parameters = request.p.clone();
        parameters["timeout"] = json!(remaining.min(EDIT_WAIT_SLICE_SECONDS));
        parameters["slice"] = json!(true);
        let slice = automation::Request {
            v: request.v,
            id: request.id,
            op: request.op,
            cx: request.cx,
            p: parameters,
        };
        let mut result = execute_gated(
            &slice,
            Some(None),
            state,
            bridge,
            bridge_wait_seconds,
            request_lease,
        )?;
        if result.get("timedOut").and_then(Value::as_bool) != Some(true) {
            result["elapsedSeconds"] = json!(started.elapsed().as_secs_f64());
            return Ok(result);
        }
        detail = result.get("value").cloned().unwrap_or(Value::Null);
        std::thread::sleep(EDIT_WAIT_SLICE_PAUSE);
    }
}

const SYNC_REVIEW_NOTICE: &str = "Live Sync is waiting for a decision and is not writing; `rbx lst --details` lists the differences and `rbx lon --prefer studio|editor` resolves them";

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
            | op::UNBIND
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

enum RequestGuard<'a> {
    Edit {
        _request: Option<RequestGateGuard<'a>>,
        _runtime: Option<RuntimeGateGuard<'a>>,
        _bound: Option<RequestEditRuntime>,
    },
    Runtime {
        _held: RuntimeGateGuard<'a>,
        _bound: Option<crate::studio::bridge::RequestPlayRuntime>,
        _edit: Option<RequestEditRuntime>,
    },
}

fn operation_name(operation: u16) -> &'static str {
    automation::opcode_by_id(operation).map_or("request", |opcode| opcode.name)
}

/// The Edit gate of one request: the gate of the Edit runtime the request
/// resolved first, then the process-wide request gate, so a request waiting
/// for its own Studio holds nothing another Studio needs, and one waiting for
/// the process-wide gate holds nothing at all between its tries. A request that
/// looks at Studio briefly holds the runtime's gate alone, with its Edit
/// calls bound to that runtime, so it never waits behind another Studio's
/// work and answers busy only when its own window is held past the admission
/// limit.
fn edit_request_guard<'a>(
    request: &automation::Request,
    state: &automation::State,
    bridge: &'a BridgeServer,
    bridge_wait_seconds: f64,
    lease: Option<&BridgeRequestLease>,
) -> std::result::Result<RequestGuard<'a>, automation::Failure> {
    let cancelled = |error: anyhow::Error| {
        automation::Failure::new("cancelled", error.to_string(), false, "retry")
    };
    let runtime_id = edit_gate_runtime(request, state, bridge, bridge_wait_seconds)?;
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(mut context) = request.cx.and_then(|id| state.context(id)) {
        context.runtime_id.clone_from(&runtime_id);
        automation::reconcile::import_settle::wait_for_request(&context, lease)
            .map_err(automation_failure)?;
    }
    let limit = admission_limit(request.op);
    let alone = runtime_id.is_some() && edit_runtime_gate_alone(request.op);
    let (runtime_gate, request_gate) = match runtime_id.as_deref() {
        Some(runtime_id) if alone => {
            let runtime = bridge
                .acquire_runtime_gate_within(runtime_id, operation_name(request.op), lease, limit)
                .map_err(cancelled)?
                .ok_or_else(|| {
                    busy_failure(
                        request.op,
                        limit.unwrap_or_default(),
                        bridge.runtime_gate_holder(runtime_id),
                    )
                })?;
            (Some(runtime), None)
        }
        Some(runtime_id) => {
            let (runtime, request) = bridge
                .acquire_edit_gates(runtime_id, operation_name(request.op), lease)
                .map_err(cancelled)?;
            (Some(runtime), Some(request))
        }
        None => {
            let request = match (lease, limit) {
                (Some(lease), limit) => bridge
                    .acquire_request_gate_for_lease_within(lease, limit)
                    .map_err(cancelled)?
                    .ok_or_else(|| busy_failure(request.op, limit.unwrap_or_default(), None))?,
                (None, Some(limit)) => bridge
                    .acquire_request_gate_within(limit)
                    .ok_or_else(|| busy_failure(request.op, limit, None))?,
                (None, None) => bridge.acquire_request_gate(),
            };
            (None, Some(request))
        }
    };
    Ok(RequestGuard::Edit {
        _request: request_gate,
        _runtime: runtime_gate,
        _bound: alone.then(|| bind_request_edit_runtime(runtime_id.as_deref().unwrap_or_default())),
    })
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

/// The gate a request that works inside one play runtime queues on: that
/// runtime's id, resolved among the runtimes the request's bound Edit window
/// launched once that window is connected, so the request waits for its own
/// Studio before any gate is held and never through the process-wide
/// selection. An explicit server or client selector that resolves to nothing
/// yet is given the connection wait, then queues on a selector gate of its
/// Edit window, never on the Edit gate, so a play request can never hold up
/// Edit requests or other Studios. A bare selector with no play server is an
/// Edit request.
/// Waits for the plugin channel of a request's target. A Play target with no
/// Play runtime connected at all fails at once: nothing is starting, so the
/// wait could only end in the same error.
fn wait_for_play_target(
    bridge: &BridgeServer,
    wait_seconds: f64,
    target: BridgeTarget,
) -> Result<()> {
    if matches!(target, BridgeTarget::Server | BridgeTarget::Client) && !bridge.has_play_runtimes()
    {
        bail!(
            "No play {} is connected: Play is stopped. Start it with rbx play -s{}",
            if target == BridgeTarget::Server {
                "server"
            } else {
                "client"
            },
            if target == BridgeTarget::Server {
                ", or drop --server to run in the Edit window"
            } else {
                ""
            }
        );
    }
    bridge.wait_for_target(wait_seconds, target)
}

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
            || play_selector_cannot_match(bridge, target, player, owner)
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

/// A Play selector that no wait can satisfy: the owner has no Play runtime at
/// all (no session), or a client index above the clients the session has
/// (a session whose clients are still joining has a server and none yet).
/// The request then fails at once with the operation's own message instead
/// of after the bridge wait.
fn play_selector_cannot_match(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    owner: &str,
) -> bool {
    let clients = bridge.play_runtime_count(BridgeTarget::Client, owner);
    if clients == 0 && bridge.play_runtime_count(BridgeTarget::Server, owner) == 0 {
        return true;
    }
    clients > 0
        && matches!(target, BridgeTarget::Client)
        && player
            .and_then(|selector| selector.parse::<usize>().ok())
            .is_some_and(|index| index > clients)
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
    if player.is_some() || flag("client") {
        Some((BridgeTarget::Client, player))
    } else if flag("server") || flag("all") {
        Some((BridgeTarget::Server, None))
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
    fn reopen_check_reports_the_first_target_in_order_without_launching() {
        let root = crate::tests::support::temp_dir("reopen-order");
        std::fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let place_file = root.join("name.rbxl");
        std::fs::write(&place_file, []).unwrap();
        let _selection = crate::app::context::select_automation_for_thread(
            None,
            root.join("renium.project.jsonc"),
            None,
        );
        let state = automation::State::default();
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let context = automation::BoundContext {
            id: 0,
            initialized: true,
            project: root.join("renium.project.jsonc").display().to_string(),
            root: root.display().to_string(),
            experience: root.display().to_string(),
            source: root.join("src").display().to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        let check = |context: &automation::BoundContext, mut parameters: Value| {
            parameters["check"] = json!(true);
            let mut missing = |id: i64| anyhow::bail!("Roblox returned no universe for place {id}");
            open_studio_with(context, &parameters, &state, &bridge, &mut missing)
        };
        let answer = check(&context, json!({})).unwrap();
        assert_eq!(answer["reason"], "project file");
        assert!(
            answer["target"]["file"]
                .as_str()
                .is_some_and(|file| file.ends_with("name.rbxl")),
            "{answer}"
        );

        std::fs::create_dir_all(root.join(".renium")).unwrap();
        let marker =
            json!({"version": 1, "target": format!("local-file:{}", place_file.display())});
        std::fs::write(
            root.join(".renium/live-watch-state.enabled"),
            marker.to_string(),
        )
        .unwrap();
        automation::write_studio_target_for_root(
            &root,
            &automation::StudioReopenTarget {
                file: None,
                game_id: Some(4567),
                place_id: Some(123),
            },
        )
        .unwrap();
        let answer = check(&context, json!({})).unwrap();
        assert_eq!(
            (answer["reason"].as_str(), &answer["target"]["file"]),
            (Some("live sync"), &json!(place_file))
        );
        let answer = check(&context, json!({ "pin": "123" })).unwrap();
        assert_eq!(
            answer,
            json!({"ok": true, "reason": "--place", "target": {"gameId": 4567, "placeId": 123}})
        );
        assert_eq!(
            check(&context, json!({ "pin": "5" }))
                .unwrap_err()
                .to_string(),
            "Renium does not know the universe of place 5 (Roblox returned no universe for place 5); pass --place UNIVERSE_ID:5.",
            "a pin whose universe nothing knows is refused, not passed over"
        );
        let answer = check(&context, json!({ "place": "99:5", "pin": "123" })).unwrap();
        assert_eq!(answer["reason"], "given");
        assert_eq!(answer["target"], json!({"gameId": 99, "placeId": 5}));
        let unknown = check(&context, json!({ "place": "5" })).unwrap_err();
        assert_eq!(
            unknown.to_string(),
            "Renium does not know the universe of place 5 (Roblox returned no universe for place 5); pass UNIVERSE_ID:5."
        );
        let mixed = automation::BoundContext {
            game_id: Some(10),
            place_id: Some(123),
            ..context.clone()
        };
        assert_eq!(
            check(&mixed, json!({ "place": "123" })).unwrap()["target"],
            json!({"gameId": 4567, "placeId": 123})
        );
        let missing = json!({ "file": root.join("missing.rbxl") });
        let refusal = open_studio(&context, &missing, &state, &bridge).unwrap_err();
        assert_eq!(
            check(&context, missing).unwrap_err().to_string(),
            refusal.to_string()
        );
        let stray = root.join("123");
        std::fs::write(&stray, []).unwrap();
        let stray = check(&context, json!({ "file": stray })).unwrap_err();
        assert!(
            stray.to_string().ends_with("pass UNIVERSE_ID:123"),
            "{stray}"
        );

        std::fs::remove_file(root.join(".renium/live-watch-state.enabled")).unwrap();
        let bound = automation::BoundContext {
            game_id: Some(1),
            place_id: Some(2),
            ..context.clone()
        };
        assert_eq!(check(&bound, json!({})).unwrap()["reason"], "bound");
        let selected = automation::BoundContext {
            place_id: Some(5),
            selector: "10:20".to_string(),
            ..context.clone()
        };
        assert_eq!(check(&selected, json!({})).unwrap()["reason"], "remembered");
        let answer = check(&context, json!({})).unwrap();
        assert_eq!(
            answer,
            json!({"ok": true, "reason": "remembered", "target": {"gameId": 4567, "placeId": 123}})
        );
        #[cfg(any(windows, target_os = "macos"))]
        let remembered = json!({"gameId": 4567, "placeId": 123});
        #[cfg(any(windows, target_os = "macos"))]
        assert_eq!(
            json!(automation::studio_target_for_root(&root)),
            remembered,
            "neither a check nor a target that fails validation is remembered"
        );

        use crate::studio::bridge::routing_tests::{connect, edit_info};
        let _studio = connect(&bridge, 0, edit_info("open-edit", 123));
        assert_eq!(
            check(&context, json!({ "place": "123" })).unwrap()["target"],
            json!({"gameId": 10, "placeId": 123}),
            "a connected Studio's universe wins over the remembered one"
        );
        #[cfg(any(windows, target_os = "macos"))]
        {
            let answer =
                open_studio(&context, &json!({ "place": "123" }), &state, &bridge).unwrap();
            assert_eq!(
                (answer["alreadyOpen"].as_bool(), answer["pid"].as_u64()),
                (Some(true), Some(u64::from(std::process::id())))
            );
            assert_eq!(json!(automation::studio_target_for_root(&root)), remembered);
        }

        std::fs::remove_file(root.join(".renium/studio-target.json")).unwrap();
        crate::automation::reconcile::pair_local_file_for_test(&root, &place_file);
        let answer = check(&context, json!({})).unwrap();
        assert_eq!(answer["reason"], "paired file");
        assert!(
            answer["target"]["file"]
                .as_str()
                .is_some_and(|file| file.ends_with("name.rbxl")),
            "{answer}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A project folder with a place file, Live Synced with `live_sync` (a
    /// marker target) when one is given.
    #[cfg(any(windows, target_os = "macos"))]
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

    /// The project `main` of an experience whose manifest is `manifest`.
    #[cfg(any(windows, target_os = "macos"))]
    fn experience_project(name: &str, manifest: Value) -> PathBuf {
        let experience = crate::tests::support::temp_dir(name);
        let main = experience.join("main");
        std::fs::create_dir_all(main.join("src")).unwrap();
        std::fs::write(
            main.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        std::fs::write(
            experience.join("renium.experience.json"),
            manifest.to_string(),
        )
        .unwrap();
        main
    }

    /// Binds as the client binds a request of `operation` from `root`.
    #[cfg(any(windows, target_os = "macos"))]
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

    #[cfg(any(windows, target_os = "macos"))]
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
    #[cfg(any(windows, target_os = "macos"))]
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
    #[cfg(any(windows, target_os = "macos"))]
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

    #[cfg(any(windows, target_os = "macos"))]
    thread_local! {
        static LAUNCHED: std::cell::RefCell<Vec<automation::StudioReopenTarget>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for Studio on this thread: each launch is recorded and
    /// answers with a live pid.
    #[cfg(any(windows, target_os = "macos"))]
    fn record_launches() {
        TEST_LAUNCH.set(Some(|target| {
            LAUNCHED.with_borrow_mut(|launched| launched.push(target.clone()));
            json!({ "ok": true, "pid": std::process::id(), "target": target })
        }));
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn published(game_id: i64, place_id: i64) -> automation::StudioReopenTarget {
        automation::StudioReopenTarget {
            file: None,
            game_id: Some(game_id),
            place_id: Some(place_id),
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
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
                    "{not_ours}; the project's commands keep targeting its own place."
                )),
            ),
            (
                false,
                Some("123"),
                json!(format!(
                    "{not_ours}; the project's commands keep targeting its own place."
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

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_project_without_a_place_keeps_using_the_studio_that_is_open() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        record_launches();
        let root = reopen_project("place-less", None);
        let state = automation::State::default();
        let bridge = fixture();
        let daemon = (&state, &bridge);
        let _lone = connect(&bridge, 0, edit_info("lone", 123));
        let note = json!(
            "This project has no place of its own; when more than one Studio is open, pass --place to choose the one its commands use."
        );
        let (_, answer) = ro(daemon, &root, (None, false), Some("10:123"));
        assert_eq!(
            (&answer["alreadyOpen"], &answer["note"]),
            (&json!(true), &note)
        );
        assert_eq!(automation::studio_target_for_root(&root), None);
        let pushed = push(daemon, &root, None).unwrap();
        assert_eq!(
            (
                pushed.game_id,
                pushed.place_id,
                pushed.runtime_id.as_deref()
            ),
            (Some(10), Some(123), Some("lone"))
        );

        let (_, launched) = ro(daemon, &root, (None, false), Some("10:777"));
        assert_eq!(
            (&launched["alreadyOpen"], &launched["note"]),
            (&Value::Null, &note)
        );

        let (context, bare) = ro(daemon, &root, (None, false), None);
        assert_eq!(context.runtime_id.as_deref(), Some("lone"));
        assert_eq!(
            (&bare["alreadyOpen"], &bare["runtimeId"]),
            (&json!(true), &json!("lone"))
        );
        assert_eq!(
            automation::studio_target_for_root(&root),
            Some(published(10, 123)),
            "`ro` with nothing given records the Studio it adopted, as before"
        );

        let other_root = reopen_project("place-less-other", None);
        let _other = connect(&bridge, 0, edit_info("other", 321));
        let (_, answer) = ro(daemon, &other_root, (None, false), Some("10:123"));
        assert_eq!(answer["note"], note);
        assert!(
            push(daemon, &other_root, None)
                .is_err_and(|error| error.starts_with("More than one Studio runtime matches")),
        );

        let alias = experience_project(
            "place-less-alias",
            json!({ "gameId": 10, "places": { "main": { "root": "main" } } }),
        );
        let (_, answer) = ro(daemon, &alias, (None, false), Some("10:123"));
        assert_eq!(answer["note"], note);
        for folder in [root, other_root, alias.parent().unwrap().to_path_buf()] {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_launch_is_found_by_its_target_whichever_project_started_it() {
        use crate::studio::bridge::routing_tests::fixture;
        record_launches();
        let state = automation::State::default();
        let bridge = fixture();
        let daemon = (&state, &bridge);
        let owner = reopen_project("launch-owner", Some("published:10:5"));
        let sharer = reopen_project("launch-sharer", Some("published:10:5"));
        let stranger = reopen_project("launch-stranger", None);
        let (owner_context, first) = ro(daemon, &owner, (None, false), None);
        assert_eq!(
            (&first["pid"], &first["alreadyOpening"]),
            (&json!(std::process::id()), &Value::Null)
        );
        for (root, pin, target) in [
            (&sharer, (None, false), Some("10:5")),
            (&stranger, (None, false), Some("10:5")),
            (&stranger, (Some("10:5"), true), None),
        ] {
            let (_, answer) = ro(daemon, root, pin, target);
            assert_eq!(
                answer["alreadyOpening"], true,
                "{root:?} {pin:?} {target:?}"
            );
        }
        let (stranger_context, _) = ro(daemon, &stranger, (None, false), Some("10:6"));
        assert_eq!(
            LAUNCHED.with_borrow(Clone::clone),
            [published(10, 5), published(10, 6)]
        );
        assert!(state.studio_launch_in_progress(&owner_context));
        assert!(!state.studio_launch_in_progress(&stranger_context));
        for folder in [owner, sharer, stranger] {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_projects_own_place_given_by_id_is_remembered_and_takes_its_launch_slot() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        record_launches();
        let state = automation::State::default();
        let bridge = fixture();
        let daemon = (&state, &bridge);
        let synced = reopen_project("own-given-synced", Some("published:10:5"));
        let manifest = experience_project(
            "own-given-manifest",
            json!({ "gameId": 10, "places": { "main": { "root": "main", "placeId": 6 } } }),
        );
        for (root, place) in [(&synced, 5), (&manifest, 6)] {
            let (context, answer) = ro(daemon, root, (None, false), Some(&format!("10:{place}")));
            assert_eq!(
                (&answer["pid"], &answer["note"]),
                (&json!(std::process::id()), &Value::Null)
            );
            assert_eq!(
                automation::studio_target_for_root(root),
                Some(published(10, place))
            );
            assert!(state.studio_launch_in_progress(&context), "{root:?}");
        }

        let placeless_universe = experience_project(
            "own-given-typed",
            json!({ "places": { "main": { "root": "main", "placeId": 7 } } }),
        );
        let (context, typed) = ro(daemon, &placeless_universe, (None, false), Some("1:7"));
        assert_eq!(typed["pid"], json!(std::process::id()));
        assert!(state.studio_launch_in_progress(&context));
        assert_eq!(
            automation::studio_target_for_root(&placeless_universe),
            None,
            "a typed universe no Studio confirmed is not stored"
        );
        let mut missing = |id: i64| anyhow::bail!("Roblox returned no universe for place {id}");
        assert_eq!(
            open_studio_with(
                &context,
                &json!({ "place": "7", "check": true }),
                &state,
                &bridge,
                &mut missing,
            )
            .unwrap_err()
            .to_string(),
            "Renium does not know the universe of place 7 (Roblox returned no universe for place 7); pass UNIVERSE_ID:7."
        );
        let _seven = connect(&bridge, 0, edit_info("seven", 7));
        let (_, confirmed) = ro(daemon, &placeless_universe, (None, false), Some("7"));
        assert_eq!(confirmed["runtimeId"], "seven");
        assert_eq!(
            automation::studio_target_for_root(&placeless_universe),
            Some(published(10, 7)),
            "the ids the connected Studio reports are stored"
        );
        assert_eq!(
            LAUNCHED.with_borrow(Clone::clone),
            [published(10, 5), published(10, 6), published(1, 7)]
        );
        std::fs::remove_dir_all(synced).unwrap();
        for main in [manifest, placeless_universe] {
            std::fs::remove_dir_all(main.parent().unwrap()).unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn ro_looks_up_unknown_universe_and_remembers_it_for_later_calls() {
        use crate::studio::bridge::routing_tests::fixture;
        record_launches();
        let state = automation::State::default();
        let bridge = fixture();
        let root = experience_project(
            "ro-lookup-own",
            json!({ "places": { "main": { "root": "main", "placeId": 1818 } } }),
        );
        let context = automation::BoundContext {
            id: 0,
            initialized: true,
            project: root.join("renium.project.jsonc").display().to_string(),
            root: root.display().to_string(),
            experience: root.parent().unwrap().display().to_string(),
            source: root.join("src").display().to_string(),
            resource_lease: None,
            place_id: Some(1818),
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };

        let calls = std::cell::Cell::new(0usize);
        let mut lookup = |place_id: i64| -> Result<i64> {
            calls.set(calls.get() + 1);
            match place_id {
                1818 => Ok(13058),
                2020 => Ok(4040),
                999999 => anyhow::bail!("Roblox returned HTTP 404: not found"),
                other => anyhow::bail!("unexpected place {other}"),
            }
        };

        let first = open_studio_with(
            &context,
            &json!({ "place": "1818" }),
            &state,
            &bridge,
            &mut lookup,
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(first["pid"], json!(std::process::id()));
        assert_eq!(
            automation::studio_target_for_root(&root),
            Some(published(13058, 1818)),
            "a universe resolved from Roblox for the project's own place is persisted"
        );

        let second = open_studio_with(
            &context,
            &json!({ "place": "1818", "check": true }),
            &state,
            &bridge,
            &mut lookup,
        )
        .unwrap();
        assert_eq!(calls.get(), 1, "second call asks Roblox nothing");
        assert_eq!(
            second["target"],
            json!({ "gameId": 13058, "placeId": 1818 })
        );

        let fresh_state = automation::State::default();
        let third = open_studio_with(
            &context,
            &json!({ "pin": "1818", "check": true }),
            &fresh_state,
            &bridge,
            &mut lookup,
        )
        .unwrap();
        assert_eq!(
            calls.get(),
            1,
            "persisted studio-target answers even after restart"
        );
        assert_eq!(third["target"], json!({ "gameId": 13058, "placeId": 1818 }));

        let other = open_studio_with(
            &context,
            &json!({ "place": "2020", "check": true }),
            &state,
            &bridge,
            &mut lookup,
        )
        .unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(other["target"], json!({ "gameId": 4040, "placeId": 2020 }));
        let other_again = open_studio_with(
            &context,
            &json!({ "place": "2020", "check": true }),
            &state,
            &bridge,
            &mut lookup,
        )
        .unwrap();
        assert_eq!(
            calls.get(),
            2,
            "daemon caches resolved non-own place universes too"
        );
        assert_eq!(
            other_again["target"],
            json!({ "gameId": 4040, "placeId": 2020 })
        );

        let failed = open_studio_with(
            &context,
            &json!({ "place": "999999", "check": true }),
            &state,
            &bridge,
            &mut lookup,
        )
        .unwrap_err();
        assert_eq!(
            failed.to_string(),
            "Renium does not know the universe of place 999999 (Roblox returned HTTP 404: not found); pass UNIVERSE_ID:999999."
        );
        assert_eq!(calls.get(), 3);
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_file_pin_inside_the_project_is_its_own() {
        use crate::studio::bridge::routing_tests::fixture;
        record_launches();
        let state = automation::State::default();
        let bridge = fixture();
        let daemon = (&state, &bridge);
        let root = reopen_project("file-pin", None);
        let inside = root.join("places").join("x.rbxl");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, []).unwrap();
        let elsewhere = crate::tests::support::temp_dir("file-pin-elsewhere");
        let outside = elsewhere.join("y.rbxl");
        std::fs::write(&outside, []).unwrap();
        let canonical = |file: &Path| std::fs::canonicalize(file).unwrap();
        let remembered = || {
            automation::studio_target_for_root(&root)
                .and_then(|target| target.file)
                .map(|file| canonical(&file))
        };
        let (context, opened) = ro(
            daemon,
            &root,
            (Some(&inside.display().to_string()), false),
            None,
        );
        assert_eq!(opened["pid"], json!(std::process::id()));
        assert_eq!(remembered(), Some(canonical(&inside)));
        assert!(state.studio_launch_in_progress(&context));
        state.clear_studio_launch(&context);
        let (context, opened) = ro(
            daemon,
            &root,
            (Some(&outside.display().to_string()), false),
            None,
        );
        assert_eq!(opened["pid"], json!(std::process::id()));
        assert_eq!(
            remembered(),
            Some(canonical(&inside)),
            "a file elsewhere is not the project's"
        );
        assert!(!state.studio_launch_in_progress(&context));
        assert_eq!(LAUNCHED.with_borrow(Vec::len), 2);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(elsewhere).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_pin_binds_the_project_alone_so_other_open_studios_leave_it_unambiguous() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        let root = reopen_project("pin-alone", None);
        let state = automation::State::default();
        let bridge = fixture();
        let _other = connect(&bridge, 0, edit_info("other", 321));
        let _cloud = connect(&bridge, 0, edit_info("cloud", 123));
        let (context, answer) = ro((&state, &bridge), &root, (Some("10:123"), false), None);
        assert_eq!(context.runtime_id, None);
        assert_eq!(
            (&answer["alreadyOpen"], &answer["runtimeId"]),
            (&json!(true), &json!("cloud"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_starting_studio_is_reused_only_while_it_still_starts_on_that_place() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        record_launches();
        let root = reopen_project("starting-studio", Some("published:10:5"));
        let state = automation::State::default();
        let bridge = fixture();
        let _elsewhere = connect(&bridge, 0, edit_info("elsewhere", 777));
        workflows::TEST_EDIT_WINDOWS.set(Some(|| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let window = |pid: u32, place: i64, age: u64| {
                let line = format!("RobloxStudioBeta.exe --placeId {place} --universeId 10");
                (pid, line, Some(now - age))
            };
            vec![
                window(std::process::id(), 123, 5),
                window(4242, 124, 5),
                window(4243, 125, 500),
            ]
        }));
        let answers = [123, 124, 125].map(|place| {
            let target = format!("10:{place}");
            let (_, answer) = ro((&state, &bridge), &root, (None, false), Some(&target));
            (answer["alreadyOpen"].clone(), answer["pid"].clone())
        });
        workflows::TEST_EDIT_WINDOWS.set(None);
        assert_eq!(
            answers,
            [
                (Value::Null, json!(std::process::id())),
                (json!(true), json!(4242)),
                (Value::Null, json!(std::process::id())),
            ]
        );
        assert_eq!(
            LAUNCHED.with_borrow(Clone::clone),
            [published(10, 123), published(10, 125)],
            "a window connected with another place, or started long ago, is launched beside"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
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
                .map(|bound| state.context(bound["id"].as_u64().unwrap()).unwrap())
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

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_check_through_the_daemon_neither_waits_nor_writes() {
        use crate::automation::authorization::signed_fixture_request;
        use crate::studio::bridge::routing_tests::fixture;
        let root = reopen_project("check-unsettled", Some("published:10:5"));
        let state = automation::State::default();
        let bridge = Arc::new(fixture());
        let check = json!({ "check": true });
        let context = bind_as_command(&state, &bridge, &root, op::STUDIO_OPEN, &check);
        assert!(
            !root.join("RENIUM.md").exists(),
            "a check's bind writes no project instructions"
        );
        let key = crate::system::files::exact_path_key(Path::new(&context.source));
        let journal = root.join(".renium/import-settlement").join(format!(
            "{:016x}",
            crate::system::files::fnv1a(key.as_bytes())
        ));
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(journal.join("pending.rmp"), b"unfinished").unwrap();
        assert!(automation::reconcile::import_settle::pending(&context));
        let held = crate::system::project_access::try_acquire(&root)
            .unwrap()
            .unwrap();
        let gate = bridge.acquire_request_gate();
        let request = signed_fixture_request(
            &state,
            json!({ "v": 1, "id": 1, "op": op::STUDIO_OPEN, "cx": context.id, "p": check }),
        );
        let (state, bridge, request) = (&state, &bridge, &request);
        let answer = std::thread::scope(|scope| {
            let (sender, receiver) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let response =
                    automation_parse_response_with_lease(request, state, bridge, 1.0, None);
                let _ = sender.send(response.r.ok_or(response.e.map(|error| error.m)));
            });
            let answer = receiver.recv_timeout(Duration::from_secs(10));
            drop((held, gate));
            answer
        });
        assert_eq!(
            answer
                .expect("the check waited behind the request gate or the import")
                .unwrap()["reason"],
            "live sync"
        );
        bind_as_command(state, bridge, &root, op::STUDIO_OPEN, &json!({}));
        assert!(
            root.join("RENIUM.md").exists(),
            "an open's bind does write them"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolved_instance_paths_come_inline_or_as_arrays() {
        let inline = json!({ "path": "Workspace.Props[2].Sign", "c": "Part" });
        assert_eq!(
            resolved_instance_path(&inline).unwrap(),
            (
                vec![
                    "Workspace".to_string(),
                    "Props".to_string(),
                    "Sign".to_string()
                ],
                vec![1, 2, 1]
            )
        );
        let arrays = json!({ "path": ["Workspace", "A.B"], "ords": [1, 3] });
        assert_eq!(
            resolved_instance_path(&arrays).unwrap(),
            (vec!["Workspace".to_string(), "A.B".to_string()], vec![1, 3])
        );
        assert!(resolved_instance_path(&json!({ "c": "Part" })).is_err());
    }

    #[test]
    fn busy_connections_and_ended_runtimes_have_distinct_actionable_errors() {
        let busy = automation_failure(anyhow::anyhow!(
            "Bridge call failed for getStudioState: all compatible bridge channels are busy"
        ));
        assert_eq!(busy.0.c, "busy");
        assert_eq!(busy.0.rt, 1);
        let ended = automation_failure(anyhow::anyhow!(
            "The pinned Studio runtime ended: edit was retired; its outstanding response is no longer valid"
        ));
        assert_eq!(ended.0.c, "no_studio");
        assert_eq!(ended.0.rt, 0);
        for operation in [op::LUAU, op::PUSH, op::PLAY_START, op::PACKAGE_PUBLISH] {
            assert!(!automation_retry_is_safe(operation, &json!({}), &ended));
            assert!(!automation_retry_is_safe(operation, &json!({}), &busy));
        }
    }

    #[test]
    fn sync_review_notice_marks_successful_commands_while_a_review_waits() {
        let waiting = json!({ "running": true, "resolutionRequired": true });
        let ok = json!({ "ok": true, "results": [1] });
        assert!(sync_review_pending(op::LUAU, &waiting, &ok));
        assert!(sync_review_pending(
            op::PUSH,
            &waiting,
            &json!({ "pushed": 3 })
        ));
        assert!(!sync_review_pending(
            op::LUAU,
            &json!({ "running": true }),
            &ok
        ));
        assert!(!sync_review_pending(
            op::LUAU,
            &json!({ "running": false }),
            &ok
        ));
        assert!(!sync_review_pending(op::LIVE_STATUS, &waiting, &ok));
        assert!(!sync_review_pending(op::STUDIO_STATUS, &waiting, &ok));
        assert!(!sync_review_pending(
            op::LUAU,
            &waiting,
            &json!({ "ok": false })
        ));
        assert!(!sync_review_pending(op::LUAU, &waiting, &json!([1])));
    }

    #[test]
    fn edits_made_in_studio_say_where_they_persist() {
        let edit = json!({ "ok": true, "context": "edit", "results": [1] });
        assert!(studio_edit_persists(op::LUAU, false, &edit));
        let server = json!({ "ok": true, "context": "server", "results": [1] });
        assert!(!studio_edit_persists(op::LUAU, false, &server));
        let failed = json!({ "ok": false, "context": "edit", "error": "x" });
        assert!(!studio_edit_persists(op::LUAU, false, &failed));
        assert!(studio_edit_persists(
            op::PUSH,
            false,
            &json!({ "ok": true, "instances": 2 })
        ));
        for key in [
            "verifyOnly",
            "unchanged",
            "skippedByReview",
            "heldForReview",
        ] {
            assert!(!studio_edit_persists(
                op::PUSH,
                false,
                &json!({ "ok": true, key: true })
            ));
        }
        assert!(studio_edit_persists(
            op::SET_PROPERTY,
            true,
            &json!({ "ok": true })
        ));
        assert!(!studio_edit_persists(
            op::REMOVE,
            true,
            &json!({ "ok": true, "skippedByReview": true })
        ));
        assert!(studio_edit_persists(
            op::ASSET_INSERT,
            false,
            &json!({ "ok": true, "instances": 1 })
        ));
        assert!(!studio_edit_persists(
            op::SET_PROPERTY,
            false,
            &json!({ "ok": true })
        ));
        assert!(!studio_edit_persists(
            op::FIND,
            false,
            &json!({ "ok": true })
        ));

        let mut result = edit.clone();
        attach_persistence(&mut result, Some(true));
        assert_eq!(result["persistence"], json!("teamCreate"));
        attach_persistence(&mut result, Some(false));
        assert_eq!(result["persistence"], json!("unsaved"));
        let mut unknown = edit;
        attach_persistence(&mut unknown, None);
        assert!(unknown.get("persistence").is_none());
    }

    #[test]
    fn status_summarizes_live_sync_only_while_it_runs() {
        assert!(live_sync_summary(&json!({ "running": false })).is_none());
        let summary = live_sync_summary(&json!({
            "running": true,
            "pendingPaths": ["src/A.luau", "src/B.luau"],
            "syncing": false,
            "paused": false,
            "lastError": "Studio live sync failed: x",
            "lastErrorAt": 1,
        }))
        .unwrap();
        assert_eq!(summary["pending"], 2);
        assert_eq!(summary["see"], "rbx lst --details");
        assert_eq!(summary["lastError"], "Studio live sync failed: x");
        assert!(summary.get("syncing").is_none());
    }

    #[test]
    fn play_target_requests_are_gated_by_the_runtime_they_address() {
        assert_eq!(
            play_target_selector(op::LUAU, &json!({"player": "2"})),
            Some((BridgeTarget::Client, Some("2".to_string())))
        );
        assert_eq!(
            play_target_selector(op::INPUT, &json!({"player": 1})),
            Some((BridgeTarget::Client, Some("1".to_string())))
        );
        assert_eq!(
            play_target_selector(op::CONSOLE, &json!({"server": true})),
            Some((BridgeTarget::Server, None))
        );
        assert_eq!(
            play_target_selector(op::LUAU, &json!({"code": "return 1"})),
            Some((BridgeTarget::Main, None))
        );
        assert_eq!(
            play_target_selector(op::SHOT, &json!({"studio": true})),
            None
        );
        assert_eq!(play_target_selector(op::LUAU, &json!({"edit": true})), None);
        assert_eq!(
            play_target_selector(op::PUSH, &json!({"player": "1"})),
            None
        );
        assert_eq!(play_target_selector(op::PLAY_START, &json!({})), None);
    }

    #[test]
    fn unresolved_play_selectors_queue_on_their_edit_windows_selector_gate() {
        assert_eq!(
            play_selector_gate(BridgeTarget::Server, None, "edit-a").as_deref(),
            Some("edit-a/server")
        );
        assert_eq!(
            play_selector_gate(BridgeTarget::Client, Some(" Player2 "), "edit-a").as_deref(),
            Some("edit-a/client/player2")
        );
        assert_eq!(
            play_selector_gate(BridgeTarget::Client, None, "unbound").as_deref(),
            Some("unbound/client")
        );
        assert_eq!(play_selector_gate(BridgeTarget::Main, None, "edit-a"), None);
        assert_eq!(play_selector_gate(BridgeTarget::Edit, None, "edit-a"), None);
    }

    #[test]
    fn a_context_without_a_runtime_never_queues_on_another_studios_play_runtime() {
        use crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, play_info};
        let bridge = fixture();
        let _edit_b = connect(&bridge, 0, edit_info("edit-b", 30));
        let _client_b = connect(
            &bridge,
            0,
            play_info(
                "client-b1",
                "edit-b",
                BRIDGE_ROLE_PLAY_CLIENT,
                "Player1",
                30,
            ),
        );
        let gate = |target, player| {
            play_gate_for_owner(&bridge, target, player, None, Instant::now(), None)
                .map_err(|failure| failure.0.m)
                .unwrap()
        };
        assert_eq!(
            gate(BridgeTarget::Client, None),
            Some(PlayGate::Selector {
                gate: "unbound/client".into(),
                owner: None,
            })
        );
        assert_eq!(
            gate(BridgeTarget::Client, Some("1")),
            Some(PlayGate::Selector {
                gate: "unbound/client/1".into(),
                owner: None,
            })
        );
        assert_eq!(gate(BridgeTarget::Main, None), None);
    }

    #[test]
    fn a_bare_client_request_takes_the_gate_of_the_client_it_runs_on() {
        use crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, focus, play_info};
        let bridge = fixture();
        let _edit_a = connect(&bridge, 0, edit_info("edit-a", 20));
        let _one = connect(
            &bridge,
            0,
            play_info(
                "client-a1",
                "edit-a",
                BRIDGE_ROLE_PLAY_CLIENT,
                "Player1",
                20,
            ),
        );
        let _two = connect(
            &bridge,
            0,
            play_info(
                "client-a2",
                "edit-a",
                BRIDGE_ROLE_PLAY_CLIENT,
                "Player2",
                20,
            ),
        );
        focus(&bridge, "client-a2");
        let runtime_of = |player: Option<&str>| match play_gate_for_owner(
            &bridge,
            BridgeTarget::Client,
            player,
            Some("edit-a"),
            Instant::now(),
            None,
        )
        .map_err(|failure| failure.0.m)
        .unwrap()
        {
            Some(PlayGate::Runtime { runtime_id, .. }) => runtime_id,
            other => panic!("{other:?}"),
        };
        assert_eq!(runtime_of(None), "client-a2");
        assert_eq!(runtime_of(Some("2")), "client-a2");
        assert_eq!(runtime_of(Some("1")), "client-a1");
    }

    const GATE_TEST_WAIT: Duration = Duration::from_secs(10);
    const PLAY_START_ENDED: &str = "play start ended";

    type Answer = std::sync::mpsc::Receiver<std::result::Result<Value, String>>;

    /// Runs the calling test alone in a child process: its requests select
    /// their contexts for the whole process, which every other test shares.
    fn runs_in_its_own_process(test: &str) -> bool {
        const MARK: &str = "RENIUM_TEST_PLAY_START_GATES";
        if std::env::var_os(MARK).is_some() {
            return true;
        }
        let status = crate::system::tools::hidden_command(std::env::current_exe().unwrap())
            .args(["--exact", &format!("automation::runtime::tests::{test}")])
            .env(MARK, "1")
            .status()
            .unwrap();
        assert!(status.success());
        false
    }

    /// A fixture Studio window: it answers every plugin call, reports a test
    /// as begun once it was asked to start one, and records each call as
    /// (window, method, the window the request named).
    fn fixture_window(
        peer: std::net::TcpStream,
        window: &'static str,
        calls: Arc<Mutex<Vec<(String, String, String)>>>,
        start_requested: std::sync::mpsc::Sender<()>,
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
                    let _ = start_requested.send(());
                }
                let result = json!({
                    "ok": true,
                    "accepted": true,
                    "decision": params["decision"],
                    "window": window,
                    "running": false,
                    "starting": false,
                    "readyForStart": true,
                    "executing": !nonce.is_null(),
                    "engineStarted": !nonce.is_null(),
                    "launchNonce": nonce,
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
        start_requested: Mutex<std::sync::mpsc::Receiver<()>>,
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
            let (start_request, start_requested) = std::sync::mpsc::channel();
            let mut contexts = Vec::new();
            for (window, place) in [("gate-a", 21), ("gate-b", 22)] {
                fixture_window(
                    connect(&bridge, 0, edit_info(window, place)),
                    window,
                    Arc::clone(&calls),
                    start_request.clone(),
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
                start_requested: Mutex::new(start_requested),
                next_request: std::sync::atomic::AtomicU64::new(100),
            })
        }

        /// Begins a play start of `gate-a` and returns once the window was
        /// asked to start the test: the start then waits, poll after poll,
        /// for the test server to connect.
        fn begin_play_start(self: &Arc<Self>) -> Answer {
            let (done, ended) = std::sync::mpsc::channel();
            let studios = Arc::clone(self);
            std::thread::spawn(move || {
                let _ = done.send(studios.play_start());
            });
            self.start_requested
                .lock_recover()
                .recv_timeout(GATE_TEST_WAIT)
                .expect("gate-a was not asked to start a test");
            ended
        }

        /// One start attempt of `gate-a` behind the gates, the selection and
        /// the wait of a play-start request.
        fn play_start(&self) -> std::result::Result<Value, String> {
            let request: automation::Request = serde_json::from_value(json!({
                "v": 1, "id": 90, "op": op::PLAY_START, "cx": self.a, "p": {}
            }))
            .unwrap();
            let _gates = edit_request_guard(&request, &self.state, &self.bridge, 0.1, None)
                .map_err(|failure| failure.0.m)?;
            let context = resolve_connected_context(&self.state, &self.bridge, self.a, 0.1)
                .map_err(|failure| failure.0.m)?;
            let selection = select_bridge_context_for_request(&context, &self.bridge, false);
            let wait = PlayStartWait::new(&context, &self.bridge, false, selection);
            let launch = crate::studio::automation::TestLaunch {
                nonce: "gate-launch".into(),
                edit_runtime_id: "gate-a".into(),
            };
            let result = crate::studio::automation::start_fixture_launch(
                &self.bridge,
                &launch,
                &|duration| wait.sleep(duration),
            );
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
                    "after its waits the play start had selected {selected:?} and pinned {pinned:?}"
                ));
            }
            result.map_err(|error| format!("{error:#}"))
        }

        /// Connects the test server of `gate-a`'s launch, which is what the
        /// play start waits for.
        fn connect_test_server(&self) {
            use crate::studio::bridge::BRIDGE_ROLE_PLAY_SERVER;
            use crate::studio::bridge::routing_tests::{connect, play_info};
            let mut info = play_info("gate-a-server", "gate-a", BRIDGE_ROLE_PLAY_SERVER, "", 21);
            info.launch_nonce = "gate-launch".into();
            fixture_window(
                connect(&self.bridge, 0, info),
                "gate-a-server",
                Arc::clone(&self.calls),
                std::sync::mpsc::channel().0,
            );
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
                Ok(response.r.unwrap_or_default())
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
    fn another_studios_edit_request_runs_while_a_play_start_waits() {
        if !runs_in_its_own_process("another_studios_edit_request_runs_while_a_play_start_waits") {
            return;
        }
        let studios = TwoStudios::open();
        let play = studios.begin_play_start();
        let answer = studios
            .send_edit_request(studios.b, "gate-b")
            .recv_timeout(GATE_TEST_WAIT)
            .expect("gate-b's request waited for gate-a's play start")
            .unwrap();
        assert_eq!(answer["window"], "gate-b");
        let deadline = Instant::now() + GATE_TEST_WAIT;
        while studios
            .bridge
            .try_acquire_edit_gate(Some("gate-b"), "live-sync")
            .is_none()
        {
            assert!(
                Instant::now() < deadline,
                "gate-b's Live Sync never got its Edit gate during gate-a's play start"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !studios.play_start_ended(),
            "the play start ended before its test server connected"
        );
        studios.connect_test_server();
        let started = play
            .recv_timeout(GATE_TEST_WAIT)
            .expect("the play start did not end")
            .unwrap();
        assert_eq!(started["editRuntimeId"], "gate-a");
        studios.assert_calls_stayed_in_their_studios();
        let _ = std::fs::remove_dir_all(&studios.root);
    }

    #[test]
    fn an_edit_request_of_the_same_studio_waits_for_its_play_start_to_end() {
        if !runs_in_its_own_process(
            "an_edit_request_of_the_same_studio_waits_for_its_play_start_to_end",
        ) {
            return;
        }
        let studios = TwoStudios::open();
        let play = studios.begin_play_start();
        let queued = studios.send_edit_request(studios.a, "gate-a");
        assert!(
            queued.recv_timeout(Duration::from_millis(600)).is_err(),
            "gate-a's request ran during gate-a's play start"
        );
        assert!(
            studios
                .bridge
                .try_acquire_edit_gate(Some("gate-a"), "live-sync")
                .is_none(),
            "gate-a's Live Sync got its Edit gate during gate-a's play start"
        );
        studios.connect_test_server();
        play.recv_timeout(GATE_TEST_WAIT)
            .expect("the play start did not end")
            .unwrap();
        let answer = queued
            .recv_timeout(GATE_TEST_WAIT)
            .expect("gate-a's request stayed queued after the play start ended")
            .unwrap();
        assert_eq!(answer["window"], "gate-a");
        let calls = studios.calls.lock_recover().clone();
        let position = |wanted: &str| {
            calls
                .iter()
                .position(|(_, method, _)| method == wanted)
                .unwrap_or_else(|| panic!("no {wanted} in {calls:?}"))
        };
        assert!(
            position(PLAY_START_ENDED) < position("multiEdit"),
            "{calls:?}"
        );
        studios.assert_calls_stayed_in_their_studios();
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
        let play = studios.begin_play_start();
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
            std::thread::spawn(move || {
                while !studios.play_start_ended() {
                    let taken = studios
                        .bridge
                        .try_acquire_edit_gate(Some("gate-a"), "live-sync");
                    assert!(
                        taken.is_none() || studios.play_start_ended(),
                        "gate-a's Live Sync got its Edit gate during gate-a's play start"
                    );
                    drop(taken);
                    drop(
                        studios
                            .bridge
                            .try_acquire_edit_gate(Some("gate-b"), "live-sync"),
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

    #[cfg(any(windows, target_os = "macos"))]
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
        let gate = studios.bridge.acquire_edit_gate(Some("gate-a"), "push");
        let (done, answer) = std::sync::mpsc::channel();
        let worker = Arc::clone(&studios);
        let task = std::thread::spawn(move || {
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

    #[cfg(any(windows, target_os = "macos"))]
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

    #[cfg(any(windows, target_os = "macos"))]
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
        let gate = studios.bridge.acquire_edit_gate(Some("gate-a"), "push");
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

    #[cfg(any(windows, target_os = "macos"))]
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
            op::CLONE,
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

        let push = operation_failure(
            op::PUSH,
            anyhow::anyhow!(
                "Studio rolled the transaction back before its commit response was received: Studio changed ReplicatedStorage while the filesystem transaction was staged; retry the sync"
            ),
        );
        assert_eq!(push.0.c, "conflict");
        assert_eq!(push.0.rt, 0);
        assert!(!automation_retry_is_safe(op::PUSH, &json!({}), &push));
    }

    #[test]
    fn recent_studio_launch_extends_only_its_connection_wait() {
        let state = automation::State::default();
        let context = state.insert_context(automation::BoundContext {
            id: 0,
            initialized: true,
            project: "project".to_string(),
            root: "root".to_string(),
            experience: String::new(),
            source: "source".to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: "fingerprint".to_string(),
        });
        assert_eq!(connected_runtime_wait_seconds(&state, context.id, 8.0), 8.0);

        state.remember_studio_launch(
            &context,
            automation::StudioReopenTarget {
                file: Some(PathBuf::from("place.rbxl")),
                game_id: None,
                place_id: None,
            },
            json!({ "pid": std::process::id() }),
        );
        assert_eq!(
            connected_runtime_wait_seconds(&state, context.id, 8.0),
            RECENT_STUDIO_LAUNCH_WAIT_SECONDS
        );
        assert!(should_extend_wait_for_starting(
            &json!({ "starting": [{ "pid": 1234, "elapsedSeconds": 12 }] }),
            8.0,
            false
        ));
        assert!(!should_extend_wait_for_starting(
            &json!({ "starting": [{ "pid": 1234, "elapsedSeconds": 12 }] }),
            8.0,
            true
        ));
        assert!(!should_extend_wait_for_starting(
            &json!({ "starting": [] }),
            8.0,
            false
        ));
        assert!(!should_extend_wait_for_starting(
            &json!({ "starting": [{ "pid": 1234, "elapsedSeconds": 12 }] }),
            30.0,
            false
        ));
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
    fn compact_push_reports_the_measured_import_write_count_including_zero() {
        let parameters =
            json!({"supplementalImportWrites": 123,"supplementalImportOfflineWrites": 123});
        for count in [None, Some(0), Some(2)] {
            let mut summary = json!({"instanceCreated": 8, "sourceVerified": 1});
            if let Some(count) = count {
                summary["supplementalImportWrites"] = json!(count);
            }
            let reply = compact_push_summary(summary.as_object().unwrap(), &parameters, false);
            assert_eq!(
                reply
                    .get("supplementalImportWrites")
                    .and_then(Value::as_u64),
                count
            );
            assert_eq!(reply["verified"], true);
            assert!(!reply.contains_key("supplementalImportOfflineWrites"));
        }
        let offline = json!({"instanceCreated": 8, "sourceVerified": 1, "supplementalImportWrites":0,"supplementalImportOfflineWrites":40});
        let reply = compact_push_summary(offline.as_object().unwrap(), &parameters, false);
        assert_eq!(reply["supplementalImportWrites"], 0);
        assert_eq!(reply["supplementalImportOfflineWrites"], 40);
        assert!(!reply.contains_key("confirmedImportOptions"));
        let confirmed = compact_push_summary(
            offline.as_object().unwrap(),
            &json!({"confirmImportOptions":true}),
            false,
        );
        assert_eq!(confirmed["confirmedImportOptions"], true);
    }

    #[test]
    fn reader_diagnostics_cannot_change_the_slow_import_error_code() {
        for reason in ["unsupported", "timeout", "unknown operation", "internal"] {
            let error = anyhow::Error::new(crate::editor::sync::SlowImportRequired {
                message: reason.into(),
                live_scope: None,
            })
            .context("push preflight");
            let failure = classify_failure(&error).0;
            assert_eq!(failure.c, "slow_import_required");
            assert_eq!(failure.d.unwrap()["code"], failure.c);
            assert!(failure.m.contains(reason));
        }
    }

    #[test]
    fn omits_echoed_push_arguments_but_keeps_verification() {
        let parameters = json!({
            "changedPaths": ["src/ReplicatedStorage/Test.luau"],
            "targetSettingsIds": ["test-id"]
        });
        let compact = |summary: Value, read_back: bool| {
            Value::Object(compact_push_summary(
                summary.as_object().unwrap(),
                &parameters,
                read_back,
            ))
        };
        assert_eq!(
            compact(
                json!({
                    "ok": true,
                    "changedPaths": ["src/ReplicatedStorage/Test.luau"],
                    "targetSettingsIds": ["test-id"],
                    "instanceQueued": 0, "sourceQueued": 0, "propertyQueued": 0, "noops": 0
                }),
                false
            ),
            json!({ "ok": true, "unchanged": true })
        );
        assert_eq!(
            compact(json!({ "ok": true }), true),
            json!({ "ok": true, "unchanged": true })
        );
        assert_eq!(
            compact(json!({ "ok": true, "unchanged": true }), true),
            json!({ "ok": true, "unchanged": true })
        );

        assert_eq!(
            compact(
                json!({
                    "ok": true, "sourceQueued": 1, "sourceUpdated": 1.0,
                    "sourceVerified": 1, "sourceVerifyFailed": 0
                }),
                false
            ),
            json!({
                "ok": true, "sourceVerified": 1, "scripts": {"updated": 1}, "verified": true
            })
        );
        assert_eq!(
            compact(
                json!({"ok": true, "sourceQueued": 1, "sourceUpdated": 1}),
                false
            ),
            json!({ "ok": true, "scripts": {"updated": 1}, "verified": false })
        );
        let sent =
            json!({"ok": true, "instanceQueued": 3, "propertyQueued": 1, "propertyUpdated": 0});
        assert_eq!(
            compact(sent.clone(), true),
            json!({ "ok": true, "unchanged": true }),
            "a push whose read-back agrees and that changed nothing found it all in Studio"
        );
        assert_eq!(
            compact(sent, false),
            json!({ "ok": true, "verified": false }),
            "a push that applied nothing and was not read back is not verified"
        );
        assert_eq!(
            compact(
                json!({"ok": true, "instanceQueued": 1, "propertyQueued": 2, "noops": 2}),
                false
            ),
            json!({ "ok": true, "unchanged": true }),
            "values Studio counted as held already are no change"
        );
        assert_eq!(
            compact(
                json!({
                    "ok": false, "verifyOnly": true, "pushed": false,
                    "sourceVerified": 2, "sourceVerifyFailed": 1,
                    "sourceVerifyErrors": ["A differs"]
                }),
                false
            ),
            json!({
                "ok": false, "verifyOnly": true, "sourceVerified": 2,
                "sourceVerifyFailed": 1, "sourceVerifyErrors": ["A differs"]
            })
        );
        assert_eq!(
            compact(
                json!({
                    "ok": true, "instanceQueued": 3, "instanceCreated": 2.0,
                    "instanceDeleted": 1, "instanceReplaced": 0, "sourceCreated": 1,
                    "propertyUpdated": 4, "attributeUpdated": 0, "historyId": "h1"
                }),
                true
            ),
            json!({
                "ok": true, "historyId": "h1",
                "instances": {"created": 2, "deleted": 1},
                "scripts": {"created": 1},
                "properties": 4,
                "verified": true
            })
        );
        assert_eq!(
            compact(
                json!({"ok": true, "skippedByReview": true, "instanceQueued": 1}),
                true
            ),
            json!({ "ok": true, "skippedByReview": true })
        );

        let package = json!({
            "ok": true,
            "packageModified": true,
            "autoDesyncedPackages": ["ReplicatedStorage.Package"]
        });
        let mut expected = package.clone();
        expected["verified"] = json!(false);
        assert_eq!(compact(package, false), expected);
    }

    #[test]
    fn live_sync_summary_says_when_verify_mode_holds_pushes() {
        let verify = live_sync_summary(&json!({
            "running": true, "mode": "verify", "pendingPaths": ["a"]
        }))
        .unwrap();
        assert_eq!(verify["mode"], json!("verify"));
        assert_eq!(verify["pushesPaused"], json!(true));
        assert_eq!(verify["pending"], json!(1));
        let reconcile =
            live_sync_summary(&json!({ "running": true, "mode": "reconcile" })).unwrap();
        assert!(reconcile.get("pushesPaused").is_none());
        assert!(reconcile.get("mode").is_none());
    }

    #[test]
    fn request_supplies_the_initial_mode_when_the_plugin_reports_no_setting() {
        let plugin = json!({ "runtimeSettingChanges": {} });
        let request = json!({
            "initialSyncPriority": "verify",
            "initialConflictPreference": "studio"
        });
        let configuration = pair_configuration(&plugin, request.as_object().unwrap()).unwrap();
        assert_eq!(configuration.mode, automation::reconcile::PairMode::Verify);
        assert_eq!(
            configuration.conflict_preference,
            automation::reconcile::ConflictPreference::Studio
        );

        let plugin = json!({ "runtimeSettingChanges": { "initialSyncPriority": "reconcile" } });
        let configuration = pair_configuration(&plugin, request.as_object().unwrap()).unwrap();
        assert_eq!(
            configuration.mode,
            automation::reconcile::PairMode::Reconcile
        );

        let request = json!({ "initialSyncPriority": "sideways" });
        assert!(pair_configuration(&json!({}), request.as_object().unwrap()).is_err());

        let request = json!({
            "initialSyncPriority": "verify",
            "resolveConflictPreference": "editor"
        });
        let configuration = pair_configuration(&json!({}), request.as_object().unwrap()).unwrap();
        assert_eq!(
            configuration.mode,
            automation::reconcile::PairMode::Reconcile
        );
    }

    #[test]
    fn decisions_by_id_reach_the_comparison_and_bad_ones_are_refused() {
        let request = json!({
            "initialSyncPriority": "verify",
            "resolveConflicts": ["0a1b2c3d=studio", "ffff0000=files"]
        });
        let configuration = pair_configuration(&json!({}), request.as_object().unwrap()).unwrap();
        assert_eq!(
            configuration.mode,
            automation::reconcile::PairMode::Reconcile
        );
        assert_eq!(
            configuration.decisions.into_iter().collect::<Vec<_>>(),
            vec![
                (
                    "0a1b2c3d".to_string(),
                    automation::reconcile::ConflictSide::Studio
                ),
                (
                    "ffff0000".to_string(),
                    automation::reconcile::ConflictSide::Editor
                ),
            ]
        );
        for refused in [
            json!(["0a1b2c3d"]),
            json!(["0A1B2C3D=studio"]),
            json!(["0a1b2c3d=both"]),
            json!(["0a1b2c3d=studio", "0a1b2c3d=editor"]),
            json!("0a1b2c3d=studio"),
        ] {
            let request = json!({ "resolveConflicts": refused });
            assert!(
                pair_configuration(&json!({}), request.as_object().unwrap()).is_err(),
                "{refused}"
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
    fn compact_live_status_summarizes_pending_state_and_daemon_errors() {
        assert_eq!(
            compact_live_status(json!({
                "ok": true,
                "role": "edit",
                "runtimeId": "runtime",
                "twoWaySyncEnabled": true,
                "changes": [{"large": "payload"}],
                "propertyChanges": [{}, {}],
                "editorActions": [],
                "daemon": {
                    "running": true,
                    "pendingPaths": ["a", "b"],
                    "autoDesyncedPackages": ["ReplicatedStorage.Package"],
                    "autoDesyncedAtPush": 3,
                    "error": "timed out"
                }
            })),
            json!({
                "ok": false,
                "error": "timed out",
                "role": "edit",
                "runtimeId": "runtime",
                "twoWaySyncEnabled": true,
                "changeCount": 1,
                "propertyChangeCount": 2,
                "pendingChanges": 3,
                "daemon": {
                    "running": true,
                    "pendingCount": 2,
                    "pendingPaths": ["a", "b"],
                    "autoDesyncedPackages": ["ReplicatedStorage.Package"],
                    "autoDesyncedAtPush": 3,
                    "error": "timed out"
                }
            })
        );
    }

    #[test]
    fn detailed_and_compact_live_status_agree_on_failures_and_wait_timeouts() {
        for daemon in [
            json!({"running":true,"error":"Export failed"}),
            json!({"running":true,"resolutionRequired":true,"error":"Size differs"}),
            json!({"running":true,"settled":false}),
        ] {
            let detailed =
                merge_live_status(json!({"ok":true,"changes":[]}), daemon.clone(), false);
            let compact = merge_live_status(json!({"ok":true,"changes":[]}), daemon, true);
            assert_eq!(detailed["ok"], false);
            assert_eq!(compact["ok"], detailed["ok"]);
            assert_eq!(compact["error"], detailed["error"]);
        }
        let healthy = merge_live_status(
            json!({"ok":true}),
            json!({"running":true,"settled":true}),
            false,
        );
        assert_eq!(healthy["ok"], true);
        assert!(healthy.get("error").is_none());
        for compact in [false, true] {
            let waiting = merge_live_status(
                json!({"ok":true}),
                json!({"running":true,"settled":false,"unsettled":"a sync pass is still running"}),
                compact,
            );
            assert_eq!(
                waiting["error"],
                "Live Sync did not settle before the wait ended: a sync pass is still running"
            );
        }
    }

    #[test]
    fn successful_stop_preserves_prior_conflict_without_reporting_stop_failure() {
        let result = compact_live_status(json!({
            "ok": true,
            "tracking": false,
            "daemon": {
                "running": false,
                "resolutionRequired": true,
                "pendingCount": 1,
                "previousError": "Source changed on both sides"
            }
        }));
        assert_eq!(result["ok"], true);
        assert_eq!(result["daemon"]["pendingCount"], 1);
        assert_eq!(result["daemon"]["resolutionRequired"], true);
        assert_eq!(
            result["daemon"]["previousError"],
            "Source changed on both sides"
        );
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
        for (window, place) in [("slow-a", 31), ("fast-b", 32)] {
            let peer = connect(&bridge, 0, edit_info(window, place));
            std::thread::spawn(move || {
                let mut peer =
                    WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None);
                while let Ok(message) = peer.read() {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    if window == "slow-a" && request["method"] == "multiEdit" {
                        std::thread::sleep(Duration::from_millis(2500));
                    }
                    let answer = json!({ "id": request["id"], "ok": true,
                        "result": { "ok": true, "window": window, "output": [], "messages": [] } });
                    if peer.send(Message::Text(answer.to_string().into())).is_err() {
                        break;
                    }
                }
            });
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
        std::thread::sleep(Duration::from_millis(400));
        for (id, operation) in [(941, op::STUDIO_STATUS), (942, op::CONSOLE)] {
            let started = Instant::now();
            let _ = automation_parse_response_with_lease(
                &signed_fixture_request(
                    &state,
                    json!({ "v": 1, "id": id, "op": operation, "cx": b, "p": {} }),
                ),
                &state,
                &bridge,
                0.1,
                None,
            );
            assert!(
                started.elapsed() < Duration::from_millis(1200),
                "op {operation} on the other Studio waited {:?} behind Studio A's request",
                started.elapsed()
            );
        }
        let _ = slow.join();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A close that keeps the place lets the settlement of an already
    /// answered push finish.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_ordinary_close_after_the_early_reply_does_not_cancel_settlement() {
        if !runs_in_its_own_process(
            "an_ordinary_close_after_the_early_reply_does_not_cancel_settlement",
        ) {
            return;
        }
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        let gate = studios.bridge.acquire_edit_gate(Some("gate-a"), "push");
        let client = Arc::new(BridgeRequestLease::new("finished-import-client".into()));
        let active = studios.bridge.activate_request_lease(client).unwrap();
        import_settle::continue_request(&context, &studios.bridge).unwrap();
        let continuation = studios.bridge.active_request_lease().unwrap();
        let close_lease = Arc::new(BridgeRequestLease::new("ordinary-close-client".into()));
        let worker_lease = Arc::clone(&close_lease);
        let worker = Arc::clone(&studios);
        let task = std::thread::spawn(move || {
            let request: automation::Request = serde_json::from_value(json!({
                "v":1,"id":904,"op":op::STUDIO_CLOSE,"cx":worker.a,"p":{"save":true}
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
        let deadline = Instant::now() + Duration::from_millis(500);
        while !continuation.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancelled = continuation.is_cancelled();
        close_lease.cancel();
        import_settle::finish_request(None).unwrap();
        drop(active);
        drop(gate);
        let _ = task.join();
        let _ = fs::remove_dir_all(&studios.root);
        assert!(
            !cancelled,
            "an ordinary close cancelled the settlement of an already answered push"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn close_during_settlement(
        close_on_a: bool,
        local_action: Option<&str>,
        cancel_close_after: Option<Duration>,
        watch: Duration,
    ) -> (bool, Option<std::result::Result<Value, String>>) {
        use crate::automation::reconcile::import_settle;
        let studios = TwoStudios::open();
        let context = studios.state.context(studios.a).unwrap();
        import_settle::fixture_running_import(&context).unwrap();
        let gate = studios.bridge.acquire_edit_gate(Some("gate-a"), "push");
        let client = Arc::new(BridgeRequestLease::new("finished-import-client".into()));
        let active = studios.bridge.activate_request_lease(client).unwrap();
        import_settle::continue_request(&context, &studios.bridge).unwrap();
        let continuation = studios.bridge.active_request_lease().unwrap();
        let close_lease = Arc::new(BridgeRequestLease::new("review-close".into()));
        let worker_lease = Arc::clone(&close_lease);
        let worker = Arc::clone(&studios);
        let cx = if close_on_a { studios.a } else { studios.b };
        let parameters = match local_action {
            Some(action) => json!({ "localAction": action }),
            None => json!({}),
        };
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let request: automation::Request = serde_json::from_value(json!({
                "v":1,"id":905,"op":op::STUDIO_CLOSE,"cx":cx,"p":parameters
            }))
            .unwrap();
            let result = execute_gated(
                &request,
                Some(None),
                &worker.state,
                &worker.bridge,
                0.1,
                Some(&worker_lease),
            )
            .map_err(|error| error.0.m);
            let _ = done.send(result);
        });
        if let Some(after) = cancel_close_after {
            std::thread::sleep(after);
            close_lease.cancel();
        }
        let deadline = Instant::now() + watch;
        let mut close_result = None;
        while !continuation.is_cancelled() && Instant::now() < deadline {
            if let Ok(result) = finished.try_recv() {
                close_result = Some(result);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancelled = continuation.is_cancelled();
        close_lease.cancel();
        import_settle::finish_request(None).unwrap();
        drop(active);
        drop(gate);
        if close_result.is_none() {
            close_result = finished.recv_timeout(Duration::from_secs(5)).ok();
        }
        let _ = fs::remove_dir_all(&studios.root);
        (cancelled, close_result)
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn terminating_studio_b_leaves_studio_a_settling() {
        if !runs_in_its_own_process("terminating_studio_b_leaves_studio_a_settling") {
            return;
        }
        let (cancelled, _) =
            close_during_settlement(false, Some("terminate"), None, Duration::from_millis(500));
        assert!(
            !cancelled,
            "closing Studio B cancelled Studio A's settlement"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_close_cancelled_while_waiting_leaves_settlement_alone() {
        if !runs_in_its_own_process("a_close_cancelled_while_waiting_leaves_settlement_alone") {
            return;
        }
        let (cancelled, result) = close_during_settlement(
            true,
            None,
            Some(Duration::from_millis(100)),
            Duration::from_millis(600),
        );
        assert!(!cancelled, "a cancelled close cancelled the settlement");
        assert!(
            result.as_ref().is_some_and(|result| result.is_err()),
            "{result:?}"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_ordinary_close_cancels_only_after_its_grace() {
        if !runs_in_its_own_process("an_ordinary_close_cancels_only_after_its_grace") {
            return;
        }
        let grace = crate::automation::reconcile::import_settle::CLOSE_WAITS_FOR_SETTLEMENT;
        let started = Instant::now();
        let (cancelled, _) =
            close_during_settlement(true, None, None, grace + Duration::from_secs(5));
        let waited = started.elapsed();
        assert!(cancelled, "a hung settlement was never cancelled");
        assert!(waited + Duration::from_millis(500) >= grace, "{waited:?}");
    }

    #[test]
    fn verify_only_push_is_safe_to_retry_on_transient_failure() {
        let transient = automation::Failure::new("bridge", "lease cancelled", true, "push");
        assert!(automation_retry_is_safe(
            op::PUSH,
            &json!({"verify": true}),
            &transient
        ));
        assert!(!automation_retry_is_safe(
            op::PUSH,
            &json!({"verify": false}),
            &transient
        ));
        assert!(!automation_retry_is_safe(op::PUSH, &json!({}), &transient));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn unconnected_close_by_pid_requires_terminate_and_studio_pid() {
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
}
