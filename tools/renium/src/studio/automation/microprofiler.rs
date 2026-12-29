//! MicroProfiler captures on disk: a `.gprx` as Studio recorded it, with what
//! else was measured beside it, or the page a phone or a server saved, and the
//! analysis of both.
use super::monitor::NO_CARD;
use super::*;
use anyhow::ensure;
use rayon::prelude::*;
use std::collections::BTreeSet;

mod compare;
mod gprx;
mod join;
mod meaning;
mod moment;
mod study;
pub(super) use meaning::find as meanings;
pub(crate) use meaning::named as named_scope;
pub(super) use moment::{Each, Moment, Worst};
pub(super) use study::variant_of;

/// Studio ends a recording at 128 MiB, after the frame that filled it.
pub(super) const MAX_CAPTURE_BYTES: u64 = 160 * 1024 * 1024;
/// Each may take several hundred megabytes while it is read.
const CAPTURES_AT_ONCE: usize = 4;
/// Studio ends a recording by itself at 128 MiB.
const FULL_CAPTURE_BYTES: usize = 120 * 1024 * 1024;

/// Whose work a whole answer is about.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Whose {
    #[default]
    Process,
    /// A server in a process of its own, which has a window as well.
    Server,
    /// A server in the process of its client and of Edit.
    SharedServer,
    /// Studio without a window, which drew nothing.
    Undrawn,
}

const SHARED: &str = "server, client and Edit share the frames of one process here";

impl Whose {
    fn of(measured: &Value) -> Self {
        match (&measured["side"], &measured["shared"]) {
            _ if measured["undrawn"] == true => Self::Undrawn,
            (side, _) if side != "server" => Self::Process,
            (_, Value::Bool(true)) => Self::SharedServer,
            _ => Self::Server,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Question<'a> {
    /// Whether the scopes of each turn of a comparison are wanted.
    pub turns: bool,
    /// How many seconds since an event are put together.
    pub step: f64,
    pub whose: Whose,
    /// The first and the last frame that it is about.
    pub frame: Option<(u32, u32)>,
    pub during: Option<&'a Moment>,
    pub each: Option<&'a Each>,
    /// What the worst frames have the most of, with its name.
    pub worst: Option<(&'a Worst, &'a str)>,
    pub top: usize,
    pub scope: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub counter: Option<&'a str>,
    /// How long a frame may take, in milliseconds.
    pub budget: f64,
    /// The number of the frame in which the measurement began.
    pub first: u32,
    /// Whether the answer goes to a file, which has room for every frame.
    pub every: bool,
}

impl Question<'_> {
    /// Whether the whole answer is wanted, not one scope or counter of it.
    pub fn asks_all(&self) -> bool {
        self.frame.is_none()
            && self.during.is_none()
            && self.each.is_none()
            && self.worst.is_none()
            && self.scope.is_none()
            && self.counter.is_none()
    }

    /// Whether it is about one frame, which is told even where a part of it lacks.
    pub fn asks_one(&self) -> bool {
        self.frame.is_some_and(|(from, to)| from == to)
    }

    /// Whether the frame of this number is among those it is about.
    pub fn numbers(&self, frame: u32) -> bool {
        self.frame
            .is_none_or(|(from, to)| (from..=to).contains(&frame))
    }

    /// Whether what the single frames took by scope is wanted.
    pub fn tells_frames(&self) -> bool {
        self.each.is_some() || self.every && self.scope.is_some()
    }

    /// The step in which so many seconds since an event are. The last one holds
    /// all that comes later.
    pub fn step_of(&self, since: f64) -> usize {
        ((since / self.step) as usize).min(self.top - 1)
    }
}

fn metadata_path(capture: &Path) -> PathBuf {
    let mut name = capture.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

fn read_metadata(capture: &Path, bytes: &[u8]) -> Result<Option<Value>> {
    let file = match fs::File::open(metadata_path(capture)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Could not read capture metadata"),
    };
    let mut metadata = Vec::new();
    file.take(65537).read_to_end(&mut metadata)?;
    if metadata.len() > 65536 {
        bail!("Capture metadata exceeds 64 KiB");
    }
    let metadata: Value = serde_json::from_slice(&metadata).context("Invalid capture metadata")?;
    if metadata["sha256"].as_str() != Some(&crate::system::files::sha256_hex(bytes)) {
        bail!(
            "Capture metadata belongs to different bytes; remove the mismatched .gprx.json sidecar to analyze the raw dump"
        );
    }
    Ok(Some(metadata))
}

pub(super) fn save_capture(path: &Path, bytes: &[u8], result: &Value) -> Result<Value> {
    let path = std::path::absolute(path)?;
    let mut metadata = result["metadata"]
        .as_object()
        .context("Capture metadata is missing; install the matching Studio plugin")?
        .clone();
    metadata.insert(
        "sha256".into(),
        json!(crate::system::files::sha256_hex(bytes)),
    );
    metadata.insert("pid".into(), result["pid"].clone());
    metadata.insert("measured".into(), result["measured"].clone());
    crate::system::files::atomic_write_file(&path, bytes)?;
    crate::system::files::atomic_write_file(&metadata_path(&path), &serde_json::to_vec(&metadata)?)
        .with_context(|| {
            format!(
                "Capture saved to {}, but its metadata could not be saved",
                path.display()
            )
        })?;
    Ok(json!({"path": path}))
}

fn future_path(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            component => {
                resolved.push(component);
                match fs::canonicalize(&resolved) {
                    Ok(path) => resolved = path,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).context("Cannot resolve the analysis output path");
                    }
                }
            }
        }
    }
    Ok(resolved)
}

fn validate_output(capture: &Path, output: &Path) -> Result<()> {
    let output_key = crate::system::files::path_key(&future_path(output)?);
    for protected in [capture.to_path_buf(), metadata_path(capture)] {
        if crate::system::files::path_key(&future_path(&protected)?) == output_key {
            bail!("The analysis output must not overwrite the capture or its metadata");
        }
        match same_file::is_same_file(&protected, output) {
            Ok(true) => bail!("The analysis output must not overwrite the capture or its metadata"),
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("Cannot verify the analysis output path"),
        }
    }
    Ok(())
}

/// A capture and what was measured beside it.
fn read_capture(path: &Path) -> Result<(Vec<u8>, Value)> {
    let file = fs::File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_CAPTURE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_CAPTURE_BYTES {
        bail!("MicroProfiler captures must be nonempty and at most 160 MiB");
    }
    let measured = read_metadata(path, &bytes)?
        .map(|mut metadata| metadata["measured"].take())
        .unwrap_or_default();
    Ok((bytes, measured))
}

fn first(measured: &Value) -> u32 {
    measured["firstFrame"].as_u64().unwrap_or(0) as u32
}

/// Adds what a capture says itself of the device and the picture: Studio's
/// recordings and the pages of phones and servers name both.
fn add_platform(measured: &mut Value, platform: &str) {
    let Ok(Value::Object(platform)) = serde_json::from_str(platform) else {
        return;
    };
    let named = |keys: &[&str], between| {
        let named = keys.iter().filter_map(|key| platform.get(*key)?.as_str());
        Vec::from_iter(named.filter(|name| !name.is_empty())).join(between)
    };
    measured["device"] = json!(named(&["Build", "DeviceName", "Platform", "GpuName"], ", "));
    if measured["viewport"].is_null() {
        measured["viewport"] = json!(named(&["DrawSize", "QualityLevel"], ", quality "));
    }
}

/// Whether the processor drew this in place of a graphics card, by the name that
/// the capture gives the device.
fn drawn_by_processor(measured: &Value) -> bool {
    const DRIVERS: [&str; 4] = ["llvmpipe", "swiftshader", "basic render", "apple software"];
    let device = measured["device"].as_str().unwrap_or_default();
    let device = device.to_ascii_lowercase();
    Whose::of(measured) == Whose::Process && DRIVERS.iter().any(|name| device.contains(name))
}

/// Withholds the answer when something else than the variants made these
/// captures differ: a window Studio held, another picture or another device.
fn withhold_answer(result: &mut Value, captures: &[(String, Value)]) {
    let held = |(_, measured): &&(String, Value)| measured["held"].is_string();
    let named: Vec<_> = (captures.iter().filter(held))
        .map(|(name, _)| name.as_str())
        .collect();
    let mut reasons = Vec::new();
    for (name, measured) in captures {
        if let Some(limit) = measured["unseen"].as_str() {
            reasons.push(format!("{name} shows no frame. {limit}"));
        }
    }
    if let Some((_, measured)) = captures.iter().find(held) {
        result["held"] = measured["held"].clone();
        reasons.push(format!(
            "Studio held the window during {} (see held)",
            named.join(", ")
        ));
    }
    for (key, name) in [
        ("viewport", "pictures"),
        ("side", "runtimes"),
        ("device", "devices"),
    ] {
        let seen: BTreeSet<_> = (captures.iter())
            .filter_map(|(_, measured)| measured[key].as_str())
            .collect();
        if seen.len() > 1 {
            let seen = Vec::from_iter(seen).join(" and ");
            reasons.push(format!("the {name} differ: {seen}"));
        }
    }
    if captures
        .iter()
        .any(|(_, measured)| Whose::of(measured) == Whose::SharedServer)
    {
        reasons.push(format!(
            "{SHARED}: `rbx play -r -p 1 --mode play` gives the server its own"
        ));
    }
    if captures
        .iter()
        .any(|(_, measured)| drawn_by_processor(measured))
    {
        reasons.push(NO_CARD.into());
    }
    if !reasons.is_empty() {
        result["answer"] = json!(format!("No verdict: {}", reasons.join("; ")));
    }
}

/// Compares captures measured in turns, as A B A B.
pub(super) fn compare(paths: &[PathBuf], budget: f64) -> Result<Value> {
    if paths.len() < 2 || paths.len() % 2 == 1 {
        bail!(
            "compare takes captures in the order they were measured, in turns: `rbx perf compare a1.gprx b1.gprx a2.gprx b2.gprx`"
        );
    }
    let mut captures = Vec::new();
    let mut conditions = Vec::new();
    for path in paths {
        let (bytes, mut measured) = read_capture(path)?;
        let frames = study::frames(&bytes, first(&measured), Whose::of(&measured), false)
            .with_context(|| path.display().to_string())?;
        add_platform(&mut measured, &frames.platform);
        if frames.rows.is_empty() {
            let seen = json!({"leftOut": frames.left_out()});
            measured["unseen"] = json!(limit_by_scripts(&seen, &measured));
        }
        captures.push(frames);
        conditions.push((path.display().to_string(), measured));
    }
    let (pairs, _) = captures.as_chunks::<2>();
    let turns = pairs
        .iter()
        .map(|[a, b]| (a.rows.clone(), b.rows.clone()))
        .collect();
    let mut result = compare::answer(turns, budget);
    compare::add_memory(&mut result, pairs);
    withhold_answer(&mut result, &conditions);
    Ok(result)
}

/// Compares the variants that took turns while one capture ran: with names, each
/// with the first, else A and B.
pub(super) fn compare_variants(path: &Path, names: &[&str], budget: f64) -> Result<Value> {
    let (bytes, mut measured) = read_capture(path)?;
    let whose = Whose::of(&measured);
    let frames = study::frames(&bytes, first(&measured), whose, true)?;
    if whose == Whose::Process {
        add_platform(&mut measured, &frames.platform);
    }
    let variants = names.len().max(2);
    let rounds = frames.rounds(variants);
    if rounds.len() < 2 {
        if let Some(left_out) = frames.left_out() {
            bail!(
                "{} of the frames did more than Studio's recorder keeps, and the others show too few turns of each variant. Turn on one after the other and measure each with `rbx perf --seconds 5`: its limit and scripts do not need the recorder",
                left_out["frames"]
            );
        }
        bail!(
            "The recording holds {} of the two rounds of {variants} variants that a comparison needs: give more --seconds, or fewer variants at once",
            rounds.len()
        );
    }
    let count = rounds.len();
    let changed = frames.changed_by(variants);
    let mut result = if names.is_empty() {
        let turns = rounds.into_iter().filter_map(|round| {
            let [a, b] = <[_; 2]>::try_from(round).ok()?;
            Some((a, b))
        });
        let mut result = compare::answer(turns.collect(), budget);
        if !changed[1].is_empty() {
            result["changed"] = json!(changed[1]);
        }
        result
    } else {
        let (answer, lines) = compare::lines(names, &rounds, budget);
        let lines = lines.into_iter().zip(changed).flat_map(|(line, changed)| {
            let changed = changed.into_iter().map(|line| format!("  {line}"));
            [line].into_iter().chain(changed)
        });
        json!({"answer": answer, "variants": Vec::from_iter(lines), "turns": count})
    };
    if bytes.len() >= FULL_CAPTURE_BYTES {
        result["note"] = json!(format!(
            "The recording was full before the end: {count} rounds are in it"
        ));
    }
    for key in ["viewport", "errors", "others"] {
        if measured[key].is_string() {
            result[key] = measured[key].clone();
        }
    }
    if whose == Whose::Undrawn {
        result["unavailable"] = measured["unavailable"].clone();
    }
    withhold_answer(&mut result, &[("this recording".to_owned(), measured)]);
    result["capture"] = json!(path);
    Ok(result)
}

/// Several captures, a line each.
pub(super) fn overview(paths: &[PathBuf], question: Question) -> Result<Value> {
    let line = |path: &PathBuf| -> Result<String> {
        let (bytes, measured) = read_capture(path)?;
        let question = Question {
            whose: Whose::of(&measured),
            first: first(&measured),
            ..question
        };
        let mut line = study::overview(&bytes, &question)?;
        for key in ["held", "others", "errors"] {
            if let Some(told) = measured[key].as_str() {
                let count = told.split(": ").next().unwrap_or(told);
                line += &format!("; {key}: {count}");
            }
        }
        Ok(line)
    };
    let mut lines = Vec::new();
    for paths in paths.chunks(CAPTURES_AT_ONCE) {
        let told = paths.par_iter().map(|path| {
            let told = line(path).unwrap_or_else(|error| format!("{error:#}"));
            format!("{}: {told}", path.display())
        });
        lines.par_extend(told);
    }
    Ok(json!({"captures": lines}))
}

/// Puts beside each thing of a scene what the frames took less without it,
/// where they were recorded.
pub(super) fn add_costs(path: Option<&Path>, drawing: &mut Value) -> Result<()> {
    let ((turns, left_out), measured) = match path {
        Some(path) => {
            let (bytes, measured) = read_capture(path)?;
            let views = study::views(&bytes, first(&measured));
            if let Err(error) = &views {
                drawing["times"] = json!(format!("left out: {error:#}"));
            }
            (views.unwrap_or_default(), measured)
        }
        None => Default::default(),
    };
    if let Some(left_out) = left_out {
        drawing["leftOut"] = left_out;
    }
    for list in ["models", "looks", "kinds"] {
        let lines = drawing[list].as_array().into_iter().flatten();
        let mut lines: Vec<_> = lines
            .map(|line| {
                let view = line["view"].as_u64().unwrap_or(0) as usize;
                let beside: Vec<_> = turns
                    .iter()
                    .filter(|_| view > 0)
                    .filter_map(|turn| Some((turn.get(&0)?.clone(), turn.get(&view)?.clone())))
                    .collect();
                let (sure, cost) = match beside.len() {
                    0 | 1 => (f64::MIN, String::new()),
                    _ => compare::cost(beside),
                };
                let [name, counts] =
                    ["name", "cost"].map(|key| line[key].as_str().unwrap_or_default());
                let between = if cost.is_empty() { "" } else { ", " };
                (sure, format!("{name}: {cost}{between}{counts}"))
            })
            .collect();
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        drawing[list] = lines.into_iter().map(|(_, line)| line).collect();
    }
    if turns.len() > 1 {
        let whole: Vec<_> = (turns.iter())
            .filter_map(|turn| turn.get(&0))
            .flatten()
            .cloned()
            .collect();
        let view = drawing["view"].as_str().unwrap_or_default();
        drawing["view"] = json!(format!("{} a frame, {view}", compare::middle(&whole)));
    }
    if path.is_some() {
        drawing["turns"] = json!(turns.len());
        drawing["capture"] = json!(path);
    }
    for key in ["held", "others"] {
        if measured[key].is_string() {
            drawing[key] = measured[key].clone();
        }
    }
    Ok(())
}

/// What a join waited for up to `ready`, in Unix milliseconds. `find` gives the
/// paths of the scripts of these names that are the game's.
pub(super) fn join(
    path: &Path,
    ready: Option<f64>,
    find: impl FnOnce(&[String]) -> Result<Value>,
) -> Result<Value> {
    let (bytes, measured) = read_capture(path)?;
    let join = join::Join::of(&bytes, first(&measured))?;
    let paths = find(&join.scripts())?;
    let started = measured["startedAt"].as_f64();
    let ready = ready
        .zip(started)
        .map(|(at, started)| (at - started) / 1000.0);
    let mut answer = join.answer(&measured, ready, &paths);
    answer["capture"] = json!(path);
    Ok(answer)
}

/// A held window waits because Studio holds it, not for a frame cap or the
/// display, and what its frames lack hides what the CPU and the GPU would do.
fn limit_by_hold(result: &mut Value, measured: &Value) {
    if measured["held"].is_string() && result.get("limit").is_some() {
        result["limit"] = json!(
            "Studio, which held the window and left out the drawing of most frames: held says how to measure the game"
        );
        result["held"] = measured["held"].clone();
    } else if drawn_by_processor(measured) && result.get("limit").is_some() {
        result["limit"] = json!(format!("The processor: {NO_CARD}"));
    }
}

/// What sets the rate where no frame tells it: what the script profile counted
/// in the heartbeats of the same time.
fn limit_by_scripts(result: &Value, measured: &Value) -> String {
    let why = match (Whose::of(measured), &result["leftOut"], &result["note"]) {
        (Whose::SharedServer, ..) => format!(
            "{SHARED}. `rbx play -r -p 1 --mode play` gives the server a process of its own"
        ),
        (_, Value::Null, Value::Null) => {
            "Studio saved no frame of this recording; measure again to see it".into()
        }
        (_, Value::Null, _) => "see note".into(),
        _ => "every frame did more than Studio's recorder keeps, see leftOut".into(),
    };
    let scripts = measured["scripts"].as_array().into_iter().flatten();
    let work: f64 = scripts.filter_map(|script| script["ms"].as_f64()).sum();
    let (Some(fps), Some(side), true) = (
        measured["heartbeat"]["fps"].as_f64(),
        measured["side"].as_str(),
        work > 0.0,
    ) else {
        return format!("Unknown: {why}");
    };
    let live = match side {
        "server" => format!(
            ". A live one has {} ms, 60 times a second",
            study::rounded(study::LIVE_HEARTBEAT_MS)
        ),
        _ => String::new(),
    };
    format!(
        "The {side}'s scripts work {} ms of a heartbeat, {:.0}% of the time{live}. What else it does is not known: {why}",
        study::rounded(work),
        work * fps / 10.0
    )
}

/// What a question may ask.
pub(super) fn validate(question: &Question) -> Result<()> {
    ensure!((1..=1000).contains(&question.top), "--top takes 1–1000");
    ensure!(
        (0.01..=60.0).contains(&question.step),
        "--step takes 0.01–60 seconds"
    );
    ensure!(
        question.each.is_none() || question.worst.is_none(),
        "--each lists the frames in turn and --worst some of them: one at a time"
    );
    ensure!(
        question.counter.is_none() || question.each.is_none() && question.worst.is_none(),
        "--each and --worst go with scopes, not with --counter"
    );
    let words = [question.scope, question.thread, question.counter];
    ensure!(
        (words.iter().flatten()).all(|value| (1..=256).contains(&value.len())),
        "--scope, --thread and --counter take 1–256 bytes"
    );
    Ok(())
}

pub(super) fn analyze(path: &Path, mut question: Question, output: Option<&Path>) -> Result<Value> {
    if let Some(output) = output {
        validate_output(path, output)?;
    }
    let (bytes, mut measured) = read_capture(path)?;
    question.first = first(&measured);
    question.every = output.is_some();
    let whose = Whose::of(&measured);
    if question.asks_all() || whose != Whose::SharedServer {
        question.whose = whose;
    }
    let (mut result, platform) = study::study(&bytes, &question, &measured)?;
    if question.whose == Whose::Process {
        add_platform(&mut measured, &platform);
    }
    result["capture"] = json!(std::path::absolute(path)?);
    if question.asks_all() && result["limit"].is_null() {
        result["limit"] = json!(limit_by_scripts(&result, &measured));
    }
    limit_by_hold(&mut result, &measured);
    if question.asks_all()
        && let Value::Object(measured) = measured
    {
        let seconds = |part: &Value| part["seconds"].as_f64().unwrap_or(0.0);
        let covered = seconds(&result) + seconds(&result["leftOut"]);
        if let Some(seconds) = measured.get("seconds").and_then(Value::as_f64)
            && covered > 0.0
            && covered < seconds * 0.8
        {
            let why = if bytes.len() < FULL_CAPTURE_BYTES {
                "Studio had not saved the rest yet when it ended"
            } else {
                "it was full"
            };
            result["note"] = json!(format!(
                "The recording holds {covered:.1} of {seconds} s: {why}. heartbeat covers them all"
            ));
        }
        for (key, value) in measured {
            match key.as_str() {
                "scripts" | "seconds" | "firstFrame" | "startedAt" | "joined" | "shared"
                | "undrawn" => {}
                "totalMb" => {
                    if let Some(memory) = result.get_mut("memoryMb") {
                        memory["studioReports"] = value;
                    }
                }
                _ => result[key] = value,
            }
        }
    }
    if let Some(output) = output {
        validate_output(path, output)?;
        crate::system::files::atomic_write_file(output, &serde_json::to_vec(&result)?)?;
        return Ok(json!({"path": std::path::absolute(output)?, "capture": result["capture"]}));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_is_bound_to_its_metadata() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "renium-profiler-save-{}",
            crate::automation::authorization::random_id()?
        ));
        fs::create_dir_all(&dir)?;
        let path = dir.join("capture.gprx");
        let checks = (|| -> Result<()> {
            let value =
                json!({"pid":12,"metadata":{"studioVersion":"fixture","runtimeId":"test-runtime"}});
            save_capture(&path, b"fixture", &value)?;
            assert_eq!(fs::read(&path)?, b"fixture");
            assert_eq!(read_metadata(&path, b"fixture")?.unwrap()["pid"], 12);
            assert!(read_metadata(&path, b"other capture").is_err());
            fs::remove_file(metadata_path(&path))?;
            assert!(read_metadata(&path, b"fixture")?.is_none());
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        checks
    }

    /// What Studio saves of a recording that ended before its first frame.
    fn without_frames(version: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (kind, payload) in [(version, 56), (2070, 0), (2071, 0), (1033, 88)] {
            bytes.extend(b"\0\0\0\0A0BF\0\0\0\0\0\0\0\0");
            bytes.extend([kind, 0].map(u16::to_le_bytes).concat());
            bytes.extend([0, payload, payload].map(u32::to_le_bytes).concat());
            bytes.resize(bytes.len() + payload as usize, 0);
        }
        bytes
    }

    #[test]
    fn a_recording_without_frames_answers_with_what_was_measured_beside_it() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "renium-profiler-empty-{}",
            crate::automation::authorization::random_id()?
        ));
        fs::create_dir_all(&dir)?;
        let path = dir.join("capture.gprx");
        let measured = json!({
            "side": "server", "seconds": 5.04, "luauMb": 42.64, "firstFrame": 7,
            "heartbeat": {"fps": 10.7, "p50Ms": 95.1},
            "scripts": [{"script": "ServerScriptService.Coins", "ms": 67.315, "functions": ["spawn:25 67.173"]}],
        });
        let answer = |bytes: &[u8], measured: &Value, question| -> Result<Value> {
            save_capture(&path, bytes, &json!({"metadata": {}, "measured": measured}))?;
            analyze(&path, question, None)
        };
        let all = Question {
            top: 10,
            ..Question::default()
        };
        let checks = (|| -> Result<()> {
            let empty = answer(&without_frames(1), &measured, all)?;
            assert_eq!(empty["frames"], 0);
            assert_eq!(empty["heartbeat"], measured["heartbeat"]);
            assert_eq!(
                empty["limit"],
                "The server's scripts work 67.32 ms of a heartbeat, 72% of the time. A live one has 16.67 ms, 60 times a second. What else it does is not known: Studio saved no frame of this recording; measure again to see it"
            );
            assert_eq!(
                empty["scripts"],
                json!([
                    "67.32 ServerScriptService.Coins (sampled)",
                    "  functions: spawn:25 67.173"
                ])
            );
            assert!(empty["note"].is_null() && empty["luauMb"] == 42.64);

            let unread = answer(&without_frames(2), &measured, all)?;
            let note = unread["note"].as_str().unwrap();
            assert!(note.contains("version 2 now") && note.contains("update Renium"));
            assert!(unread["limit"].as_str().unwrap().ends_with("see note"));

            let mut shared = measured.clone();
            shared["shared"] = json!(true);
            let shared = answer(&without_frames(1), &shared, all)?;
            let limit = shared["limit"].as_str().unwrap();
            assert!(
                limit.starts_with("The server's scripts work 67.32 ms"),
                "{limit}"
            );
            assert!(limit.contains("`rbx play -r -p 1 --mode play`"), "{limit}");

            let scope = Question {
                scope: Some("coins"),
                ..all
            };
            let told = answer(&without_frames(1), &measured, scope).unwrap_err();
            assert!(told.to_string().contains("without a filter"), "{told}");
            let told = answer(&without_frames(1), &Value::Null, all).unwrap_err();
            assert!(told.to_string().contains("--seconds 5"), "{told}");
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        checks
    }

    #[test]
    fn a_held_window_is_named_wherever_its_frames_are_judged() {
        let held = json!({"held": "Studio drew 15 of 60 frames a second", "viewport": "800x600"});
        let free = json!({"viewport": "1153x520, quality 21"});
        let mut told = json!({"limit": "A frame cap or the display"});
        limit_by_hold(&mut told, &free);
        assert_eq!(told, json!({"limit": "A frame cap or the display"}));
        limit_by_hold(&mut told, &held);
        assert!(
            told["limit"]
                .as_str()
                .unwrap()
                .starts_with("Studio, which held")
        );
        assert_eq!(told["held"], held["held"]);

        let compared = |captures: &[(&str, &Value)]| {
            let captures: Vec<_> = (captures.iter())
                .map(|(name, measured)| ((*name).to_owned(), (*measured).clone()))
                .collect();
            let mut result = json!({"answer": "CPU: B takes 2 ms less"});
            withhold_answer(&mut result, &captures);
            result
        };
        let same = compared(&[("a.gprx", &free), ("b.gprx", &free)]);
        assert_eq!(same, json!({"answer": "CPU: B takes 2 ms less"}));
        let mixed = compared(&[("a.gprx", &free), ("b.gprx", &held)]);
        assert_eq!(mixed["held"], held["held"]);
        assert_eq!(
            mixed["answer"],
            "No verdict: Studio held the window during b.gprx (see held); the pictures differ: 1153x520, quality 21 and 800x600"
        );
        let on = |device: &str, quality: &str| {
            let mut measured = Value::Null;
            let platform = json!({"Build": "Client", "DeviceName": device, "Platform": "iOS", "DrawSize": "1170 x 540", "QualityLevel": quality});
            add_platform(&mut measured, &platform.to_string());
            measured
        };
        let (old, new) = (on("iPhone12,1", "3"), on("iPhone15,2", "3"));
        assert_eq!(old["viewport"], "1170 x 540, quality 3");
        assert_eq!(compared(&[("a", &old), ("b", &old)]), same);
        assert_eq!(
            compared(&[("a", &old), ("b", &new)])["answer"],
            "No verdict: the devices differ: Client, iPhone12,1, iOS and Client, iPhone15,2, iOS"
        );
        let mut drawn = json!({"side": "client"});
        add_platform(
            &mut drawn,
            r#"{"Build": "Studio", "GpuName": "llvmpipe (LLVM 19)"}"#,
        );
        assert_eq!(drawn["device"], "Studio, llvmpipe (LLVM 19)");
        assert_eq!(
            compared(&[("a", &drawn)])["answer"],
            format!("No verdict: {NO_CARD}")
        );
        let mut limited = json!({"limit": "The CPU"});
        limit_by_hold(&mut limited, &drawn);
        assert_eq!(limited["limit"], format!("The processor: {NO_CARD}"));
        let server = |shared: bool| json!({"side": "server", "shared": shared});
        assert_eq!(compared(&[("a", &server(false))]), same);
        let shared = compared(&[("a", &server(true))]);
        assert!(shared["answer"].as_str().unwrap().contains(SHARED));
    }

    #[test]
    fn analysis_cannot_replace_its_capture_through_path_or_hard_link_aliases() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "renium-profiler-output-{}",
            crate::automation::authorization::random_id()?
        ));
        fs::create_dir_all(&dir)?;
        let capture = dir.join("capture.gprx");
        let alias = dir.join("alias.gprx");
        fs::write(&capture, b"capture")?;
        fs::hard_link(&capture, &alias)?;
        let checks = (|| -> Result<()> {
            assert!(validate_output(&capture, &capture).is_err());
            assert!(validate_output(&capture, &dir.join("./capture.gprx")).is_err());
            assert!(validate_output(&capture, &alias).is_err());
            let metadata = metadata_path(&capture);
            assert!(validate_output(&capture, &metadata).is_err());
            assert!(
                validate_output(&capture, &dir.join("not-created/../capture.gprx.json")).is_err()
            );
            #[cfg(unix)]
            {
                let link = dir.join("alias-dir");
                std::os::unix::fs::symlink(&dir, &link)?;
                assert!(
                    validate_output(&capture, &link.join("not-created/../capture.gprx.json"))
                        .is_err()
                );
            }
            fs::write(&metadata, b"metadata")?;
            let metadata_alias = dir.join("metadata-alias.json");
            fs::hard_link(&metadata, &metadata_alias)?;
            assert!(validate_output(&capture, &metadata).is_err());
            assert!(validate_output(&capture, &metadata_alias).is_err());
            assert!(validate_output(&capture, &dir.join("new.json")).is_ok());
            fs::write(dir.join("existing.json"), b"old analysis")?;
            assert!(validate_output(&capture, &dir.join("existing.json")).is_ok());
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        checks
    }
}
