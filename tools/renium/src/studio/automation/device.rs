use super::*;
use crate::cli::StudioDeviceArgs;
use crate::studio::native::serializer::disconnect_gamepad_runtimes;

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

pub(super) fn resolution(raw: &str) -> Result<(u32, u32)> {
    let normalized = raw.trim().to_ascii_lowercase().replace('×', "x");
    match normalized.as_str() {
        "4k" | "2160p" => return Ok((3840, 2160)),
        "1440p" => return Ok((2560, 1440)),
        "1080p" => return Ok((1920, 1080)),
        "720p" => return Ok((1280, 720)),
        _ => {}
    }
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
    // A size stands for a computer's screen, drawn whole whatever the window has.
    let screen = device.and_then(|name| resolution(name).ok());
    let (width, height) = screen.unzip();
    compact_json(json!({
        "action": action,
        "device": screen.map_or(device, |_| Some("hd_1080")),
        "orientation": orientation,
        "scalingMode": scaling_mode.or(screen.map(|_| "actual")),
        "width": width,
        "height": height,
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

pub(super) fn close_toolbar(
    bridge: &BridgeServer,
    target: BridgeTarget,
    runtime: &str,
) -> Result<()> {
    let pid = bridge.studio_pid_for_runtime(target, runtime)?;
    let status = |closed: bool| {
        let request = json!({ "action": "capture-status", "closed": closed });
        call(bridge, target, runtime, request)
    };
    if status(false)?["keepsBar"] != true && input_inject::close_device_emulator_toolbar(pid)? {
        status(true)?;
    }
    Ok(())
}

fn close_stopped_toolbar(
    bridge: &BridgeServer,
    target: BridgeTarget,
    runtime: &str,
    answer: &mut Value,
) -> Result<()> {
    if answer["action"] == "stop" && answer["alreadyStopped"] != true {
        close_toolbar(bridge, target, runtime)?;
        let read = json!({ "action": "status", "includeSettle": true });
        answer["viewport"] = call(bridge, target, runtime, read)?["viewport"].take();
    }
    Ok(())
}

/// Connects a console's gamepad, and takes it away with the console. Returns
/// whether there is one now.
fn follow(bridge: &BridgeServer, target: BridgeTarget, runtime: &str, answer: &mut Value) -> bool {
    // Until then Studio gives the device a keyboard and a mouse.
    if answer["device"].is_object()
        && let Ok(pid) = bridge.studio_pid_for_runtime(target, runtime)
    {
        crate::studio::bridge::await_calls(pid);
    }
    if answer["device"]["form"] != "Console" {
        let mut runtimes = vec![runtime.to_owned()];
        // An ordinary Play has the gamepad of its Edit window.
        let info = bridge.cached_bridge_info_for_runtime(target, runtime);
        runtimes.extend(info.ok().map(|info| info.launch_edit_runtime_id.clone()));
        disconnect_gamepad_runtimes(&runtimes);
        return false;
    }
    let connected = input::connect_gamepad(bridge, target, runtime);
    if let Err(error) = &connected {
        answer["gamepadNote"] = json!(format!("The console has no gamepad: {error:#}"));
    }
    connected.is_ok()
}

fn play_clients(bridge: &BridgeServer, edit: &str, player: Option<&str>) -> Result<Vec<Value>> {
    let mut clients = PlayState::read(bridge, edit, None)?.running;
    if clients.is_empty() {
        return Ok(clients);
    }
    clients.retain(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT);
    if let Some(player) = player {
        let named = bridge
            .play_runtime_for_request(BridgeTarget::Client, Some(player), edit)
            .with_context(|| {
                let known = bridge.play_runtimes(BridgeTarget::Client, Some(edit));
                bridge.no_client(&known, Some(player))
            })?;
        clients.retain(|client| client["runtimeId"] == named);
    }
    anyhow::ensure!(
        !clients.is_empty(),
        "This Play session has no client to simulate a device on. Retry once `rbx cs` lists one; a Run session never has one, `rbx play -r --mode play --device NAME` starts one that does"
    );
    Ok(clients)
}

/// The answer of each of these clients, all asked at once.
pub(super) fn each_client(
    bridge: &BridgeServer,
    clients: &[Value],
    ask: impl Fn(&str) -> Result<Value> + Sync,
) -> Vec<Result<Value>> {
    let ask = &ask;
    let lease = &bridge.active_request_lease();
    thread::scope(|scope| {
        let workers = clients
            .iter()
            .map(|client| {
                scope.spawn(crate::studio::bridge::for_request(move || {
                    let _lease = bridge.inherit_request_lease(lease.clone())?;
                    ask(client["runtimeId"].as_str().unwrap_or_default())
                }))
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("a client request panicked"))
            .collect()
    })
}

fn row(mut answer: Value, device: &str) -> Value {
    let mut row = json!({
        "device": answer["device"]["name"].as_str().unwrap_or(device),
        "touch": answer["inputCapabilities"]["touch"],
    });
    for key in [
        "viewport",
        "orientation",
        "orientationNote",
        "deviceNote",
        "clients",
        "stillMoving",
        "read",
        "result",
        "shot",
        "looksWrong",
        "languages",
        "error",
    ] {
        row[key] = answer[key].take();
    }
    compact_json(row)
}

fn run_on_clients(
    bridge: &BridgeServer,
    edit: &str,
    clients: &[Value],
    request: &Value,
) -> Result<Value> {
    let stops = request["action"] == "stop";
    let switches = stops || request["action"] == "set";
    let session = |current: Value| {
        let request = compact_json(json!({
            "action": "session",
            "current": current,
            "launchNonce": clients.first().map(|client| &client["launchNonce"]),
        }));
        call(bridge, BridgeTarget::Edit, edit, request)
    };
    if switches {
        session(Value::Null)?;
    }
    let mut answers = each_client(bridge, clients, |runtime| {
        let mut answer = call(bridge, BridgeTarget::Client, runtime, request.clone())?;
        close_stopped_toolbar(bridge, BridgeTarget::Client, runtime, &mut answer)?;
        Ok(answer)
    });
    let ok = answers.iter().all(Result::is_ok);
    if switches
        && ok
        && clients.len() == bridge.play_runtimes(BridgeTarget::Client, Some(edit)).len()
        && let Some(Ok(answer)) = answers.first()
    {
        session(answer["configuration"].clone())?;
    }
    if switches {
        for (client, answer) in clients.iter().zip(&mut answers) {
            let runtime = client["runtimeId"].as_str().unwrap_or_default();
            if let Ok(answer) = answer
                && follow(bridge, BridgeTarget::Client, runtime, answer)
            {
                let read = json!({ "action": "status" });
                let status = call(bridge, BridgeTarget::Client, runtime, read);
                answer["inputCapabilities"] = status?["inputCapabilities"].take();
            }
        }
    }
    if answers.len() == 1 || answers.iter().all(Result::is_err) {
        let mut answer = answers.swap_remove(0)?;
        answer["configuration"].take();
        return Ok(compact_json(answer));
    }
    let mut note = Value::Null;
    for answer in answers.iter_mut().flatten() {
        if answer["deviceNote"].is_string() {
            note = answer["deviceNote"].take();
        }
    }
    let rows = clients
        .iter()
        .zip(answers)
        .enumerate()
        .map(|(index, (client, answer))| {
            let mut row = match answer {
                Ok(mut answer) if request["details"] == true => {
                    for key in ["ok", "action", "playRunning", "configuration"] {
                        answer[key].take();
                    }
                    compact_json(answer)
                }
                Ok(answer) => row(answer, "off"),
                Err(error) => json!({ "error": format!("{error:#}") }),
            };
            row["player"] = match client["playerName"].as_str() {
                Some(name) => json!(name),
                None => json!((index + 1).to_string()),
            };
            row
        })
        .collect::<Vec<_>>();
    Ok(compact_json(json!({
        "ok": ok,
        "action": request["action"],
        "playRunning": true,
        "deviceNote": note,
        "clients": rows,
    })))
}

pub(super) fn run(
    bridge: &BridgeServer,
    edit: &str,
    player: Option<&str>,
    request: Value,
) -> Result<Value> {
    if request["action"] != "list" {
        let clients = play_clients(bridge, edit, player)?;
        if !clients.is_empty() {
            return run_on_clients(bridge, edit, &clients, &request);
        }
    }
    if matches!(request["action"].as_str(), Some("set" | "stop")) {
        bridge.choose_device(edit);
    }
    let mut result = call(bridge, BridgeTarget::Edit, edit, request)?;
    let configuration = result["configuration"].take();
    if configuration.is_object() {
        bridge.keep_device(edit, configuration)?;
    }
    close_stopped_toolbar(bridge, BridgeTarget::Edit, edit, &mut result)?;
    if matches!(result["action"].as_str(), Some("set" | "stop")) {
        follow(bridge, BridgeTarget::Edit, edit, &mut result);
    }
    Ok(compact_json(result))
}

pub(super) fn on_every_client(result: Value) -> Result<Value> {
    for row in result["clients"].as_array().into_iter().flatten() {
        if let Some(error) = row["error"].as_str() {
            bail!("{}: {error}", row["player"].as_str().unwrap_or_default());
        }
    }
    Ok(result)
}

/// Applies the device a test starts with, or only looks it up for clients that
/// have a Studio process of their own.
pub(super) fn prepare(
    bridge: &BridgeServer,
    edit: &str,
    device: Option<&Value>,
    own_processes: bool,
) -> Result<Option<Value>> {
    let Some(mut request) = device.cloned() else {
        // A test that somebody ended in Studio takes its console along, but not
        // the gamepad.
        if input::console_gamepad(bridge, edit).is_some() {
            let request = json!({ "action": "status" });
            let mut status = call(bridge, BridgeTarget::Edit, edit, request)?;
            follow(bridge, BridgeTarget::Edit, edit, &mut status);
        }
        return Ok(None);
    };
    let stops = request["action"] == "stop";
    if own_processes {
        if !stops {
            request["action"] = json!("check");
            call(bridge, BridgeTarget::Edit, edit, request)?;
        }
        return Ok(None);
    }
    request["session"] = json!(true);
    bridge.choose_device(edit);
    let applied = call(bridge, BridgeTarget::Edit, edit, request);
    if applied.is_err() {
        let _ = restore(bridge, edit);
    }
    let mut result = applied?;
    if stops {
        close_toolbar(bridge, BridgeTarget::Edit, edit)?;
    }
    follow(bridge, BridgeTarget::Edit, edit, &mut result);
    for key in [
        "ok",
        "action",
        "playRunning",
        "viewport",
        "orientation",
        "configuration",
    ] {
        result[key].take();
    }
    Ok(Some(compact_json(result)))
}

fn enlarge_small_view(bridge: &BridgeServer, client: &Value, screen: &Value) -> Result<()> {
    let view = ["width", "height"].map(|side| screen[side].as_f64().unwrap_or_default());
    anyhow::ensure!(view[1] > 1.0, "its game view is not drawn yet");
    let runtime = client["runtimeId"].as_str().unwrap_or_default();
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Client, runtime)?;
    input_inject::enlarge_small_view(pid, view)?;
    Ok(())
}

pub(super) fn open_clients(
    bridge: &BridgeServer,
    edit: &str,
    clients: &[Value],
    device: Option<&Value>,
    wait: PollWait<'_>,
) -> Result<Option<Value>> {
    if device.is_none() && super::is_windowless(bridge) {
        return Ok(None);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let read = json!({ "action": "status", "includeSettle": true });
    let screens = loop {
        let screens = each_client(bridge, clients, |runtime| {
            call(bridge, BridgeTarget::Client, runtime, read.clone())
        });
        let drawn = screens.iter().all(|screen| {
            screen
                .as_ref()
                .is_ok_and(|screen| screen["viewport"]["height"].as_f64() > Some(1.0))
        });
        let caller_left = bridge
            .active_request_lease()
            .is_some_and(|lease| lease.is_cancelled());
        if drawn || caller_left || Instant::now() >= deadline {
            break screens;
        }
        wait(PLAY_POLL);
    };
    for (client, screen) in clients.iter().zip(screens) {
        let enlarged =
            screen.and_then(|screen| enlarge_small_view(bridge, client, &screen["viewport"]));
        if let Err(error) = enlarged {
            log_global(
                5,
                format_args!(
                    "[renium] the window of {} keeps its size: {error:#}",
                    client["playerName"]
                ),
            );
        }
    }
    let Some(device) = device else {
        return Ok(None);
    };
    let mut result = if device["action"] == "set" {
        on_every_client(run_on_clients(bridge, edit, clients, device)?)?
    } else {
        run_on_clients(bridge, edit, clients, &json!({ "action": "status" }))?
    };
    for key in ["ok", "action", "playRunning"] {
        result[key].take();
    }
    Ok(Some(compact_json(result)))
}

/// Has the Edit window put the device `before` back once the Play in it is
/// over, where that ends before what its client changed is given back.
pub(super) fn restore_after_play(
    bridge: &BridgeServer,
    client: &str,
    before: &Value,
) -> Result<()> {
    let edit = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)?;
    let pid = |target, runtime: &str| bridge.studio_pid_for_runtime(target, runtime);
    if pid(BridgeTarget::Client, client)? != pid(BridgeTarget::Edit, &edit.runtime_id)? {
        return Ok(());
    }
    let request = json!({ "action": "session", "restore": before });
    call(bridge, BridgeTarget::Edit, &edit.runtime_id, request)?;
    Ok(())
}

pub(super) fn restore(bridge: &BridgeServer, edit: &str) -> Result<()> {
    let request = json!({ "action": "restore" });
    let mut restored = call(bridge, BridgeTarget::Edit, edit, request)?;
    follow(bridge, BridgeTarget::Edit, edit, &mut restored);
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
    run(bridge, &edit, player, request)
}

pub(super) fn running(args: &StartStopPlayArgs, launched: &Value) -> Value {
    let status = daemon_control_request(
        op::DEVICE,
        None,
        json!({
            "action": "status",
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
        let mut entry = step(&args, device, args.shot.clone())?;
        if crate::app::output::compact_text_output() {
            entry = short(entry, &args);
        }
        return print_json_result(&entry, false);
    }
    let mut ok = true;
    let mut devices = Vec::new();
    for device in &args.devices {
        let shot = args.shot.as_ref().map(|path| named_shot(path, device));
        let entry = step(&args, Some(device.as_str()), shot)
            .unwrap_or_else(|error| json!({ "ok": false, "error": format!("{error:#}") }));
        ok &= entry["ok"] == true;
        devices.push(row(entry, device));
    }
    print_json_result(&json!({ "ok": ok, "devices": devices }), false)
}

/// What a change of the device leaves on the screen, and the names of a list.
fn short(mut answer: Value, args: &StudioDeviceArgs) -> Value {
    if args.action == "list" && !args.details {
        return answer["devices"].take();
    }
    if !matches!(args.action.as_str(), "set" | "stop") || args.details {
        return answer;
    }
    let failed = answer["ok"] != true;
    let scaling = args
        .scaling_mode
        .as_ref()
        .map(|_| answer["scalingMode"].take());
    let mut short = row(answer, "off");
    if !short["clients"].is_null() {
        short["device"].take();
    }
    short["ok"] = failed.then_some(false).into();
    short["scalingMode"] = scaling.unwrap_or_default();
    compact_json(short)
}

/// The file to keep a picture in, or `None` for one of Renium's own.
type Shot = Option<PathBuf>;

fn step(args: &StudioDeviceArgs, device: Option<&str>, shot: Option<Shot>) -> Result<Value> {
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
    let screen = device.filter(|name| resolution(name).is_ok());
    let client = entry["playRunning"] == true;
    let mut ok = entry["ok"] == true;
    if let Some(name) = screen.filter(|_| entry["device"].is_object()) {
        entry["device"]["name"] = json!(name);
    }
    if let Some(rows) = entry.get_mut("clients").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter(|row| row["error"].is_null()) {
            let player = row["player"].as_str().unwrap_or_default().to_string();
            let shot = shot.as_ref().map(|path| named_shot(path, &player));
            ok &= look(args, row, client, Some(&player), shot);
        }
    } else {
        ok &= look(args, &mut entry, client, args.player.as_deref(), shot);
    }
    entry["ok"] = json!(ok);
    Ok(entry)
}

fn look(
    args: &StudioDeviceArgs,
    entry: &mut Value,
    client: bool,
    player: Option<&str>,
    shot: Option<Shot>,
) -> bool {
    let mut ok = true;
    let mut failed = |error: anyhow::Error| {
        ok = false;
        json!({ "error": format!("{error:#}") })
    };
    let switched = matches!(args.action.as_str(), "set" | "stop");
    let mut still = args.screen.no_settle;
    if client && args.screen.asks(switched || args.result.is_some()) || !args.screen.read.is_empty()
    {
        let request = args.screen.request(json!(player));
        let screen = daemon_result(op::UI, None, request, false, Some(&args.bridge));
        still |= screen.is_ok() && args.result.is_none();
        add_screen(entry, screen, &args.screen);
    }
    if let Some(code) = &args.result {
        entry["result"] = measure(args, code, client, player).unwrap_or_else(&mut failed);
    }
    if let Some(path) = shot.or_else(|| args.preview.as_ref().map(|_| None)) {
        entry["shot"] = daemon_result(
            op::SHOT,
            None,
            json!({
                "output": path.map(absolute_from_cwd),
                "client": client,
                "studio": !client,
                "player": player,
                "noSettle": still,
                "preview": args.preview,
                "languages": args.languages,
            }),
            false,
            Some(&args.bridge),
        )
        .map_or_else(&mut failed, |mut shot| {
            entry["looksWrong"] = shot["looksWrong"].take();
            if let Some(languages) = shot.get_mut("languages") {
                entry["languages"] = languages.take();
            }
            shot["path"].take()
        });
    } else if client && args.action == "set" {
        let screen = daemon_result(
            op::UI,
            None,
            json!({ "path": "PlayerGui", "depth": 0, "limit": 1, "player": player }),
            false,
            Some(&args.bridge),
        );
        entry["looksWrong"] = match screen {
            Ok(mut screen) => screen["looksWrong"].take(),
            Err(error) => json!([format!("could not look at the screen: {error:#}")]),
        };
    }
    if entry["looksWrong"].is_null()
        && let Some(entry) = entry.as_object_mut()
    {
        entry.remove("looksWrong");
    }
    ok
}

fn measure(
    args: &StudioDeviceArgs,
    code: &str,
    client: bool,
    player: Option<&str>,
) -> Result<Value> {
    let run = daemon_result(
        op::LUAU,
        None,
        json!({
            "code": wait_result_body(code)?,
            "timeout": default_luau_run_timeout(code),
            "client": client,
            "edit": !client,
            "player": player,
        }),
        false,
        Some(&args.bridge),
    )?;
    let value = returned_value(&run);
    Ok(if crate::app::output::compact_text_output() {
        result_text::compact_value(&value)
    } else {
        value
    })
}

fn named_shot(path: &Shot, device: &str) -> Shot {
    let path = path.as_ref()?;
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
    Some(path.with_file_name(format!("{stem}-{name}.{extension}")))
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use tungstenite::{Message, WebSocket, protocol::Role};

    use super::*;
    use crate::app::output::{CaptureMode, capture_json_output, capture_output};
    use crate::cli::TestPlayArgs;
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, play_info};

    pub(in crate::studio::automation) type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    /// A Studio whose runtimes take device and camera requests.
    pub(in crate::studio::automation) fn studio(
        answer: fn(&str, &Value) -> Value,
        players: &[&str],
    ) -> (BridgeServer, Calls) {
        let bridge = fixture();
        let calls = Calls::default();
        let playing = !players.is_empty();
        let mut runtimes = vec![edit_info("edit", 20)];
        for player in players {
            let runtime = player.to_ascii_lowercase();
            runtimes.push(play_info(
                &runtime,
                "edit",
                BRIDGE_ROLE_PLAY_CLIENT,
                player,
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
                    let method = request["method"].as_str();
                    let result = if matches!(method, Some("deviceSimulator" | "cameraCapture")) {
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
            "device": { "name": "iPhone 16 Pro" },
            "viewport": { "width": 749, "height": 381 },
            "configuration": { "action": "set", "device": "iphone_16_pro" },
        })
    }

    fn row_of(player: &str) -> Value {
        json!({
            "player": player,
            "device": "iPhone 16 Pro",
            "viewport": { "width": 749, "height": 381 },
        })
    }

    #[test]
    fn a_device_answers_with_what_is_on_the_screen_now() {
        let args = |args: &[&str]| StudioDeviceArgs::parse_from(["dev"].iter().chain(args));
        let answer = json!({
            "ok": true,
            "action": "set",
            "device": { "name": "iPhone 16 Pro", "id": "iphone_16_pro" },
            "viewport": { "width": 749, "height": 381 },
            "scalingMode": "fit",
            "devices": ["a", "b"],
        });
        let told = |given: &[&str], answer: &Value| short(answer.clone(), &args(given));
        let screen =
            json!({ "device": "iPhone 16 Pro", "viewport": { "width": 749, "height": 381 } });
        assert_eq!(told(&["set", "iPhone 16 Pro"], &answer), screen);
        let scaled = told(&["set", "x", "--scaling", "fit"], &answer);
        assert_eq!(scaled["scalingMode"], "fit");
        assert_eq!(told(&["list"], &answer), json!(["a", "b"]));
        for whole in [
            &["status"][..],
            &["set", "x", "--details"],
            &["list", "--details"],
        ] {
            assert_eq!(told(whole, &answer), answer, "{whole:?}");
        }
        assert_eq!(
            told(&["off"], &json!({ "ok": true })),
            json!({ "device": "off" })
        );
        let failed = json!({ "ok": false, "error": "no", "clients": [{ "player": "Ann" }] });
        let wanted = json!({ "ok": false, "error": "no", "clients": [{ "player": "Ann" }] });
        assert_eq!(told(&["set", "x"], &failed), wanted);
    }

    /// A Studio that has just opened the place gets the one of before back a
    /// moment later.
    #[test]
    fn a_chosen_device_is_not_replaced_by_the_one_of_before() {
        let set = || device_request("set", Some("iPhone 16 Pro"), None, None);
        let stop = || device_request("stop", None, None, None);
        for (request, chooses) in [
            (set(), true),
            (stop(), true),
            (json!({ "action": "status" }), false),
            (json!({ "action": "list" }), false),
        ] {
            let (bridge, _calls) = studio(
                |_, params| json!({ "ok": true, "action": params["action"], "alreadyStopped": true }),
                &[],
            );
            run(&bridge, "edit", None, request.clone()).unwrap();
            assert_eq!(bridge.is_device_settled("edit"), chooses, "{request}");
        }
        for own_processes in [false, true] {
            let (bridge, _calls) = studio(switched, &[]);
            prepare(&bridge, "edit", Some(&set()), own_processes).unwrap();
            assert_eq!(bridge.is_device_settled("edit"), !own_processes);
        }
    }

    #[test]
    fn a_device_takes_a_density_above_zero_and_a_size_with_two_sides() {
        let (bridge, calls) = studio(switched, &[]);
        let set = |given: &[&str]| {
            let args = ["dev", "set", "x"].iter().chain(given);
            result(&StudioDeviceArgs::parse_from(args), &bridge).map_err(|error| error.to_string())
        };
        for given in ["0", "-1", "NaN"] {
            let density = format!("--pixel-density={given}");
            let refused = set(&[&density]).unwrap_err();
            assert!(refused.contains("greater than zero"), "{given}: {refused}");
        }
        assert!(set(&["--resolution", "800"]).is_err());
        assert!(calls.lock().unwrap().is_empty());
        set(&["--resolution", "800x600", "--pixel-density", "320"]).unwrap();
        let asked = calls.lock().unwrap().pop().unwrap();
        assert_eq!(asked.0, "edit");
        let asked = ["width", "height", "pixelDensity"].map(|key| asked.1[key].as_f64());
        assert_eq!(asked, [Some(800.0), Some(600.0), Some(320.0)]);
    }

    #[test]
    fn only_the_edit_window_of_the_same_studio_gives_its_device_back() {
        let (bridge, calls) = studio(switched, &["Ann"]);
        let before = json!({ "device": "iphone_16_pro" });
        restore_after_play(&bridge, "ann", &before).unwrap();
        let asked = calls.lock().unwrap().pop().unwrap();
        let wanted = json!({ "action": "session", "restore": before });
        assert_eq!(asked, ("edit".to_string(), wanted));
        crate::studio::bridge::routing_tests::runs_in(&bridge, 0, "ann", 1);
        restore_after_play(&bridge, "ann", &before).unwrap();
        assert!(calls.lock().unwrap().is_empty(), "a window of its own");

        let (bridge, calls) = studio(|_, _| json!({ "ok": true, "keepsBar": true }), &[]);
        close_toolbar(&bridge, BridgeTarget::Edit, "edit").unwrap();
        let asked = json!({ "action": "capture-status", "closed": false });
        assert_eq!(*calls.lock().unwrap(), [("edit".to_string(), asked)]);
    }

    #[test]
    fn a_running_client_switches_once_edit_knows_what_to_restore() {
        let (bridge, calls) = studio(switched, &["Ann"]);
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        let switched = run(&bridge, "edit", None, request).unwrap();
        assert_eq!(switched["viewport"]["width"], 749);
        assert!(switched.get("configuration").is_none());
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0],
            (
                "edit".to_string(),
                json!({ "action": "session", "launchNonce": "launch-edit" })
            )
        );
        assert_eq!(calls[1].0, "ann");
        assert_eq!(calls[1].1["device"], "iPhone 16 Pro");
        assert_eq!(calls[2].0, "edit");
        assert_eq!(calls[2].1["current"]["device"], "iphone_16_pro");
    }

    #[test]
    fn every_client_switches_and_answers_with_its_own_screen() {
        let (bridge, calls) = studio(
            |runtime, params| {
                if runtime == "bob" && params["device"] == "Fridge" {
                    json!({ "ok": false, "error": "Unknown device 'Fridge'" })
                } else {
                    switched(runtime, params)
                }
            },
            &["Bob", "Ann"],
        );
        let taken = || std::mem::take(&mut *calls.lock().unwrap());
        let set = |name, player| {
            let request = device_request("set", Some(name), None, None);
            run(&bridge, "edit", player, request).unwrap()
        };

        assert_eq!(
            set("iPhone 16 Pro", None),
            json!({
                "ok": true,
                "action": "set",
                "playRunning": true,
                "clients": [row_of("Ann"), row_of("Bob")],
            })
        );
        let mut asked = taken();
        assert_eq!(
            asked.pop().unwrap().1["current"]["device"],
            "iphone_16_pro",
            "a restart keeps the device all clients show"
        );
        asked.sort_by(|left, right| left.0.cmp(&right.0));
        let runtimes = asked.iter().map(|(runtime, _)| runtime.as_str());
        assert_eq!(runtimes.collect::<Vec<_>>(), ["ann", "bob", "edit"]);

        let one = set("iPhone 16 Pro", Some("2"));
        assert_eq!(one["device"]["name"], "iPhone 16 Pro");
        let asked = taken();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[1].0, "bob");

        let partly = set("Fridge", None);
        assert_eq!(partly["ok"], false);
        assert_eq!(partly["clients"][0], row_of("Ann"));
        assert_eq!(partly["clients"][1]["player"], "Bob");
        assert!(
            partly["clients"][1]["error"]
                .as_str()
                .unwrap()
                .contains("Fridge")
        );
        assert!(
            taken()
                .iter()
                .all(|(_, params)| params["current"].is_null())
        );

        let status = device_request("status", None, None, None);
        let status = run(&bridge, "edit", None, status).unwrap();
        assert_eq!(status["clients"], json!([row_of("Ann"), row_of("Bob")]));
    }

    #[test]
    fn a_size_is_a_screen_that_is_drawn_whole() {
        let of = |name| device_request("set", Some(name), None, None);
        let screen = |width, height| json!({"action": "set", "device": "hd_1080", "scalingMode": "actual", "width": width, "height": height});
        assert_eq!(of("1440p"), screen(2560, 1440));
        assert_eq!(of("4k"), screen(3840, 2160));
        assert_eq!(of("1920x1200"), screen(1920, 1200));
        assert_eq!(
            of("iPhone 7"),
            json!({"action": "set", "device": "iPhone 7"})
        );
        let fitted = device_request("set", Some("1440p"), None, Some("fit"));
        assert_eq!(fitted["scalingMode"], "fit");
    }

    #[test]
    fn clients_with_their_own_windows_start_on_the_device() {
        let (bridge, calls) = studio(
            |runtime, params| {
                if runtime == "bob" && params["device"] == "Fridge" {
                    return json!({ "ok": false, "error": "SetDeviceAsync failed" });
                }
                let mut answer = switched(runtime, params);
                answer["deviceNote"] = json!("iPhone 16 Pro has the closest screen");
                answer["settleSeconds"] = json!(2.5);
                answer
            },
            &["Ann", "Bob"],
        );
        let taken = || std::mem::take(&mut *calls.lock().unwrap());
        let request = device_request("set", Some("iPhone 17 Pro"), None, None);
        assert_eq!(
            prepare(&bridge, "edit", Some(&request), true).unwrap(),
            None
        );
        let mut looked_up = request.clone();
        looked_up["action"] = json!("check");
        assert_eq!(taken(), [("edit".to_string(), looked_up)]);

        let clients = play_clients(&bridge, "edit", None).unwrap();
        let waited = Mutex::new(Vec::new());
        let open = |device: Option<&Value>| {
            open_clients(&bridge, "edit", &clients, device, &|time| {
                waited.lock().unwrap().push(time);
            })
        };
        assert_eq!(
            open(Some(&request)).unwrap(),
            Some(json!({
                "deviceNote": "iPhone 16 Pro has the closest screen",
                "clients": [row_of("Ann"), row_of("Bob")],
            }))
        );
        assert!(
            waited.lock().unwrap().is_empty(),
            "a new window takes its device at once"
        );
        let mut asked = taken();
        assert_eq!(asked.pop().unwrap().1["current"]["device"], "iphone_16_pro");
        asked.retain(|(_, params)| params["action"] == "set");
        asked.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            asked,
            [
                ("ann".to_string(), request.clone()),
                ("bob".to_string(), request)
            ]
        );

        let refused = device_request("set", Some("Fridge"), None, None);
        let error = format!("{:#}", open(Some(&refused)).unwrap_err());
        assert!(error.contains("Bob: SetDeviceAsync failed"), "{error}");
        taken();
        assert!(open(Some(&json!({ "action": "stop" }))).unwrap().unwrap()["clients"].is_array());
        assert_eq!(open(None).unwrap(), None);
        assert!(
            taken()
                .iter()
                .all(|(_, params)| params["action"] == "status")
        );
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
            &["Ann"],
        );
        let status = device_request("status", None, None, None);
        assert_eq!(
            run(&bridge, "edit", None, status).unwrap()["viewport"]["width"],
            749
        );
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        let error = run(&bridge, "edit", None, request).unwrap_err();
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
            &[],
        );
        let request = device_request("set", Some("iPhone 16 Pro"), None, None);
        prepare(&bridge, "edit", Some(&request), false).unwrap_err();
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
            op::UI => {
                assert_eq!(params["noSettle"], false);
                json!({ "ok": true, "stillMoving": ["Main.Timer"] })
            }
            op::LUAU => {
                assert_eq!(params["client"], true);
                json!({ "ok": true, "results": [[300, 200]] })
            }
            op::SHOT => {
                assert_eq!(params["client"], true);
                assert_eq!(params["preview"], "Shop");
                assert_eq!(params["languages"], json!(["de", "ar"]));
                let tablet = params["output"].as_str().unwrap().contains("galaxy");
                let wrong = tablet.then_some(["Shop: 9 px off the left of the screen"]);
                json!({
                    "ok": true, "path": params["output"], "looksWrong": wrong,
                    "languages": tablet.then_some(json!({ "de": ["Shop: too long"], "ar": "nothing wrong" })),
                })
            }
            _ => panic!("unexpected operation {operation}"),
        }));
        let sweep = |devices: &[&str]| {
            let mut line = vec!["dev", "set"];
            line.extend(devices);
            line.extend([
                "--result",
                "shared.Size",
                "--shot",
                "shop.png",
                "--preview",
                "Shop",
                "--language",
                "de,ar",
            ]);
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
                    "stillMoving": ["Main.Timer"],
                    "result": [300, 200],
                    "shot": null,
                    "looksWrong": ["Shop: 9 px off the left of the screen"],
                    "languages": { "de": ["Shop: too long"], "ar": "nothing wrong" },
                },
                {
                    "device": "off",
                    "stillMoving": ["Main.Timer"],
                    "result": [300, 200],
                    "shot": null,
                },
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
    fn a_device_without_a_picture_still_tells_what_looks_wrong_there() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::DEVICE => json!({ "ok": true, "action": "set", "playRunning": true }),
            op::UI if params["path"].is_null() => json!({ "ok": true }),
            op::UI if params["player"] == "2" => Value::Null,
            op::UI => {
                assert_eq!(params["path"], "PlayerGui");
                json!({ "ok": true, "looksWrong": ["Shop.Close: 20x20 px, too small to tap"] })
            }
            _ => panic!("unexpected operation {operation}"),
        }));
        let wrong = |player| {
            let line = ["dev", "set", "iPhone 7", "-p", player];
            let args = StudioDeviceArgs::try_parse_from(line).unwrap();
            let (_, output, _) = capture_output(CaptureMode::Structured, || command(args));
            output.unwrap()["looksWrong"].take()
        };
        assert_eq!(
            wrong("1"),
            json!(["Shop.Close: 20x20 px, too small to tap"])
        );
        let unseen = wrong("2")[0].as_str().unwrap().to_string();
        assert!(unseen.starts_with("could not look at the screen: "));
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_device_is_measured_and_captured_on_every_client() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::DEVICE => json!({
                "ok": true,
                "action": "set",
                "playRunning": true,
                "clients": [{ "player": "Ann" }, { "player": "Bob" }],
            }),
            op::UI => json!({ "ok": true }),
            op::LUAU => json!({ "ok": true, "results": [params["player"]] }),
            op::SHOT if params["player"] == "Bob" => Value::Null,
            op::SHOT => json!({ "ok": true, "path": params["output"] }),
            _ => panic!("unexpected operation {operation}"),
        }));
        let line = ["dev", "set", "iPhone 7", "--result", "1", "--shot", "a.png"];
        let args = StudioDeviceArgs::try_parse_from(line).unwrap();
        let (done, output, _) = capture_output(CaptureMode::Structured, || command(args));
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::DEVICE => json!({ "ok": true, "action": "set", "playRunning": true }),
            op::UI => json!({ "ok": true }),
            _ => {
                assert!(params["output"].is_null());
                assert_eq!(params["noSettle"], true, "the screen was waited for once");
                json!({ "ok": true, "path": "renium/shot.png" })
            }
        }));
        let args = StudioDeviceArgs::try_parse_from(["dev", "set", "A06", "--shot"]).unwrap();
        let (_, unnamed, _) = capture_output(CaptureMode::Structured, || command(args));
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(unnamed.unwrap()["shot"], "renium/shot.png");
        assert!(done.is_err());
        let output = output.unwrap();
        assert_eq!(output["ok"], false);
        let [ann, bob] = [&output["clients"][0], &output["clients"][1]];
        assert_eq!([&ann["result"], &bob["result"]], ["Ann", "Bob"]);
        assert!(ann["shot"].as_str().unwrap().ends_with("a-ann.png"));
        assert!(bob["shot"]["error"].is_string());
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
                assert!(params["player"].is_null(), "every client is asked");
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
