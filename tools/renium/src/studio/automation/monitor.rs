mod repeat;
mod scene;

use super::microprofiler::{LISTED, TOP_TAKES};
use super::*;
use crate::daemon::shortage;
use crate::studio::native::serializer::with_texture_memory;
use crate::system::load::Load;
use crate::system::{LockRecover, cores};
use anyhow::ensure;
use clap::Args;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::studio::{fps, headless};

#[derive(Args)]
pub(crate) struct MonitorArgs {
    #[arg(default_value = "snapshot", value_parser = ["snapshot", "start", "stop", "scene", "changing", "assets", "network", "heap", "analyze", "compare", "means"])]
    action: String,
    #[arg(
        value_name = "FILE",
        help = "Saved captures, .gprx or the .x.html of a phone or server: one for analyze, or several for a line each; for compare two or more, in turns of A and B. For scene the paths to measure, - reads them from stdin: one with everything in it, several each as one. For means names of scopes"
    )]
    files: Vec<PathBuf>,
    #[arg(
        id = "every_thing",
        long = "all",
        help = "scene: measure every single thing, however long it takes, not only the largest"
    )]
    every_thing: bool,
    #[arg(
        long,
        value_name = "FILE",
        help = "scene: go on with the list that an earlier run saved, after it was interrupted or for surer numbers"
    )]
    resume: Option<PathBuf>,
    #[arg(
        long,
        help = "Measure for 0.1–120 seconds and answer; `start` returns at once instead (10 seconds by default)"
    )]
    seconds: Option<f64>,
    #[arg(
        long,
        value_name = "LUAU",
        requires = "b",
        help = "Compare two variants while measuring: this Luau switches to A, --b to B; they take turns and A stays"
    )]
    a: Option<String>,
    #[arg(
        long,
        value_name = "LUAU",
        requires = "a",
        help = "Luau that switches to B, for --a"
    )]
    b: Option<String>,
    #[arg(
        long,
        num_args = 2,
        value_names = ["NAME", "LUAU"],
        allow_hyphen_values = true,
        conflicts_with_all = ["a", "repeat"],
        help = "Compare any number of variants while measuring, one --variant each: this Luau switches to it and may return a function that undoes it; they take turns, each is told beside the first, and the first stays"
    )]
    variant: Vec<String>,
    #[arg(
        long,
        value_name = "LUAU",
        conflicts_with = "repeat",
        help = "Tell what the frames cost by the time since this Luau ran, or since the event that it returns last fired. With --a and --b or --variant: compare them over that event, run by run in turns"
    )]
    since: Option<String>,
    #[arg(
        long,
        value_name = "SECONDS",
        requires = "since",
        help = "Run the Luau of --since again and again, and put its runs together. In a comparison: how long each run of the event is measured, 5 seconds by default"
    )]
    every: Option<f64>,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 0.5,
        help = "How long each step of --since is; --top sets how many there are"
    )]
    step: f64,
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
        help = "Entries in each list: 10 by default, 5 in heap and with --repeat and --worst"
    )]
    top: Option<usize>,
    #[arg(
        long,
        value_name = "N or N-M",
        value_parser = frames,
        help = "analyze: one frame, by the number the lists give, or several, as in 84-120"
    )]
    frame: Option<(u32, u32)>,
    #[arg(
        long,
        value_name = "WHEN",
        help = "analyze: the frames in which a scope or label ran (boom), or a time between two edges, each a label, seconds or nothing (2..4.5, boom..boomOver, boom..+2), beside the other frames"
    )]
    during: Option<String>,
    #[arg(
        long,
        value_name = "WHAT",
        help = "analyze: a table over time with a line for each frame (frame), each second (second), so many seconds (0.5) or for each label of a name ('MARK_*'); --scope gives it columns"
    )]
    each: Option<String>,
    #[arg(
        long,
        value_name = "BY",
        help = "analyze: the frames with the most of this and what was in them: game (without Studio's and Renium's own work), scripts, another part of splitMs, gpu, frame or the name of a scope"
    )]
    worst: Option<String>,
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
        value_name = "SIZE",
        conflicts_with = "server",
        help = "Draw the view at this size while it is measured, whatever its window has: 1440p, 1080p, 4k, 1920x1200"
    )]
    size: Option<String>,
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
    /// Whether the view may be drawn without a graphics card. Before, `start`
    /// only says that there is none, so that the view is made lighter first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ready: bool,
    /// Whether `start` only times scripts and makes no recording.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    scripts_only: bool,
    /// The process that stops the recording itself. Once it has ended, the next
    /// recording takes the place of this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped_by: Option<u32>,
    /// The size that `start` has the view drawn in until `stop`.
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<(u32, u32)>,
}

/// What is known of the recording of a runtime while it runs.
#[derive(Default)]
struct Recording {
    /// The process that stops it.
    stopped_by: Option<u32>,
    /// What each program had taken of this computer when it began.
    load: Option<thread::JoinHandle<Load>>,
    /// The processors that Studio is held on.
    processors: Option<String>,
    worked: Option<cores::Worked>,
    /// The view while it is drawn in another size than its window's.
    sized: Option<Drawn>,
}

struct Drawn {
    view: View,
    /// Its size in Studio's points, and in pixels of the screen.
    points: (u32, u32),
    pixels: (u32, u32),
}

/// Tells the pixels as well where a point has several, as on a Retina screen.
fn say_pixels(measured: &mut Value, points: (u32, u32), pixels: (u32, u32)) {
    let [points, pixels] = [points, pixels].map(|(width, height)| format!("{width}x{height}"));
    let rest = (measured["viewport"].as_str()).and_then(|told| told.strip_prefix(&points));
    if let Some(rest) = rest.filter(|_| points != pixels) {
        measured["viewport"] = json!(format!("{points} drawn in {pixels} pixels{rest}"));
    }
}

impl Recording {
    fn begin(
        stopped_by: Option<u32>,
        held: Option<&cores::Held>,
        pid: u32,
        sized: Option<Drawn>,
    ) -> Self {
        let on = held.and_then(cores::Held::processors);
        Self {
            stopped_by,
            load: Some(thread::spawn(|| Load::now(on))),
            processors: held.and_then(cores::Held::said),
            worked: cores::worked(pid),
            sized,
        }
    }

    /// Ends it, and tells what the computer had to do beside it.
    fn end(mut self, bridge: &BridgeServer, pid: u32) -> thread::JoinHandle<Beside> {
        if let Some(sized) = self.sized.take() {
            // One that ended by itself has its own size again already.
            let _ = sized.view.give_back(bridge, None);
        }
        let worked = self.worked.zip(cores::worked(pid));
        let slowed = worked.and_then(|(before, now)| cores::slowed(before, now));
        thread::spawn(move || Beside {
            others: (self.load).and_then(|load| load.join().ok()?.others(&of_game(pid))),
            memory: shortage::summary(pid),
            processors: self.processors,
            slowed,
        })
    }
}

static RECORDING: Mutex<BTreeMap<String, Recording>> = Mutex::new(BTreeMap::new());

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
/// What an agent would otherwise take for the frame rate of the players.
const ORDINARY: &str = "the server and the editor work in the frames of this player too, so a player has more FPS than these: `rbx play -r -p 1 --mode play` gives this one a process of its own. Two measurements made like this can be compared";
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
        ensure!(
            self.top.is_none_or(|top| LISTED.contains(&top)),
            "{TOP_TAKES}"
        );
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

/// The first and the last frame of `84` or `84-120`.
fn frames(text: &str) -> Result<(u32, u32), String> {
    let (from, to) = text.split_once('-').unwrap_or((text, text));
    match (from.trim().parse(), to.trim().parse()) {
        (Ok(from), Ok(to)) if from <= to => Ok((from, to)),
        _ => Err("a frame is a number, several are 84-120".into()),
    }
}

/// Whether `args` go together, before anything is measured.
pub(crate) fn check(args: MonitorArgs) -> Result<()> {
    act(args, true)
}

pub(crate) fn command(args: MonitorArgs) -> Result<()> {
    act(args, false)
}

fn act(args: MonitorArgs, only_checks: bool) -> Result<()> {
    use super::microprofiler::{Each, Moment, Worst};
    let during = args.during.as_deref().map(Moment::read).transpose()?;
    let each = args.each.as_deref().map(Each::read).transpose()?;
    let worst = args.worst.as_deref().map(Worst::read).transpose()?;
    let question = super::microprofiler::Question {
        frame: args.frame,
        during: during.as_ref(),
        each: each.as_ref(),
        worst: worst.as_ref().zip(args.worst.as_deref()),
        top: (args.top).unwrap_or(if worst.is_some() { 5 } else { 10 }),
        scope: args.scope.as_deref(),
        thread: args.thread.as_deref(),
        counter: args.counter.as_deref(),
        budget: args.budget,
        step: args.step,
        ..Default::default()
    };
    super::microprofiler::validate(&question)?;
    if args.reads_captures() {
        if args.capture.is_some() || args.seconds.is_some() || args.player.is_some() || args.server
        {
            bail!(
                "{} reads saved captures offline; live capture options do not apply",
                args.action
            );
        }
        if only_checks {
            return Ok(());
        }
        let result = if args.action == "compare" {
            super::microprofiler::compare(&args.files, args.budget)?
        } else {
            match args.files.as_slice() {
                [] => bail!("analyze takes a capture, as in `rbx perf analyze FILE.gprx`"),
                [path] => super::microprofiler::analyze(path, question, args.out.as_deref())?,
                paths => {
                    ensure!(
                        args.out.is_none()
                            && args.frame.is_none()
                            && args.counter.is_none()
                            && each.is_none()
                            && worst.is_none(),
                        "--out, --frame, --each, --worst and --counter take one capture"
                    );
                    super::microprofiler::overview(paths, question)?
                }
            }
        };
        return print_tables(&result);
    }
    if args.action == "means" {
        ensure!(
            !args.files.is_empty(),
            "means takes names of scopes, as in `rbx perf means updatePerform Id_Screen`"
        );
        if only_checks {
            return Ok(());
        }
        let names = args.files.iter().map(|name| name.to_string_lossy());
        let names = Vec::from_iter(names.map(|name| name.into_owned()));
        return print_tables(&super::microprofiler::meanings(&names, question.top));
    }
    let scene = args.action == "scene";
    ensure!(
        scene || !args.every_thing && args.resume.is_none(),
        "--all and --resume go with `rbx perf scene -p 1`"
    );
    if !scene && !args.files.is_empty() || !question.asks_all() || args.thread.is_some() {
        bail!(
            "FILE, --frame, --during, --each, --worst, --scope, --thread and --counter go with `rbx perf analyze FILE.gprx`"
        );
    }
    let looks = matches!(args.action.as_str(), "scene" | "changing" | "network");
    let draws = matches!(args.action.as_str(), "scene" | "changing" | "start");
    ensure!(
        args.size.is_none() || draws || args.action == "snapshot" && args.repeat.is_empty(),
        "--size goes with what times frames: `rbx perf -p 1 --seconds 5 --size 1440p`, start, scene and changing"
    );
    let variants = match (&args.a, &args.b) {
        (Some(a), Some(b)) => vec![("A", a.as_str()), ("B", b)],
        _ => {
            let (named, _) = args.variant.as_chunks::<2>();
            named
                .iter()
                .map(|[name, code]| (name.as_str(), code.as_str()))
                .collect()
        }
    };
    ensure!(
        variants.len() != 1,
        "--variant compares: give the first one, which the others are told beside, and at least one more"
    );
    let over_event = !variants.is_empty() && args.since.is_some();
    let measured = match args.seconds {
        seconds if over_event => seconds.or(Some(0.0)),
        None if !variants.is_empty() => {
            Some((variants.len() as f64 * TURN_ROUNDS).clamp(DEFAULT_SECONDS, 90.0))
        }
        None if args.since.is_some() => Some(DEFAULT_SECONDS),
        seconds => seconds,
    };
    let measured = measured.filter(|_| args.action == "snapshot");
    ensure!(
        over_event || measured.is_none_or(|seconds| (0.1..=120.0).contains(&seconds)),
        "--seconds takes 0.1–120"
    );
    let stops = measured.is_some() || args.action == "stop";
    let heap = args.action == "heap";
    let assets = args.action == "assets";
    let repeats = !args.repeat.is_empty();
    if args.out.is_some() && !(stops || heap || scene)
        || args.top.is_some() && !(stops || heap || looks || assets || repeats)
    {
        bail!(
            "--out goes with `rbx perf --seconds N`, stop, heap and analyze, --top with every list"
        );
    }
    ensure!(
        variants.is_empty() || measured.is_some(),
        "--a, --b and --variant measure and answer: `rbx perf -p 1 --a LUAU --b LUAU`"
    );
    let starts = args.action == "start";
    ensure!(
        args.since.is_none() || measured.is_some() || starts || args.action == "changing",
        "--since goes with `rbx perf -p 1 --seconds N`, with changing or with start"
    );
    ensure!(
        !(starts && args.since.is_some()) || args.server || args.player.is_some(),
        "start --since needs --server or --player: what an Edit chunk connects ends with it. `rbx perf --seconds N --since LUAU` measures Edit"
    );
    ensure!(
        args.every
            .is_none_or(|every| (0.05..=60.0).contains(&every))
            && !(starts && args.every.is_some()),
        "--every takes 0.05–60 seconds, and goes with --seconds N, not with start"
    );
    if let Some(event) = args.since.as_deref().filter(|_| over_event) {
        ensure!(
            args.action == "snapshot" && args.out.is_none(),
            "--since with variants measures and answers, each run in a file of its own: `rbx perf -p 1 --since LUAU --a LUAU --b LUAU`"
        );
        return print_tables(&compare_over(&args, event, &variants, question.top)?);
    }
    if looks {
        fits_look(&args)?;
    }
    let again = match args.repeat.as_slice() {
        [runs, code] => Some((repeat::runs(&args, runs, code)?, code)),
        _ => None,
    };
    if only_checks && (looks || again.is_some()) {
        return Ok(());
    }
    if looks {
        return print_tables(&look(&args, question.top)?);
    }
    if let Some((runs, code)) = again {
        return print_tables(&repeat::command(&args, runs, code)?);
    }
    let out = match args.out.clone() {
        Some(path) => Some(std::path::absolute(path)?),
        _ if only_checks => None,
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
        seconds: match variants.is_empty() {
            false => measured.map(|seconds| (seconds * 1.5 + 10.0).min(120.0)),
            true => measured.or(args.seconds),
        },
        top: args.top.filter(|_| heap).or(assets.then_some(question.top)),
        player: args.player.clone(),
        server: args.server,
        target: heap.then(|| if args.server { "server" } else { "client" }.to_string()),
        output_path: out.clone().filter(|_| measured.is_none()),
        stopped_by: measured.map(|_| std::process::id()),
        size: args.drawn_size()?.filter(|_| starts || measured.is_some()),
        ..Default::default()
    };
    parameters.validate()?;
    if only_checks {
        return Ok(());
    }
    let mut result = ask(&args.bridge, &parameters)?;
    let began = Instant::now();
    if let Some(code) = &args.since {
        run_since(&args, code, measured)?;
    }
    if let Some(seconds) = measured {
        match variants.is_empty() {
            false => take_turns(&args, seconds, &variants)?,
            true => thread::sleep(Duration::from_secs_f64(seconds).saturating_sub(began.elapsed())),
        }
        parameters.action = "stop".into();
        parameters.seconds = None;
        parameters.size = None;
        parameters.capture_id = result["captureId"].as_str().map(str::to_owned);
        parameters.output_path = out;
        result = ask(&args.bridge, &parameters)?;
    }
    if stops && let Some(path) = result["path"].as_str() {
        let path = Path::new(path);
        let names = variants
            .iter()
            .map(|(name, _)| *name)
            .filter(|_| args.a.is_none());
        result = match variants.is_empty() {
            false => {
                let names = Vec::from_iter(names);
                super::microprofiler::compare_variants(&[path.into()], &names, args.budget)?
            }
            true => super::microprofiler::analyze(path, question, None)?,
        };
        if args.server
            && let Some(rate) = result["heartbeat"]["fps"].as_f64().and_then(other_rate)
        {
            result["serverRate"] = json!(rate);
        }
    }
    print_tables(&result)
}

impl MonitorArgs {
    pub(crate) fn reads_captures(&self) -> bool {
        matches!(self.action.as_str(), "analyze" | "compare")
    }

    fn drawn_size(&self) -> Result<Option<(u32, u32)>> {
        self.size
            .as_deref()
            .map(super::device::resolution)
            .transpose()
    }
}

/// Has the view drawn in this size until the result is given back, or for so
/// many seconds.
fn draw_in(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    size: (u32, u32),
    seconds: f64,
) -> Result<Option<Drawn>> {
    let window = super::capture_window(bridge, target == BridgeTarget::Edit, target, player)?;
    let points = window.in_view(size)?;
    let watched = super::Watched {
        seconds: seconds + 5.0,
        motion: false,
        sounds: false,
        size: Some(points),
    };
    let view = View::take(bridge, target, player, &Default::default(), Some(watched))?;
    Ok(view.map(|view| Drawn {
        view,
        points,
        pixels: size,
    }))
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

/// How often each variant has its turn, of a second where there is time: fewer
/// turns show no small difference.
const FEWEST_ROUNDS: f64 = 4.0;
const TURN_ROUNDS: f64 = 6.0;
const MOST_ROUNDS: f64 = 10.0;

/// Undoes the variant before, with the function that it returned.
const UNDO: &str =
    "local undo = shared.reniumUndo shared.reniumUndo = nil if undo then undo() end;";

/// Ends what the variant before connected and started. In Edit, `script` is the
/// plugin itself.
const REPLACE: &str = "local before = shared.reniumVariant shared.reniumVariant = script if before then before:Destroy() end;";

/// How often each variant has the event at least: less tells chance for a change.
const FEWEST_RUNS: usize = 3;
/// How long a run waits for an event that the game fires by itself.
const EVENT_SECONDS: f64 = 90.0;

/// How long each run of an event is measured, and how many there are in all.
fn runs_of(args: &MonitorArgs, variants: usize, steps: usize) -> Result<(f64, usize)> {
    let length = args.every.unwrap_or(args.step * steps as f64);
    let every = length * variants as f64;
    let rounds = (args.seconds).map_or(TURN_ROUNDS as usize, |seconds| {
        (seconds / every).round() as usize
    });
    ensure!(
        (FEWEST_RUNS..=100).contains(&rounds),
        "{FEWEST_RUNS} to 100 runs with each variant make a comparison, {length} s each: --seconds {} to {}, or another --every",
        every * FEWEST_RUNS as f64,
        every * 100.0
    );
    Ok((length, rounds * variants))
}

/// Compares variants over an event: each run of it belongs to one of them, in
/// turns, and has a recording of its own, as one holds little of a large game.
fn compare_over(
    args: &MonitorArgs,
    event: &str,
    variants: &[(&str, &str)],
    steps: usize,
) -> Result<Value> {
    let (length, runs) = runs_of(args, variants.len(), steps)?;
    let mut parameters = Parameters {
        player: args.player.clone(),
        server: args.server,
        stopped_by: Some(std::process::id()),
        ..Default::default()
    };
    let mut captures = Vec::new();
    for run in 0..runs {
        let variant = super::microprofiler::variant_of(run, variants.len());
        switch(args, variants, variant, &settled(), 0.0)?;
        parameters.action = "start".into();
        parameters.seconds = Some((length + EVENT_SECONDS).min(120.0));
        parameters.size = args.drawn_size()?;
        let begun = ask(&args.bridge, &parameters)?;
        let ran = run_event(args, event, run, length);
        parameters.action = "stop".into();
        (parameters.seconds, parameters.size) = (None, None);
        parameters.capture_id = begun["captureId"].as_str().map(str::to_owned);
        parameters.output_path = Some(captures::new_file("perf", "gprx")?);
        let recorded = ask(&args.bridge, &parameters);
        (parameters.capture_id, parameters.output_path) = (None, None);
        if let Err(error) = ran {
            let _ = switch(args, variants, 0, "", 0.0);
            return Err(error);
        }
        captures.push(recorded_path(&recorded?)?.to_path_buf());
    }
    switch(args, variants, 0, "", 0.0)?;
    let names = (variants.iter().map(|(name, _)| *name)).filter(|_| args.a.is_none());
    super::microprofiler::compare_variants(&captures, &Vec::from_iter(names), args.budget)
}

/// Runs the Luau of an event, or waits until the one that it returns fires, and
/// numbers the frames from then on.
fn run_event(args: &MonitorArgs, event: &str, run: usize, length: f64) -> Result<()> {
    let code = event_code(event, run, length);
    let timeout = length + EVENT_SECONDS + 10.0;
    let parameters = json!({"code": code, "timeout": timeout, "keepAliveSeconds": super::LUAU_KEEP_ALIVE_SECONDS});
    run_with(args, args.server, parameters).map(|_| ())
}

fn event_code(event: &str, run: usize, length: f64) -> String {
    format!(
        "local event = (function() {event}\nend)() if typeof(event) == \"RBXScriptSignal\" then local came = false local heard = event:Once(function() came = true end) local late = os.clock() + {EVENT_SECONDS} while not came and os.clock() < late do task.wait() end heard:Disconnect() assert(came, \"the event of --since did not fire within {EVENT_SECONDS} s\") end {}",
        numbered_frames(run, length)
    )
}

/// Switches between the variants while a capture runs and leaves the first on. A
/// scope in every frame of a turn numbers it, once the variant has taken effect.
fn take_turns(args: &MonitorArgs, seconds: f64, variants: &[(&str, &str)]) -> Result<()> {
    let count = variants.len();
    let rounds = (seconds / count as f64).clamp(FEWEST_ROUNDS, MOST_ROUNDS) as usize;
    let turns = rounds * count;
    let length = seconds / turns as f64;
    for turn in 0..turns {
        let variant = super::microprofiler::variant_of(turn, count);
        let frames = settled() + &numbered_frames(turn, length);
        switch(args, variants, variant, &frames, length)?;
    }
    switch(args, variants, 0, "", 0.0)
}

/// Undoes the variant before, switches to this one and then does `then`, for so
/// many seconds.
fn switch(
    args: &MonitorArgs,
    variants: &[(&str, &str)],
    variant: usize,
    then: &str,
    seconds: f64,
) -> Result<()> {
    let replace = match args.server || args.player.is_some() {
        true => REPLACE,
        false => "",
    };
    let (name, code) = variants[variant];
    let code = turn_code(replace, code, then);
    let parameters = json!({"code": code, "timeout": 10.0 + seconds, "keepAliveSeconds": super::LUAU_KEEP_ALIVE_SECONDS});
    (run_with(args, args.server, parameters).map(|_| ())).with_context(|| format!("Variant {name}"))
}

fn turn_code(replace: &str, variant: &str, then: &str) -> String {
    format!(
        "{UNDO} {replace} local undo = (function() {variant}\nend)() if type(undo) == \"function\" then shared.reniumUndo = undo end {then}"
    )
}

fn settled() -> String {
    format!("for _ = 1, {SETTLING_FRAMES} do task.wait() end ")
}

/// Numbers the frames of so many seconds.
fn numbered_frames(turn: usize, seconds: f64) -> String {
    format!(
        "local over = os.clock() + {seconds} repeat debug.profilebegin(\"renium:{turn}\") debug.profileend() task.wait() until os.clock() > over"
    )
}

/// Runs the Luau of `--since` after some frames without it. A scope marks each
/// frame in which it was done, or in which the event that it returned fired.
fn run_since(args: &MonitorArgs, code: &str, measured: Option<f64>) -> Result<()> {
    let seconds = measured.or(args.seconds).unwrap_or(DEFAULT_SECONDS);
    let before = (seconds * 0.2).clamp(0.1, 2.0);
    let code = since_code(code, before, args.every, measured);
    let timeout = measured.unwrap_or(before) + 10.0;
    let parameters = json!({"code": code, "timeout": timeout, "keepAliveSeconds": super::LUAU_KEEP_ALIVE_SECONDS});
    run_with(args, args.server, parameters).map(|_| ())
}

/// Listeners in Edit end with their chunk, so one that measures there lasts as
/// long.
fn since_code(code: &str, before: f64, every: Option<f64>, measured: Option<f64>) -> String {
    let every = every.map_or("nil".to_owned(), |every| every.to_string());
    let lasts = measured.unwrap_or(0.0);
    format!(
        "local over = os.clock() + {lasts} task.wait({before}) local function run() {code}\nend local function came() debug.profilebegin(\"renium:since\") debug.profileend() end local every, event = {every}, run() if typeof(event) == \"RBXScriptSignal\" then event:Connect(came) else came() while every and os.clock() + every < over do task.wait(every) run() came() end end while os.clock() < over do task.wait() end"
    )
}

const BODIES: &str = include_str!("monitor/bodies.luau");
const TRAFFIC: &str = include_str!("monitor/traffic.luau");
const SCRIPTS: &str = include_str!("monitor/scripts.luau");

/// What of the game costs drawing, physics or traffic, by name.
fn fits_look(args: &MonitorArgs) -> Result<()> {
    let client = args.player.is_some();
    ensure!(
        client || args.server,
        "{} looks at a running Play: `rbx perf {} -p 1`",
        args.action,
        args.action
    );
    ensure!(
        client || args.action != "changing",
        "changing looks at what a player sees: `rbx perf changing -p 1`"
    );
    Ok(())
}

fn look(args: &MonitorArgs, top: usize) -> Result<Value> {
    let client = args.player.is_some();
    let code = |code: &str| format!("local TOP = {top} {code}");
    match args.action.as_str() {
        "changing" => scene::command(args),
        "scene" => {
            let mut result = json!({});
            if client {
                result["drawing"] = scene::command(args)?;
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
    let size = parameters.size.take();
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
    let left = (RECORDING.lock_recover().get(&runtime_id)).and_then(|left| left.stopped_by);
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
        "start" => Some(super::frames::Measured::begin(pid)),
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
    // Each frame that the processor draws takes seconds while it is recorded.
    let only_draws = parameters.draw == Some(true) && undrawn.is_some();
    if only_draws && starts && !parameters.ready {
        return Ok(json!({"undrawn": true}));
    }
    let seconds = parameters.seconds.unwrap_or(DEFAULT_SECONDS);
    let player = parameters.player.as_deref();
    let sized = (size.filter(|_| starts))
        .map(|size| draw_in(bridge, target, player, size, seconds))
        .transpose()?
        .flatten();
    let drawing = match (&view, parameters.action.as_str()) {
        (Some(view), "start") if parameters.draw.unwrap_or(undrawn.is_none()) => {
            Some(view.draw(seconds)?)
        }
        (Some(view), "snapshot") if undrawn.is_none() => Some(view.draw(1.0)?),
        (Some(view), "assets") => Some(view.draw(ASSETS_TIMEOUT.as_secs_f64())?),
        _ => None,
    };
    let asked = Instant::now();
    let ask = || {
        let mut request = serde_json::to_value(&parameters)?;
        if let Some(why) = undrawn {
            request["undrawn"] = json!(format!(
                "nothing was drawn: {why}. What scripts, physics and animation take is right, and `rbx perf scene -p 1` counts the draw calls and triangles"
            ));
        }
        call(request)
    };
    let result = match parameters.action.as_str() {
        "start" | "stop" if only_draws => Ok(json!({})),
        "assets" if !parameters.server => with_texture_memory(pid, ask),
        _ => ask(),
    };
    let mut beside = None;
    let mut sizes = None;
    if parameters.action == "stop" {
        fps::put_back(&recording);
        let ended = RECORDING.lock_recover().remove(&runtime_id);
        let ended = ended.unwrap_or_default();
        sizes = (ended.sized.as_ref()).map(|sized| (sized.points, sized.pixels));
        beside = Some(ended.end(bridge, pid));
    }
    let mut result = result?;
    match parameters.action.as_str() {
        "start" => {
            let held = lift.as_ref().and_then(|lift| lift.held.as_ref());
            let begun = Recording::begin(stopped_by, held, pid, sized);
            RECORDING.lock_recover().insert(runtime_id.clone(), begun);
            fps::leave_on((lift, drawing), recording, seconds);
            if undrawn.is_some() {
                result["undrawn"] = json!(true);
            }
        }
        _ => drop(drawing),
    }
    if let Some(measured) = result.get_mut("measured") {
        super::frames::say_held(measured, parameters.player.as_deref());
        let edit = (target == BridgeTarget::Client).then(|| {
            bridge
                .studio_pid_for_selector(BridgeTarget::Edit, None)
                .ok()
        });
        say_shared(measured, shared, edit.flatten(), pid);
        if undrawn.is_some() {
            measured["undrawn"] = json!(true);
        }
        if let Some((points, pixels)) = sizes {
            say_pixels(measured, points, pixels);
        }
        add_beside(measured, bridge, target, beside);
        if let Some(slowed) = super::weak::note(pid) {
            measured["slowed"] = json!(slowed);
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
    let saved = output_path.filter(|_| result["bytes"].is_u64());
    let bytes = (saved.is_some().then(|| download(&result, call))).transpose()?;
    say_recorder(&mut result, asked.elapsed());
    let Some((path, bytes)) = saved.zip(bytes) else {
        let answer = ["measured", "assets"]
            .iter()
            .find_map(|part| result.get_mut(*part).map(Value::take));
        return Ok(answer.unwrap_or(result));
    };
    if heap {
        super::heap::save_report(&path, &bytes, parameters.target.as_deref(), parameters.top)
    } else {
        super::microprofiler::save_capture(&path, &bytes, &result)
    }
}

/// Tells who else works in the frames of the process `pid`, as its editor does
/// where that is `edit`.
fn say_shared(measured: &mut Value, shared: bool, edit: Option<u32>, pid: u32) {
    if shared {
        measured["shared"] = json!(true);
    } else if edit == Some(pid) {
        measured["ordinaryPlay"] = json!(ORDINARY);
    }
}

/// Puts into words when the recorder itself held frames up, which a game that
/// times its own frames sees as well. What was measured leaves them out.
fn say_recorder(result: &mut Value, read_in: Duration) {
    let Some(measured) = result.get_mut("measured") else {
        return;
    };
    let recorder = measured["recorder"].take();
    let usual = measured["heartbeat"]["p50Ms"].as_f64().unwrap_or_default();
    let said = ["began", "ended"].map(|when| {
        let [from, seconds, longest] = ["from", "seconds", "longestMs"]
            .map(|key| recorder[when][key].as_f64().unwrap_or_default());
        (longest > 2.0 * usual && longest >= 10.0).then(|| {
            format!(
                "one of {longest:.0} ms as it {when}, {from:.2} to {:.2}",
                from + seconds
            )
        })
    });
    let read = recorder["read"].as_f64().map(|from| {
        format!(
            "some as it was read, {from:.2} to {:.2}",
            from + read_in.as_secs_f64()
        )
    });
    let said = Vec::from_iter(said.into_iter().flatten().chain(read));
    if said.is_empty() {
        measured.as_object_mut().unwrap().remove("recorder");
    } else {
        measured["recorder"] = json!(format!(
            "held frames up before and after what was measured: {}, by workspace:GetServerTimeNow(). They are not the game's where it times its own frames",
            said.join(", ")
        ));
    }
}

/// What the computer had to do beside the game.
struct Beside {
    others: Option<String>,
    memory: Option<String>,
    processors: Option<String>,
    slowed: Option<String>,
}

/// Adds what else can explain the numbers: what other programs took of the
/// computer, how much of its memory is free, and the errors of the game.
fn add_beside(
    measured: &mut Value,
    bridge: &BridgeServer,
    target: BridgeTarget,
    beside: Option<thread::JoinHandle<Beside>>,
) {
    if let Some(beside) = beside.and_then(|beside| beside.join().ok()) {
        for (key, told) in [
            ("others", beside.others),
            ("memory", beside.memory),
            ("processors", beside.processors),
            ("efficiencyCores", beside.slowed),
        ] {
            if let Some(told) = told {
                measured[key] = json!(told);
            }
        }
    }
    if target != BridgeTarget::Edit
        && let Ok(edit) = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)
        && let Some(errors) =
            super::play_news::errors(&edit.runtime_id, |id| bridge.is_connected(id))
    {
        measured["errors"] = json!(errors);
    }
}

/// The processes of the Play that `pid` is part of: a window of a test, or the
/// Edit window, with all windows of tests that it started.
pub(crate) fn of_game(pid: u32) -> Vec<u32> {
    super::test_processes::with_its_windows(&super::test_processes::studio_process_table(), pid)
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
    fn a_size_is_told_in_pixels_where_a_point_has_several() {
        let told = |points| {
            let mut measured = json!({"viewport": "1280x720, quality 8"});
            say_pixels(&mut measured, points, (2560, 1440));
            measured["viewport"].take()
        };
        assert_eq!(
            told((1280, 720)),
            "1280x720 drawn in 2560x1440 pixels, quality 8"
        );
        // Somebody else has the view in a size of theirs.
        assert_eq!(told((2560, 1440)), "1280x720, quality 8");
    }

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
        let checked = |words: &[&str]| {
            let args = ["perf"].iter().chain(words).map(|word| word.to_string());
            let step = crate::cli::queue::read(&args.collect::<Vec<_>>()).unwrap();
            crate::cli::queue::check(step)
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
                "--variant measure and answer",
            ),
            (&["scene"], "`rbx perf scene -p 1`"),
            (&["--variant", "one", "x()"], "at least one more"),
            (&["start", "--since", "x()"], "needs --server or --player"),
            (&["--repeat", "1", "x()"], "2 to 2000"),
            (
                &["--repeat", "50", "x()"],
                "`rbx perf -p 1 --repeat 50 'LUAU'`",
            ),
            (&["--frame", "3"], "`rbx perf analyze FILE.gprx`"),
            (&["analyze", "a.gprx", "-p", "1"], "offline"),
            (&["start", "--top", "5"], "--top with every list"),
            (&["changing", "--server"], "what a player sees"),
            (&["heap"], "pass --server or --player"),
        ] {
            let told = ran(words).unwrap_err().to_string();
            assert!(told.contains(problem), "{told}");
            let told = checked(words).unwrap_err().to_string();
            assert!(told.contains(problem), "ck {words:?}: {told}");
        }
        crate::daemon::TEST_DAEMON.set(Some(|_, params| panic!("ck asked for {params}")));
        for words in [
            &["start", "-p", "1"][..],
            &["-p", "1", "--seconds", "4", "--top", "5"],
            &["-p", "1", "--repeat", "50", "x()"],
            &["changing", "-p", "1"],
            &["heap", "--server"],
            &["analyze", "a.gprx", "b.gprx"],
            &["means", "updatePerform"],
        ] {
            assert!(checked(words).is_ok(), "{words:?}");
        }
        crate::daemon::TEST_DAEMON.set(Some(|_, params| match params["action"].as_str() {
            Some("heap") => json!({"path":params["outputPath"], "asked":params}),
            _ => json!({"captureId":"one", "asked":params}),
        }));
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
    fn frames_that_the_recorder_held_up_are_told_with_their_time() {
        let told = |began: f64, ended: f64, read: Option<f64>| {
            let part = |from: f64, longest: f64| json!({"from": from, "seconds": 0.5, "longestMs": longest});
            let mut result = json!({"measured": {"heartbeat": {"p50Ms": 16.7}, "recorder": {"read": read, "began": part(100.0, began), "ended": part(200.25, ended)}}});
            say_recorder(&mut result, Duration::from_millis(400));
            let said = result["measured"].get("recorder");
            assert!(said.is_none_or(Value::is_string), "{result}");
            result["measured"]["recorder"].take()
        };
        assert_eq!(told(20.0, 30.0, None), Value::Null);
        let said = told(105.4, 20.0, None);
        let said = said.as_str().unwrap();
        assert!(
            said.contains(": one of 105 ms as it began, 100.00 to 100.50, by"),
            "{said}"
        );
        let all = told(105.4, 289.8, Some(203.0));
        assert!(
            all.as_str()
                .unwrap()
                .contains(", one of 290 ms as it ended, 200.25 to 200.75, some as it was read, 203.00 to 203.40, by"),
            "{all}"
        );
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
        for measured in [None, Some(9.0)] {
            let code = since_code("return game.Changed -- low", 0.5, Some(2.0), measured);
            validate_luau_syntax(&code).unwrap();
        }
        for replace in ["", REPLACE] {
            for then in ["", &(settled() + &numbered_frames(3, 0.5))] {
                let code = turn_code(replace, "workspace.Gravity = 9 -- low", then);
                validate_luau_syntax(&code).unwrap();
            }
        }
    }

    #[test]
    fn a_player_in_the_process_of_its_editor_is_told_to_have_fewer_frames() {
        let said = |edit| {
            let mut measured = json!({});
            say_shared(&mut measured, false, edit, 7);
            measured["ordinaryPlay"].take()
        };
        assert!(said(Some(7)).as_str().unwrap().contains("--mode play"));
        assert_eq!([said(Some(8)), said(None)], [Value::Null, Value::Null]);
    }

    #[test]
    fn each_run_of_an_event_belongs_to_one_variant() {
        use clap::Parser;
        use std::cell::RefCell;
        thread_local! { static ASKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
        let args = |words: &[&str]| {
            let words = ["rbx", "perf", "-p", "1", "--since", "return wave"]
                .iter()
                .chain(words);
            let crate::cli::Commands::PerformanceMonitor(args) =
                crate::cli::Cli::try_parse_from(words).unwrap().command
            else {
                panic!("expected perf")
            };
            args
        };
        let two = ["--a", "old()", "--b", "new()"];
        let of = |more: &[&str]| runs_of(&args(&[&two, more].concat()), 2, 10);
        assert_eq!(of(&[]).unwrap(), (5.0, 12));
        assert_eq!(of(&["--every", "20"]).unwrap(), (20.0, 12));
        assert_eq!(of(&["--seconds", "30"]).unwrap(), (5.0, 6));
        let few = of(&["--seconds", "20"]).unwrap_err().to_string();
        assert!(few.contains("--seconds 30 to"), "{few}");

        // The first recording cannot be read, but all have been made by then.
        crate::daemon::TEST_DAEMON.set(Some(|_, params| {
            let said = match params["code"].as_str() {
                Some(code) => ["old()", "new()", "return wave"]
                    .into_iter()
                    .filter(|part| code.contains(part))
                    .collect(),
                None => params["action"].as_str().unwrap().to_owned(),
            };
            ASKED.with_borrow_mut(|asked| asked.push(said));
            json!({"captureId": "one", "path": "none.gprx"})
        }));
        let asked = command(args(&[&two[..], &["--seconds", "30"]].concat()));
        crate::daemon::TEST_DAEMON.set(None);
        assert!(format!("{:#}", asked.unwrap_err()).contains("none.gprx"));
        let run = |variant| [variant, "start", "return wave", "stop"];
        let order = ["old()", "new()", "new()", "old()", "old()", "new()"];
        let all = order.into_iter().flat_map(run).chain(["old()"]);
        assert_eq!(ASKED.take(), Vec::from_iter(all));

        // It tells frames from the moment the event fires.
        let lua = mlua::Lua::new();
        lua.load(
            "now, log = 0, {} os.clock = function() return now end
            debug = { profilebegin = function(name) table.insert(log, name .. ' ' .. now) end, profileend = function() end }
            typeof = function(value) return if type(value) == 'table' then 'RBXScriptSignal' else type(value) end
            wave = {} function wave:Once(call) fire = call return { Disconnect = function() fire = nil end } end
            task = { wait = function() now += 1 if now == fires and fire then fire() end end }",
        )
        .exec()
        .unwrap();
        for (event, fires, log) in [
            (
                "return wave -- the next",
                3,
                "renium:4 3,renium:4 4,renium:4 5",
            ),
            ("started = now", 0, "renium:4 0,renium:4 1,renium:4 2"),
        ] {
            let code = format!(
                "now, fires = 0, {fires} table.clear(log) {} return table.concat(log, ',')",
                event_code(event, 4, 2.0)
            );
            assert_eq!(lua.load(code).eval::<String>().unwrap(), log);
        }
        let late = lua.load(event_code("return wave", 4, 2.0)).exec();
        assert!(
            late.unwrap_err()
                .to_string()
                .contains("did not fire within 90 s")
        );
    }

    #[test]
    fn the_scripts_a_look_runs_are_whole() {
        let lua = mlua::Lua::new();
        for code in [
            scene::SCENE,
            scene::MOMENT,
            BODIES,
            TRAFFIC,
            SCRIPTS,
            repeat::INSTANCES,
        ] {
            lua.load(code).into_function().unwrap();
        }
        // What a held window draws cannot be told from what is hidden there.
        assert!(super::super::frames::times_frames(scene::SCENE));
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
