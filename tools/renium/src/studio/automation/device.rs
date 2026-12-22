use super::*;
use crate::cli::StudioDeviceArgs;

pub(crate) fn parse_action(text: &str) -> std::result::Result<String, String> {
    if ends_simulation(text) {
        Ok("stop".to_string())
    } else if matches!(text, "list" | "status" | "set") {
        Ok(text.to_string())
    } else {
        Err("use list, status, set DEVICE or off".to_string())
    }
}

pub(super) fn ends_simulation(name: &str) -> bool {
    ["off", "stop", "none", "clear", "reset"]
        .iter()
        .any(|word| name.trim().eq_ignore_ascii_case(word))
}

fn resolution(raw: &str) -> Result<(u32, u32)> {
    let normalized = raw.trim().to_ascii_lowercase().replace('×', "x");
    let (width, height) = normalized
        .split_once('x')
        .with_context(|| format!("Invalid resolution '{raw}'. Use WIDTHxHEIGHT."))?;
    let width = width
        .trim()
        .parse::<u32>()
        .with_context(|| format!("Invalid resolution width in '{raw}'"))?;
    let height = height
        .trim()
        .parse::<u32>()
        .with_context(|| format!("Invalid resolution height in '{raw}'"))?;
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        bail!("Resolution must use positive 32-bit dimensions");
    }
    Ok((width, height))
}

fn device_request(
    action: &str,
    device: Option<&str>,
    orientation: Option<&str>,
    scaling_mode: Option<&str>,
) -> Value {
    if ends_simulation(action) || device.is_some_and(ends_simulation) {
        return json!({ "action": "stop" });
    }
    compact_json(json!({
        "action": action,
        "device": device,
        "orientation": orientation,
        "scalingMode": scaling_mode,
    }))
}

pub(super) fn launch_request(args: &StartStopPlayArgs) -> Option<Value> {
    match args.device.as_deref() {
        Some(device) => Some(device_request(
            "set",
            Some(device),
            args.orientation.as_deref(),
            args.scaling_mode.as_deref(),
        )),
        None => args.session_device.clone(),
    }
}

fn call(
    bridge: &BridgeServer,
    target: BridgeTarget,
    runtime: &str,
    request: Value,
) -> Result<Value> {
    let result =
        bridge.call_for_runtime_with_timeout("deviceSimulator", request, target, runtime, None)?;
    ensure_plugin_api_ok(&result)?;
    Ok(result)
}

fn close_toolbar(bridge: &BridgeServer, target: BridgeTarget, runtime: &str) -> Result<()> {
    #[cfg(any(windows, target_os = "macos"))]
    input_inject::close_device_emulator_toolbar(bridge.studio_pid_for_runtime(target, runtime)?)?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (bridge, target, runtime);
    Ok(())
}

fn play_client(bridge: &BridgeServer, edit: &str, player: Option<&str>) -> Result<Option<String>> {
    if PlayState::read(bridge, edit)?.running.is_empty() {
        return Ok(None);
    }
    bridge
        .play_runtime_for_request(BridgeTarget::Client, player, edit)
        .map(Some)
        .with_context(|| match player {
            Some(player) => {
                format!("No Play client matches player '{player}'; `rbx cs` lists them")
            }
            None => "This Play session has no client to simulate a device on. Retry once `rbx cs` lists one; a Run session never has one, `rbx play -r --mode play --device NAME` starts one that does".to_string(),
        })
}

pub(super) fn run(
    bridge: &BridgeServer,
    edit: &str,
    player: Option<&str>,
    mut request: Value,
    launch: bool,
) -> Result<Value> {
    let stops = request["action"] == "stop";
    let client = if request["action"] == "list" {
        None
    } else {
        play_client(bridge, edit, player)?
    };
    let (target, runtime) = match client.as_deref() {
        Some(client) => (BridgeTarget::Client, client),
        None => (BridgeTarget::Edit, edit),
    };
    if !stops && request["action"] != "set" {
        return call(bridge, target, runtime, request);
    }
    let session = |current: Value| {
        let request = compact_json(json!({ "action": "session", "current": current }));
        call(bridge, BridgeTarget::Edit, edit, request)
    };
    if client.is_some() {
        session(Value::Null)?;
    }
    let launch = launch && client.is_none();
    request["session"] = json!(launch);
    let applied = call(bridge, target, runtime, request);
    if launch && applied.is_err() {
        let _ = restore(bridge, edit);
    }
    let mut result = applied?;
    let configuration = result["configuration"].take();
    if client.is_some() {
        if bridge.studio_pid_for_runtime(target, runtime).ok()
            == bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit).ok()
        {
            session(configuration)?;
        }
    } else if !launch && configuration.is_object() {
        bridge.set_desired_device_request(configuration);
    }
    if stops {
        close_toolbar(bridge, target, runtime)?;
    }
    if launch {
        for key in ["ok", "action", "playRunning", "viewport", "orientation"] {
            result[key].take();
        }
    } else if stops {
        let status = call(bridge, target, runtime, json!({ "action": "status" }))?;
        result["viewport"] = status["viewport"].clone();
    }
    Ok(compact_json(result))
}

/// Applies the device a test starts with. Without one, the plugin reads
/// Studio's own device while it still can, for a switch during the test.
pub(super) fn prepare(
    bridge: &BridgeServer,
    edit: &str,
    device: Option<&Value>,
) -> Result<Option<Value>> {
    if let Some(device) = device {
        return run(bridge, edit, None, device.clone(), true).map(Some);
    }
    let read = json!({ "action": "capture-status" });
    if let Err(error) = call(bridge, BridgeTarget::Edit, edit, read) {
        log_global(
            5,
            format_args!("[renium] Studio's own device is unknown: {error:#}"),
        );
    }
    Ok(None)
}

pub(super) fn restore(bridge: &BridgeServer, edit: &str) -> Result<()> {
    let restored = call(
        bridge,
        BridgeTarget::Edit,
        edit,
        json!({ "action": "restore" }),
    )?;
    if restored["simulating"] == false {
        close_toolbar(bridge, BridgeTarget::Edit, edit)?;
    }
    Ok(())
}

pub(crate) fn result(args: &StudioDeviceArgs, bridge: &BridgeServer) -> Result<Value> {
    let mut request = device_request(
        &args.action,
        args.devices.first().map(String::as_str),
        args.orientation.as_deref(),
        args.scaling_mode.as_deref(),
    );
    if let Some(raw) = args.resolution.as_deref() {
        let (width, height) = resolution(raw)?;
        request["width"] = json!(width);
        request["height"] = json!(height);
    }
    if let Some(density) = args.pixel_density {
        if !density.is_finite() || density <= 0.0 {
            bail!("Pixel density must be a finite number greater than zero");
        }
        request["pixelDensity"] = json!(density);
    }
    request["details"] = json!(args.details);
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    let edit = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    run(bridge, &edit, player, request, false)
}

pub(super) fn running(args: &StartStopPlayArgs, launched: &Value) -> Value {
    let status = daemon_control_request(
        op::DEVICE,
        None,
        json!({
            "action": "status",
            "player": "1",
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    );
    let mut device = status.unwrap_or_else(|error| {
        let mut launched = launched.clone();
        launched["error"] = json!(format!("{error:#}"));
        launched
    });
    device["deviceNote"] = launched["deviceNote"].clone();
    for key in ["ok", "action", "playRunning"] {
        device[key].take();
    }
    compact_json(device)
}

pub(crate) fn command(args: StudioDeviceArgs) -> Result<()> {
    anyhow::ensure!(
        args.action == "set" || args.devices.is_empty(),
        "Only `rbx dev set` takes a device"
    );
    if let Some(code) = &args.result {
        wait_result_body(code)?;
    }
    if args.devices.len() < 2 {
        let device = args.devices.first().map(String::as_str);
        return print_json_result(&step(&args, device, args.shot.as_deref())?, false);
    }
    let mut ok = true;
    let mut devices = Vec::new();
    for device in &args.devices {
        let shot = args.shot.as_deref().map(|path| named_shot(path, device));
        let mut entry = step(&args, Some(device.as_str()), shot.as_deref())
            .unwrap_or_else(|error| json!({ "ok": false, "error": format!("{error:#}") }));
        ok &= entry["ok"] == true;
        let mut row = json!({
            "device": entry["device"]["name"].as_str().unwrap_or(device),
            "touch": entry["inputCapabilities"]["touch"],
        });
        for key in [
            "viewport",
            "orientation",
            "orientationNote",
            "deviceNote",
            "result",
            "shot",
            "error",
        ] {
            row[key] = entry[key].take();
        }
        devices.push(compact_json(row));
    }
    print_json_result(&json!({ "ok": ok, "devices": devices }), false)
}

fn step(args: &StudioDeviceArgs, device: Option<&str>, shot: Option<&Path>) -> Result<Value> {
    let mut entry = daemon_result(
        op::DEVICE,
        None,
        json!({
            "action": args.action,
            "device": device,
            "orientation": args.orientation,
            "scalingMode": args.scaling_mode,
            "resolution": args.resolution,
            "pixelDensity": args.pixel_density,
            "details": args.details,
            "player": args.player,
        }),
        false,
        Some(&args.bridge),
    )?;
    let client = entry["playRunning"] == true;
    let failed = |entry: &mut Value, error: anyhow::Error| {
        entry["ok"] = json!(false);
        json!({ "error": format!("{error:#}") })
    };
    if let Some(code) = &args.result {
        let measured =
            measure(args, code, client).unwrap_or_else(|error| failed(&mut entry, error));
        entry["result"] = measured;
    }
    if let Some(path) = shot {
        let output = absolute_from_cwd(path.to_path_buf());
        let captured = daemon_result(
            op::SHOT,
            None,
            json!({
                "output": output,
                "client": client,
                "studio": !client,
                "player": args.player,
            }),
            false,
            Some(&args.bridge),
        );
        let captured = match captured {
            Ok(_) => json!(output),
            Err(error) => failed(&mut entry, error),
        };
        entry["shot"] = captured;
    }
    Ok(entry)
}

fn measure(args: &StudioDeviceArgs, code: &str, client: bool) -> Result<Value> {
    let run = daemon_result(
        op::LUAU,
        None,
        json!({
            "code": wait_result_body(code)?,
            "timeout": default_luau_run_timeout(code),
            "client": client,
            "edit": !client,
            "player": args.player,
        }),
        false,
        Some(&args.bridge),
    )?;
    let value = &run["results"][0];
    Ok(if crate::app::output::compact_text_output() {
        result_text::compact_value(value)
    } else {
        value.clone()
    })
}

fn named_shot(path: &Path, device: &str) -> PathBuf {
    let name = device
        .to_ascii_lowercase()
        .replace('+', " plus")
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .unwrap_or(std::ffi::OsStr::new("png"))
        .to_string_lossy();
    path.with_file_name(format!("{stem}-{name}.{extension}"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use tungstenite::{Message, WebSocket, protocol::Role};

    use super::*;
    use crate::app::output::{CaptureMode, capture_json_output, capture_output};
    use crate::cli::TestPlayArgs;
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, play_info};

    type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    fn studio(answer: fn(&str, &Value) -> Value, playing: bool) -> (BridgeServer, Calls) {
        let bridge = fixture();
        let calls = Calls::default();
        let mut runtimes = vec![edit_info("edit", 20)];
        if playing {
            runtimes.push(play_info(
                "client",
                "edit",
                BRIDGE_ROLE_PLAY_CLIENT,
                "Ann",
                20,
            ));
        }
        for info in runtimes {
            let runtime = info.runtime_id.clone();
            let stream = connect(&bridge, 0, info);
            let calls = Arc::clone(&calls);
            thread::spawn(move || {
                let mut peer = WebSocket::from_raw_socket(stream, Role::Client, None);
                while let Ok(message) = peer.read() {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    let result = if request["method"] == "deviceSimulator" {
                        let params = request["params"].clone();
                        let result = answer(&runtime, &params);
                        calls.lock().unwrap().push((runtime.clone(), params));
                        result
                    } else {
                        json!({ "ok": true, "running": playing, "starting": false })
                    };
                    let answer = json!({ "id": request["id"], "ok": true, "result": result });
                    if peer.send(Message::Text(answer.to_string().into())).is_err() {
                        break;
                    }
                }
            });
        }
        (bridge, calls)
    }

    fn switched(_: &str, _: &Value) -> Value {
        json!({
            "ok": true,
            "simulating": true,
            "viewport": { "width": 749, "height": 381 },
            "configuration": { "action": "set", "device": "iphone_16_pro" },
        })
    }

    #[test]
    fn a_running_client_switches_once_edit_knows_what_to_restore() {
        let (bridge, calls) = studio(switched, true);
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        let switched = run(&bridge, "edit", None, request, false).unwrap();
        assert_eq!(switched["viewport"]["width"], 749);
        assert!(switched.get("configuration").is_none());
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0],
            ("edit".to_string(), json!({ "action": "session" }))
        );
        assert_eq!(calls[1].0, "client");
        assert_eq!(calls[1].1["device"], "iPhone 16 Pro");
        assert_eq!(calls[2].0, "edit");
        assert_eq!(calls[2].1["current"]["device"], "iphone_16_pro");
    }

    #[test]
    fn a_session_renium_did_not_start_keeps_its_device() {
        let (bridge, calls) = studio(
            |_, params| {
                if params["action"] == "session" {
                    json!({ "ok": false, "error": "Renium did not start this Play session" })
                } else {
                    json!({ "ok": true, "viewport": { "width": 749, "height": 381 } })
                }
            },
            true,
        );
        let status = device_request("status", None, None, None);
        assert_eq!(
            run(&bridge, "edit", None, status, false).unwrap()["viewport"]["width"],
            749
        );
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        let error = run(&bridge, "edit", None, request, false).unwrap_err();
        assert!(format!("{error:#}").contains("did not start"), "{error:#}");
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, "edit");
    }

    #[test]
    fn a_launch_device_that_failed_is_taken_back() {
        let (bridge, calls) = studio(
            |_, params| {
                if params["action"] == "set" {
                    json!({ "ok": false, "timedOut": true, "error": "timed out" })
                } else {
                    json!({ "ok": true, "simulating": true })
                }
            },
            false,
        );
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        run(&bridge, "edit", None, request, true).unwrap_err();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1["session"], true);
        assert_eq!(calls[1].1["action"], "restore");
    }

    #[test]
    fn every_command_ends_the_simulation_with_the_same_words() {
        let stop = json!({ "action": "stop" });
        for word in ["off", "stop", "none", "clear", "reset", "Off"] {
            let args = StudioDeviceArgs::try_parse_from(["dev", word]).unwrap();
            assert_eq!(args.action, "stop");
            assert_eq!(device_request("set", Some(word), None, None), stop);
            let args = TestPlayArgs::try_parse_from(["test", "--device", word])
                .unwrap()
                .into_play_args();
            assert_eq!(launch_request(&args), Some(stop.clone()));
        }
        assert!(StudioDeviceArgs::try_parse_from(["dev", "iPhone"]).is_err());
    }

    #[test]
    fn several_devices_are_measured_and_captured_in_one_call() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::DEVICE if params["device"] == "Fridge" => Value::Null,
            op::DEVICE if params["device"] == "off" => json!({
                "ok": true, "action": "stop", "playRunning": true, "simulating": false,
            }),
            op::DEVICE => json!({
                "ok": true,
                "action": "set",
                "playRunning": true,
                "simulating": true,
                "device": { "id": "a", "name": params["device"], "form": "Phone" },
                "viewport": { "width": 666, "height": 374 },
                "inputCapabilities": { "touch": true, "mouse": false },
            }),
            op::LUAU => {
                assert_eq!(params["client"], true);
                json!({ "ok": true, "results": [[300, 200]] })
            }
            op::SHOT => {
                assert_eq!(params["client"], true);
                json!({ "ok": true, "path": params["output"] })
            }
            _ => panic!("unexpected operation {operation}"),
        }));
        let sweep = |devices: &[&str]| {
            let mut line = vec!["dev", "set"];
            line.extend(devices);
            line.extend(["--result", "shared.Size", "--shot", "shop.png"]);
            let args = StudioDeviceArgs::try_parse_from(line).unwrap();
            capture_output(CaptureMode::Structured, || command(args))
        };
        let (done, swept, _) = sweep(&["Galaxy Tab A9+", "off"]);
        let (failed, partial, _) = sweep(&["Fridge", "iPhone 7"]);
        crate::daemon::TEST_DAEMON.set(None);

        done.unwrap();
        let mut swept = swept.unwrap();
        for (index, file) in ["shop-galaxy-tab-a9-plus.png", "shop-off.png"]
            .iter()
            .enumerate()
        {
            let shot = swept["devices"][index]["shot"].take();
            assert!(shot.as_str().unwrap().ends_with(file), "{shot}");
        }
        assert_eq!(
            swept,
            json!({ "ok": true, "devices": [
                {
                    "device": "Galaxy Tab A9+",
                    "touch": true,
                    "viewport": { "width": 666, "height": 374 },
                    "result": [300, 200],
                    "shot": null,
                },
                { "device": "off", "result": [300, 200], "shot": null },
            ] })
        );

        assert!(failed.is_err());
        let partial = partial.unwrap();
        assert_eq!(partial["ok"], false);
        assert_eq!(partial["devices"][0]["device"], "Fridge");
        assert!(partial["devices"][0]["error"].is_string());
        assert_eq!(partial["devices"][1]["device"], "iPhone 7");
    }

    #[test]
    fn a_restart_keeps_the_device_and_reports_the_running_client() {
        let mut args = TestPlayArgs::try_parse_from(["test", "--restart", "--keep-open"])
            .unwrap()
            .into_play_args();
        args.session_device = Some(json!({ "action": "set", "device": "iphone_7" }));
        assert_eq!(launch_request(&args), args.session_device);
        args.session_device = None;
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::PLAY_STOP => json!({
                "ok": true,
                "action": "stop",
                "sessionDevice": { "action": "set", "device": "samsung_galaxy_a06" },
            }),
            op::PLAY_START => {
                assert_eq!(params["sessionDevice"]["device"], "samsung_galaxy_a06");
                json!({
                    "ok": true,
                    "device": {
                        "device": { "name": "Samsung Galaxy A06" },
                        "deviceNote": "This Studio has no Galaxy S24",
                    },
                })
            }
            op::DEVICE => {
                assert_eq!(params["action"], "status");
                json!({
                    "ok": true,
                    "action": "status",
                    "viewport": { "width": 705, "height": 338 },
                    "orientation": "Landscape",
                })
            }
            op::WAIT => json!({ "ok": true }),
            _ => Value::Null,
        }));
        let output = capture_json_output(|| start_stop_play_command(args));
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            output.unwrap()["device"],
            json!({
                "viewport": { "width": 705, "height": 338 },
                "orientation": "Landscape",
                "deviceNote": "This Studio has no Galaxy S24",
            })
        );
    }
}
