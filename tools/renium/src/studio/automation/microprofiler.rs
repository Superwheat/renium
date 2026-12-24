//! MicroProfiler captures on disk: a `.gprx` as Studio recorded it, with what
//! else was measured beside it, and the analysis of both.
use super::*;
use std::collections::BTreeSet;

mod compare;
mod gprx;
mod join;
mod study;
pub(super) use study::VARIANTS;

/// Studio ends a recording at 128 MiB, after the frame that filled it.
pub(super) const MAX_CAPTURE_BYTES: u64 = 160 * 1024 * 1024;

/// Whose work a whole answer is about.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Whose {
    #[default]
    Process,
    /// A server in a process of its own, which has a window as well.
    Server,
    /// A server in the process of its client and of Edit.
    SharedServer,
}

impl Whose {
    fn of(measured: &Value) -> Self {
        match (&measured["side"], &measured["shared"]) {
            (side, _) if side != "server" => Self::Process,
            (_, Value::Bool(true)) => Self::SharedServer,
            _ => Self::Server,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Question<'a> {
    pub whose: Whose,
    pub frame: Option<u32>,
    pub top: usize,
    pub scope: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub counter: Option<&'a str>,
    /// Frames at the start that are older than the measurement.
    pub earlier: u64,
    /// Whether the answer goes to a file, which has room for every frame.
    pub every: bool,
}

impl Question<'_> {
    /// Whether the whole answer is wanted, not one scope or counter of it.
    pub fn asks_all(&self) -> bool {
        self.frame.is_none() && self.scope.is_none() && self.counter.is_none()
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

fn earlier(measured: &Value) -> u64 {
    measured["earlierFrames"].as_u64().unwrap_or(0)
}

/// Says before the answer what keeps these captures from telling which variant
/// is faster: a window Studio held, or pictures that differ.
fn name_doubts(result: &mut Value, captures: &[(String, Value)]) {
    let held = |(_, measured): &&(String, Value)| measured["held"].is_string();
    let named: Vec<_> = (captures.iter().filter(held))
        .map(|(name, _)| name.as_str())
        .collect();
    let pictures: BTreeSet<_> = (captures.iter())
        .filter_map(|(_, measured)| measured["viewport"].as_str())
        .collect();
    let mut told = Vec::new();
    if let Some((_, measured)) = captures.iter().find(held) {
        result["held"] = measured["held"].clone();
        told.push(format!(
            "Studio held the window during {} (see held), so this does not tell which is faster in the game",
            named.join(", ")
        ));
    }
    if pictures.len() > 1 {
        let pictures = Vec::from_iter(pictures).join(" and ");
        told.push(format!(
            "The pictures differ, {pictures}, which changes the times by itself"
        ));
    }
    told.extend(result["answer"].as_str().map(str::to_owned));
    result["answer"] = json!(told.join(". "));
}

/// Compares captures measured in turns, as A B A B.
pub(super) fn compare(paths: &[PathBuf]) -> Result<Value> {
    if paths.len() < 2 || paths.len() % 2 == 1 {
        bail!(
            "compare takes captures in the order they were measured, in turns: `rbx perf compare a1.gprx b1.gprx a2.gprx b2.gprx`"
        );
    }
    let mut captures = Vec::new();
    let mut conditions = Vec::new();
    for path in paths {
        let (bytes, measured) = read_capture(path)?;
        let rows = study::rows(&bytes, earlier(&measured));
        captures.push(rows.with_context(|| path.display().to_string())?);
        conditions.push((path.display().to_string(), measured));
    }
    let turns = captures
        .chunks_exact(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect();
    let mut result = compare::answer(turns);
    name_doubts(&mut result, &conditions);
    Ok(result)
}

/// Compares the two variants that took turns while one capture ran.
pub(super) fn compare_variants(path: &Path) -> Result<Value> {
    let (bytes, measured) = read_capture(path)?;
    let turns = study::turns(&bytes, earlier(&measured))?;
    if turns.len() < 2 {
        bail!("The capture holds too few turns of A and B; measure longer, as with --seconds 20");
    }
    let mut result = compare::answer(turns);
    if measured["viewport"].is_string() {
        result["viewport"] = measured["viewport"].clone();
    }
    name_doubts(&mut result, &[("this recording".to_owned(), measured)]);
    result["capture"] = json!(path);
    Ok(result)
}

/// Puts beside each thing of a scene what the frames took less without it.
pub(super) fn add_costs(path: &Path, drawing: &mut Value) -> Result<()> {
    let (bytes, measured) = read_capture(path)?;
    let turns = study::views(&bytes, earlier(&measured))?;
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
                    _ => compare::cost(&beside),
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
    let whole = turns.iter().filter_map(|turn| turn.get(&0)).flatten();
    let [gpu, cpu] = compare::middle(whole);
    let view = drawing["view"].as_str().unwrap_or_default();
    drawing["view"] = json!(format!("GPU {gpu} ms, CPU {cpu} ms a frame, {view}"));
    drawing["turns"] = json!(turns.len());
    drawing["capture"] = json!(path);
    if measured["held"].is_string() {
        drawing["held"] = measured["held"].clone();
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
    let join = join::Join::of(&bytes, earlier(&measured))?;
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
    }
}

pub(super) fn analyze(path: &Path, mut question: Question, output: Option<&Path>) -> Result<Value> {
    if !(1..=50).contains(&question.top) {
        bail!("--top takes 1–50");
    }
    if [question.scope, question.thread, question.counter]
        .iter()
        .flatten()
        .any(|value| value.is_empty() || value.len() > 256)
    {
        bail!("--scope, --thread and --counter take 1–256 bytes");
    }
    if let Some(output) = output {
        validate_output(path, output)?;
    }
    let (bytes, measured) = read_capture(path)?;
    question.earlier = earlier(&measured);
    question.every = output.is_some();
    if question.asks_all() {
        question.whose = Whose::of(&measured);
    }
    let mut result = study::study(&bytes, &question, measured["scripts"].as_array())?;
    result["capture"] = json!(std::path::absolute(path)?);
    limit_by_hold(&mut result, &measured);
    if question.asks_all()
        && let Value::Object(measured) = measured
    {
        let seconds = |part: &Value| part["seconds"].as_f64().unwrap_or(0.0);
        let covered = seconds(&result) + seconds(&result["leftOut"]);
        if measured["seconds"]
            .as_f64()
            .is_some_and(|seconds| covered < seconds * 0.8)
        {
            result["note"] = json!(format!(
                "The recording holds the first {covered:.1} of {} s: it was full. heartbeat covers them all",
                measured["seconds"]
            ));
        }
        for (key, value) in measured {
            if !matches!(
                key.as_str(),
                "scripts" | "seconds" | "earlierFrames" | "startedAt" | "joined" | "shared"
            ) {
                result[key] = value;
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
            name_doubts(&mut result, &captures);
            result
        };
        let same = compared(&[("a.gprx", &free), ("b.gprx", &free)]);
        assert_eq!(same, json!({"answer": "CPU: B takes 2 ms less"}));
        let mixed = compared(&[("a.gprx", &free), ("b.gprx", &held)]);
        assert_eq!(mixed["held"], held["held"]);
        let answer = mixed["answer"].as_str().unwrap();
        assert!(
            answer.starts_with("Studio held the window during b.gprx (see held)")
                && answer.contains("1153x520, quality 21 and 800x600")
                && answer.ends_with("CPU: B takes 2 ms less"),
            "{answer}"
        );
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
