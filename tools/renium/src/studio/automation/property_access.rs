use super::*;
use crate::automation::property_access::{Decision, Operation};
use crate::automation::property_access::{Intent, Mode, Scope, WRITE_WARNING};
use crate::rbx::encode::{enum_item_name_by_value, json_f64};
use crate::system::LockRecover;
use clap::{Args, Subcommand};

#[derive(Args)]
pub(crate) struct PropertyAccessArgs {
    #[command(subcommand)]
    action: Action,
    #[arg(
        short,
        long,
        global = true,
        help = "Target this play client's permission mode"
    )]
    player: Option<String>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

impl PropertyAccessArgs {
    pub(crate) fn reads_only(&self) -> bool {
        matches!(
            self.action,
            Action::Read { .. } | Action::Mode { mode: None, .. }
        )
    }
}

#[derive(Subcommand, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "action",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Action {
    #[command(about = "Show or set protected-property access for this Studio runtime")]
    Mode {
        #[arg(value_enum)]
        mode: Option<Mode>,
        #[arg(
            long,
            help = "Acknowledge protected-write risks after the user's explicit request"
        )]
        #[serde(default)]
        accept_risk: bool,
    },
    #[command(
        about = "Read an engine property from one or more instances, requesting exact approval when needed"
    )]
    Read {
        #[arg(help = "Instance path, dotted or a JSON string array when a name contains dots")]
        target: String,
        #[arg(help = "Property name as Studio shows it")]
        property: String,
        #[arg(
            long,
            value_delimiter = ',',
            help = "One-based sibling ordinal per path segment for duplicate names"
        )]
        #[serde(default)]
        ords: Vec<usize>,
        #[arg(
            help = "More instances to read with the same property under one approval (64 per call)",
            value_name = "TARGET"
        )]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        more: Vec<String>,
    },
    #[command(about = "Write and verify an engine property; respects the selected access mode")]
    Write {
        #[arg(help = "Instance path, dotted or a JSON string array when a name contains dots")]
        target: String,
        #[arg(help = "Property name as Studio shows it")]
        property: String,
        #[arg(
            value_parser = property_value,
            allow_hyphen_values = true,
            help = "New value in Studio's text form, a number or a boolean"
        )]
        value: Value,
        #[arg(
            long,
            value_delimiter = ',',
            help = "One-based sibling ordinal per path segment for duplicate names"
        )]
        #[serde(default)]
        ords: Vec<usize>,
    },
    #[command(about = "Call an engine function with exact, runtime-scoped approval")]
    Call {
        #[arg(help = "Instance path, dotted or a JSON string array when a name contains dots")]
        target: String,
        #[arg(help = "Function name")]
        function: String,
        #[arg(
            default_value = "[]",
            value_parser = function_arguments,
            help = "Arguments as one JSON array"
        )]
        arguments: Value,
        #[arg(
            long,
            value_delimiter = ',',
            help = "One-based sibling ordinal per path segment for duplicate names"
        )]
        #[serde(default)]
        ords: Vec<usize>,
    },
    #[command(about = "Call one function with up to 32 argument arrays under one exact approval")]
    Batch {
        #[arg(help = "Instance path, dotted or a JSON string array when a name contains dots")]
        target: String,
        #[arg(help = "Function name")]
        function: String,
        #[arg(
            value_parser = function_arguments,
            help = "JSON array of argument arrays, one per call"
        )]
        arguments: Value,
        #[arg(
            long,
            value_delimiter = ',',
            help = "One-based sibling ordinal per path segment for duplicate names"
        )]
        #[serde(default)]
        ords: Vec<usize>,
    },
    #[command(about = "Approve and execute one exact pending property request")]
    Approve {
        #[arg(
            allow_hyphen_values = true,
            help = "Request ID from an approval-required result"
        )]
        request_id: String,
    },
    #[command(about = "Reject a pending property request")]
    Reject {
        #[arg(
            allow_hyphen_values = true,
            help = "Request ID from an approval-required result"
        )]
        request_id: String,
    },
}

fn property_value(raw: &str) -> Result<Value, String> {
    let value = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()));
    value_text(&value).map_err(|error| error.to_string())?;
    Ok(value)
}

fn function_arguments(raw: &str) -> Result<Value, String> {
    if raw.len() > 60 * 1024 {
        return Err("Function arguments exceed 60 KiB".into());
    }
    let value: Value = serde_json::from_str(raw)
        .map_err(|error| format!("Arguments must be a JSON array: {error}"))?;
    if !value.is_array() {
        return Err("Arguments must be a JSON array".into());
    }
    Ok(value)
}

fn batch_arguments(value: &Value) -> Result<Vec<Vec<Value>>> {
    let arrays = value
        .as_array()
        .context("Batch arguments must be an array of argument arrays")?;
    anyhow::ensure!(
        (1..=32).contains(&arrays.len()) && serde_json::to_vec(value)?.len() <= 60 * 1024,
        "Function batches require 1–32 calls and at most 60 KiB of arguments"
    );
    arrays
        .iter()
        .map(|value| {
            value
                .as_array()
                .cloned()
                .context("Every batch item must be an argument array")
        })
        .collect()
}

fn ordered_function_batch(
    arguments: &[Vec<Value>],
    mut call: impl FnMut(&[Value]) -> Result<Value>,
) -> Value {
    let mut results = Vec::with_capacity(arguments.len());
    let mut stopped = false;
    let mut bytes = 0;
    for (index, arguments) in arguments.iter().enumerate() {
        if stopped || bytes >= 1024 * 1024 {
            results.push(json!({"index":index,"status":"not-executed","reason":if stopped {"earlier-call-failed"} else {"response-limit"}}));
            continue;
        }
        let item = match call(arguments) {
            Ok(value) => json!({"index":index,"status":"applied","value":value}),
            Err(error) => {
                stopped = true;
                let failure =
                    error.downcast_ref::<crate::studio::native::serializer::FunctionFailure>();
                let sent = failure.and_then(|failure| failure.sent);
                let status = match sent {
                    Some(true) => "sent",
                    Some(false) => "not-executed",
                    None => "unconfirmed",
                };
                json!({"index":index,"status":status,"requestSent":sent,
                    "code":failure.map(|failure| format!("0x{:X}", failure.code)),"error":format!("{error:#}")})
            }
        };
        bytes += item.to_string().len();
        results.push(item);
    }
    json!(results)
}

fn value_text(value: &Value) -> Result<String> {
    match value {
        Value::String(text) if text.len() <= 65536 => Ok(text.clone()),
        Value::Bool(_) | Value::Number(_) => Ok(value.to_string()),
        _ => bail!("Property value must be text (up to 64 KiB), a boolean, or a number"),
    }
}

/// Studio text for a stored value, as the native property writer takes it.
/// Stores keep integers as floats, so an integer field gets integer text.
pub(crate) fn saved_field_text(value: &Value, class_name: &str, property: &str) -> Result<String> {
    match value {
        Value::Number(number) => {
            let database = rbx_reflection_database::get()?;
            let descriptor =
                crate::rbx::encode::rbx_property_descriptor(database, class_name, property);
            let kind = descriptor.map(|descriptor| &descriptor.data_type);
            let integer_field = matches!(
                kind,
                Some(rbx_reflection::DataType::Value(
                    rbx_dom_weak::types::VariantType::Int32
                        | rbx_dom_weak::types::VariantType::Int64
                ))
            );
            match number.as_f64() {
                Some(float) if integer_field && float.fract() == 0.0 => {
                    Ok(format!("{}", float as i64))
                }
                _ => value_text(value),
            }
        }
        Value::String(_) | Value::Bool(_) => value_text(value),
        Value::Object(object)
            if object.get("_type").and_then(Value::as_str) == Some("EnumItem") =>
        {
            let name = object.get("name").and_then(Value::as_str);
            let name = name.context("Enum value has no name")?;
            // A Renium that did not know the property yet stored the number as the name.
            let item = name.parse().ok().and_then(|item| {
                let database = rbx_reflection_database::get().ok()?;
                let descriptor =
                    crate::rbx::encode::rbx_property_descriptor(database, class_name, property)?;
                match &descriptor.data_type {
                    rbx_reflection::DataType::Enum(of) => {
                        enum_item_name_by_value(database, of, item)
                    }
                    _ => None,
                }
            });
            Ok(item.unwrap_or_else(|| name.to_owned()))
        }
        Value::Object(object) if object.get("_type") == Some(&"Float".into()) => {
            let number = json_f64(value).context("Float value has no number")?;
            Ok(number.to_string())
        }
        Value::Object(object) if object.get("_type") == Some(&"Vector3".into()) => {
            let number = |axis| object.get(axis).and_then(json_f64);
            match (number("x"), number("y"), number("z")) {
                (Some(x), Some(y), Some(z)) => Ok(format!("{x}, {y}, {z}")),
                _ => bail!("Vector3 value has no x, y or z"),
            }
        }
        _ => bail!("only text, numbers, booleans, vectors and enum values can be written natively"),
    }
}

pub(crate) fn command(args: PropertyAccessArgs) -> Result<()> {
    if let Action::Mode { mode, accept_risk } = &args.action {
        if *accept_risk && *mode != Some(Mode::ReadWrite) {
            bail!("--accept-risk applies only to read-write mode");
        }
        if *mode == Some(Mode::ReadWrite) {
            eprintln!("{WRITE_WARNING}");
            if !accept_risk {
                bail!("Read-write mode requires --accept-risk");
            }
        }
    }
    let mut parameters = serde_json::to_value(args.action)?;
    parameters["player"] = json!(args.player);
    let mut result = daemon_result(
        op::PROPERTY_ACCESS,
        None,
        parameters,
        false,
        Some(&args.bridge),
    )?;
    crate::app::output::strip_empty(&mut result);
    print_json_output(&result, false)?;
    if result["status"] == "partial" {
        bail!(
            "Function batch stopped; results and requestSent are shown above. Inspect before retrying a sent or unconfirmed call"
        );
    }
    Ok(())
}

fn target_parts(raw: &str, ords: &[usize]) -> Result<Vec<String>> {
    let parts = if raw.trim_start().starts_with('[') {
        serde_json::from_str::<Vec<String>>(raw).context("Target JSON must be a string array")?
    } else {
        raw.split('.').map(str::to_owned).collect()
    };
    if parts.is_empty()
        || parts.len() > 64
        || parts.iter().any(String::is_empty)
        || (!ords.is_empty() && ords.len() != parts.len())
        || ords.contains(&0)
    {
        bail!("Target needs 1–64 nonempty path segments and matching positive ordinals");
    }
    Ok(parts)
}

pub(crate) fn result(
    parameters: &Value,
    context: &crate::automation::BoundContext,
    state: &crate::automation::State,
    bridge: &BridgeServer,
    wait_seconds: f64,
) -> Result<Value> {
    let mut parameters = parameters.clone();
    let object = parameters
        .as_object_mut()
        .context("Expected property-access options")?;
    object.remove("bridgeWaitSeconds");
    object.remove("bridgePorts");
    let player = object
        .remove("player")
        .map(serde_json::from_value::<Option<String>>)
        .transpose()?
        .flatten();
    let action: Action = serde_json::from_value(parameters)?;
    let target = if player.is_some() {
        BridgeTarget::Client
    } else {
        BridgeTarget::Edit
    };
    if let Some(player) = &player {
        if player.trim().is_empty() || player == "0" {
            bail!("Choose a play client name or positive index");
        }
        wait_for_player_bridge(bridge, player, wait_seconds)?;
    } else {
        bridge.wait_for_target(wait_seconds, target)?;
    }
    let pin = bridge.runtime_pin_for_selector(target, player.as_deref())?;
    let scope = Scope {
        project: context.project.clone(),
        pid: bridge.studio_pid_for_runtime(target, &pin.runtime_id)?,
        runtime: pin.runtime_id,
    };
    let active = bridge
        .list_bridge_clients()
        .iter()
        .filter_map(|entry| entry["runtimeId"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let mut policy = state.property_access.lock_recover();
    policy.retain_runtimes(&active);
    match action {
        Action::Mode { mode, accept_risk } => {
            if let Some(mode) = mode {
                policy.set_mode(&scope, mode, accept_risk)?;
            } else if accept_risk {
                bail!("Risk acknowledgement applies only to read-write mode");
            }
            let mode = policy.mode(&scope);
            Ok(
                json!({"mode":mode,"defaultMode":Mode::Ask,"runtimeId":scope.runtime,"pid":scope.pid,
                "scope":"selected-runtime","ordinaryEditsUnaffected":true,
                "warning":if mode == Mode::ReadWrite {Some(WRITE_WARNING)} else {None}}),
            )
        }
        Action::Reject { request_id } => {
            policy.reject(&scope, &request_id)?;
            Ok(json!({"status":"rejected","requestId":request_id}))
        }
        action => {
            let approved = if let Action::Approve { request_id } = &action {
                Some(policy.approve(&scope, request_id)?)
            } else {
                None
            };
            drop(policy);
            if player.is_some() {
                bail!(
                    "Native property calls require Edit mode until client DataModel identity can be verified"
                );
            }
            perform(action, approved, &scope, state, bridge)
        }
    }
}

fn perform(
    action: Action,
    approved: Option<Vec<Intent>>,
    scope: &Scope,
    state: &crate::automation::State,
    bridge: &BridgeServer,
) -> Result<Value> {
    if approved.as_ref().is_some_and(|intents| intents.len() > 1)
        || matches!(&action, Action::Read { more, .. } if !more.is_empty())
    {
        return perform_reads(action, approved, scope, state, bridge);
    }
    let approved = approved.and_then(|mut intents| intents.pop());
    let (target, property, ordinals, operation) = if let Some(intent) = &approved {
        (
            intent.path.clone(),
            intent.property.clone(),
            intent.ordinals.clone(),
            intent.operation.clone(),
        )
    } else {
        match action {
            Action::Read {
                target,
                property,
                ords,
                ..
            } => (target, property, ords, Operation::Read),
            Action::Write {
                target,
                property,
                ords,
                value,
            } => {
                value_text(&value)?;
                (target, property, ords, Operation::Write { value })
            }
            Action::Call {
                target,
                function,
                arguments,
                ords,
            } => {
                let arguments = arguments
                    .as_array()
                    .context("Function arguments must be a JSON array")?
                    .clone();
                (target, function, ords, Operation::Call { arguments })
            }
            Action::Batch {
                target,
                function,
                arguments,
                ords,
            } => {
                let arguments = batch_arguments(&arguments)?;
                (target, function, ords, Operation::CallBatch { arguments })
            }
            _ => unreachable!("permission action handled before native invocation"),
        }
    };
    if property.is_empty() || property.len() > 256 {
        bail!("Property name must contain 1–256 bytes");
    }
    let path = target_parts(&target, &ordinals)?;
    // Native targeting needs the document caption on Windows and the bridge's
    // DataModel name on macOS, without adding macOS Accessibility permissions.
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    anyhow::ensure!(
        info.runtime_id == scope.runtime,
        "Protected property runtime was replaced"
    );
    let title = crate::studio::native::serializer::target_name(scope.pid, &info.place_name)?;
    let mut native = crate::studio::native::serializer::prepare_property(
        scope.pid,
        &title,
        &path,
        &ordinals,
        if matches!(
            operation,
            Operation::Call { .. } | Operation::CallBatch { .. }
        ) {
            "Name"
        } else {
            &property
        },
        crate::studio::native::field_batch::NATIVE_LIMIT,
    )?;
    let intent = Intent {
        path: target,
        ordinals,
        property,
        operation,
        class_name: native.class_name.clone(),
        instance_id: native.instance_id.clone(),
    };
    let enum_items = if intent.class_name == "HttpRbxApiService"
        && matches!(
            intent.property.as_str(),
            "GetAsyncFullUrl" | "PostAsyncFullUrl"
        )
        && matches!(
            intent.operation,
            Operation::Call { .. } | Operation::CallBatch { .. }
        ) {
        http_enum_items(bridge, scope)?
    } else {
        Value::Null
    };
    if let Operation::Call { arguments } = &intent.operation {
        crate::studio::native::serializer::validate_function_arguments(
            &native.class_name,
            &intent.property,
            arguments,
            &enum_items,
        )?;
        native.prepare_function(scope.pid, &title, &intent.property, arguments)?;
    }
    if let Operation::CallBatch { arguments } = &intent.operation {
        for item in arguments {
            crate::studio::native::serializer::validate_function_arguments(
                &native.class_name,
                &intent.property,
                item,
                &enum_items,
            )?;
        }
        native.prepare_function(scope.pid, &title, &intent.property, &arguments[0])?;
    }
    if let Some(approved) = approved {
        if intent != approved {
            bail!("Property target changed since approval; request access again");
        }
    } else {
        let decision = state.property_access.lock_recover().check(scope, &intent)?;
        if matches!(decision, Decision::ApprovalRequired { .. }) {
            return Ok(serde_json::to_value(decision)?);
        }
    }
    // The pinned runtime must still be alive; never retarget an approved request.
    if bridge.studio_pid_for_runtime(BridgeTarget::Edit, &scope.runtime)? != scope.pid {
        bail!("Protected property runtime was replaced");
    }
    if matches!(intent.operation, Operation::Call { .. }) {
        let value = native.call_function_answer(Duration::from_secs(30))?;
        return Ok(
            json!({"status":"applied","path":intent.path,"function":intent.property,
            "className":intent.class_name,"value":value,"runtimeId":scope.runtime}),
        );
    }
    if let Operation::CallBatch { arguments } = &intent.operation {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut result = json!({"status":"applied","path":intent.path,"function":intent.property,
            "className":intent.class_name,"runtimeId":scope.runtime});
        result["results"] = ordered_function_batch(arguments, |arguments| {
            anyhow::ensure!(
                bridge.studio_pid_for_runtime(BridgeTarget::Edit, &scope.runtime)? == scope.pid,
                "Function batch runtime was replaced"
            );
            native.prepare_function(scope.pid, &title, &intent.property, arguments)?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("Function batch exceeded its 30-second deadline")?;
            native.call_function_answer(remaining)
        });
        if result["results"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["status"] != "applied"))
        {
            result["status"] = json!("partial");
        }
        return Ok(result);
    }
    let before = native.read()?;
    let mut packages = Vec::new();
    let result = match &intent.operation {
        Operation::Call { .. } | Operation::CallBatch { .. } => {
            unreachable!("function handled above")
        }
        Operation::Read => Ok(before.clone()),
        Operation::Write { value } => {
            let text = value_text(value)?;
            if crate::automation::property_access::property_text_matches(
                &intent.class_name,
                &intent.property,
                &text,
                &before,
            ) {
                Ok(before.clone())
            } else {
                native.ensure_writable()?;
                prepare_packages(
                    bridge,
                    scope,
                    &title,
                    &path,
                    &intent,
                    native.remaining()?,
                    &mut packages,
                )
                .and_then(|()| native.write(&text))
            }
        }
    };
    let result = result.and_then(|value| {
        sample_completed_write(bridge, scope, &path, &intent)?;
        Ok(value)
    });
    match result {
        Ok(value) => Ok(
            json!({"status":"applied","path":intent.path,"property":intent.property,
            "className":intent.class_name,"value":value,"encoding":"studio-text","changed":before!=value,
            "runtimeId":scope.runtime,"autoDesyncedPackages":packages}),
        ),
        Err(error) if !packages.is_empty() => Err(error.context(format!(
            "Packages marked Changed before the failure: {}",
            packages.join(", ")
        ))),
        Err(error) => Err(error),
    }
}

fn perform_reads(
    action: Action,
    approved: Option<Vec<Intent>>,
    scope: &Scope,
    state: &crate::automation::State,
    bridge: &BridgeServer,
) -> Result<Value> {
    let (targets, property) = match (&approved, action) {
        (Some(intents), _) => (
            intents
                .iter()
                .map(|intent| (intent.path.clone(), intent.ordinals.clone()))
                .collect::<Vec<_>>(),
            intents[0].property.clone(),
        ),
        (
            None,
            Action::Read {
                target,
                property,
                ords,
                more,
            },
        ) => {
            let mut targets = vec![(target, ords)];
            targets.extend(more.into_iter().map(|target| (target, Vec::new())));
            (targets, property)
        }
        _ => unreachable!("only reads carry several targets"),
    };
    if property.is_empty() || property.len() > 256 {
        bail!("Property name must contain 1–256 bytes");
    }
    if targets.len() > 64 {
        bail!("Read up to 64 instances per call");
    }
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    anyhow::ensure!(
        info.runtime_id == scope.runtime,
        "Protected property runtime was replaced"
    );
    let title = crate::studio::native::serializer::target_name(scope.pid, &info.place_name)?;
    let mut natives = Vec::with_capacity(targets.len());
    let mut intents = Vec::with_capacity(targets.len());
    for (target, ordinals) in targets {
        let path = target_parts(&target, &ordinals)?;
        let native = crate::studio::native::serializer::prepare_property(
            scope.pid,
            &title,
            &path,
            &ordinals,
            &property,
            crate::studio::native::field_batch::NATIVE_LIMIT,
        )?;
        intents.push(Intent {
            path: target,
            ordinals,
            property: property.clone(),
            operation: Operation::Read,
            class_name: native.class_name.clone(),
            instance_id: native.instance_id.clone(),
        });
        natives.push(native);
    }
    if let Some(approved) = approved {
        if intents != approved {
            bail!("Property target changed since approval; request access again");
        }
    } else {
        let decision = state
            .property_access
            .lock_recover()
            .check_many(scope, &intents)?;
        if matches!(decision, Decision::ApprovalRequired { .. }) {
            return Ok(serde_json::to_value(decision)?);
        }
    }
    if bridge.studio_pid_for_runtime(BridgeTarget::Edit, &scope.runtime)? != scope.pid {
        bail!("Protected property runtime was replaced");
    }
    let mut results = Vec::with_capacity(intents.len());
    for (native, intent) in natives.iter_mut().zip(&intents) {
        let value = native.read()?;
        results.push(json!({"path":intent.path,"className":intent.class_name,"value":value}));
    }
    Ok(
        json!({"status":"applied","property":property,"encoding":"studio-text",
        "runtimeId":scope.runtime,"results":results}),
    )
}

// Read the selected engine's declarations; never fall back to the bundled API
// dump.
pub(super) fn http_enum_items(bridge: &BridgeServer, scope: &Scope) -> Result<Value> {
    let code = r#"
local values = {}
for _, name in {"ThrottlingPriority", "HttpContentType", "HttpRequestType"} do
    local items = {}
    for _, item in Enum[name]:GetEnumItems() do
        table.insert(items, item.Value)
    end
    values[name] = items
end
return values
"#;
    let result = bridge
        .call_for_runtime_with_timeout(
            "executeLuau",
            luau_request(code, "ReniumHttpEnums", BridgeTarget::Edit, 3.0)?,
            BridgeTarget::Edit,
            &scope.runtime,
            Some(Duration::from_secs(4)),
        )
        .context("http-enum-items detector")?;
    ensure_luau_api_ok(&result).context("http-enum-items detector")?;
    result
        .get("results")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .filter(|value| value.is_object())
        .cloned()
        .context("http-enum-items detector: engine returned no enum declarations")
}

fn sample_completed_write(
    bridge: &BridgeServer,
    scope: &Scope,
    path: &[String],
    intent: &Intent,
) -> Result<()> {
    if intent.class_name != "MeshPart"
        || intent.property != "CollisionFidelity"
        || !matches!(intent.operation, Operation::Write { .. })
    {
        return Ok(());
    }
    // Cooking may finish after both the original and deferred engine signals.
    // Sample after verified completion, before another transaction captures its guard.
    // This is a user edit: record it normally rather than suppressing or acknowledging it.
    let result = bridge.call_for_runtime_with_timeout(
        "sampleStudioProperty",
        json!({ "pathSegments": path, "pathOrdinals": intent.ordinals,
            "className": intent.class_name, "property": intent.property }),
        BridgeTarget::Edit,
        &scope.runtime,
        Some(Duration::from_secs(2)),
    )?;
    crate::app::output::ensure_plugin_api_ok(&result)
}

fn prepare_packages(
    bridge: &BridgeServer,
    scope: &Scope,
    title: &str,
    path: &[String],
    intent: &Intent,
    timeout: Duration,
    changed: &mut Vec<String>,
) -> Result<()> {
    use crate::studio::native::serializer::{PackageAction, PackageTarget, run_package_action};
    let include_self = !crate::editor::sync::package_root_property_is_override(
        &intent.class_name,
        &intent.property,
    );
    let targets = [
        json!({"service":path[0],"pathSegments":path,"pathOrdinals":intent.ordinals,"includeSelf":include_self}),
    ];
    let started = Instant::now();
    let roots = crate::editor::sync::discover_editor_mutation_packages_with_timeout(
        bridge,
        &targets,
        Some(&scope.runtime),
        Some(timeout),
    )?
    .packages;
    for root in roots {
        let remaining = timeout
            .checked_sub(started.elapsed())
            .context("Package preparation exceeded its deadline")?;
        let result = run_package_action(
            scope.pid,
            title,
            &PackageTarget {
                path_segments: root.path_segments,
                path_ordinals: root.path_ordinals,
                expected_version: root.expected_version,
            },
            PackageAction::Desync,
            remaining,
        )?;
        if result.changed {
            changed.push(result.path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_requests_cannot_supply_identity_trust_or_extra_mode_fields() {
        for extra in ["trusted", "className", "instanceId", "mode"] {
            let mut request =
                json!({"action":"read","target":"Workspace","property":"StreamingEnabled"});
            request[extra] = json!(true);
            assert!(serde_json::from_value::<Action>(request).is_err());
        }
        assert!(target_parts("[\"Workspace\",\"Name.with.dots\"]", &[1, 2]).is_ok());
        assert!(target_parts("Workspace.Name", &[1]).is_err());
        assert!(target_parts("Workspace.Name", &[1, 0]).is_err());
        assert!(value_text(&json!({"script":"not executable"})).is_err());
    }

    #[test]
    fn access_is_given_to_the_edit_window_that_asks_for_it() {
        use crate::studio::automation::play_state_tests::answering;
        use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
        let bridge = fixture();
        let enums = json!({ "HttpContentType": [0, 1] });
        let engine = enums.clone();
        let _windows = [
            edit_info("edit", 20),
            play_info(
                "client",
                "edit",
                crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT,
                "Ann",
                20,
            ),
        ]
        .map(|info| {
            let engine = engine.clone();
            answering(std::process::id(), &bridge, info, move |_, params| {
                let code = params["code"].as_str().unwrap_or_default();
                let asked = code.contains("HttpContentType");
                json!({ "ok": true, "results": [if asked { engine.clone() } else { Value::Null }] })
            })
        });
        let state = crate::automation::State::default();
        let context = crate::automation::tests::context_in("/shop", "/shop", "one");
        let ask = |asked: Value| {
            result(&asked, &context, &state, &bridge, 1.0).map_err(|error| error.to_string())
        };
        let mode = |mode: Value, risk: bool| {
            let told = ask(json!({ "action": "mode", "mode": mode, "acceptRisk": risk }))?;
            Ok::<_, String>((told["mode"].clone(), told["warning"].is_string()))
        };
        assert_eq!(mode(Value::Null, false), Ok((json!("ask"), false)));
        assert!(
            mode(json!("read-write"), false)
                .unwrap_err()
                .contains("acknowledgement")
        );
        assert!(
            mode(Value::Null, true)
                .unwrap_err()
                .contains("only to read-write")
        );
        assert_eq!(
            mode(json!("read-write"), true),
            Ok((json!("read-write"), true))
        );
        assert_eq!(mode(Value::Null, false), Ok((json!("read-write"), true)));
        assert_eq!(
            mode(json!("read-only"), false),
            Ok((json!("read-only"), false))
        );

        let read = |target: &str, property: &str, player: Value| {
            ask(
                json!({ "action": "read", "target": target, "property": property, "player": player }),
            )
        };
        let refused = read("Workspace", "Name", json!("Ann")).unwrap_err();
        assert!(refused.contains("require Edit mode"), "{refused}");
        let refused = read("Workspace", "Name", json!("0")).unwrap_err();
        assert!(refused.contains("name or positive index"), "{refused}");
        let refused = read("Workspace", "", Value::Null).unwrap_err();
        assert!(refused.starts_with("Property name must"), "{refused}");
        let many = json!(vec!["Workspace"; 64]);
        let refused = ask(
            json!({ "action": "read", "target": "Workspace", "property": "Name", "more": many }),
        );
        assert_eq!(refused.unwrap_err(), "Read up to 64 instances per call");

        let scope = Scope {
            project: String::new(),
            pid: std::process::id(),
            runtime: "edit".into(),
        };
        assert_eq!(http_enum_items(&bridge, &scope).unwrap(), enums);
    }

    #[test]
    fn an_enum_stored_by_its_number_is_written_as_its_item() {
        let class = "StarterPlayer";
        let property = "UseImprovedCharacterEvents";
        for (stored, text) in [("1", "Disabled"), ("Enabled", "Enabled"), ("77", "77")] {
            let value = json!({"_type": "EnumItem", "name": stored});
            assert_eq!(saved_field_text(&value, class, property).unwrap(), text);
        }
    }

    #[test]
    fn batches_validate_before_execution_and_stop_without_replaying() {
        assert!(batch_arguments(&json!([])).is_err());
        assert!(batch_arguments(&json!([["one"], "two"])).is_err());
        assert!(batch_arguments(&json!(vec![vec!["x"]; 33])).is_err());
        let arguments = batch_arguments(&json!([[1], [2], [3]])).unwrap();
        let mut invoked = Vec::new();
        let results = ordered_function_batch(&arguments, |arguments| {
            invoked.push(arguments[0].clone());
            if arguments[0] == 2 {
                bail!("response lost")
            }
            Ok("first response".into())
        });
        assert_eq!(invoked, vec![json!(1), json!(2)]);
        assert_eq!(results[0]["value"], "first response");
        assert_eq!(results[1]["status"], "unconfirmed");
        assert_eq!(results[2]["status"], "not-executed");
    }
}
