use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::op;
use crate::cli::{
    BridgeConnectionArgs, EditorReviewDecisionArgs, ExecuteLuauArgs, GotoArgs,
    PluginConsoleOutputArgs, PressArgs, ProjectSourceArgs, SavesMode, ScreenReadArgs, ShotArgs,
    StartStopPlayArgs, StudioChangeStateArgs, StudioDeviceArgs, TypeArgs, UiArgs, WaitUntilArgs,
};
use crate::studio::automation::network::Preset;
use crate::studio::automation::trial::Trial;
use crate::studio::automation::{DEFAULT_LUAU_TIMEOUT_SECONDS, PushedScripts, run_limit};

fn object(parameters: &Value) -> Result<&Map<String, Value>> {
    parameters.as_object().context("p must be an object")
}

fn string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String> {
    string(object, key).with_context(|| format!("p.{key} is required"))
}

fn boolean(object: &Map<String, Value>, key: &str) -> Result<bool> {
    match object.get(key) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("p.{key} must be a boolean"),
    }
}

fn number<T>(object: &Map<String, Value>, key: &str, default: T) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let Some(value) = string(object, key) else {
        return Ok(default);
    };
    value
        .parse()
        .map_err(|error| anyhow::anyhow!("p.{key} has an invalid numeric value: {error}"))
}

fn optional_number<T>(object: &Map<String, Value>, key: &str) -> Result<Option<T>>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    string(object, key)
        .map(|value| {
            value
                .parse()
                .map_err(|error| anyhow::anyhow!("p.{key} has an invalid numeric value: {error}"))
        })
        .transpose()
}

fn strings(object: &Map<String, Value>, key: &str) -> Result<Vec<String>> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(Value::String(value)) => Ok(value.split(',').map(str::to_string).collect()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .with_context(|| format!("p.{key} must contain strings"))
            })
            .collect(),
        Some(_) => bail!("p.{key} must be a string or string array"),
    }
}

fn bridge(object: &Map<String, Value>) -> Result<BridgeConnectionArgs> {
    let mut bridge = BridgeConnectionArgs::local(number(object, "bridgeWaitSeconds", 2.0)?);
    if let Some(ports) = string(object, "bridgePorts") {
        bridge.ports = ports;
    }
    Ok(bridge)
}

pub(super) fn live(operation: u16, parameters: &Value) -> Result<StudioChangeStateArgs> {
    let object = object(parameters)?;
    let action_results = match object.get("ackActionResults") {
        None => "{}".to_string(),
        Some(Value::String(value)) => value.clone(),
        Some(value @ Value::Object(_)) => serde_json::to_string(value)?,
        Some(_) => bail!("p.ackActionResults must be an object or JSON string"),
    };
    Ok(StudioChangeStateArgs {
        start: crate::cli::LiveStartArgs {
            bridge: bridge(object)?,
            settle_wait_seconds: optional_number(object, "settleWaitSeconds")?,
            details: object.get("compact").and_then(Value::as_bool) != Some(true),
            prefer: string(object, "resolveConflictPreference"),
            resolve: strings(object, "resolveConflicts")?,
            initial_sync_priority: string(object, "initialSyncPriority"),
            initial_conflict_preference: string(object, "initialConflictPreference"),
            take_over: boolean(object, "takeOver")?,
        },
        services: strings(object, "services")?,
        reset: boolean(object, "reset")?,
        replace_services: boolean(object, "replaceServices")?,
        clear_pending: operation == op::DISCARD_PENDING,
        no_start: operation == op::LIVE_STATUS,
        stop: operation == op::LIVE_STOP,
        ack_seq: optional_number(object, "ackSeq")?,
        ack_runtime_settings_seq: optional_number(object, "ackRuntimeSettingsSeq")?,
        ack_actions: strings(object, "ackActions")?,
        ack_action_results: action_results,
        runtime_id: string(object, "runtimeId"),
        suppress_seconds: optional_number(object, "suppressSeconds")?,
        event_wait_seconds: optional_number(object, "eventWaitSeconds")?,
        context_bound: boolean(object, "contextBound")?,
        live_sync_lock: match operation {
            op::LIVE_STATUS => Some("inspect"),
            op::LIVE_START if object.get("manageFiles") != Some(&Value::Bool(false)) => {
                Some(if boolean(object, "takeOver")? {
                    "takeOver"
                } else {
                    "acquire"
                })
            }
            _ => None,
        },
        shares_with_rojo: boolean(object, "sharesWithRojo")?,
    })
}

pub(super) fn luau(root: &Path, parameters: &Value) -> Result<ExecuteLuauArgs> {
    let object = object(parameters)?;
    let file = string(object, "file").map(PathBuf::from).map(|file| {
        if file.is_absolute() {
            file
        } else {
            root.join(file)
        }
    });
    Ok(ExecuteLuauArgs {
        read_output: None,
        offset: 0,
        grep: None,
        bridge: bridge(object)?,
        code: string(object, "code"),
        inline_code: None,
        file,
        client: boolean(object, "client")?,
        player: string(object, "player"),
        server: boolean(object, "server")?,
        edit: boolean(object, "edit")?,
        own_edit: boolean(object, "changesPlace")?,
        tracking: None,
        timeout: Some(run_limit(number(
            object,
            "timeout",
            DEFAULT_LUAU_TIMEOUT_SECONDS,
        )?)?),
        arg: match object.get("args") {
            None | Some(Value::Array(_)) => strings(object, "args")?,
            Some(_) => bail!("p.args must be an array of strings"),
        },
        at_once: crate::cli::AtOnceArgs {
            times: optional_number(object, "times")?,
        },
        watched: None,
        out: None,
        runner: crate::cli::LuauRunnerArgs {
            detach: string(object, "detach"),
            collect: string(object, "collect"),
            stop: boolean(object, "stop")?,
            lifetime: run_limit(number(object, "lifetime", 600.0)?)?,
            keep_alive: optional_number(object, "keepAliveSeconds")?,
        },
    })
}

pub(super) fn console(parameters: &Value) -> Result<PluginConsoleOutputArgs> {
    let object = object(parameters)?;
    Ok(PluginConsoleOutputArgs {
        untold: boolean(object, "untold")?,
        bridge: bridge(object)?,
        limit: number(object, "limit", 200)?,
        since_seq: number(object, "sinceSeq", 0)?,
        from_oldest: boolean(object, "fromOldest")?,
        clear: boolean(object, "clear")?,
        client: boolean(object, "client")?,
        server: boolean(object, "server")?,
        all: boolean(object, "all")?,
        player: string(object, "player"),
        follow: boolean(object, "follow")?,
        grep: string(object, "grep"),
        fixed: boolean(object, "fixed")?,
        level: strings(object, "level")?,
        errors: false,
        interval_ms: number(object, "intervalMs", 200)?,
    })
}

pub(super) fn play(operation: u16, parameters: &Value) -> Result<StartStopPlayArgs> {
    let object = object(parameters)?;
    let add_players = optional_number(object, "addPlayers")?;
    let leave = boolean(object, "leave")?;
    let probe = boolean(object, "probe")?;
    Ok(StartStopPlayArgs {
        owned_launch: string(object, "ownedLaunch"),
        users_play: boolean(object, "usersPlay")?,
        fixture: Default::default(),
        bridge: bridge(object)?,
        start: operation == op::PLAY_START && add_players.is_none() && !leave && !probe,
        stop: operation == op::PLAY_STOP,
        restart: boolean(object, "restart")?,
        players: optional_number(object, "players")?,
        add_players,
        leave,
        mode: string(object, "mode"),
        saves: object
            .get("saves")
            .map(Option::<SavesMode>::deserialize)
            .transpose()?
            .flatten(),
        seed: object
            .get("seed")
            .map(Vec::deserialize)
            .transpose()?
            .unwrap_or_default(),
        with: Vec::new(),
        random: None,
        trial: object
            .get("trial")
            .map(Option::<Trial>::deserialize)
            .transpose()?
            .flatten(),
        block_http: boolean(object, "blockHttp")?,
        fail_on_errors: boolean(object, "failOnErrors")?,
        net: object
            .get("net")
            .map(Option::<Preset>::deserialize)
            .transpose()?
            .flatten(),
        pf: optional_number(object, "pf")?,
        until: None,
        client_until: None,
        until_console: None,
        until_timeout: number(object, "untilTimeout", 120.0)?,
        result: None,
        client_result: None,
        rejoin: None,
        cover_seconds: number(object, "coverSeconds", 0)?,
        console: None,
        at: None,
        stop_after: false,
        errors: false,
        device: string(object, "device"),
        orientation: string(object, "orientation"),
        scaling_mode: string(object, "scalingMode"),
        session_device: object
            .get("sessionDevice")
            .filter(|device| device.is_object())
            .cloned(),
        no_ready: boolean(object, "noReady")?,
        join: false,
        plain: boolean(object, "plain")?,
        remember: false,
        kill_orphans: false,
        push: None,
        screen: Default::default(),
        shot: boolean(object, "shot")?.then_some(None),
        probe,
        stop_on_failure: false,
    })
}

pub(super) fn shot(root: &Path, parameters: &Value) -> Result<ShotArgs> {
    let object = object(parameters)?;
    let studio = boolean(object, "studio")?;
    let client = boolean(object, "client")?;
    let player = string(object, "player");
    if studio && (client || player.is_some()) {
        bail!("shot studio cannot be combined with client or player");
    }
    Ok(ShotArgs {
        preview: string(object, "preview"),
        preview_set: strings(object, "previewSet")?,
        languages: strings(object, "languages")?,
        crop: string(object, "crop"),
        size: string(object, "size"),
        annotate: string(object, "annotate"),
        same_as: string(object, "sameAs").map(|picture| root.join(picture)),
        wait_assets: optional_number(object, "waitAssets")?,
        no_settle: boolean(object, "noSettle")?,
        like: string(object, "like").map(PathBuf::from),
        bridge: bridge(object)?,
        output: string(object, "output").map(|output| root.join(output)),
        path: None,
        player,
        studio,
        client,
        frames_ms: None,
        run: None,
        levels: Vec::new(),
        visit: Vec::new(),
        states: Vec::new(),
        still: boolean(object, "still")?,
        around: optional_number(object, "around")?,
        view: object
            .get("view")
            .map(|view| serde_json::from_value(view.clone()))
            .transpose()
            .context("Invalid shot view")?
            .unwrap_or_default(),
    })
}

pub(super) fn device(parameters: &Value) -> Result<StudioDeviceArgs> {
    let object = object(parameters)?;
    Ok(StudioDeviceArgs {
        action: string(object, "action").unwrap_or_else(|| "status".to_string()),
        devices: string(object, "device").into_iter().collect(),
        player: string(object, "player"),
        result: None,
        screen: Default::default(),
        shot: None,
        preview: None,
        languages: Vec::new(),
        orientation: string(object, "orientation"),
        scaling_mode: string(object, "scalingMode"),
        resolution: string(object, "resolution"),
        pixel_density: optional_number(object, "pixelDensity")?,
        details: boolean(object, "details")?,
        bridge: bridge(object)?,
    })
}

pub(super) fn ui(parameters: &Value) -> Result<UiArgs> {
    let object = object(parameters)?;
    Ok(UiArgs {
        target: string(object, "path").into_iter().collect(),
        project: ProjectSourceArgs::current(),
        depth: number(object, "depth", usize::MAX)?,
        include: serde_json::from_value(
            parameters
                .get("include")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )?,
        bridge: bridge(object)?,
        player: string(object, "player"),
        limit: number(object, "limit", 200)?,
        include_offscreen: boolean(object, "includeOffscreen")?,
    })
}

pub(super) fn press(parameters: &Value) -> Result<PressArgs> {
    let object = object(parameters)?;
    Ok(PressArgs {
        bridge: bridge(object)?,
        path: string(object, "path"),
        id: string(object, "id"),
        player: string(object, "player"),
        right: boolean(object, "right")?,
        world: boolean(object, "world")?,
        hold: number(object, "hold", 30)?,
    })
}

pub(super) fn type_text(parameters: &Value) -> Result<TypeArgs> {
    let object = object(parameters)?;
    Ok(TypeArgs {
        bridge: bridge(object)?,
        text: required_string(object, "text")?,
        path: string(object, "path"),
        player: string(object, "player"),
        enter: boolean(object, "enter")?,
    })
}

pub(super) fn wait(root: &Path, parameters: &Value) -> Result<WaitUntilArgs> {
    let object = object(parameters)?;
    let pushed = strings(object, "pushed")?.into_iter().map(PathBuf::from);
    Ok(WaitUntilArgs {
        strict: boolean(object, "strict")?,
        tolerant: boolean(object, "tolerant")?,
        bridge: bridge(object)?,
        condition: required_string(object, "condition")?,
        player: string(object, "player"),
        client: boolean(object, "client")?,
        server: boolean(object, "server")?,
        timeout: run_limit(number(object, "timeout", 60.0)?)?,
        interval: number(object, "interval", 0.25)?,
        result: string(object, "result"),
        screen: ScreenReadArgs {
            read: Vec::new(),
            no_settle: boolean(object, "noSettle")?,
        },
        shot: boolean(object, "shot")?.then_some(None),
        client_chosen: boolean(object, "clientChosen")?,
        waited: number(object, "waited", 0.0)?,
        slice: optional_number(object, "slice")?,
        pushed: PushedScripts::new(root, pushed),
    })
}

pub(super) fn goto(parameters: &Value) -> Result<GotoArgs> {
    let object = object(parameters)?;
    Ok(GotoArgs {
        bridge: bridge(object)?,
        targets: strings(object, "targets")?,
        pos: strings(object, "pos")?,
        near: optional_number(object, "near")?,
        through: strings(object, "through")?,
        player: string(object, "player"),
        tp: boolean(object, "tp")?,
        timeout: run_limit(number(object, "timeout", 300.0)?)?,
        speed_multiplier: number(object, "speedMultiplier", 1.0)?,
    })
}

pub(super) fn review(parameters: &Value) -> Result<EditorReviewDecisionArgs> {
    let object = object(parameters)?;
    Ok(EditorReviewDecisionArgs {
        decision: string(object, "decision").unwrap_or_else(|| "apply".to_string()),
        review_id: string(object, "reviewId"),
        bridge: bridge(object)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_request_gives_its_command_the_texts_numbers_and_lists() {
        let typed = type_text(&json!({ "text": "hello", "enter": true })).unwrap();
        assert_eq!((&*typed.text, typed.enter), ("hello", true));
        let told = type_text(&json!({})).err().unwrap();
        assert_eq!(told.to_string(), "p.text is required");

        let asked = json!({
            "services": ["Workspace", "Lighting"], "ackActions": "a,b",
            "ackSeq": 7, "settleWaitSeconds": "1.5",
        });
        let started = live(op::LIVE_START, &asked).unwrap();
        assert_eq!(started.services, ["Workspace", "Lighting"]);
        assert_eq!(started.ack_actions, ["a", "b"]);
        assert_eq!(started.ack_seq, Some(7));
        assert_eq!(started.start.settle_wait_seconds, Some(1.5));
        for (wrong, told) in [
            (json!({ "services": 5 }), "must be a string or string array"),
            (json!({ "services": [5] }), "must contain strings"),
            (json!({ "ackSeq": "x" }), "has an invalid numeric value"),
        ] {
            let error = live(op::LIVE_START, &wrong).err().unwrap().to_string();
            assert!(error.contains(told), "{error}");
        }
    }

    #[test]
    fn an_unnamed_shot_is_not_given_a_file_in_the_project() {
        let output = |output: Value| {
            shot(Path::new("project"), &json!({"output":output}))
                .unwrap()
                .output
        };
        assert_eq!(output(Value::Null), None);
        assert_eq!(
            output("docs/a.png".into()),
            Some(Path::new("project").join("docs/a.png"))
        );
    }

    #[test]
    fn a_shot_and_a_recording_take_the_same_view() {
        use crate::cli::RecordStartArgs;
        use clap::Parser;
        let line = "sc --look-at -1,2,3 --from -4,5,6 --fov 30 --no-ui --lit";
        let typed = ShotArgs::try_parse_from(line.split(' ')).unwrap().view;
        let received = shot(Path::new("."), &json!({ "view": typed }))
            .unwrap()
            .view;
        assert_eq!(received.look_at.as_deref(), Some("-1,2,3"));
        assert_eq!(received.from.as_deref(), Some("-4,5,6"));
        assert_eq!(
            (received.fov, received.no_ui, received.lit),
            (Some(30.), true, true)
        );
        assert_eq!(
            json!(
                RecordStartArgs::try_parse_from(line.split(' '))
                    .unwrap()
                    .view
            ),
            json!(received)
        );
        let old = "sc --camera-position -4,5,6 --look-at 0,5,0";
        let old = ShotArgs::try_parse_from(old.split(' ')).unwrap().view;
        assert_eq!(old.from.as_deref(), Some("-4,5,6"));
        assert!(ShotArgs::try_parse_from(["sc", "--from", "spawn"]).is_ok());
        assert!(shot(Path::new("."), &json!({ "view": { "look": 1 } })).is_err());
    }

    #[test]
    fn play_receives_the_saves_it_was_started_with() {
        for (sent, received) in [
            (json!({"saves": SavesMode::Fresh}), Some(SavesMode::Fresh)),
            (json!({"saves": null}), None),
            (json!({}), None),
        ] {
            assert_eq!(play(op::PLAY_START, &sent).unwrap().saves, received);
        }
        assert!(play(op::PLAY_START, &json!({"saves": "cpoy"})).is_err());
        let blocked = json!({"saves": "copy", "blockHttp": true});
        assert!(play(op::PLAY_START, &blocked).unwrap().block_http);
        let strict = json!({"failOnErrors": true});
        assert!(play(op::PLAY_START, &strict).unwrap().fail_on_errors);
    }
}
