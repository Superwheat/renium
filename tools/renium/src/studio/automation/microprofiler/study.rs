//! What a capture says about its frames: where the time of each went, what the
//! slow ones did more, and the scopes, scripts, draw calls and traffic behind it.
use super::compare::{Difference, OF_MANY};
use super::gprx::{Capture, Counter, Segment, Span, ThreadFrame, Timer, Walk};
use super::{Question, Whose};
use ahash::HashMap;
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const SLOW_FRAMES: usize = 3;
/// How much longer than usual a scope has to take to be named for it, and how
/// much of a frame a variant has to change in one.
const LONGER_MS: f64 = 0.3;
const CHANGED_MS: f64 = 0.05;
/// A frame that lacks no more of what its threads logged is as good as whole:
/// in heavy recordings, without the logs of so small a part, 95% of the frames
/// wait less than a millisecond more or less.
const KEPT: f64 = 0.9;
const SCRIPT: &str = "Script_";
/// The node that holds every script once, beside the threads they ran on.
const SCRIPTS: u32 = 1;
/// Begins the scope that numbers a frame: by the thing that its view of a scene
/// is without, or by the turn of the variants.
const MARK: &str = "renium:";
/// Ends the scope of a frame in which the event came that others count from.
const EVENT: &str = "since";
/// What a live server has for one of its heartbeats, 60 a second.
pub(super) const LIVE_HEARTBEAT_MS: f64 = 1000.0 / 60.0;
const GPU_TIME: &str = "frame_stats/basic/gpu_device_time_microsec";
const MAX_LABELS: usize = 64;
const DRAW_CALLS: &str = "DrawCount";
const TRIANGLES: &str = "TriCount";

/// What a moment of a thread was for.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Part {
    Scripts,
    LuauGc,
    Physics,
    Render,
    Network,
    Sound,
    Studio,
    #[default]
    Other,
    Waiting,
    Idle,
    Background,
}

const PARTS: [(Part, &str); 9] = [
    (Part::Scripts, "scripts"),
    (Part::LuauGc, "luauGc"),
    (Part::Physics, "physics"),
    (Part::Render, "render"),
    (Part::Network, "network"),
    (Part::Sound, "sound"),
    (Part::Studio, "studio"),
    (Part::Other, "other"),
    (Part::Waiting, "waiting"),
];

impl Part {
    fn of(timer: &Timer, outer: Part) -> Part {
        if outer == Part::Background {
            return outer;
        }
        match (timer.group.as_str(), timer.name.as_str()) {
            ("Runtime", name) if name.starts_with("Thread (BG)") => Part::Background,
            ("Runtime", "Sleep")
            | (_, "waitOnGpu" | "acquireFramebuffer" | "acquireSwapchains" | "WaitForLock")
            | (_, "waitUntilCompleted" | "waitUntilEmpty") => Part::Waiting,
            ("Render", "PrepareStandalone" | "Prepare2dWindow") | ("Qt" | "QtUIThread", _) => {
                Part::Studio
            }
            ("Render", "PrepareBound" | "Perform") => Part::Render,
            ("Jobs", name) if name.starts_with("RenderJob") => Part::Render,
            ("Script", "GC") | ("Jobs", "LuaGc") => Part::LuauGc,
            ("Script" | "LuaBridge", _) => Part::Scripts,
            // How Renium's plugin talks to Renium; no game has web sockets.
            ("Network", name) if name.starts_with("WsClient") => Part::Studio,
            ("Physics" | "Simulation", _) | ("Jobs", "Simulation") => Part::Physics,
            ("Render" | "GPU", _) if outer != Part::Studio => Part::Render,
            ("Network", _) => Part::Network,
            ("Sound", _) | ("Jobs", "Sound") => Part::Sound,
            _ => outer,
        }
    }

    /// What the window does that a server has only in Studio.
    fn draws(self) -> bool {
        matches!(self, Part::Render | Part::Studio)
    }

    fn works(self) -> bool {
        !matches!(self, Part::Waiting | Part::Idle | Part::Background)
    }
}

/// A frame does not wait for the threads of files, connections and sound, which
/// work on beside it.
fn part_of_thread(name: &str, gpu: bool) -> Part {
    match name {
        "main" | "workers" => Part::Other,
        _ if gpu || name.contains("Render") => Part::Other,
        _ => Part::Background,
    }
}

/// Scopes that only carry others.
fn carrier(timer: &Timer) -> bool {
    match timer.group.as_str() {
        "Runtime" => timer.name == "Sleep" || timer.name.starts_with("Thread ("),
        "Jobs" => timer.name.starts_with("TS::") || timer.name.contains('('),
        "Qt" => true,
        _ => false,
    }
}

#[derive(Default)]
struct Tally {
    times: u64,
    sum: f64,
}

#[derive(Default)]
struct Node {
    name: u32,
    parent: u32,
    part: Part,
    ms: f64,
    times: u64,
    worst: f64,
    worst_frame: u32,
    now: f64,
    allocated: u64,
    labels: HashMap<String, Tally>,
    beside: Beside,
}

/// How a script ran in Parallel Luau.
#[derive(Default)]
struct Beside {
    most: usize,
    elapsed: f64,
    work: f64,
}

/// The entry of a scope, what it is for, and whether it runs in Parallel Luau.
type Place = (u32, Part, bool);

/// A scope that took another time than usual, by the entries it has, and how much
/// more or less.
struct Changed {
    nodes: Vec<u32>,
    path: String,
    more: f64,
}

/// A stay in a script or a label of Parallel Luau.
struct Run {
    node: u32,
    begin: i64,
    end: i64,
}

#[derive(Clone)]
pub(super) struct Row {
    id: u32,
    pub ms: f64,
    split: [f64; PARTS.len()],
    pub gpu: Option<f64>,
    /// Its draw calls and triangles.
    drawn: [f64; 2],
    /// The seconds since the last event.
    since: Option<f64>,
}

impl Row {
    /// A frame that waits for the display, which comes every 16 ms.
    #[cfg(test)]
    pub fn of(cpu: f64, gpu: Option<f64>) -> Self {
        let ms = cpu.max(16.0);
        let mut split = [0.0; PARTS.len()];
        split[Part::Waiting as usize] = ms - cpu;
        Self {
            id: 0,
            ms,
            split,
            gpu,
            drawn: [0.0; 2],
            since: None,
        }
    }

    pub fn cpu(&self) -> f64 {
        self.ms - self.split[Part::Waiting as usize]
    }

    /// What the frame needed, however long a cap or the display made it wait: the
    /// longer of its work on the CPU and the GPU. A frame that hardly waited had
    /// no longer work on a GPU that is not timed.
    pub fn work(&self) -> Option<f64> {
        let cpu = self.cpu();
        match self.gpu {
            Some(gpu) => Some(cpu.max(gpu)),
            None => (cpu >= self.ms * 0.9).then_some(cpu),
        }
    }
}

/// A value of the frames, when it is known of most of them.
pub(super) fn known(rows: &[Row], value: impl Fn(&Row) -> Option<f64>) -> Option<Vec<f64>> {
    let known: Vec<_> = rows.iter().filter_map(value).collect();
    (known.len() * 2 > rows.len()).then_some(known)
}

/// The value that this share of them does not exceed.
pub(super) fn quantile(mut values: Vec<f64>, share: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let at = (values.len() as f64 * share).ceil().max(1.0) as usize - 1;
    values.get(at).copied().unwrap_or(0.0)
}

/// The percentage of frames that needed longer than the budget.
pub(super) fn over(work: &[f64], budget: f64) -> f64 {
    let over = work.iter().filter(|ms| **ms > budget).count();
    over as f64 * 100.0 / work.len().max(1) as f64
}

#[derive(Default)]
pub(super) struct Study {
    nodes: Vec<Node>,
    names: Vec<String>,
    name_ids: HashMap<String, u32>,
    children: HashMap<(u32, u32), u32>,
    pub rows: Vec<Row>,
    pub platform: String,
    walk: Walk,
    whose: Whose,
    /// How many frames lack too much to be counted, all their time and the longest.
    lost: (u32, f64, f64),
    /// How many of those counted lack a little, and the most that one lacks.
    partial: (u32, f64),
    /// The numbers that Renium gave frames.
    marks: Vec<(usize, usize)>,
    /// When the last event came, in milliseconds, and how many there were.
    event: Option<f64>,
    events: usize,
    /// What the frames of each turn, or of each step since an event, took by
    /// scope.
    taken: BTreeMap<usize, HashMap<u32, f64>>,
    slow: Vec<(usize, f64, HashMap<u32, f64>)>,
    traffic: HashMap<(bool, u8), (u64, u64)>,
    counters: HashMap<String, Vec<(u32, f64)>>,
    first: Option<u32>,
    last: u32,
}

pub(super) fn rounded(value: f64) -> f64 {
    let scale = if value.abs() < 10.0 { 1000.0 } else { 100.0 };
    // No difference is not a negative one.
    (value * scale).round() / scale + 0.0
}

/// Whether a name holds one of the words between `|`; `*` stands for any text.
fn matches(mask: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    mask.to_lowercase().split('|').any(|word| {
        let mut rest = name.as_str();
        word.split('*').all(|part| match rest.find(part) {
            Some(at) => {
                rest = &rest[at + part.len()..];
                true
            }
            None => false,
        })
    })
}

/// The numbers a scope's label names, as in `Emitters: 32`.
fn numbers(label: &str) -> Vec<(String, f64)> {
    let mut pairs = Vec::new();
    let mut key: Vec<&str> = Vec::new();
    for word in label.split([' ', ':', '=']).filter(|word| !word.is_empty()) {
        match word.parse() {
            Ok(value) if word.ends_with(|c: char| c.is_ascii_digit()) && !key.is_empty() => {
                pairs.push((key.join(" "), value));
                key.clear();
            }
            _ => key.push(word),
        }
    }
    pairs
}

/// A timer as the study knows it, whatever number a segment gave it.
struct Scope {
    name: u32,
    timer: Timer,
    carrier: bool,
    /// A job or an event of the window. What no scope in it explains is told.
    job: bool,
    script: bool,
    parallel: bool,
}

enum Mark {
    Number(usize),
    Event,
}

/// What a scope says of its frame. Studio names what a plugin times, as in the
/// Edit window, another way than what the game does.
fn marked(name: &str) -> Option<Mark> {
    let scope = (name.strip_prefix('\'')).or_else(|| name.strip_prefix("Script/::"))?;
    match scope.strip_prefix(MARK)?.trim_end_matches('\'') {
        EVENT => Some(Mark::Event),
        number => number.parse().ok().map(Mark::Number),
    }
}

impl Study {
    fn name(&mut self, name: &str) -> u32 {
        if let Some(id) = self.name_ids.get(name) {
            return *id;
        }
        let id = self.names.len() as u32;
        self.names.push(name.to_owned());
        self.name_ids.insert(name.to_owned(), id);
        id
    }

    fn node(&mut self, parent: u32, name: u32, part: Part) -> u32 {
        let next = self.nodes.len() as u32;
        let node = *self.children.entry((parent, name)).or_insert(next);
        if node == next {
            self.nodes.push(Node {
                name,
                parent,
                part,
                ..Default::default()
            });
        }
        node
    }

    /// A study with its two roots: the threads', and the scripts'.
    fn new() -> Self {
        let mut study = Self::default();
        let name = study.name("");
        for _ in 0..=SCRIPTS {
            study.nodes.push(Node {
                name,
                ..Default::default()
            });
        }
        study
    }

    fn of(bytes: &[u8], question: &Question) -> Result<Self> {
        let mut study = Self::new();
        study.whose = question.whose;
        let capture = Capture::open(bytes)?;
        for index in 0..capture.segments.len() {
            let mut segment = capture.segment(index)?;
            segment.leave_out(question.first);
            study.segment(segment, question);
        }
        Ok(study)
    }

    fn segment(&mut self, mut segment: Segment, question: &Question) {
        let scopes = std::mem::take(&mut segment.timers)
            .into_iter()
            .map(|(id, timer)| {
                let script = timer.name.starts_with(SCRIPT);
                let scope = Scope {
                    name: self.name(&match timer.name.strip_prefix(SCRIPT) {
                        Some(name) => name.to_owned(),
                        None if timer.user => format!("'{}'", timer.name),
                        None => format!("{}/{}", timer.group, timer.name),
                    }),
                    carrier: carrier(&timer),
                    job: match timer.group.as_str() {
                        "Jobs" => timer.name.contains('('),
                        group => group == "Qt",
                    },
                    script,
                    parallel: timer.name == "resumeVMThreads",
                    timer,
                };
                (id, scope)
            })
            .collect();
        let counters = std::mem::take(&mut segment.counters);
        // Some graphics drivers time a frame as a whole, not its scopes.
        let gpu: HashMap<u32, f64> = counters
            .iter()
            .filter(|counter| counter.path == GPU_TIME)
            .flat_map(|counter| &counter.samples)
            .filter(|(_, time)| *time > 0.0)
            .map(|(frame, time)| (*frame, time / 1000.0))
            .collect();
        if self.platform.is_empty() {
            self.platform = std::mem::take(&mut segment.platform);
        }
        for frame in &segment.frames {
            self.first.get_or_insert(frame.id);
            self.last = frame.id;
            let threads = self.walk.frame(&segment, frame);
            let ms = frame.end.saturating_sub(frame.begin) as f64 * segment.cpu_ms;
            let kept = self.walk.kept;
            if kept < KEPT {
                let (frames, all, longest) = self.lost;
                self.lost = (frames + 1, all + ms, longest.max(ms));
            }
            let known = self.walk.follows && kept >= KEPT;
            if question.frame.map_or(!known, |id| id != frame.id) {
                continue;
            }
            if kept < 1.0 {
                let (frames, most) = self.partial;
                self.partial = (frames + 1, most.max(1.0 - kept));
            }
            if ms > 0.0 {
                let row = Row {
                    id: frame.id,
                    ms,
                    split: [0.0; PARTS.len()],
                    gpu: gpu.get(&frame.id).copied(),
                    drawn: [0.0; 2],
                    since: None,
                };
                let begin = frame.begin as f64 * segment.cpu_ms;
                self.frame(&segment, &scopes, (row, begin), &threads, question);
            }
        }
        // A segment begins with samples of the frames before it.
        let Some(first) = self.first else { return };
        for Counter { path, samples } in counters {
            let known = self.counters.entry(path).or_default();
            let last = known.last().map(|(frame, _)| *frame);
            known.extend(samples.into_iter().filter(|(frame, _)| {
                *frame >= first
                    && Some(*frame) > last
                    && question.frame.is_none_or(|asked| asked == *frame)
            }));
        }
    }

    fn frame(
        &mut self,
        segment: &Segment,
        scopes: &HashMap<u32, Scope>,
        (mut row, begin): (Row, f64),
        threads: &[ThreadFrame],
        question: &Question,
    ) {
        let mut touched = Vec::new();
        let mut changes: Vec<(i64, usize, Part)> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let mut gpu = 0.0;
        for (slot, thread) in threads.iter().enumerate() {
            let Some(known) = segment.threads.get(&thread.thread) else {
                continue;
            };
            let shown = match known.name.as_str() {
                name if name.starts_with("RBX Worker") => "workers",
                "RBX Main" => "main",
                name => name,
            };
            let slot = if shown == "main" { 0 } else { slot + 1 };
            let counted = question
                .thread
                .is_none_or(|mask| matches(mask, shown) || matches(mask, &known.name));
            let part = part_of_thread(shown, thread.gpu);
            let shown = self.name(shown);
            let root = self.node(0, shown, part);
            let timed = !thread.gpu && part == Part::Other;
            let scale = match thread.gpu {
                true => segment.gpu_ms,
                false => segment.cpu_ms,
            };
            let mut places = Vec::with_capacity(thread.spans.len());
            // When each job and event of the window ends, and what it did outside of
            // the scopes in it: first those that are open, then the others.
            let mut jobs: Vec<(u32, Part, i64, f64)> = Vec::new();
            let mut ended = Vec::new();
            // When what runs in parallel on this thread ends, by its entry.
            let mut ends: HashMap<u32, i64> = HashMap::default();
            for span in &thread.spans {
                let (outer, outer_part, parallel) = match span.parent {
                    Some(parent) => places[parent as usize],
                    None => (root, Part::Other, false),
                };
                let Some(scope) = scopes.get(&span.timer) else {
                    places.push((outer, outer_part, parallel));
                    continue;
                };
                let parallel = parallel || scope.parallel;
                let part = Part::of(&scope.timer, outer_part);
                let again = scope.script && self.nodes[outer as usize].name == scope.name;
                let length = (span.end - span.begin).max(0) as f64 * scale;
                while let Some(job) = jobs.pop_if(|(.., end, _)| *end <= span.begin) {
                    ended.push(job);
                }
                let carries = (scope.carrier || again) && !scope.job && part != Part::Waiting;
                if outer == root
                    && !carries
                    && let Some((.., own)) = jobs.last_mut()
                {
                    *own -= length;
                }
                if scope.job {
                    jobs.push((scope.name, part, span.end, length));
                }
                if scope.carrier || again {
                    let outer = match part {
                        Part::Background if outer_part != part => {
                            let name = self.name("background");
                            self.node(0, name, part)
                        }
                        _ => outer,
                    };
                    places.push((outer, part, parallel));
                    continue;
                }
                if thread.gpu && span.parent.is_none() {
                    gpu += length;
                }
                let mut place = outer;
                // A script has one entry for all the places it runs from.
                let script = scope.script.then_some(SCRIPTS);
                for outer in [Some(outer), script].into_iter().flatten() {
                    place = self.node(outer, scope.name, part);
                    if counted {
                        self.stay(place, length, &mut touched);
                        let drawn = self.nodes[place as usize].label(segment, span, part);
                        self.draw(place, drawn, &mut row);
                    }
                }
                if parallel && counted && (scope.script || scope.timer.user) {
                    let (begin, end) = (span.begin, span.end);
                    for node in [Some(place), script].into_iter().flatten() {
                        let last = ends.entry(node).or_insert(i64::MIN);
                        if end > *last {
                            *last = end;
                            runs.push(Run { node, begin, end });
                        }
                    }
                }
                places.push((place, part, parallel));
            }
            if timed {
                add_changes(&thread.spans, &places, slot, &mut changes);
            }
            ended.extend(jobs);
            for (name, part, _, own) in ended.into_iter().filter(|job| counted && job.3 > 0.0) {
                let place = self.node(root, name, part);
                self.stay(place, own, &mut touched);
            }
            self.events(thread, &places);
        }
        if self.whose == Whose::Server {
            leave_window_out(&mut changes);
        }
        changes.sort_by_key(|(at, ..)| *at);
        let length = (row.ms / segment.cpu_ms) as i64;
        row.split = split(&changes, threads.len() + 1, length).map(|ticks| ticks * segment.cpu_ms);
        row.gpu = match self.whose {
            Whose::Server | Whose::Undrawn => Some(0.0),
            _ if gpu > 0.0 => Some(gpu),
            _ => row.gpu,
        };
        self.end_parallel(runs, segment.cpu_ms);
        self.end_frame(row, begin, touched, question);
    }

    /// Adds what a stay in a scope drew to its frame: the whole picture with its
    /// shadows, which no scope of theirs counts, but without Roblox's own panels.
    /// A server draws only in Studio.
    fn draw(&self, place: u32, drawn: [f64; 2], row: &mut Row) {
        let way = match self.title(place) {
            _ if self.whose == Whose::Server => return,
            "Render/Scene" => 1.0,
            "Render/Scene2D" => -1.0,
            _ => return,
        };
        row.drawn = [0, 1].map(|at| row.drawn[at] + drawn[at] * way);
    }

    /// Adds a stay in a scope to this frame.
    fn stay(&mut self, place: u32, length: f64, touched: &mut Vec<u32>) {
        let node = &mut self.nodes[place as usize];
        if node.now == 0.0 {
            touched.push(place);
        }
        node.now += length;
        node.times += 1;
    }

    /// Adds what a thread sent, received and allocated, by the places of its
    /// scopes.
    fn events(&mut self, thread: &ThreadFrame, places: &[Place]) {
        for event in &thread.events {
            match event.kind {
                3 | 4 => {
                    let what = (event.data >> 40) as u8 & 31;
                    let sent = self.traffic.entry((event.kind == 4, what)).or_default();
                    sent.0 += 1;
                    sent.1 += event.data & 0xffff_ffff;
                }
                20 => {
                    if let Some(span) = event.span
                        && let (node, Part::Scripts, _) = places[span as usize]
                    {
                        self.nodes[node as usize].allocated += event.extra >> 32;
                    }
                }
                _ => {}
            }
        }
    }

    /// Adds what ran in parallel in a frame, by when it ran.
    fn end_parallel(&mut self, mut runs: Vec<Run>, scale: f64) {
        runs.sort_unstable_by_key(|run| (run.node, run.begin));
        for runs in runs.chunk_by(|a, b| a.node == b.node) {
            let beside = &mut self.nodes[runs[0].node as usize].beside;
            let mut open: Vec<i64> = Vec::new();
            let mut until = i64::MIN;
            for Run { begin, end, .. } in runs {
                open.retain(|other| other > begin);
                open.push(*end);
                beside.most = beside.most.max(open.len());
                beside.work += (end - begin) as f64 * scale;
                beside.elapsed += (end - until.max(*begin)).max(0) as f64 * scale;
                until = until.max(*end);
            }
        }
    }

    /// Adds a frame that took `touched` scopes to what is known of them.
    fn end_frame(&mut self, mut row: Row, begin: f64, touched: Vec<u32>, question: &Question) {
        let mut group = None;
        for node in &touched {
            let node = &mut self.nodes[*node as usize];
            match marked(&self.names[node.name as usize]) {
                Some(Mark::Number(number)) => {
                    self.marks.push((number, self.rows.len()));
                    group = Some(number).filter(|_| question.turns);
                }
                Some(Mark::Event) => {
                    self.event = Some(begin);
                    self.events += 1;
                }
                None => {}
            }
            node.ms += node.now;
            if node.now > node.worst {
                (node.worst, node.worst_frame) = (node.now, row.id);
            }
        }
        if let Some(event) = self.event {
            let since = (begin - event) / 1000.0;
            row.since = Some(since);
            group = Some(question.step_of(since));
        }
        if let Some(group) = group {
            let taken = self.taken.entry(group).or_default();
            for node in &touched {
                *taken.entry(*node).or_default() += self.nodes[*node as usize].now;
            }
        }
        let length = self.length(&row);
        if self.slow.len() < SLOW_FRAMES || self.slow.last().is_some_and(|last| last.1 < length) {
            let scopes = touched
                .iter()
                .map(|node| (*node, self.nodes[*node as usize].now))
                .collect();
            self.slow.push((self.rows.len(), length, scopes));
            self.slow.sort_by(|a, b| b.1.total_cmp(&a.1));
            self.slow.truncate(SLOW_FRAMES);
        }
        for node in touched {
            self.nodes[node as usize].now = 0.0;
        }
        self.rows.push(row);
    }

    /// How long a frame was: on a server, without what it waited.
    fn length(&self, row: &Row) -> f64 {
        match self.whose {
            Whose::Server => row.cpu(),
            _ => row.ms,
        }
    }
}

impl Node {
    /// Counts what a stay is labelled with, and gives its draw calls and
    /// triangles.
    fn label(&mut self, segment: &Segment, span: &Span, part: Part) -> [f64; 2] {
        let mut drawn = [0.0; 2];
        let mut texts = span.labels.iter().filter_map(|label| segment.label(*label));
        if part == Part::Scripts {
            // An engine call from a script names the member and the class.
            match (texts.next(), texts.next()) {
                (Some(member), Some(class)) => self.count(format!("{class}.{member}"), 0.0),
                (Some(label), None) => self.count(label.to_owned(), 0.0),
                _ => {}
            }
            return drawn;
        }
        for text in texts {
            for (key, value) in numbers(text) {
                match key.as_str() {
                    DRAW_CALLS | "Batches" => drawn[0] += value,
                    TRIANGLES | "Triangles" => drawn[1] += value,
                    _ => {}
                }
                self.count(key, value);
            }
        }
        drawn
    }

    fn count(&mut self, key: String, value: f64) {
        if self.labels.len() < MAX_LABELS || self.labels.contains_key(&key) {
            let tally = self.labels.entry(key).or_default();
            tally.times += 1;
            tally.sum += value;
        }
    }

    fn number(&self, key: &str) -> f64 {
        self.labels.get(key).map_or(0.0, |tally| tally.sum)
    }
}

/// Adds when a thread began and ended what each of its scopes is for.
fn add_changes(all: &[Span], places: &[Place], slot: usize, changes: &mut Vec<(i64, usize, Part)>) {
    let mut open: Vec<usize> = Vec::new();
    let spans = all.iter().map(Some).chain([None]).enumerate();
    for (index, span) in spans {
        while open.last().map(|top| *top as u32) != span.and_then(|span| span.parent)
            && let Some(top) = open.pop()
        {
            let below = open.last().map_or(Part::Idle, |index| places[*index].1);
            changes.push((all[top].end, slot, below));
        }
        if let Some(span) = span {
            changes.push((span.begin, slot, places[index].1));
            open.push(index);
        }
    }
}

/// A server does nothing for its game while it draws its window.
fn leave_window_out(changes: &mut [(i64, usize, Part)]) {
    for (.., part) in changes.iter_mut().filter(|(.., part)| part.draws()) {
        *part = Part::Waiting;
    }
}

/// Gives every moment of a frame to what it was for: what the main thread does,
/// while that waits what the other threads do, and else the wait itself.
fn split(changes: &[(i64, usize, Part)], threads: usize, length: i64) -> [f64; PARTS.len()] {
    let mut now = vec![Part::Idle; threads];
    let mut working = [0u32; PARTS.len()];
    let mut split = [0.0; PARTS.len()];
    let mut last = 0;
    for (at, slot, part) in changes.iter().copied().chain([(length, 0, Part::Idle)]) {
        let passed = (at - last) as f64;
        last = at;
        let others: u32 = working.iter().sum();
        if now[0].works() {
            split[now[0] as usize] += passed;
        } else if others > 0 {
            for (part, count) in working.iter().enumerate() {
                split[part] += passed * f64::from(*count) / f64::from(others);
            }
        } else {
            split[Part::Waiting as usize] += passed;
        }
        if slot > 0 {
            if now[slot].works() {
                working[now[slot] as usize] -= 1;
            }
            if part.works() {
                working[part as usize] += 1;
            }
        }
        now[slot] = part;
    }
    split
}

/// What took longest of a frame, waiting aside.
fn longest(split: &[f64; PARTS.len()]) -> (&'static str, f64) {
    PARTS
        .iter()
        .zip(split)
        .filter(|((part, _), _)| *part != Part::Waiting)
        .map(|((_, name), ms)| (*name, *ms))
        .fold(
            ("nothing", 0.0),
            |most, part| if part.1 > most.1 { part } else { most },
        )
}
/// Which of so many variants has this turn. A B C, C B A, A B C: a trend over the
/// whole recording evens out.
pub(in crate::studio::automation) fn variant_of(turn: usize, variants: usize) -> usize {
    let at = turn % variants;
    match turn / variants % 2 {
        0 => at,
        _ => variants - 1 - at,
    }
}

/// The frames in which A was on and those in which B was.
pub(super) type Pair = (Vec<Row>, Vec<Row>);

/// The frames of each variant in one round of all.
pub(super) type Round = Vec<Vec<Row>>;

/// A large number as people write it: 1.2M, 640k.
fn short(number: f64) -> String {
    match number {
        1e6.. => format!("{}M", (number / 1e5).round() / 10.0),
        1e4.. => format!("{}k", (number / 1e3).round()),
        _ => number.round().to_string(),
    }
}

/// How much a frame of these drew, where one did.
pub(super) fn drawn<'a>(rows: impl ExactSizeIterator<Item = &'a Row> + Clone) -> String {
    let [calls, triangles] = [0, 1].map(|at| mean(rows.clone().map(|row| row.drawn[at])));
    match calls > 0.0 {
        true => format!(
            ", {} draw calls, {} triangles",
            short(calls),
            short(triangles)
        ),
        false => String::new(),
    }
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len().max(1) as f64;
    values.sum::<f64>() / count
}

/// The time of the GPU, which works for no server.
fn shown_gpu(gpu: Option<f64>) -> Option<f64> {
    gpu.filter(|ms| *ms > 0.0).map(rounded)
}

fn shown_split(split: &[f64; PARTS.len()]) -> Value {
    PARTS
        .iter()
        .zip(split)
        .filter(|(_, ms)| **ms >= 0.005)
        .map(|((_, name), ms)| ((*name).to_owned(), json!(rounded(*ms))))
        .collect::<Map<_, _>>()
        .into()
}

/// Names of what the engine's replication events carry.
fn traffic_kind(kind: u8) -> &'static str {
    match kind {
        1 | 2 => "physics",
        3 => "input",
        4..=6 => "instances",
        7 => "properties",
        8 | 13 => "attributes and tags",
        12 => "remotes",
        15 | 20 => "terrain",
        16..=19 | 21 => "streaming",
        _ => "data",
    }
}

impl Study {
    fn frames(&self) -> f64 {
        self.rows.len().max(1) as f64
    }

    fn title(&self, node: u32) -> &str {
        &self.names[self.nodes[node as usize].name as usize]
    }

    fn path(&self, mut node: u32) -> String {
        let mut parts = Vec::new();
        while node > SCRIPTS {
            parts.push(self.title(node));
            node = self.nodes[node as usize].parent;
        }
        parts.reverse();
        parts.join(" > ")
    }

    /// The children of every node, longest first.
    fn tree(&self) -> Vec<Vec<u32>> {
        let mut tree = vec![Vec::new(); self.nodes.len()];
        for (index, node) in self.nodes.iter().enumerate().skip(2) {
            let shown = self.whose != Whose::Server || !node.part.draws();
            if shown && node.times > 0 || node.parent == 0 {
                tree[node.parent as usize].push(index as u32);
            }
        }
        for children in &mut tree {
            children.sort_by(|a, b| self.ms(*b).total_cmp(&self.ms(*a)));
        }
        tree[0].sort_by_key(|root| self.title(*root) != "main");
        tree
    }

    fn ms(&self, node: u32) -> f64 {
        self.nodes[node as usize].ms
    }

    /// One scope in words: its time in each frame, how often it ran, what its
    /// labels say.
    fn words(&self, node: u32) -> String {
        let frames = self.frames();
        let at = &self.nodes[node as usize];
        let mut text = format!("{} {}", rounded(at.ms / frames), self.title(node));
        let times = at.times as f64 / frames;
        if !(0.9..1.5).contains(&times) {
            text += &format!(" x{}", rounded((times * 10.0).round() / 10.0));
        }
        if at.worst > 0.5 && at.worst > at.ms / frames * 3.0 {
            text += &format!(" (worst {} in frame {})", rounded(at.worst), at.worst_frame);
        }
        let allocated = at.allocated as f64 / 1024.0 / frames;
        if allocated >= 1.0 {
            text += &format!(" allocates {} KB", rounded(allocated));
        }
        text
    }

    fn labels(&self, node: u32) -> String {
        let at = &self.nodes[node as usize];
        let mut labels: Vec<_> = at.labels.iter().collect();
        labels.sort_by(|a, b| b.1.times.cmp(&a.1.times).then(a.0.cmp(b.0)));
        let labels: Vec<_> = labels
            .iter()
            .filter(|(_, tally)| at.part == Part::Scripts || tally.sum > 0.0)
            .take(3)
            .map(|(key, tally)| match at.part {
                Part::Scripts => format!("{key} x{}", rounded(tally.times as f64 / self.frames())),
                _ => format!("{key} {}", rounded(tally.sum / tally.times as f64)),
            })
            .collect();
        match labels.is_empty() {
            true => String::new(),
            false => format!(" [{}]", labels.join(", ")),
        }
    }

    /// The `lines` longest scopes under some nodes, indented below their caller;
    /// a scope that is all of its caller shares the line.
    fn lines(&self, tree: &[Vec<u32>], roots: &[u32], lines: usize) -> Vec<String> {
        let whole = |node: u32| {
            let parent = self.nodes[node as usize].parent;
            !roots.contains(&node) && self.ms(node) >= self.ms(parent) * 0.9
        };
        let mut all = Vec::new();
        let mut open = roots.to_vec();
        while let Some(node) = open.pop() {
            if !whole(node) {
                all.push(self.ms(node));
            }
            open.extend(&tree[node as usize]);
        }
        all.sort_by(|a, b| b.total_cmp(a));
        let least = all
            .get(lines)
            .copied()
            .unwrap_or(0.0)
            .max(0.002 * self.frames());
        let mut text: Vec<String> = Vec::new();
        let mut open: Vec<(u32, usize)> = roots.iter().rev().map(|node| (*node, 0)).collect();
        while let Some((node, depth)) = open.pop() {
            if self.ms(node) <= least {
                continue;
            }
            let joins = whole(node) && depth > 0;
            if joins && let Some(line) = text.last_mut() {
                *line += &format!(" > {}{}", self.title(node), self.labels(node));
            } else {
                text.push("  ".repeat(depth) + &self.words(node) + &self.labels(node));
            }
            let depth = if joins { depth } else { depth + 1 };
            open.extend(
                tree[node as usize]
                    .iter()
                    .rev()
                    .map(|child| (*child, depth)),
            );
        }
        text
    }

    /// The scopes that took another time than usual, each followed down to where
    /// most of it is, with how much more or less they took.
    fn changed(
        &self,
        tree: &[Vec<u32>],
        taken: impl Fn(u32) -> f64,
        usual: impl Fn(u32) -> f64,
    ) -> Vec<Changed> {
        let more = |node: u32| taken(node) - usual(node);
        let most_of = |mut node: u32| {
            let way = more(node).signum();
            while let Some(next) = tree[node as usize]
                .iter()
                .copied()
                .max_by(|a, b| (more(*a) * way).total_cmp(&(more(*b) * way)))
                .filter(|next| more(*next) * way >= more(node) * way * 0.6)
            {
                node = next;
            }
            node
        };
        let mut places = Vec::new();
        for root in &tree[0] {
            if self.nodes[*root as usize].part == Part::Background {
                continue;
            }
            for child in &tree[*root as usize] {
                let mut node = most_of(*child);
                let mut path = self.path(node);
                // What a script did is known at its own entry.
                let name = self.nodes[node as usize].name;
                let mut scripts = tree[SCRIPTS as usize].iter();
                if let Some(script) = scripts.find(|own| self.nodes[**own as usize].name == name) {
                    let inside = most_of(*script);
                    if inside != *script {
                        path += &self.path(inside)[self.title(*script).len()..];
                        node = inside;
                    }
                }
                if self.nodes[node as usize].part != Part::Waiting {
                    places.push((more(node), node, path));
                }
            }
        }
        places.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()));
        // The engine does the same work now on one thread and now on another.
        let whose = |node: u32| match &self.nodes[node as usize] {
            own if own.part == Part::Scripts => (0, node),
            own => (1, own.name),
        };
        let mut found: Vec<Changed> = Vec::new();
        for (more, node, path) in places {
            let same = |known: &&mut Changed| whose(known.nodes[0]) == whose(node);
            match found.iter_mut().find(same) {
                Some(known) if known.nodes.contains(&node) => {}
                Some(known) => {
                    known.nodes.push(node);
                    known.more += more;
                }
                None => found.push(Changed {
                    nodes: vec![node],
                    path,
                    more,
                }),
            }
        }
        found.sort_by(|a, b| b.more.abs().total_cmp(&a.more.abs()));
        found
    }

    /// What made a frame, or the frames of a step, longer than usual.
    fn excess(
        &self,
        tree: &[Vec<u32>],
        taken: impl Fn(u32) -> f64,
        usual: impl Fn(u32) -> f64,
        waited: f64,
    ) -> Vec<String> {
        let changed = self.changed(tree, taken, &usual).into_iter();
        let mut found: Vec<_> = changed
            .filter(|scope| scope.more >= LONGER_MS)
            .map(|Changed { nodes, path, more }| {
                let usual = nodes.into_iter().map(&usual).sum();
                let (more, usual) = (rounded(more), rounded(usual));
                (more, format!("+{more} {path} (usually {usual})"))
            })
            .collect();
        if waited >= LONGER_MS && self.whose != Whose::Server {
            let text = "waiting for the display, the GPU or other programs on this computer";
            found.push((waited, format!("+{} {text}", rounded(waited))));
            found.sort_by(|a, b| b.0.total_cmp(&a.0));
        }
        found.into_iter().take(3).map(|(_, text)| text).collect()
    }

    /// The turns that so many variants took, round by round, where each has frames.
    pub fn rounds(&self, variants: usize) -> Vec<Round> {
        let mut rounds: BTreeMap<usize, Round> = BTreeMap::new();
        for (turn, row) in &self.marks {
            let round = rounds.entry(turn / variants);
            let round = round.or_insert_with(|| vec![Vec::new(); variants]);
            round[variant_of(*turn, variants)].push(self.rows[*row].clone());
        }
        rounds.retain(|_, round| round.iter().all(|rows| !rows.is_empty()));
        rounds.into_values().collect()
    }

    /// The scopes that surely took each variant more or less than the first.
    pub fn changed_by(self, variants: usize) -> Vec<Vec<String>> {
        let mut frames: BTreeMap<usize, f64> = BTreeMap::new();
        for (turn, _) in &self.marks {
            *frames.entry(*turn).or_default() += 1.0;
        }
        let study = self.summed();
        let tree = study.tree();
        let in_turn = |turn: usize, node: u32| {
            let taken = study.taken.get(&turn)?.get(&node).copied();
            Some(taken.unwrap_or_default() / frames.get(&turn)?)
        };
        let rounds = frames.keys().last().map_or(0, |last| last / variants + 1);
        let of = |variant: usize, nodes: &[u32]| {
            let round = |round: usize| {
                let turns = round * variants..(round + 1) * variants;
                let mut turns = turns.filter(|turn| variant_of(*turn, variants) == variant);
                let turn = turns.next()?;
                nodes.iter().map(|node| in_turn(turn, *node)).sum()
            };
            (0..rounds).map(round).collect::<Vec<_>>()
        };
        let middle = |times: Vec<Option<f64>>| {
            let known = Vec::from_iter(times.into_iter().flatten());
            mean(known.into_iter())
        };
        (0..variants)
            .map(|variant| {
                let changed = study.changed(
                    &tree,
                    |node| middle(of(variant, &[node])),
                    |node| middle(of(0, &[node])),
                );
                changed
                    .into_iter()
                    .filter(|scope| scope.more.abs() >= CHANGED_MS)
                    .filter_map(|Changed { nodes, path, .. }| {
                        let turns = of(0, &nodes).into_iter().zip(of(variant, &nodes));
                        let turns = Vec::from_iter(turns.filter_map(|(a, b)| a.zip(b)));
                        let told = Difference::of(&turns, &OF_MANY)?.changed()?;
                        Some(format!("{told} {path}"))
                    })
                    .take(3)
                    .collect()
            })
            .collect()
    }

    /// The frames of some rows in one line.
    pub fn line(&self, rows: &[&Row], budget: f64) -> String {
        let lengths = Vec::from_iter(rows.iter().map(|row| self.length(row)));
        let [middle, slow, longest] =
            [0.5, 0.95, 1.0].map(|share| rounded(quantile(lengths.clone(), share)));
        let mut line = format!(
            "{} frames, p50 {middle} ms, p95 {slow}, longest {longest}",
            rows.len()
        );
        if self.whose != Whose::Server {
            let cpu = quantile(rows.iter().map(|row| row.cpu()).collect(), 0.5);
            line += &format!(", CPU {}", rounded(cpu));
            let gpu = Vec::from_iter(rows.iter().filter_map(|row| row.gpu));
            if let Some(gpu) = shown_gpu(Some(quantile(gpu, 0.5))) {
                line += &format!(", GPU {gpu}");
            }
        }
        let work = Vec::from_iter(rows.iter().filter_map(|row| row.work()));
        let over = over(&work, budget);
        if over > 0.0 && work.len() * 2 > rows.len() {
            line += &format!(", {}% need over {budget} ms", rounded(over));
        }
        line + &drawn(rows.iter().copied())
    }

    /// The frames before the first event, and step by step since the last one.
    fn since(&self, tree: &[Vec<u32>], question: &Question) -> Value {
        let mut steps: BTreeMap<usize, Vec<&Row>> = BTreeMap::new();
        for row in &self.rows {
            let step = row.since.map_or(0, |since| question.step_of(since) + 1);
            steps.entry(step).or_default().push(row);
        }
        let empty = Vec::new();
        let before = steps.get(&0).unwrap_or(&empty);
        let waiting =
            |rows: &[&Row]| mean(rows.iter().map(|row| row.split[Part::Waiting as usize]));
        let length = |rows: &[&Row]| mean(rows.iter().map(|row| row.ms));
        let usual = |node: u32| {
            let since = self.taken.values().filter_map(|taken| taken.get(&node));
            (self.ms(node) - since.sum::<f64>()) / before.len().max(1) as f64
        };
        let mut lines = Vec::new();
        for (step, rows) in &steps {
            let line = self.line(rows, question.budget);
            let Some(step) = step.checked_sub(1) else {
                lines.push(format!("before: {line}"));
                continue;
            };
            let [from, to] = [step, step + 1].map(|step| rounded(step as f64 * question.step));
            lines.push(match step + 1 == question.top {
                true => format!("{from} s and later: {line}"),
                false => format!("{from} to {to} s: {line}"),
            });
            if !before.is_empty()
                && let Some(taken) = self.taken.get(&step)
            {
                let taken =
                    |node: u32| taken.get(&node).copied().unwrap_or(0.0) / rows.len() as f64;
                // A frame cap makes a frame with less work wait more, not last longer.
                let longer = length(rows) - length(before);
                let waited = (waiting(rows) - waiting(before)).min(longer);
                let longer = self.excess(tree, taken, usual, waited);
                lines.extend(longer.into_iter().map(|line| format!("  {line}")));
            }
        }
        json!({"events": self.events, "steps": lines})
    }

    /// Where a counter of memory settled, by the middle of its last quarter, and
    /// its peak, in megabytes.
    pub fn memory(&self, path: &str) -> Option<[f64; 2]> {
        let values = self.counters.get(path).filter(|known| !known.is_empty())?;
        let mb = |values: &[(u32, f64)], share| {
            let values = values.iter().map(|(_, bytes)| bytes / 1048576.0);
            quantile(values.collect(), share)
        };
        Some([mb(&values[values.len() * 3 / 4..], 0.5), mb(values, 1.0)])
    }

    /// The largest counters under a path, in megabytes.
    fn largest(&self, path: &str, top: usize) -> Vec<String> {
        let mut sizes: Vec<_> = self
            .counters
            .keys()
            .filter_map(|name| Some((name.strip_prefix(path)?, self.memory(name)?)))
            .filter(|(_, [_, peak])| *peak >= 1.0)
            .collect();
        sizes.sort_by(|a, b| b.1[0].total_cmp(&a.1[0]));
        sizes
            .into_iter()
            .take(top)
            .map(|(name, [settled, peak])| {
                let mut line = format!("{name} {}", rounded(settled));
                if peak - settled >= settled.mul_add(0.01, 1.0) {
                    line += &format!(", peak {}", rounded(peak));
                }
                line
            })
            .collect()
    }

    /// What drawing one view took, by pass, the most draw calls first.
    fn passes(&self, top: usize) -> Vec<String> {
        let mut passes: HashMap<&str, [f64; 4]> = HashMap::default();
        for (index, node) in self.nodes.iter().enumerate() {
            let title = self.title(index as u32);
            let drew = node.part == Part::Render && node.number(DRAW_CALLS) > 0.0;
            if drew && !title.ends_with("/Scene2D") {
                let sums = passes.entry(title).or_default();
                for (sum, key) in sums
                    .iter_mut()
                    .zip([DRAW_CALLS, TRIANGLES, "InstanceCount"])
                {
                    *sum += node.number(key) / self.frames();
                }
                sums[3] += node.ms / self.frames();
            }
        }
        let mut passes: Vec<_> = passes.into_iter().collect();
        passes.sort_by(|a, b| b.1[0].total_cmp(&a.1[0]));
        passes
            .into_iter()
            .take(top)
            .map(|(name, [draws, triangles, instances, ms])| {
                format!(
                    "{}: {} draw calls, {} triangles, {} instances, {} ms",
                    name.trim_start_matches("Render/"),
                    draws.round(),
                    triangles.round(),
                    instances.round(),
                    rounded(ms)
                )
            })
            .collect()
    }

    fn traffic(&self, seconds: f64) -> Value {
        let mut ways = Map::new();
        for (sent, way) in [(false, "receivedKbPerSecond"), (true, "sentKbPerSecond")] {
            let mut kinds: HashMap<&str, f64> = HashMap::default();
            for ((_, kind), (_, bytes)) in self.traffic.iter().filter(|((out, _), _)| *out == sent)
            {
                *kinds.entry(traffic_kind(*kind)).or_default() += *bytes as f64 / 1024.0 / seconds;
            }
            let kinds: Map<_, _> = kinds
                .into_iter()
                .filter(|(_, kb)| *kb >= 0.01)
                .map(|(kind, kb)| (kind.to_owned(), json!(rounded(kb))))
                .collect();
            if !kinds.is_empty() {
                ways.insert(way.into(), kinds.into());
            }
        }
        ways.into()
    }

    /// What sets the rate. A display that shows only every second frame makes work
    /// that is over the budget wait as well.
    fn limit(&self, ms: f64, split: &[f64; PARTS.len()], gpu: Option<f64>, budget: f64) -> String {
        let waiting = split[Part::Waiting as usize];
        let cpu = ms - waiting;
        let undrawn = self.whose == Whose::Undrawn;
        let without = if undrawn { ", without drawing" } else { "" };
        if let Some(gpu) = gpu.filter(|gpu| *gpu > cpu && *gpu > budget.min(ms * 0.85)) {
            return format!(
                "The GPU: it works {} of the {} ms of a frame, the CPU {}",
                rounded(gpu),
                rounded(ms),
                rounded(cpu)
            );
        }
        if waiting <= ms * 0.1 || cpu > budget {
            let (name, most) = longest(split);
            return format!(
                "The CPU: it works {} of the {} ms of a frame, {} of them for {name}{without}",
                rounded(cpu),
                rounded(ms),
                rounded(most)
            );
        }
        let (cause, gpu) = match gpu {
            _ if undrawn => ("A frame cap", String::new()),
            Some(gpu) => {
                let gpu = format!(", the GPU's {} ms {:.0}", rounded(gpu), 1000.0 / gpu);
                ("A frame cap or the display", gpu)
            }
            None => (
                "A frame cap, the display or the GPU, whose time is not in this capture",
                String::new(),
            ),
        };
        format!(
            "{cause}: {} of the {} ms of a frame are waiting. The CPU's {} ms would allow {:.0} fps{gpu}{without}",
            rounded(waiting),
            rounded(ms),
            rounded(cpu),
            1000.0 / cpu.max(0.01)
        )
    }

    /// Names a filter found nothing for, with the nearest there are.
    fn unknown(kind: &str, mask: &str, names: impl Iterator<Item = String>) -> anyhow::Error {
        let names: Vec<_> = names.collect();
        let word = mask.replace(['*', '/', '|'], "");
        let near = crate::bytecode::closest_property_names(&word, names.iter().map(String::as_str));
        let near = match near.is_empty() {
            true => String::new(),
            false => format!("; near it: {}", near.join(", ")),
        };
        anyhow::anyhow!(
            "No {kind} in this capture matches '{mask}'{near}. * stands for any text, | separates names"
        )
    }

    /// Every scope of a name with its callers and what it held.
    fn scopes(&self, tree: &[Vec<u32>], mask: &str, top: usize) -> Result<Value> {
        let mut found: HashMap<&str, Vec<u32>> = HashMap::default();
        for root in tree[0].iter().chain(&tree[SCRIPTS as usize]) {
            let mut open = vec![*root];
            while let Some(node) = open.pop() {
                if matches(mask, self.title(node)) {
                    found.entry(self.title(node)).or_default().push(node);
                } else {
                    open.extend(&tree[node as usize]);
                }
            }
        }
        if found.is_empty() {
            return Err(Self::unknown("scope", mask, self.names.iter().cloned()));
        }
        let total = |nodes: &[u32]| nodes.iter().map(|node| self.ms(*node)).sum::<f64>();
        let mut found: Vec<_> = found.into_iter().collect();
        found.sort_by(|a, b| total(&b.1).total_cmp(&total(&a.1)));
        Ok(found
            .into_iter()
            .take(top)
            .map(|(name, nodes)| {
                // What a script held is known at its own entry, who ran it at the
                // places it ran from.
                let own = |node: &u32| self.nodes[*node as usize].parent == SCRIPTS;
                let (own, mut nodes): (Vec<_>, Vec<_>) = nodes.into_iter().partition(own);
                if nodes.is_empty() {
                    nodes.clone_from(&own);
                }
                nodes.sort_by(|a, b| self.ms(*b).total_cmp(&self.ms(*a)));
                let worst = nodes.iter().map(|node| &self.nodes[*node as usize]);
                let worst = worst.max_by(|a, b| a.worst.total_cmp(&b.worst));
                let callers: Vec<_> = nodes
                    .iter()
                    .take(top)
                    .map(|node| {
                        format!(
                            "{} {}",
                            rounded(self.ms(*node) / self.frames()),
                            self.path(*node)
                        )
                    })
                    .collect();
                json!({
                    "scope": name,
                    "ms": rounded(total(&nodes) / self.frames()),
                    "worstMs": worst.map(|node| rounded(node.worst)),
                    "worstFrame": worst.map(|node| node.worst_frame),
                    "callers": callers,
                    "inside": self.lines(tree, own.get(..1).unwrap_or(&nodes[..1]), top),
                })
            })
            .collect())
    }

    fn counters(&self, mask: &str, top: usize) -> Result<Value> {
        let mut found: Vec<_> = self
            .counters
            .iter()
            .filter(|(path, _)| matches(mask, path))
            .collect();
        if found.is_empty() {
            return Err(Self::unknown(
                "counter",
                mask,
                self.counters.keys().cloned(),
            ));
        }
        found.sort_by(|a, b| a.0.cmp(b.0));
        let count = found.len();
        let counters: Vec<_> = found
            .into_iter()
            .filter(|(_, values)| values.iter().any(|(_, value)| *value != 0.0))
            .take(top)
            .map(|(path, values)| {
                let (at, most) = values.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or(&(0, 0.0));
                let mean = mean(values.iter().map(|(_, value)| *value));
                json!({"path": path, "mean": rounded(mean), "max": rounded(*most), "maxFrame": at, "last": values.last().map(|(_, value)| value)})
            })
            .collect();
        Ok(json!({"found": count, "counters": counters}))
    }

    /// The game's scripts with where their time went. A capture knows scripts
    /// by name; the script profile, when there is one, adds their paths and
    /// functions and tells the game's scripts from the others.
    fn scripts(&self, tree: &[Vec<u32>], profile: Option<&Vec<Value>>, top: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let mut others = Vec::new();
        let functions = |scripts: &[&Value]| {
            let functions = scripts
                .iter()
                .filter_map(|script| script["functions"].as_array());
            let functions: Vec<_> = functions.flatten().filter_map(Value::as_str).collect();
            (!functions.is_empty()).then(|| format!("  functions: {}", functions.join(", ")))
        };
        // The capture counts what a module does for the script that called it.
        let mut modules: Vec<_> = profile.into_iter().flatten().collect();
        for node in &tree[SCRIPTS as usize] {
            let title = self.title(*node);
            let known: Vec<_> = modules
                .extract_if(.., |script| {
                    let path = script["script"].as_str().unwrap_or_default();
                    path.strip_suffix(title)
                        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
                })
                .collect();
            let ms = self.ms(*node) / self.frames();
            if profile.is_some() && known.is_empty() {
                others.push((ms, title));
                continue;
            }
            if ms < 0.005 || lines.len() >= top * 3 {
                continue;
            }
            let mut inside = self.lines(tree, &[*node], 3).into_iter();
            let paths: Vec<_> = known
                .iter()
                .filter_map(|script| script["script"].as_str())
                .collect();
            let first = inside.next().unwrap_or_default();
            lines.push(match paths.is_empty() {
                true => first,
                false => first.replacen(title, &paths.join(" and "), 1),
            });
            lines.extend(functions(&known));
            lines.extend(inside);
        }
        for module in modules {
            let ms = module["ms"].as_f64().unwrap_or(0.0);
            if ms >= 0.005 && lines.len() < top * 3 {
                let path = module["script"].as_str().unwrap_or_default();
                lines.push(format!("{} {path} (sampled)", rounded(ms)));
                lines.extend(functions(&[module]));
            }
        }
        let rest: f64 = others.iter().map(|(ms, _)| ms).sum();
        if rest >= 0.005 && self.whose != Whose::SharedServer {
            let names: Vec<_> = others
                .iter()
                .take(4)
                .map(|(ms, name)| format!("{name} {}", rounded(*ms)))
                .collect();
            lines.push(format!(
                "{} scripts this side's script profile does not name (the other side's, Roblox's, plugins', or with all their work in modules): {}",
                rounded(rest),
                names.join(", ")
            ));
        }
        lines
    }

    /// What ran in Parallel Luau: how many at once at most, how long that kept
    /// the frame for how much work, and what its scripts and their labels took
    /// outside it.
    fn parallel(&self, tree: &[Vec<u32>], top: usize) -> Vec<String> {
        let frames = self.frames();
        let line = |node: u32, name: &str| {
            let Beside {
                most,
                elapsed,
                work,
            } = &self.nodes[node as usize].beside;
            let mut parts = Vec::new();
            if *most > 0 {
                parts.push(format!(
                    "up to {most} at once, {} ms for {} ms of work",
                    rounded(elapsed / frames),
                    rounded(work / frames)
                ));
            }
            let serial = (self.ms(node) - work) / frames;
            if serial >= 0.005 {
                parts.push(format!("{} ms serial", rounded(serial)));
            }
            format!("{name}: {}", parts.join(", "))
        };
        let ran = |node: &&u32| self.nodes[**node as usize].beside.most > 0;
        let scripts: Vec<_> = tree[SCRIPTS as usize].iter().filter(ran).collect();
        let mut lines = Vec::new();
        if scripts.len() > 1 {
            lines.push(line(SCRIPTS, "together"));
        }
        for script in scripts.into_iter().take(top) {
            lines.push(line(*script, self.title(*script)));
            let mut open: Vec<_> = tree[*script as usize].iter().rev().collect();
            while let Some(node) = open.pop() {
                let title = self.title(*node);
                if title.starts_with('\'') {
                    lines.push(format!("  {}", line(*node, title)));
                }
                open.extend(tree[*node as usize].iter().rev());
            }
        }
        lines
    }

    /// Gives a caller what its scopes allocated, and a thread their time.
    fn summed(mut self) -> Self {
        let frames = self.rows.len() as u64;
        for index in (2..self.nodes.len()).rev() {
            let Node {
                parent,
                ms,
                allocated,
                ..
            } = self.nodes[index];
            if parent > SCRIPTS {
                let hidden = self.whose == Whose::Server && self.nodes[index].part.draws();
                let thread = self.nodes[parent as usize].parent == 0 && !hidden;
                let caller = &mut self.nodes[parent as usize];
                caller.allocated += allocated;
                if thread {
                    caller.ms += ms;
                    caller.times = frames;
                }
            }
        }
        self
    }

    pub fn left_out(&self) -> Option<Value> {
        let (frames, all, longest) = self.lost;
        (frames > 0).then(|| {
            json!({
                "frames": frames,
                "seconds": rounded(all / 1000.0),
                "longestMs": rounded(longest),
                "why": "they did more than the recorder keeps of one frame, so no other number here counts them",
            })
        })
    }

    fn incomplete(&self) -> Option<String> {
        let (frames, lack) = self.partial;
        (frames > 0).then(|| {
            format!(
                "{frames} of the {} frames lack up to {}% of what their threads did",
                self.rows.len(),
                rounded((lack * 1000.0).ceil() / 10.0)
            )
        })
    }

    fn memory_mb(&self, top: usize) -> Value {
        let mut memory = json!({});
        for (name, path) in [("cpu", "memory/"), ("gpu", "memorygpu/")] {
            let largest = self.largest(path, top / 2 + 1);
            if !largest.is_empty() && (name == "cpu" || self.whose != Whose::Server) {
                memory[name] = json!(largest);
            }
        }
        memory
    }

    fn answer(&self, question: &Question, profile: Option<&Vec<Value>>) -> Result<Value> {
        let tree = self.tree();
        if let Some(mask) = question.counter {
            return self.counters(mask, question.top);
        }
        let ms = mean(self.rows.iter().map(|row| row.ms));
        let mut split = [0.0; PARTS.len()];
        for row in &self.rows {
            for (sum, part) in split.iter_mut().zip(&row.split) {
                *sum += part / self.frames();
            }
        }
        let mut answer = json!({
            "frames": self.rows.len(),
            "seconds": rounded(ms * self.frames() / 1000.0),
        });
        if let Some(left_out) = self.left_out() {
            answer["leftOut"] = left_out;
        }
        if let Some(incomplete) = self.incomplete() {
            answer["incomplete"] = json!(incomplete);
        }
        if self.whose == Whose::SharedServer || self.rows.is_empty() {
            answer["scripts"] = json!(self.scripts(&tree, profile, question.top));
            if self.whose != Whose::SharedServer {
                answer["memoryMb"] = self.memory_mb(question.top);
            }
            return Ok(answer);
        }
        let gpu = known(&self.rows, |row| row.gpu).map(|times| mean(times.into_iter()));
        let spread = |value: fn(&Row) -> f64| {
            let values: Vec<f64> = self.rows.iter().map(value).collect();
            let mean = rounded(mean(values.iter().copied()));
            let [p50, p95, max] =
                [0.5, 0.95, 1.0].map(|share| rounded(quantile(values.clone(), share)));
            json!({"mean": mean, "p50": p50, "p95": p95, "max": max})
        };
        answer["frameMs"] = spread(|row| row.ms);
        answer["splitMs"] = shown_split(&split);
        answer["limit"] = json!(self.limit(ms, &split, gpu, question.budget));
        if self.whose == Whose::Server {
            let work = spread(Row::cpu);
            let share = 100.0 - split[Part::Waiting as usize] / ms * 100.0;
            answer["limit"] = json!(format!(
                "The server works {} ms of a heartbeat, {} in the longest 5%, and {share:.0}% of the time, most for {}. A live one has {} ms, 60 times a second",
                work["p50"],
                work["p95"],
                longest(&split).0,
                rounded(LIVE_HEARTBEAT_MS)
            ));
            answer["workMs"] = work;
        }
        if let Some(gpu) = shown_gpu(gpu) {
            answer["gpuMs"] = json!(gpu);
        }
        if let Some(work) = known(&self.rows, Row::work) {
            let share = rounded(over(&work, question.budget));
            answer["overBudget"] = json!(format!(
                "{share}% of the frames need more than {} ms",
                question.budget
            ));
        }
        if question.every {
            answer["everyFrame"] = self
                .rows
                .iter()
                .map(|row| json!({"frame": row.id, "ms": rounded(row.ms), "gpuMs": shown_gpu(row.gpu), "splitMs": shown_split(&row.split)}))
                .collect();
        }
        if let Some(mask) = question.scope {
            answer["scopes"] = self.scopes(&tree, mask, question.top)?;
            return Ok(answer);
        }
        let roots = &tree[0];
        answer["scopes"] = json!(self.lines(&tree, roots, question.top * 2));
        answer["scripts"] = json!(self.scripts(&tree, profile, question.top));
        let parallel = self.parallel(&tree, question.top);
        if !parallel.is_empty() {
            answer["parallel"] = json!(parallel);
        }
        answer["network"] = self.traffic(ms * self.frames() / 1000.0);
        answer["memoryMb"] = self.memory_mb(question.top);
        if self.whose != Whose::Server {
            answer["render"] = json!(self.passes(question.top));
        }
        if self.events > 0 {
            answer["since"] = self.since(&tree, question);
        }
        let frames = self.frames();
        answer["slowestFrames"] = self
            .slow
            .iter()
            .map(|(row, ms, taken)| {
                let row = &self.rows[*row];
                let taken = |node: u32| taken.get(&node).copied().unwrap_or(0.0);
                let usual = |node: u32| self.ms(node) / frames;
                let mut parts: Vec<_> = PARTS.iter().zip(row.split).collect();
                parts.sort_by(|a, b| b.1.total_cmp(&a.1));
                let parts: Vec<_> = parts
                    .iter()
                    .filter(|(_, ms)| *ms >= 0.1)
                    .map(|((_, name), ms)| format!("{name} {}", rounded(*ms)))
                    .collect();
                let waiting = Part::Waiting as usize;
                let waited = row.split[waiting] - split[waiting];
                let longer = self.excess(&tree, taken, usual, waited);
                let mut told = json!({"frame": row.id, "ms": rounded(*ms), "gpuMs": shown_gpu(row.gpu), "split": parts.join(", "), "longer": longer});
                if let Some(since) = row.since {
                    told["sinceEvent"] = json!(rounded(since));
                }
                told
            })
            .collect();
        Ok(answer)
    }
}

/// The frames of a whole capture, each turn of its variants also by scope.
pub(super) fn frames(bytes: &[u8], first: u32, whose: Whose, turns: bool) -> Result<Study> {
    let question = Question {
        top: 1,
        first,
        whose,
        turns,
        ..Question::default()
    };
    Study::of(bytes, &question)
}

/// A whole capture in one line, with what the scopes of a name took in it.
pub(super) fn overview(bytes: &[u8], question: &Question) -> Result<String> {
    let study = Study::of(bytes, question)?.summed();
    let rows = Vec::from_iter(&study.rows);
    let mut line = match rows.is_empty() {
        true => "no frame with enough of what its threads did".to_owned(),
        false => study.line(&rows, question.budget),
    };
    if let Some(mask) = question.scope {
        let found = study.scopes(&study.tree(), mask, question.top.min(3));
        let found = found.unwrap_or_default();
        let found = found.as_array().into_iter().flatten().map(|scope| {
            let name = scope["scope"].as_str().unwrap_or_default();
            format!("; {name} {} ms, worst {}", scope["ms"], scope["worstMs"])
        });
        let found = String::from_iter(found);
        line += match found.is_empty() {
            true => "; no such scope",
            false => &found,
        };
    }
    Ok(line)
}

/// The frames of a turn of a scene by view, 0 with everything.
pub(super) type Turn = HashMap<usize, Vec<Row>>;

fn scene_turns(study: &Study) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for (view, row) in &study.marks {
        if *view == 0 && turns.last().is_none_or(|turn| turn.len() > 1) {
            turns.push(Turn::default());
        }
        if let Some(turn) = turns.last_mut() {
            let row = study.rows[*row].clone();
            turn.entry(*view).or_default().push(row);
        }
    }
    turns
}

/// The turns of a recorded scene, and the frames that none of them has.
pub(super) fn views(bytes: &[u8], first: u32) -> Result<(Vec<Turn>, Option<Value>)> {
    let study = frames(bytes, first, Whose::Process, false)?;
    Ok((scene_turns(&study), study.left_out()))
}

/// Answers from a capture and what was measured beside it, which is all there is
/// to tell when Studio saved no frame or in a form that Renium cannot read.
pub(super) fn study(
    bytes: &[u8],
    question: &Question,
    measured: &Value,
) -> Result<(Value, String)> {
    let beside = question.asks_all() && measured.is_object();
    let mut unread = None;
    let mut study = match Study::of(bytes, question) {
        Err(error) if beside => {
            unread = Some(format!("The recording was not read: {error:#}"));
            let mut study = Study::new();
            study.whose = question.whose;
            study
        }
        study => study?,
    };
    if let (Some(frame), Some(first)) = (question.frame, study.first) {
        ensure!(
            !study.rows.is_empty(),
            "Frame {frame} is not in this capture; it holds {first} to {}",
            study.last
        );
    }
    ensure!(
        !study.rows.is_empty() || beside || question.counter.is_some(),
        "This capture has no frame with enough of what its threads did; {}",
        match measured.is_object() {
            true => "`rbx perf analyze FILE` without a filter tells what was measured beside it",
            false => "measure with `rbx perf --seconds 5`",
        }
    );
    let platform = std::mem::take(&mut study.platform);
    let mut answer = (study.summed()).answer(question, measured["scripts"].as_array())?;
    if let Some(unread) = unread {
        answer["note"] = json!(unread);
    }
    Ok((answer, platform))
}

#[cfg(test)]
mod tests {
    use super::super::gprx::{Did, sample};
    use super::*;

    fn question(scope: Option<&str>) -> Question<'_> {
        Question {
            top: 10,
            scope,
            first: 2,
            every: true,
            budget: 16.7,
            ..Question::default()
        }
    }

    /// Frames of 10 ms, the last of 20: the main thread renders and runs a
    /// script, then sleeps, and physics goes on beside it.
    fn studied(scope: Option<&str>, profile: Option<Vec<Value>>) -> Result<Value> {
        let question = question(scope);
        let mut study = Study::new();
        study.segment(recorded(question.first), &question);
        study.summed().answer(&question, profile.as_ref())
    }

    fn recorded(first: u32) -> Segment {
        const TIMERS: [(&str, &str); 5] = [
            ("Render", "Prepare"),
            ("Script", "Script_Pets"),
            ("Runtime", "Sleep"),
            ("Physics", "worldStep"),
            ("User", "popper"),
        ];
        let frame = |more: u64| {
            use Did::{Enter, Leave, Took};
            let main = vec![
                Enter(0, 0),
                Enter(100, 1),
                Enter(120, 4),
                Took(4096),
                Leave(140, 4),
                Leave(200 + more, 1),
                Leave(400 + more, 0),
                Enter(400 + more, 2),
                Leave(1000 + more, 2),
            ];
            let worker = vec![Enter(300, 3), Leave(700, 3)];
            (1000 + more, vec![main, worker])
        };
        // The first two are older than the measurement and the one that shows
        // which scopes were open.
        let frames: Vec<_> = [0, 0, 0, 0, 0, 1000].map(frame).into_iter().collect();
        let mut segment = sample(&TIMERS, &["RBX Main", "RBX Worker 1"], &frames);
        segment.leave_out(first);
        segment
    }

    #[test]
    fn a_server_answers_for_its_own_work_and_not_for_its_window() {
        let answer = |whose| {
            let question = Question {
                whose,
                every: false,
                ..question(None)
            };
            let mut study = Study::new();
            study.whose = whose;
            study.segment(recorded(2), &question);
            study.summed().answer(&question, None).unwrap()
        };
        let own = answer(Whose::Server);
        assert_eq!(
            own["splitMs"],
            json!({"scripts": 3.5, "physics": 3.0, "waiting": 6.0})
        );
        assert_eq!(
            own["workMs"],
            json!({"mean": 6.5, "p50": 5.0, "p95": 11.0, "max": 11.0})
        );
        let limit = own["limit"].as_str().unwrap();
        assert!(
            limit.starts_with("The server works 5.0 ms of a heartbeat, 11.0 in the longest 5%, and 52% of the time, most for scripts"),
            "{limit}"
        );
        for name in ["gpuMs", "render"] {
            assert!(own[name].is_null() && own["memoryMb"]["gpu"].is_null());
        }
        let shared = answer(Whose::SharedServer);
        assert!(shared["scripts"][0].as_str().unwrap().contains("Pets"));
        for name in [
            "limit",
            "frameMs",
            "splitMs",
            "scopes",
            "slowestFrames",
            "memoryMb",
        ] {
            assert!(shared[name].is_null(), "{name}");
        }
        let undrawn = answer(Whose::Undrawn);
        assert_eq!(
            undrawn["limit"],
            "A frame cap: 3.75 of the 12.5 ms of a frame are waiting. The CPU's 8.75 ms would allow 114 fps, without drawing"
        );
        assert!(undrawn["overBudget"].is_string() && undrawn["gpuMs"].is_null());
    }

    #[test]
    fn a_job_is_named_with_what_none_of_its_scopes_explains() {
        use Did::{Enter, Leave};
        let timers = [("Jobs", "Ticker(Default;Game)"), ("Physics", "worldStep")];
        let worker = || {
            vec![
                Enter(100, 0),
                Enter(100, 1),
                Leave(300, 1),
                Leave(700, 0),
                Enter(700, 1),
                Leave(800, 1),
            ]
        };
        let frames: Vec<_> = (0..3).map(|_| (1000, vec![worker()])).collect();
        let mut study = Study::new();
        study.segment(sample(&timers, &["RBX Worker 1"], &frames), &question(None));
        let answer = study.summed().answer(&question(None), None).unwrap();
        assert_eq!(
            answer["scopes"],
            json!([
                "7 workers",
                "  4 Jobs/Ticker(Default;Game)",
                "  3 Physics/worldStep x2"
            ])
        );
    }

    #[test]
    fn a_long_frame_is_explained_by_the_threads_it_waited_for() {
        use Did::{Enter, Leave};
        let timers = [
            ("Qt", "$Event"),
            ("Physics", "worldStep"),
            ("Runtime", "Sleep"),
            ("Http", "Request"),
        ];
        let frame = |more: u64| {
            let main = vec![
                Enter(0, 0),
                Enter(100, 1),
                Leave(200, 1),
                Leave(300 + more, 0),
                Enter(300 + more, 2),
                Leave(1000 + more, 2),
            ];
            let files = vec![Enter(300, 3), Leave(900 + more, 3)];
            (1000 + more, vec![main, files])
        };
        let frames: Vec<_> = [0, 0, 0, 0, 2000].map(frame).into();
        let mut study = Study::new();
        let threads = ["RBX Main", "HttpClient"];
        study.segment(sample(&timers, &threads, &frames), &question(None));
        let answer = study.summed().answer(&question(None), None).unwrap();
        assert_eq!(
            answer["splitMs"],
            json!({"physics": 1.0, "studio": 7.0, "waiting": 7.0})
        );
        assert_eq!(
            answer["slowestFrames"][0]["longer"],
            json!(["+15 main > Qt/$Event (usually 7)"])
        );
        assert!(answer["scopes"].to_string().contains("Http/Request"));
    }

    #[test]
    fn work_over_the_budget_sets_the_rate_though_the_display_makes_it_wait() {
        let limit = |cpu: f64, gpu| {
            let mut split = [0.0; PARTS.len()];
            split[Part::Physics as usize] = cpu;
            split[Part::Waiting as usize] = 33.3 - cpu;
            Study::new().limit(33.3, &split, Some(gpu), 16.7)
        };
        for (cpu, gpu, cause) in [
            (20.0, 8.0, "The CPU: it works 20 "),
            (20.0, 24.0, "The GPU: it works 24 "),
            (10.0, 12.0, "A frame cap or the display"),
        ] {
            assert!(limit(cpu, gpu).starts_with(cause), "{}", limit(cpu, gpu));
        }
    }

    #[test]
    fn frames_from_before_and_frames_not_recorded_whole_are_told_apart() {
        let question = question(None);
        let mut study = Study::new();
        let mut segment = recorded(0);
        // The profiler was off before the third frame, and lost one after it.
        for frame in &mut segment.frames[2..] {
            frame.absolute += 500;
        }
        segment.leave_out(0);
        assert_eq!(segment.frames.len(), 4);
        segment.frames[1].whole = false;
        study.segment(segment, &question);
        let study = study.summed().answer(&question, None).unwrap();
        assert_eq!(study["frames"], 2);
        assert_eq!(study["leftOut"]["frames"], 1);
        assert_eq!(study["leftOut"]["longestMs"], 10.0);

        // In the third, a later run is written over what the thread did.
        let ran = |at| {
            let did = vec![Did::Enter(at, 0), Did::Leave(at + 100, 0)];
            (1000, vec![did])
        };
        let mut study = Study::new();
        let frames: Vec<_> = [10, 10, 5000, 10, 10].map(ran).into_iter().collect();
        let timers = [("Script", "Script_Pets")];
        study.segment(sample(&timers, &["RBX Worker 1"], &frames), &question);
        let study = study.summed().answer(&question, None).unwrap();
        assert_eq!(study["frames"], 3);
        assert_eq!(study["leftOut"]["frames"], 1);
        assert_eq!(study["splitMs"]["scripts"], 1.0);
        assert!(study["incomplete"].is_null());
    }

    #[test]
    fn a_frame_that_lacks_little_is_counted_and_says_so() {
        // The first worker runs a script again and again. What the second did in
        // the frames from the third on was written over later.
        let frames = |runs: u64| {
            let frame = move |index: u64| {
                let run = |at| [Did::Enter(at * 10, 0), Did::Leave(at * 10 + 5, 0)];
                let late = if index > 1 { 5000 } else { 500 };
                let other = vec![Did::Enter(late, 1), Did::Leave(late + 10, 1)];
                (1000, vec![(0..runs).flat_map(run).collect(), other])
            };
            Vec::from_iter((0..5).map(frame))
        };
        let timers = [("Script", "Script_Coins"), ("Physics", "worldStep")];
        let answer = |runs, whose| {
            let question = Question {
                whose,
                every: false,
                ..question(None)
            };
            let mut study = Study::new();
            study.whose = whose;
            let threads = ["RBX Worker 1", "RBX Worker 2"];
            study.segment(sample(&timers, &threads, &frames(runs)), &question);
            study.summed().answer(&question, None).unwrap()
        };
        let little = answer(40, Whose::Server);
        assert_eq!(little["frames"], 4);
        assert!(little["leftOut"].is_null());
        assert_eq!(
            little["incomplete"],
            "3 of the 4 frames lack up to 2.5% of what their threads did"
        );
        assert_eq!(little["splitMs"]["scripts"], 2.0);

        let much = answer(5, Whose::SharedServer);
        assert_eq!(
            (&much["frames"], &much["incomplete"]),
            (&json!(1), &json!(null))
        );
        assert_eq!(much["leftOut"]["frames"], 3);
    }

    #[test]
    fn a_scene_puts_each_view_beside_the_frames_with_everything() {
        let timers = [
            ("Render", "Perform"),
            ("User", "renium:0"),
            ("User", "renium:1"),
        ];
        let shown = |view: usize| {
            use Did::{Enter, Leave};
            let work = if view == 1 { 200 } else { 500 };
            let main = vec![
                Enter(0, 0),
                Enter(10, view + 1),
                Leave(11, view + 1),
                Leave(work, 0),
            ];
            (1000, vec![main])
        };
        // A last turn that the recording ended in has no other view.
        let frames: Vec<_> = [0, 0, 0, 1, 1, 0, 0, 1, 0, 0].map(shown).into();
        let mut study = Study::new();
        study.segment(sample(&timers, &["RBX Main"], &frames), &question(None));
        let turns = scene_turns(&study);
        assert_eq!(turns.len(), 3);
        let beside: Vec<_> = turns
            .iter()
            .filter_map(|turn| Some((turn.get(&0)?.clone(), turn.get(&1)?.clone())))
            .collect();
        assert_eq!(beside.len(), 2);
        let (sure, words) = super::super::compare::cost(beside);
        assert_eq!((sure, words.as_str()), (3.0, "GPU not timed, CPU 3 ±0 ms"));
    }

    #[test]
    fn a_study_says_what_the_frames_took_and_what_made_one_longer() {
        let profile = json!([{"script": "Workspace.Pets", "ms": 1, "functions": ["step:4 0.9"]}]);
        let study = studied(None, profile.as_array().cloned()).unwrap();
        assert_eq!(study["frames"], 4);
        assert_eq!(
            study["frameMs"],
            json!({"mean": 12.5, "p50": 10.0, "p95": 20.0, "max": 20.0})
        );
        // What physics did while the main thread worked did not take longer.
        assert_eq!(
            study["splitMs"],
            json!({"scripts": 3.5, "physics": 2.25, "render": 3.0, "waiting": 3.75})
        );
        let limit = study["limit"].as_str().unwrap();
        let unknown = "A frame cap, the display or the GPU, whose time is not in this capture";
        assert!(limit.starts_with(&format!("{unknown}: 3.75 of the 12.5 ms")));
        assert!(study["overBudget"].is_null(), "waiting may be for the GPU");
        assert_eq!(
            study["scripts"],
            json!([
                "3.5 Workspace.Pets (worst 11 in frame 6) allocates 4 KB",
                "  functions: step:4 0.9",
                "  0.2 'popper' allocates 4 KB"
            ])
        );
        assert_eq!(study["everyFrame"][3]["splitMs"]["scripts"], 11.0);
        let slowest = &study["slowestFrames"][0];
        assert_eq!(
            (&slowest["frame"], &slowest["ms"]),
            (&json!(6), &json!(20.0))
        );
        assert_eq!(
            slowest["longer"][0],
            "+7.5 main > Render/Prepare > Pets (usually 3.5)"
        );

        let modules =
            json!([{"script": "Workspace.Pet.Walk", "ms": 2.5, "functions": ["go:1 2.5"]}]);
        assert_eq!(
            studied(None, modules.as_array().cloned()).unwrap()["scripts"],
            json!([
                "2.5 Workspace.Pet.Walk (sampled)",
                "  functions: go:1 2.5",
                "3.5 scripts this side's script profile does not name (the other side's, Roblox's, plugins', or with all their work in modules): Pets 3.5"
            ])
        );

        let pets = &studied(Some("pet*"), None).unwrap()["scopes"][0];
        assert_eq!(pets["callers"], json!(["3.5 main > Render/Prepare > Pets"]));
        assert_eq!(pets["inside"][1], "  0.2 'popper' allocates 4 KB");
        let missing = studied(Some("popperr"), None).unwrap_err().to_string();
        assert!(missing.contains("near it: 'popper'"), "{missing}");
    }

    #[test]
    fn what_ran_in_parallel_is_more_than_its_sum() {
        use Did::{Enter, Leave};
        const TIMERS: [(&str, &str); 5] = [
            ("Script", "resumeVMThreads"),
            ("Script", "runSerial"),
            ("Script", "Script_Crowd"),
            ("User", "crunch"),
            ("User", "commit"),
        ];
        let stay = |begin, end, timers: [usize; 3]| {
            let enter = timers.map(|timer| Enter(begin, timer));
            enter
                .into_iter()
                .chain(timers.map(|timer| Leave(end, timer)))
        };
        let frame = || {
            let main = stay(700, 900, [1, 2, 4]).collect();
            let workers = [(100, 500), (300, 700)];
            let workers = workers.map(|(begin, end)| stay(begin, end, [0, 2, 3]).collect());
            (1000, Vec::from_iter([main].into_iter().chain(workers)))
        };
        let threads = ["RBX Main", "RBX Worker 1", "RBX Worker 2"];
        let mut study = Study::new();
        let segment = sample(&TIMERS, &threads, &[frame(), frame(), frame()]);
        study.segment(segment, &question(None));
        assert_eq!(
            study.summed().answer(&question(None), None).unwrap()["parallel"],
            json!([
                "Crowd: up to 2 at once, 6 ms for 8 ms of work, 2 ms serial",
                "  'crunch': up to 2 at once, 6 ms for 8 ms of work",
                "  'commit': 2 ms serial",
            ])
        );
    }

    #[test]
    fn a_counter_keeps_its_frames_and_a_gpu_may_be_what_is_slow() {
        let segment = |after: u32, counters: &[(&str, &[(u32, f64)])]| {
            let frame = || (1000, vec![vec![Did::Enter(0, 0), Did::Leave(400, 0)]]);
            let mut segment = sample(
                &[("Render", "Prepare")],
                &["RBX Main"],
                &[frame(), frame(), frame()],
            );
            for frame in &mut segment.frames {
                (frame.id, frame.absolute) = (frame.id + after, frame.absolute + after);
            }
            segment.counters = (counters.iter())
                .map(|(path, samples)| Counter {
                    path: (*path).into(),
                    samples: samples.to_vec(),
                })
                .collect();
            segment
        };
        const MB: f64 = 1024.0 * 1024.0;
        let total = "memory/total";
        let mut study = Study::new();
        let first = [(1, 900.0 * MB), (2, 100.0 * MB), (3, 500.0 * MB)];
        let gpu = [(2, 5e3), (3, 5e3)];
        let mut one = segment(0, &[(total, &first), (GPU_TIME, &gpu)]);
        one.leave_out(2);
        study.segment(one, &question(None));
        // Studio repeats what the segment before it held.
        let then = [
            (2, 100.0 * MB),
            (3, 500.0 * MB),
            (4, 200.0 * MB),
            (5, 200.0 * MB),
            (6, 200.0 * MB),
        ];
        let gpu = [(4, 20e3), (5, 5e3), (6, 5e3)];
        study.segment(
            segment(3, &[(total, &then), (GPU_TIME, &gpu)]),
            &question(None),
        );
        assert_eq!(study.memory(total), Some([200.0, 500.0]));
        let counted = &study.counters(total, 1).unwrap()["counters"][0];
        assert_eq!(counted["mean"], 240.0 * MB);
        assert_eq!(
            (&counted["maxFrame"], &counted["last"]),
            (&json!(3), &json!(200.0 * MB))
        );
        let answer = study.summed().answer(&question(None), None).unwrap();
        assert_eq!(answer["memoryMb"], json!({"cpu": ["total 200, peak 500"]}));
        assert_eq!(
            answer["overBudget"],
            "25% of the frames need more than 16.7 ms"
        );
    }

    #[test]
    fn variants_are_told_apart_though_most_of_their_frames_are_lost() {
        let game = ["renium:0", "renium:1", "renium:2", "renium:3"];
        let plugin = ["::renium:0", "::renium:1", "::renium:2", "::renium:3"];
        // B takes 5 ms and A 10. Before each turn a frame of 30 ms settles, and of
        // each turn only one frame is not written over later.
        let turn = |turn: usize| {
            let length = [1000, 500][variant_of(turn, 2)];
            [
                (3000, false),
                (length, true),
                (length, true),
                (length, true),
            ]
            .into_iter()
            .enumerate()
            .map(move |(index, (length, marked))| {
                let at = if index == 2 { 0 } else { 9000 };
                let mark = [Did::Enter(at, turn), Did::Leave(at + 1, turn)];
                let did = if marked { Vec::from(mark) } else { Vec::new() };
                (length, vec![did])
            })
        };
        let frames = Vec::from_iter((0..4).flat_map(turn));
        let lengths = |rows: &[Row]| Vec::from_iter(rows.iter().map(|row| row.ms));
        for (group, names) in [("User", game), ("Script", plugin)] {
            let timers = names.map(|name| (group, name));
            let mut study = Study::new();
            study.segment(sample(&timers, &["RBX Worker 1"], &frames), &question(None));
            assert_eq!(study.lost.0, 8);
            let rounds = study.rounds(2);
            let rounds = rounds
                .iter()
                .map(|round| [0, 1].map(|variant| lengths(&round[variant])));
            assert_eq!(
                Vec::from_iter(rounds),
                [[vec![10.0], vec![5.0]], [vec![10.0], vec![5.0]]]
            );
        }
    }

    /// Frames of 10 ms and of what else they do, each with a scope of Renium's
    /// where it has one.
    fn frames_of(marks: &[&str], did: &[(Option<usize>, u64, u64)], question: &Question) -> Study {
        use Did::{Enter, Leave};
        let marks = marks.iter().map(|mark| ("User", *mark));
        let timers = [("Render", "Scene"), ("Script", "Script_Boom")];
        let timers = Vec::from_iter(timers.into_iter().chain(marks));
        let frames = did.iter().map(|(mark, drew, ran)| {
            let mark = mark.map(|mark| [Enter(5, mark + 2), Leave(6, mark + 2)]);
            let mut main = Vec::from_iter(mark.into_iter().flatten());
            let says = Did::Says("Triangles 1200000 Batches 640");
            main.extend([Enter(10, 0), says, Leave(10 + drew, 0)]);
            if *ran > 0 {
                main.extend([Enter(10 + drew, 1), Leave(10 + drew + ran, 1)]);
            }
            (1000 + ran, vec![main])
        });
        let mut study = Study::new();
        let frames = Vec::from_iter(frames);
        study.segment(sample(&timers, &["RBX Main"], &frames), question);
        study
    }

    #[test]
    fn each_variant_is_told_beside_the_first() {
        let names = ["all", "half", "same"];
        let mut frames = vec![(None, 500, 0)];
        for turn in 0..6 {
            let drew = [500, 300, 500][variant_of(turn, 3)];
            frames.extend([(Some(turn), drew, 0); 3]);
        }
        let marks = [
            "renium:0", "renium:1", "renium:2", "renium:3", "renium:4", "renium:5",
        ];
        let question = Question {
            turns: true,
            ..question(None)
        };
        let study = frames_of(&marks, &frames, &question);
        let rounds = study.rounds(3);
        assert_eq!(rounds.len(), 2);
        let (answer, lines) = super::super::compare::lines(&names, &rounds, 16.7);
        assert_eq!(
            answer,
            "Less than all: half. No difference that can be measured: same"
        );
        assert_eq!(
            lines,
            [
                "all: CPU 5.01 ms",
                "half: CPU 3.01 ms (-2 ±0)",
                "same: CPU 5.01 ms (same ±0)"
            ]
            .map(|line| format!("{line}, 640 draw calls, 1.2M triangles"))
        );
        assert_eq!(
            study.changed_by(3),
            [
                vec![],
                vec!["-2 (3 instead of 5) main > Render/Scene".to_owned()],
                vec![]
            ]
        );
    }

    #[test]
    fn frames_are_put_together_by_the_time_since_an_event() {
        let question = Question {
            top: 3,
            step: 0.02,
            ..question(None)
        };
        // The event comes twice, each time with a script that takes 20 ms.
        let quiet = [(None, 500, 0); 4];
        let event = [(Some(0), 500, 2000)];
        let frames = [&quiet[..], &event, &quiet, &event, &quiet].concat();
        let answer = frames_of(&["renium:since"], &frames, &question).summed();
        let answer = answer.answer(&question, None).unwrap();
        let since = &answer["since"];
        assert_eq!(since["events"], 2);
        let steps = Vec::from_iter(
            since["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|step| step.as_str().unwrap()),
        );
        assert_eq!(
            steps[0],
            "before: 3 frames, p50 10 ms, p95 10, longest 10, CPU 5, 640 draw calls, 1.2M triangles"
        );
        assert!(
            steps[1].starts_with("0 to 0.02 s: 2 frames, p50 30 ms"),
            "{steps:?}"
        );
        assert!(steps[1].contains("CPU 25.01, 640"), "{steps:?}");
        assert_eq!(steps[2], "  +20 main > Boom (usually 0)");
        assert!(
            steps[3].starts_with("0.02 to 0.04 s: 2 frames, p50 10 ms"),
            "{steps:?}"
        );
        assert!(
            steps[4].starts_with("0.04 s and later: 6 frames"),
            "{steps:?}"
        );
        assert_eq!(answer["slowestFrames"][0]["sinceEvent"], 0.0);
    }

    #[test]
    fn filters_and_labels_are_read_as_people_write_them() {
        for (mask, name, found) in [
            ("pets", "Script_Pets", true),
            ("raycast|pets", "Workspace.Pets", true),
            ("render/*scene", "Render/Prepare > Scene", true),
            ("scene*render", "Render/Scene", false),
        ] {
            assert_eq!(matches(mask, name), found, "{mask}");
        }
        for (label, read) in [
            ("Emitters: 32", vec![("Emitters", 32.0)]),
            (
                "DrawCount=4 TriCount=1.5",
                vec![("DrawCount", 4.0), ("TriCount", 1.5)],
            ),
            ("Workspace.Model", vec![]),
        ] {
            let read: Vec<_> = read
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect();
            assert_eq!(numbers(label), read);
        }
    }
}
