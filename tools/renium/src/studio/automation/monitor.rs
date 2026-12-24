use super::*;
use anyhow::ensure;
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::studio::fps;

#[derive(Args)]
pub(crate) struct MonitorArgs {
    #[arg(default_value = "snapshot", value_parser = ["snapshot", "start", "stop", "read", "export", "micro", "micro-start", "micro-stop", "heap", "analyze"])]
    action: String,
    #[arg(help = "Saved .gprx capture for offline analyze")]
    file: Option<PathBuf>,
    #[arg(long, help = "Analyze one MicroProfiler frame ID")]
    frame: Option<u32>,
    #[arg(
        long,
        help = "Entries in each list, 1–50: 10 in an analysis, 5 in heap"
    )]
    top: Option<usize>,
    #[arg(
        long,
        help = "MicroProfiler rolling frame limit (1–256), micro-start only"
    )]
    frames: Option<u32>,
    #[arg(
        long,
        help = "Analyze scopes whose name holds this; * wildcard and | alternatives"
    )]
    scope: Option<String>,
    #[arg(long, help = "Analyze threads whose name holds this")]
    thread: Option<String>,
    #[arg(
        long,
        help = "List counters whose path holds this, e.g. Luau or **/Luau/**"
    )]
    counter: Option<String>,
    #[arg(
        long,
        help = "Capture to read, stop or export; without it the latest of that runtime"
    )]
    capture: Option<String>,
    #[arg(
        long,
        help = "Measure for 0.1–120 seconds and answer with frames, slowest scripts and memory; `start` returns at once instead (10 seconds by default)"
    )]
    seconds: Option<f64>,
    #[arg(long, help = "Read one page of 1000 frames")]
    page: Option<usize>,
    #[arg(short, long, conflicts_with = "server", help = "Measure a play client")]
    player: Option<String>,
    #[arg(long, help = "Measure the play server; default is Edit mode")]
    server: bool,
    #[arg(
        long,
        help = "File to keep: JSON for export/analyze/heap, .gprx for micro"
    )]
    out: Option<PathBuf>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Parameters {
    action: String,
    frames: Option<u32>,
    capture_id: Option<String>,
    seconds: Option<f64>,
    page: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top: Option<usize>,
    player: Option<String>,
    #[serde(default)]
    server: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<PathBuf>,
}

/// How long the plugin measures when `start` names no `--seconds`.
const DEFAULT_SECONDS: f64 = 10.0;
/// How long a `micro-start` nobody stops keeps an unfocused window at its full
/// frame rate.
const MICRO_SECONDS: f64 = 600.0;
/// Studio answers a heap request within HeapProfilerTimeoutSeconds (20 s)
/// and the plugin gives up at 30 s; the bridge waits a little longer.
const HEAP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(45);
/// The plugin gives Studio's script profiler 2 s to report on a capture that
/// ended and 1 s to read the game's Luau memory.
const ENDED_CAPTURE_TIMEOUT: Duration = Duration::from_secs(6);

impl Parameters {
    fn validate(&self) -> Result<()> {
        if !matches!(
            self.action.as_str(),
            "snapshot"
                | "start"
                | "stop"
                | "read"
                | "micro"
                | "micro-start"
                | "micro-stop"
                | "heap"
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
        if self.frames.is_some_and(|n| !(1..=256).contains(&n))
            || self.frames.is_some() && self.action != "micro-start"
        {
            bail!("Only micro-start accepts --frames (1–256)");
        }
        if self
            .seconds
            .is_some_and(|s| !s.is_finite() || !(0.1..=120.0).contains(&s))
            || self.seconds.is_some() && self.action != "start"
        {
            bail!(
                "--seconds takes 0.1–120, as `rbx perf --seconds N` (measures and answers) or `rbx perf start --seconds N` (returns at once)"
            );
        }
        if self.page.is_some_and(|p| !(1..=60).contains(&p))
            || self.page.is_some() && self.action != "read"
        {
            bail!("Only read accepts --page (1–60)");
        }
        if self.capture_id.as_ref().is_some_and(|id| {
            id.is_empty() || id.len() > 128 || !matches!(self.action.as_str(), "stop" | "read")
        }) {
            bail!("--capture takes the ID that start returned, and goes with read, stop or export");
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
                matches!(self.action.as_str(), "micro" | "micro-stop" | "heap")
                    && path.is_absolute(),
                "Only MicroProfiler and heap captures accept an absolute output path"
            );
        }
        Ok(())
    }
}

pub(crate) fn command(args: MonitorArgs) -> Result<()> {
    if args.action == "analyze" {
        if args.capture.is_some()
            || args.seconds.is_some()
            || args.page.is_some()
            || args.player.is_some()
            || args.server
            || args.frames.is_some()
        {
            bail!("analyze reads a saved capture offline; live capture options do not apply");
        }
        let path = args
            .file
            .as_deref()
            .context("analyze requires a .gprx capture file")?;
        return print_json_output(
            &super::microprofiler::analyze(
                path,
                args.frame,
                args.top.unwrap_or(10),
                [
                    args.scope.as_deref(),
                    args.thread.as_deref(),
                    args.counter.as_deref(),
                ],
                args.out.as_deref(),
            )?,
            false,
        );
    }
    let export = args.action == "export";
    let heap = args.action == "heap";
    if args.file.is_some()
        || args.frame.is_some()
        || args.top.is_some() && !heap
        || args.scope.is_some()
        || args.thread.is_some()
        || args.counter.is_some()
    {
        bail!(
            "FILE, --frame, --scope, --thread and --counter go with `rbx perf analyze FILE.gprx`, --top with it or `rbx perf heap`"
        );
    }
    let measured = args.seconds.filter(|_| args.action == "snapshot");
    let saved = heap || matches!(args.action.as_str(), "micro" | "micro-stop");
    if args.out.is_some() && !(export || saved) || export && args.page.is_some() {
        bail!("--out applies to export/micro/heap; export reads every frame");
    }
    let out = match args.out {
        Some(path) => Some(std::path::absolute(path)?),
        None if export || saved => {
            let kind = if export || heap { "json" } else { "gprx" };
            Some(captures::new_file(&format!(
                "{}.{kind}",
                automation_token(&args.action)
            ))?)
        }
        None => None,
    };
    let mut parameters = Parameters {
        frames: args.frames,
        action: match measured {
            Some(_) => "start".into(),
            None if export => "read".into(),
            None => args.action,
        },
        capture_id: args.capture,
        seconds: args.seconds,
        page: if export { Some(1) } else { args.page },
        top: args.top,
        player: args.player,
        server: args.server,
        target: heap.then(|| if args.server { "server" } else { "client" }.to_string()),
        output_path: out.clone().filter(|_| saved),
    };
    parameters.validate()?;
    let call = |parameters: &Parameters| {
        daemon_result(
            op::PERFORMANCE_MONITOR,
            None,
            serde_json::to_value(parameters)?,
            false,
            Some(&args.bridge),
        )
    };
    let mut result = call(&parameters)?;
    if let Some(seconds) = measured {
        thread::sleep(Duration::from_secs_f64(seconds));
        parameters.action = "stop".into();
        parameters.seconds = None;
        parameters.capture_id = result["captureId"].as_str().map(str::to_owned);
        result = call(&parameters)?;
    }
    if saved {
        return print_json_output(&result, false);
    }
    if let Some(path) = out {
        if result["state"] != "complete" {
            bail!("This capture is still recording; `rbx perf stop` ends it");
        }
        let runtime = result["runtimeId"].clone();
        let capture = result["captureId"].clone();
        let expected_count = result["frameCount"]
            .as_u64()
            .context("Capture omitted frame count")?;
        let mut frames = result["frames"]
            .as_array()
            .context("Capture omitted frames")?
            .clone();
        let mut next = result["nextPage"].as_u64();
        while let Some(page) = next {
            if page > 60
                || parameters
                    .page
                    .is_some_and(|previous| page <= previous as u64)
            {
                bail!("Invalid performance capture pagination");
            }
            parameters.page = Some(page as usize);
            let more = call(&parameters)?;
            if more["runtimeId"] != runtime
                || more["captureId"] != capture
                || more["state"] != "complete"
                || more["frameCount"].as_u64() != Some(expected_count)
            {
                bail!("Performance capture changed while exporting; no file was written");
            }
            frames.extend_from_slice(
                more["frames"]
                    .as_array()
                    .context("Capture page omitted frames")?,
            );
            next = more["nextPage"].as_u64();
        }
        if frames.len() as u64 != expected_count {
            bail!("Performance capture omitted frames; no file was written");
        }
        result["frames"] = json!(frames);
        let object = result.as_object_mut().context("Invalid capture response")?;
        object.remove("nextPage");
        object.remove("page");
        crate::system::files::atomic_write_file(&path, &serde_json::to_vec(&result)?)?;
        let mut said = json!({"path":path,"runtimeId":runtime,"captureId":capture,"frameCount":expected_count});
        add_held(&mut said, &result["held"]);
        return print_json_output(&said, false);
    }
    print_json_output(&result, false)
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
        bridge.wait_for_target(wait_seconds, target)?;
    }
    let runtime_id = match edit_runtime {
        Some(runtime) => runtime.to_owned(),
        None => {
            bridge
                .runtime_pin_for_selector(target, parameters.player.as_deref())?
                .runtime_id
        }
    };
    if parameters.server
        && !bridge.list_bridge_clients().iter().any(|client| {
            client["runtimeId"].as_str() == Some(&runtime_id)
                && client["role"].as_str() == Some(BRIDGE_ROLE_PLAY_SERVER)
        })
    {
        bail!("No play server is connected; omit --server to sample Edit mode");
    }
    let mut request = serde_json::to_value(&parameters)?;
    request["runtimeId"] = json!(runtime_id);
    let heap = parameters.action == "heap";
    let micro = heap || matches!(parameters.action.as_str(), "micro" | "micro-stop");
    if micro && !heap {
        request["chunked"] = json!(true);
    }
    let call = |request| -> Result<Value> {
        let result = bridge.call_for_selector_runtime_with_timeout(
            "performance",
            request,
            target,
            parameters.player.as_deref(),
            Some(&runtime_id),
            Some(match parameters.action.as_str() {
                "heap" => HEAP_RESPONSE_TIMEOUT,
                "stop" | "read" => ENDED_CAPTURE_TIMEOUT,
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
    let lifted = |kind: &str| format!("{kind} {runtime_id}");
    let starts = match parameters.action.as_str() {
        "start" => Some(("frames", parameters.seconds.unwrap_or(DEFAULT_SECONDS))),
        "micro-start" => Some(("micro", MICRO_SECONDS)),
        _ => None,
    };
    let lift = starts
        .filter(|_| target != BridgeTarget::Server)
        .and_then(|_| fps::lift(pid).ok());
    let mut result = call(request)?;
    if let Some((lift, (kind, seconds))) = lift.zip(starts) {
        lift.leave_on(lifted(kind), seconds);
    }
    match parameters.action.as_str() {
        "stop" => fps::put_back(&lifted("frames")),
        "micro-stop" => fps::put_back(&lifted("micro")),
        _ => {}
    }
    super::frames::say_held(&mut result, parameters.player.as_deref());
    if micro && result["captureId"].is_string() {
        const CHUNK: u64 = 3 * 1024 * 1024;
        let total = result["bytes"]
            .as_u64()
            .context("Capture omitted its size")?;
        ensure!(
            (1..=128 * 1024 * 1024).contains(&total),
            "Capture size is invalid"
        );
        let id = result["captureId"].clone();
        let pages = total.div_ceil(CHUNK);
        let mut encoded = String::with_capacity(total.div_ceil(3) as usize * 4);
        for page in 1..=pages {
            let more;
            let chunk = if page == 1 {
                &result
            } else {
                more = call(
                    json!({"action":"micro-read", "runtimeId":runtime_id, "captureId":id, "page":page}),
                )?;
                &more
            };
            ensure!(
                chunk["captureId"] == id
                    && chunk["bytes"].as_u64() == Some(total)
                    && chunk["page"].as_u64() == Some(page)
                    && if page < pages {
                        chunk["nextPage"].as_u64() == Some(page + 1)
                    } else {
                        chunk["nextPage"].is_null()
                    },
                "MicroProfiler snapshot changed or omitted a page; no file was written"
            );
            let data = chunk["data"]
                .as_str()
                .context("MicroProfiler page omitted bytes")?;
            let expected = (total - (page - 1) * CHUNK).min(CHUNK).div_ceil(3) * 4;
            ensure!(
                data.len() as u64 == expected,
                "MicroProfiler snapshot page is incomplete"
            );
            encoded.push_str(data);
        }
        result["data"] = json!(encoded);
        result.as_object_mut().unwrap().remove("page");
        result.as_object_mut().unwrap().remove("nextPage");
    }
    result["pid"] = json!(pid);
    if heap && result.get("target").is_none_or(Value::is_null) {
        result["target"] = json!(parameters.target.clone());
    }
    match output_path {
        Some(path) if heap => super::heap::save_report(&path, &result, parameters.top),
        Some(path) => super::microprofiler::save_capture(&path, &result),
        None => Ok(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_edit_diagnostics_bypass_the_mutation_gate() {
        for parameters in [
            json!({"action":"micro"}),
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
            json!({"action":"micro", "code":"return 1"}),
            json!({"action":"micro-start", "frames":257}),
        ] {
            let decoded = serde_json::from_value::<Parameters>(parameters);
            assert!(decoded.is_err() || decoded.unwrap().validate().is_err());
        }
    }

    #[test]
    fn one_command_measures_and_a_heap_snapshot_needs_no_file_name() {
        use clap::Parser;
        crate::daemon::TEST_DAEMON.set(Some(
            |_, params| json!({"path":params["outputPath"], "captureId":"one", "asked":params}),
        ));
        let run = |words: &[&str]| {
            let args = ["rbx", "perf"].iter().chain(words);
            let crate::cli::Commands::PerformanceMonitor(args) =
                crate::cli::Cli::try_parse_from(args).unwrap().command
            else {
                panic!("expected perf")
            };
            crate::app::output::capture_json_output(|| command(args)).unwrap()
        };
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
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(unnamed.extension(), Some("json".as_ref()));
        assert!(unnamed.is_absolute() && !unnamed.starts_with(&here));
        assert_eq!(named, here.join("heap.json"));
    }

    #[test]
    fn monitor_rejects_invalid_or_ambiguous_requests_before_studio() {
        for (action, capture, seconds, page, player, server, valid) in [
            ("snapshot", None, None, None, None, false, true),
            ("start", None, Some(10.), None, Some("1"), false, true),
            ("stop", Some("id"), None, None, None, true, true),
            ("read", Some("id"), None, Some(2), None, false, true),
            ("start", None, Some(f64::NAN), None, None, false, false),
            ("start", None, Some(121.), None, None, false, false),
            ("stop", None, None, None, None, false, true),
            ("start", Some("id"), None, None, None, false, false),
            ("heap", None, Some(5.), None, None, true, false),
            ("read", Some("id"), None, Some(0), None, false, false),
            ("read", Some("id"), None, None, Some("1"), true, false),
            ("snapshot", None, Some(10.), None, None, false, false),
        ] {
            assert_eq!(
                Parameters {
                    action: action.into(),
                    frames: None,
                    capture_id: capture.map(str::to_owned),
                    seconds,
                    page,
                    top: None,
                    player: player.map(str::to_owned),
                    target: (action == "heap").then(|| "server".into()),
                    server,
                    output_path: None,
                }
                .validate()
                .is_ok(),
                valid
            );
        }
    }
}
