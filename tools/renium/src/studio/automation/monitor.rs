mod repeat;

use super::*;
use crate::studio::native::serializer::with_texture_memory;
use crate::system::LockRecover;
use anyhow::ensure;
use clap::Args;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::studio::{fps, headless};

#[derive(Args)]
pub(crate) struct MonitorArgs {
    #[arg(default_value = "snapshot", value_parser = ["snapshot", "start", "stop", "scene", "assets", "network", "heap", "analyze", "compare"])]
    action: String,
    #[arg(
        value_name = "FILE",
        help = "Saved captures, .gprx or the .x.html of a phone or server: one for analyze; for compare two or more, in turns of A and B"
    )]
    files: Vec<PathBuf>,
    #[arg(
        long,
        help = "Measure for 0.1–120 seconds and answer; `start` returns at once instead (10 seconds by default)"
    )]
    seconds: Option<f64>,
    #[arg(
        long,
        value_name = "LUAU",
        requires = "b",
        requires = "seconds",
        help = "Compare two variants while measuring: this Luau switches to A, --b to B; they take turns and A stays"
    )]
    a: Option<String>,
    #[arg(long, value_name = "LUAU", requires = "a")]
    b: Option<String>,
    #[arg(
        long,
        value_name = "MS",
        default_value_t = 16.7,
        help = "How long a frame may take: 16.7 is 60 a second"
    )]
    budget: f64,
    #[arg(
        long,
        num_args = 2,
        value_names = ["N", "LUAU"],
        allow_hyphen_values = true,
        conflicts_with_all = ["action", "files", "seconds", "capture", "out"],
        help = "Run this N times, one a frame, and name what grew with the runs: instances, Luau objects, memory and time of scripts, on the server too"
    )]
    repeat: Vec<String>,
    #[arg(
        long,
        help = "Entries in each list, 1–50: 10 by default, 5 in heap and with --repeat"
    )]
    top: Option<usize>,
    #[arg(long, help = "analyze: one frame, by the number the lists give")]
    frame: Option<u32>,
    #[arg(
        long,
        help = "analyze: scopes whose name holds this, with callers and contents; * wildcard, | alternatives"
    )]
    scope: Option<String>,
    #[arg(
        long,
        help = "analyze: threads whose name holds this, e.g. main or workers"
    )]
    thread: Option<String>,
    #[arg(
        long,
        help = "analyze: counters whose path holds this, e.g. memorygpu/"
    )]
    counter: Option<String>,
    #[arg(long, help = "Capture to stop; without it the latest of that runtime")]
    capture: Option<String>,
    #[arg(short, long, conflicts_with = "server", help = "Measure a play client")]
    player: Option<String>,
    #[arg(long, help = "Measure the play server; default is Edit mode")]
    server: bool,
    #[arg(
        long,
        help = "File to keep: the capture as .gprx, or the JSON of heap, or of analyze with every frame"
    )]
    out: Option<PathBuf>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Parameters {
    action: String,
    capture_id: Option<String>,
    seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top: Option<usize>,
    player: Option<String>,
    #[serde(default)]
    server: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<PathBuf>,
    /// Whether a client joined while Edit recorded, and says what it got when.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    join: bool,
    /// Whether Studio without a window draws while it records. Unless this says
    /// so it does where a graphics card draws.
    #[serde(skip_serializing_if = "Option::is_none")]
    draw: Option<bool>,
    /// Whether `start` only times scripts and makes no recording.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    scripts_only: bool,
    /// The process that stops the recording itself. Once it has ended, the next
    /// recording takes the place of this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped_by: Option<u32>,
}

/// Which process stops the recording of a runtime.
static STOPPED_BY: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());

/// How long the plugin records when `start` names no `--seconds`.
const DEFAULT_SECONDS: f64 = 10.0;
/// Studio answers a heap request within HeapProfilerTimeoutSeconds (20 s)
/// and the plugin gives up at 30 s; the bridge waits a little longer.
const HEAP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(45);
/// The plugin gives the MicroProfiler 5 s to finish a recording, the script
/// profiler 2 s to report and the game 1 s to say its Luau memory.
const ENDED_CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);
/// Finding the users of every asset takes as long as the place is large.
const ASSETS_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `scene` hides one thing after the other, and how long all of it may
/// take: a little more than the chunk gives itself.
const SCENE_SECONDS: f64 = 15.0;
const SCENE_LONGEST_SECONDS: f64 = 115.0;
pub(super) const NO_CARD: &str = "this computer has no graphics card, and how long the processor takes to draw says nothing about a player's computer";
const PAGE_BYTES: u64 = 3 * 1024 * 1024;
const PAGES_AT_ONCE: usize = 4;

impl Parameters {
    fn validate(&self) -> Result<()> {
        if !matches!(
            self.action.as_str(),
            "snapshot" | "start" | "stop" | "heap" | "assets"
        ) {
            bail!("Unknown performance action");
        }
        if self.action == "heap" && self.player.is_none() && !self.server {
            bail!(
                "Luau heap snapshots come from a running Play session: pass --server or --player"
            );
        }
        ensure!(
            (self.action == "heap") == self.target.is_some(),
            "Only heap carries a target"
        );
        if self
            .seconds
            .is_some_and(|s| !s.is_finite() || !(0.1..=120.0).contains(&s))
            || self.seconds.is_some() && self.action != "start"
        {
            bail!(
                "--seconds takes 0.1–120, as `rbx perf --seconds N` (measures and answers) or `rbx perf start --seconds N` (returns at once)"
            );
        }
        if self
            .capture_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 128 || self.action != "stop")
        {
            bail!("--capture takes the ID that start returned, and goes with stop");
        }
        if self.top.is_some_and(|top| !(1..=50).contains(&top)) {
            bail!("--top takes 1–50");
        }
        if self.player.is_some() && self.server
            || self
                .player
                .as_ref()
                .is_some_and(|p| p.trim().is_empty() || p == "0")
        {
            bail!("Select either a play client (--player) or --server");
        }
        if let Some(path) = &self.output_path {
            ensure!(
                matches!(self.action.as_str(), "stop" | "heap") && path.is_absolute(),
                "Only captures and heap reports accept an absolute output path"
            );
        }
        Ok(())
    }
}

pub(crate) fn command(args: MonitorArgs) -> Result<()> {
    let question = super::microprofiler::Question {
        frame: args.frame,
        top: args.top.unwrap_or(10),
        scope: args.scope.as_deref(),
        thread: args.thread.as_deref(),
        counter: args.counter.as_deref(),
        budget: args.budget,
        ..Default::default()
    };
    if matches!(args.action.as_str(), "analyze" | "compare") {
        if args.capture.is_some() || args.seconds.is_some() || args.player.is_some() || args.server
        {
            bail!(
                "{} reads saved captures offline; live capture options do not apply",
                args.action
            );
        }
        let result = if args.action == "compare" {
            super::microprofiler::compare(&args.files, args.budget)?
        } else {
            let [path] = args.files.as_slice() else {
                bail!("analyze takes one capture, as in `rbx perf analyze FILE.gprx`");
            };
            super::microprofiler::analyze(path, question, args.out.as_deref())?
        };
        return print_tables(&result);
    }
    if !args.files.is_empty() || !question.asks_all() || args.thread.is_some() {
        bail!(
            "FILE, --frame, --scope, --thread and --counter go with `rbx perf analyze FILE.gprx`"
        );
    }
    let looks = matches!(args.action.as_str(), "scene" | "network");
    let measured = args.seconds.filter(|_| args.action == "snapshot");
    let stops = measured.is_some() || args.action == "stop";
    let heap = args.action == "heap";
    let assets = args.action == "assets";
    let repeats = !args.repeat.is_empty();
    if args.out.is_some() && !(stops || heap)
        || args.top.is_some() && !(stops || heap || looks || assets || repeats)
    {
        bail!(
            "--out goes with `rbx perf --seconds N`, stop, heap and analyze, --top with every list"
        );
    }
    if args.a.is_some() && measured.is_none() {
        bail!(
            "--a and --b go with `rbx perf --seconds N`, as in `rbx perf -p 1 --seconds 20 --a LUAU --b LUAU`"
        );
    }
    if looks {
        return print_tables(&look(&args, question.top)?);
    }
    if let [runs, code] = args.repeat.as_slice() {
        return print_tables(&repeat::command(&args, runs, code)?);
    }
    let out = match args.out.clone() {
        Some(path) => Some(std::path::absolute(path)?),
        None if heap => Some(captures::new_file("heap", "json")?),
        None if stops => Some(captures::new_file("perf", "gprx")?),
        None => None,
    };
    let mut parameters = Parameters {
        action: match measured {
            Some(_) => "start".into(),
            None => args.action.clone(),
        },
        capture_id: args.capture.clone(),
        // Each switch takes time of its own; stop ends the recording.
        seconds: match args.a {
            Some(_) => args
                .seconds
                .map(|seconds| (seconds * 1.5 + 10.0).min(120.0)),
            None => args.seconds,
        },
        top: args.top.filter(|_| heap).or(assets.then_some(question.top)),
        player: args.player.clone(),
        server: args.server,
        target: heap.then(|| if args.server { "server" } else { "client" }.to_string()),
        output_path: out.clone().filter(|_| measured.is_none()),
        stopped_by: measured.map(|_| std::process::id()),
        ..Default::default()
    };
    parameters.validate()?;
    let mut result = ask(&args.bridge, &parameters)?;
    if let Some(seconds) = measured {
        match (&args.a, &args.b) {
            (Some(a), Some(b)) => take_turns(&args, seconds, [a, b])?,
            _ => thread::sleep(Duration::from_secs_f64(seconds)),
        }
        parameters.action = "stop".into();
        parameters.seconds = None;
        parameters.capture_id = result["captureId"].as_str().map(str::to_owned);
        parameters.output_path = out;
        result = ask(&args.bridge, &parameters)?;
    }
    if stops && let Some(path) = result["path"].as_str() {
        let path = Path::new(path);
        result = match args.a {
            Some(_) => super::microprofiler::compare_variants(path, args.budget)?,
            None => super::microprofiler::analyze(path, question, None)?,
        };
        if args.server
            && let Some(rate) = result["heartbeat"]["fps"].as_f64().and_then(other_rate)
        {
            result["serverRate"] = json!(rate);
        }
    }
    print_tables(&result)
}

fn ask(bridge: &BridgeConnectionArgs, parameters: &Parameters) -> Result<Value> {
    let mut result = daemon_result(
        op::PERFORMANCE_MONITOR,
        None,
        serde_json::to_value(parameters)?,
        false,
        Some(bridge),
    )?;
    if let Some(told) = result.as_object_mut() {
        told.remove("runtimeId");
    }
    Ok(result)
}

/// Begins to record the Edit window, in which ordinary Play then runs.
pub(super) fn record_join(bridge: &BridgeConnectionArgs) -> Result<()> {
    let parameters = Parameters {
        action: "start".into(),
        seconds: Some(120.0),
        draw: Some(false),
        stopped_by: Some(std::process::id()),
        ..Default::default()
    };
    ask(bridge, &parameters).map(|_| ())
}

/// Ends that recording unread, when nobody joined.
pub(super) fn drop_join(bridge: &BridgeConnectionArgs) -> Result<()> {
    let parameters = Parameters {
        action: "stop".into(),
        ..Default::default()
    };
    ask(bridge, &parameters).map(|_| ())
}

/// Ends that recording and tells what the player waited for until now, or as
/// far as the join came.
pub(super) fn end_join(bridge: &BridgeConnectionArgs, is_ready: bool) -> Result<Value> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let parameters = Parameters {
        action: "stop".into(),
        output_path: Some(captures::file("join.gprx")?),
        join: true,
        ..Default::default()
    };
    let recorded = ask(bridge, &parameters)?;
    let ready = is_ready.then_some(now.as_millis() as f64);
    super::microprofiler::join(recorded_path(&recorded)?, ready, |names| {
        let names = crate::bytecode::edit::luau_string_list(names);
        let code = format!("local NAMES = {names} {SCRIPTS}");
        let parameters = json!({"code": code, "timeout": 10.0, "edit": true});
        daemon_result(op::LUAU, None, parameters, false, Some(bridge))
            .map(|answer| returned_value(&answer))
    })
}

fn recorded_path(recorded: &Value) -> Result<&Path> {
    let path = recorded["path"].as_str().with_context(|| {
        let why = recorded["traceMissing"].as_str().unwrap_or_default();
        format!("Studio recorded no frames, so nothing was timed: {why}")
    })?;
    Ok(Path::new(path))
}

/// Studio's play server has another rate than a live one, four times as high or
/// lower on a busy computer, so its heartbeats hold more or less of the work.
fn other_rate(fps: f64) -> Option<String> {
    const LIVE: f64 = 60.0;
    let times = LIVE / fps;
    (!(0.83..1.2).contains(&times)).then(|| {
        format!(
            "{fps:.0} heartbeats a second here, {LIVE} on a live server: what every heartbeat runs or sends comes {times:.2}x as often there, with {:.2}x the calls and the physics in each",
            1.0 / times
        )
    })
}

/// Runs Luau on the measured side, or on the server.
fn run(args: &MonitorArgs, server: bool, code: &str, timeout: f64) -> Result<Value> {
    run_with(args, server, json!({"code": code, "timeout": timeout}))
}

fn run_with(args: &MonitorArgs, server: bool, mut parameters: Value) -> Result<Value> {
    match &args.player {
        Some(player) if !server => parameters["player"] = json!(player),
        _ if server => parameters["server"] = json!(true),
        _ => parameters["edit"] = json!(true),
    }
    daemon_result(op::LUAU, None, parameters, false, Some(&args.bridge))
}

/// The frames in which the engine still does what a switch asked for.
const SETTLING_FRAMES: usize = 3;

/// Ends what the variant before connected and started. In Edit, `script` is the
/// plugin itself.
const REPLACE: &str = "local before = shared.reniumVariant shared.reniumVariant = script if before then before:Destroy() end;";

/// Switches between two variants while a capture runs and leaves the first on. A
/// scope in every frame of a turn numbers it, once the variant has taken effect.
fn take_turns(args: &MonitorArgs, seconds: f64, variants: [&str; 2]) -> Result<()> {
    let pairs = (seconds / 2.0).clamp(2.0, 10.0) as usize;
    let length = seconds / (pairs * 2) as f64;
    let replace = match args.server || args.player.is_some() {
        true => REPLACE,
        false => "",
    };
    let switch = |variant: usize, then: &str| {
        let code = turn_code(replace, variants[variant], then);
        let parameters = json!({"code": code, "timeout": 10.0 + length, "keepAlive": true});
        run_with(args, args.server, parameters)
    };
    for turn in 0..pairs * 2 {
        let variant = usize::from(super::microprofiler::is_b(turn));
        switch(variant, &numbered_frames(turn, length))?;
    }
    switch(0, "")?;
    Ok(())
}

fn turn_code(replace: &str, variant: &str, then: &str) -> String {
    format!("{replace} (function() {variant}\nend)() {then}")
}

/// Numbers the frames of so many seconds, after those that settle.
fn numbered_frames(turn: usize, seconds: f64) -> String {
    format!(
        "for _ = 1, {SETTLING_FRAMES} do task.wait() end local over = os.clock() + {seconds} repeat debug.profilebegin(\"renium:{turn}\") debug.profileend() task.wait() until os.clock() > over"
    )
}

const SCENE: &str = include_str!("monitor/scene.luau");
const BODIES: &str = include_str!("monitor/bodies.luau");
const TRAFFIC: &str = include_str!("monitor/traffic.luau");
const SCRIPTS: &str = include_str!("monitor/scripts.luau");

/// What of the game costs drawing, physics or traffic, by name.
fn look(args: &MonitorArgs, top: usize) -> Result<Value> {
    let client = args.player.is_some();
    if !client && !args.server {
        bail!(
            "{} looks at a running Play: `rbx perf {} -p 1`",
            args.action,
            args.action
        );
    }
    let code = |code: &str| format!("local TOP = {top} {code}");
    match args.action.as_str() {
        "scene" => {
            let mut result = json!({});
            if client {
                result["drawing"] = scene(args, top)?;
            }
            let physics = run(args, !client, &code(BODIES), 10.0)?;
            put_returned(&mut result, "physics", &physics);
            Ok(result)
        }
        _ => {
            let seconds = args.seconds.unwrap_or(5.0);
            let code = code(&format!("local SECONDS = {seconds} {TRAFFIC}"));
            let side = |server| {
                run(args, server, &code, seconds + 10.0).map(|answer| {
                    let mut seen = returned_value(&answer);
                    add_held(&mut seen, &answer["held"]);
                    seen
                })
            };
            thread::scope(|scope| {
                let server = scope.spawn(crate::studio::bridge::for_request(|| side(true)));
                let to_client = client.then(|| side(false)).transpose()?;
                let mut result = server.join().expect("the server's count")?;
                let sent =
                    |side: &mut Value| side.as_object_mut().and_then(|side| side.remove("remotes"));
                result["toServer"] = sent(&mut result).into();
                let mut engine = json!({"server": result["engine"].take()});
                let rate = result["framesPerSecond"].as_f64().and_then(other_rate);
                if let Some(rate) = rate {
                    result["framesPerSecond"] = json!(rate);
                }
                if let Some(mut to_client) = to_client {
                    result["toClient"] = sent(&mut to_client).into();
                    add_held(&mut result, &to_client["held"]);
                    engine["client"] = to_client["engine"].take();
                } else {
                    result["toClient"] =
                        json!("counted where it arrives: `rbx perf network -p 1` has both sides");
                }
                result["engine"] = engine;
                Ok(result)
            })
        }
    }
}

/// What each thing in view takes the CPU and the GPU: the chunk hides one at a
/// time while a recording runs, which knows the frames by what they are without.
fn scene(args: &MonitorArgs, top: usize) -> Result<Value> {
    let seconds = args.seconds.unwrap_or(SCENE_SECONDS);
    ensure!(
        (1.0..=60.0).contains(&seconds),
        "scene takes --seconds 1 to 60, the time for its measured frames"
    );
    let ask = |action: &str, seconds, output_path| {
        let parameters = Parameters {
            action: action.into(),
            seconds,
            player: args.player.clone(),
            output_path,
            draw: Some(true),
            stopped_by: Some(std::process::id()),
            ..Default::default()
        };
        ask(&args.bridge, &parameters)
    };
    let timed = ask("start", Some(120.0), None)?["undrawn"].is_null();
    let code = format!("local TOP, SECONDS, TIMED = {top}, {seconds}, {timed} {SCENE}");
    let seen = run(args, false, &code, SCENE_LONGEST_SECONDS);
    let recorded = ask("stop", None, Some(captures::file("scene.gprx")?))?;
    let mut drawing = returned_value(&seen?);
    let recording = match timed {
        true => recorded_path(&recorded),
        false => Err(anyhow!(NO_CARD)),
    };
    super::microprofiler::add_costs(recording.as_deref().ok(), &mut drawing)?;
    if let Err(why) = recording {
        drawing["times"] = json!(format!("left out: {why:#}"));
    }
    Ok(drawing)
}

// Edit diagnostics use an explicit bound runtime and never change place data or
// global routing. Play selectors still use the serialized selection path.
pub(crate) fn is_edit_request(parameters: &Value) -> bool {
    parameters.is_object()
        && parameters.get("player").is_none_or(Value::is_null)
        && parameters
            .get("server")
            .is_none_or(|value| value.as_bool() == Some(false))
}

pub(crate) fn result(
    parameters: &Value,
    bridge: &BridgeServer,
    wait_seconds: f64,
    edit_runtime: Option<&str>,
) -> Result<Value> {
    let mut parameters = parameters.clone();
    let object = parameters
        .as_object_mut()
        .context("Expected performance options")?;
    object.remove("bridgeWaitSeconds");
    object.remove("bridgePorts");
    let mut parameters: Parameters = serde_json::from_value(parameters)?;
    parameters.validate()?;
    // Save in the local daemon, so large captures never enter the bounded CLI
    // response line. A host path is not part of the Studio request.
    let output_path = parameters.output_path.take();
    let stopped_by = parameters.stopped_by.take();
    let target = if parameters.player.is_some() {
        BridgeTarget::Client
    } else if parameters.server {
        BridgeTarget::Server
    } else {
        BridgeTarget::Edit
    };
    if edit_runtime.is_some() {
        ensure!(
            target == BridgeTarget::Edit,
            "Expected an Edit performance target"
        );
    } else if let Some(player) = &parameters.player {
        wait_for_player_bridge(bridge, player, wait_seconds)?;
    } else {
        crate::automation::runtime::wait_for_play_target(bridge, wait_seconds, target)?;
    }
    let runtime_id = match edit_runtime {
        Some(runtime) => runtime.to_owned(),
        None => {
            bridge
                .runtime_pin_for_selector(target, parameters.player.as_deref())?
                .runtime_id
        }
    };
    let starts = parameters.action == "start";
    let left = STOPPED_BY.lock_recover().get(&runtime_id).copied();
    if starts && left.is_some_and(|pid| !crate::daemon::is_process_alive(pid)) {
        let stop =
            json!({"action": "stop", "player": parameters.player, "server": parameters.server});
        let _ = result(&stop, bridge, wait_seconds, edit_runtime);
    }
    // Studio tells the memory of textures at the next frame of the window, and
    // that of Edit draws none until the Play in it ends.
    let never_drawn = target == BridgeTarget::Server
        || target == BridgeTarget::Edit
            && bridge
                .runtime_pin_for_selector(BridgeTarget::Server, None)
                .is_ok_and(|server| in_edit_window(bridge, &server.runtime_id));
    ensure!(
        parameters.action != "assets" || parameters.server || !never_drawn,
        "Edit draws nothing while a Play runs in its window: list what the player holds with --player 1, or stop the Play"
    );
    let heap = parameters.action == "heap";
    let call = |mut request: Value| -> Result<Value> {
        request["runtimeId"] = json!(runtime_id);
        let result = bridge.call_for_selector_runtime_with_timeout(
            "performance",
            request,
            target,
            parameters.player.as_deref(),
            Some(&runtime_id),
            Some(match parameters.action.as_str() {
                "heap" => HEAP_RESPONSE_TIMEOUT,
                "stop" => ENDED_CAPTURE_TIMEOUT,
                "assets" => ASSETS_TIMEOUT,
                _ => Duration::from_secs(3),
            }),
        )?;
        ensure_plugin_api_ok(&result)?;
        ensure!(
            result["runtimeId"].as_str() == Some(&runtime_id),
            "Performance response came from a different runtime"
        );
        Ok(result)
    };
    let pid = bridge.studio_pid_for_runtime(target, &runtime_id)?;
    let shared = parameters.server && in_edit_window(bridge, &runtime_id);
    // A recording holds what the whole process draws, so the server's needs the
    // lift as well.
    let recording = format!("recording {runtime_id}");
    let lift = match parameters.action.as_str() {
        "start" => fps::lift(pid).ok(),
        _ => None,
    };
    let measures = matches!(
        parameters.action.as_str(),
        "snapshot" | "start" | "stop" | "assets"
    );
    let session = headless::of(pid)
        .filter(|session| measures && target != BridgeTarget::Server && session.is_windowless());
    let view = (session.as_ref().filter(|_| !never_drawn))
        .map(|session| (session.clone()).view(pid, target == BridgeTarget::Client))
        .transpose()?;
    let undrawn = match &view {
        Some(view) => (!view.has_graphics_card()?).then_some(NO_CARD),
        None => session.map(|_| "Edit draws nothing while a Play runs in it"),
    };
    let drawing = match (&view, parameters.action.as_str()) {
        (Some(view), "start") if parameters.draw.unwrap_or(undrawn.is_none()) => {
            Some(view.draw(parameters.seconds.unwrap_or(DEFAULT_SECONDS))?)
        }
        (Some(view), "snapshot") if undrawn.is_none() => Some(view.draw(1.0)?),
        (Some(view), "assets") => Some(view.draw(ASSETS_TIMEOUT.as_secs_f64())?),
        _ => None,
    };
    let ask = || {
        let mut request = serde_json::to_value(&parameters)?;
        if let Some(why) = undrawn {
            request["undrawn"] = json!(format!(
                "nothing was drawn: {why}. What scripts, physics and animation take is right, and `rbx perf scene -p 1` counts the draw calls and triangles"
            ));
        }
        call(request)
    };
    // Each frame that the processor draws takes seconds while it is recorded.
    let only_draws = parameters.draw == Some(true) && undrawn.is_some();
    let result = match parameters.action.as_str() {
        "start" | "stop" if only_draws => Ok(json!({})),
        "assets" if !parameters.server => with_texture_memory(pid, ask),
        _ => ask(),
    };
    if parameters.action == "stop" {
        fps::put_back(&recording);
        STOPPED_BY.lock_recover().remove(&runtime_id);
    }
    let mut result = result?;
    if let Some(pid) = stopped_by.filter(|_| starts) {
        STOPPED_BY.lock_recover().insert(runtime_id.clone(), pid);
    }
    match parameters.action.as_str() {
        "start" => {
            let seconds = parameters.seconds.unwrap_or(DEFAULT_SECONDS);
            fps::leave_on((lift, drawing), recording, seconds);
            if undrawn.is_some() {
                result["undrawn"] = json!(true);
            }
        }
        _ => drop(drawing),
    }
    if let Some(measured) = result.get_mut("measured") {
        super::frames::say_held(measured, parameters.player.as_deref());
        if shared {
            measured["shared"] = json!(true);
        }
        if undrawn.is_some() {
            measured["undrawn"] = json!(true);
        }
        if parameters.join {
            let state = bridge.call_for_selector_runtime_with_timeout(
                "playerState",
                json!({"joined": true}),
                BridgeTarget::Client,
                None,
                None,
                Some(Duration::from_secs(3)),
            )?;
            measured["joined"] = state["joined"].clone();
        }
    }
    result["pid"] = json!(pid);
    let Some(path) = output_path.filter(|_| result["bytes"].is_u64()) else {
        let answer = ["measured", "assets"]
            .iter()
            .find_map(|part| result.get_mut(*part).map(Value::take));
        return Ok(answer.unwrap_or(result));
    };
    let bytes = download(&result, call)?;
    if heap {
        super::heap::save_report(&path, &bytes, parameters.target.as_deref(), parameters.top)
    } else {
        super::microprofiler::save_capture(&path, &bytes, &result)
    }
}

/// The capture or report an answer brought the first page of.
fn download(first: &Value, call: impl Fn(Value) -> Result<Value> + Sync) -> Result<Vec<u8>> {
    let total = first["bytes"].as_u64().unwrap_or(0);
    ensure!(
        (1..=super::microprofiler::MAX_CAPTURE_BYTES).contains(&total),
        "Capture size is invalid"
    );
    let id = &first["captureId"];
    let decoded = |part: &Value| {
        ensure!(part["captureId"] == *id, "Studio's capture changed");
        base64::decode(part["data"].as_str().unwrap_or_default())
            .context("Invalid capture encoding")
    };
    let mut bytes = decoded(first)?;
    let pages: Vec<_> = (2..=total.div_ceil(PAGE_BYTES)).collect();
    let request = crate::studio::bridge::RequestBinding::of_this_thread();
    let page = |page| {
        let _request = request.enter();
        decoded(&call(
            json!({"action": "page", "captureId": id, "page": page}),
        )?)
    };
    for pages in pages.chunks(PAGES_AT_ONCE) {
        let parts: Result<Vec<_>> = pages.par_iter().map(|number| page(*number)).collect();
        bytes.extend(parts?.concat());
    }
    ensure!(
        bytes.len() as u64 == total,
        "Studio's capture is incomplete; no file was written"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_edit_diagnostics_bypass_the_mutation_gate() {
        for parameters in [
            json!({"action":"start"}),
            json!({"action":"snapshot", "player":null, "server":false}),
        ] {
            assert!(is_edit_request(&parameters));
        }
        for parameters in [
            Value::Null,
            json!({"server":true}),
            json!({"server":"false"}),
            json!({"server":null}),
            json!({"player":"1"}),
            json!({"player":false}),
        ] {
            assert!(!is_edit_request(&parameters));
        }
        for parameters in [
            json!({"action":"executeLuau"}),
            json!({"action":"start", "code":"return 1"}),
            json!({"action":"start", "seconds":121}),
        ] {
            let decoded = serde_json::from_value::<Parameters>(parameters);
            assert!(decoded.is_err() || decoded.unwrap().validate().is_err());
        }
    }

    #[test]
    fn one_command_measures_and_a_heap_snapshot_needs_no_file_name() {
        use clap::Parser;
        crate::daemon::TEST_DAEMON.set(Some(|_, params| match params["action"].as_str() {
            Some("heap") => json!({"path":params["outputPath"], "asked":params}),
            _ => json!({"captureId":"one", "asked":params}),
        }));
        let ran = |words: &[&str]| {
            let args = ["rbx", "perf"].iter().chain(words);
            let crate::cli::Commands::PerformanceMonitor(args) =
                crate::cli::Cli::try_parse_from(args).unwrap().command
            else {
                panic!("expected perf")
            };
            crate::app::output::capture_json_output(|| command(args))
        };
        for (words, problem) in [
            (
                &[
                    "start",
                    "-p",
                    "1",
                    "--seconds",
                    "4",
                    "--a",
                    "x()",
                    "--b",
                    "y()",
                ][..],
                "--a and --b go with",
            ),
            (&["scene"], "`rbx perf scene -p 1`"),
            (&["--repeat", "1", "x()"], "2 to 2000"),
            (
                &["--repeat", "50", "x()"],
                "`rbx perf -p 1 --repeat 50 'LUAU'`",
            ),
            (&["--frame", "3"], "`rbx perf analyze FILE.gprx`"),
            (&["analyze", "a.gprx", "-p", "1"], "offline"),
        ] {
            let told = ran(words).unwrap_err().to_string();
            assert!(told.contains(problem), "{told}");
        }
        let run = |words: &[&str]| ran(words).unwrap();
        assert_eq!(run(&["assets"])["asked"]["top"], 10);
        let measured = run(&["-p", "1", "--seconds", "0.1"]);
        assert_eq!(measured["asked"]["action"], "stop");
        assert_eq!(measured["asked"]["captureId"], "one");
        assert_eq!(run(&["heap", "--server", "--top", "2"])["asked"]["top"], 2);
        let saved = |out: &[&str]| {
            let result = run(&[&["heap", "--server"], out].concat());
            result["path"].as_str().map(PathBuf::from).unwrap()
        };
        let here = std::env::current_dir().unwrap();
        let [unnamed, named] = [saved(&[]), saved(&["--out", "heap.json"])];
        assert_ne!(unnamed, saved(&[]), "the next one leaves it alone");
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(unnamed.extension(), Some("json".as_ref()));
        assert!(unnamed.is_absolute() && !unnamed.starts_with(&here));
        assert_eq!(named, here.join("heap.json"));
    }

    #[test]
    fn a_server_that_is_faster_or_slower_than_a_live_one_says_so() {
        assert_eq!(other_rate(59.8), None);
        for (fps, said) in [
            (240.0, "comes 0.25x as often there, with 4.00x the calls"),
            (30.0, "comes 2.00x as often there, with 0.50x the calls"),
        ] {
            let rate = other_rate(fps).unwrap();
            assert!(rate.contains(said), "{rate}");
        }
    }

    #[test]
    fn the_scripts_that_switch_variants_are_whole() {
        for replace in ["", REPLACE] {
            for then in ["", &numbered_frames(3, 0.5)] {
                let code = turn_code(replace, "workspace.Gravity = 9 -- low", then);
                validate_luau_syntax(&code).unwrap();
            }
        }
    }

    #[test]
    fn the_scripts_a_look_runs_are_whole() {
        let lua = mlua::Lua::new();
        for code in [SCENE, BODIES, TRAFFIC, SCRIPTS, repeat::INSTANCES] {
            lua.load(code).into_function().unwrap();
        }
        // What a held window draws cannot be told from what is hidden there.
        assert!(super::super::frames::times_frames(SCENE));
    }

    #[test]
    fn monitor_rejects_invalid_or_ambiguous_requests_before_studio() {
        for (action, capture, seconds, player, server, valid) in [
            ("snapshot", None, None, None, false, true),
            ("start", None, Some(10.), Some("1"), false, true),
            ("stop", Some("id"), None, None, true, true),
            ("stop", None, None, None, false, true),
            ("start", None, Some(f64::NAN), None, false, false),
            ("start", None, Some(121.), None, false, false),
            ("start", Some("id"), None, None, false, false),
            ("heap", None, Some(5.), None, true, false),
            ("stop", Some("id"), None, Some("1"), true, false),
            ("snapshot", None, Some(10.), None, false, false),
            ("assets", None, None, Some("1"), false, true),
            ("assets", None, None, None, true, true),
        ] {
            assert_eq!(
                Parameters {
                    action: action.into(),
                    capture_id: capture.map(str::to_owned),
                    seconds,
                    top: None,
                    player: player.map(str::to_owned),
                    target: (action == "heap").then(|| "server".into()),
                    server,
                    ..Default::default()
                }
                .validate()
                .is_ok(),
                valid
            );
        }
    }
}
