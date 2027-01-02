//! What a capture says about its frames: where the time of each went, what the
//! slow ones did more, and the scopes, scripts, draw calls and traffic behind it.
use super::compare::{Difference, OF_MANY};
use super::gprx::{Capture, Counter, Frame, Segment, Span, ThreadFrame, Timer, Walk};
use super::moment::{Each, Open, Worst};
use super::{Question, Whose};
use ahash::{HashMap, HashSet};
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const SLOW_FRAMES: usize = 3;
/// How much of each of the worst frames is told, and the most lines of a table.
const INSIDE_LINES: usize = 8;
const INSIDE_SCRIPTS: usize = 2;
const MOST_LINES: usize = 500;
/// How much longer than usual a scope has to take to be named for it, and how
/// much of a frame a variant has to change in one.
const LONGER_MS: f64 = 0.3;
const CHANGED_MS: f64 = 0.05;
/// A frame that lacks no more of what its threads logged is as good as whole:
/// in heavy recordings, without the logs of so small a part, 95% of the frames
/// wait less than a millisecond more or less.
const KEPT: f64 = 0.9;
const SCRIPT: &str = "Script_";
/// Beside how many others of a segment a single frame is told, spread over it,
/// and how much they logged together: reading more would take longer than it
/// takes to read the recording.
const BESIDE: usize = 20;
const LOGGED_BESIDE: usize = 800_000;
/// The node that holds every script once, beside the threads they ran on.
const SCRIPTS: u32 = 1;
/// Begins the scope that numbers a frame by the turn of the variants.
const MARK: &str = "renium:";
/// Ends the scope of a frame in which the event came that others count from.
const EVENT: &str = "since";
/// What a live server has for one of its heartbeats, 60 a second.
pub(super) const LIVE_HEARTBEAT_MS: f64 = 1000.0 / 60.0;
const GPU_TIME: &str = "frame_stats/basic/gpu_device_time_microsec";
const MAX_LABELS: usize = 64;
const DRAW_CALLS: &str = "DrawCount";
const TRIANGLES: &str = "TriCount";
/// The script of Renium's plugin.
const RENIUM: &str = "Script_Renium";
/// What the scripts are called that Renium runs in a Play.
const RUNNER: &str = "__Renium";
/// Draws the panels of Studio and those that Roblox puts over every game.
const PANELS: &str = "/Scene2D";

/// What a moment of a thread was for.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Part {
    Scripts,
    LuauGc,
    Physics,
    Render,
    Network,
    Sound,
    Studio,
    Renium,
    #[default]
    Other,
    Waiting,
    Idle,
    Background,
}

pub(super) const PARTS: [(Part, &str); 10] = [
    (Part::Scripts, "scripts"),
    (Part::LuauGc, "luauGc"),
    (Part::Physics, "physics"),
    (Part::Render, "render"),
    (Part::Network, "network"),
    (Part::Sound, "sound"),
    (Part::Studio, "studio"),
    (Part::Renium, "renium"),
    (Part::Other, "other"),
    (Part::Waiting, "waiting"),
];

/// In the order in which they are declared.
const EVERY_PART: [Part; 12] = [
    Part::Scripts,
    Part::LuauGc,
    Part::Physics,
    Part::Render,
    Part::Network,
    Part::Sound,
    Part::Studio,
    Part::Renium,
    Part::Other,
    Part::Waiting,
    Part::Idle,
    Part::Background,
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
            ("Script", RENIUM) => Part::Renium,
            ("Script" | "LuaBridge", _) if outer == Part::Renium => outer,
            ("Script" | "LuaBridge", _) => Part::Scripts,
            // How Renium's plugin talks to Renium; no game has web sockets.
            ("Network", name) if name.starts_with("WsClient") => Part::Renium,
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

    /// Whether players do without it.
    fn foreign(self) -> bool {
        matches!(self, Part::Studio | Part::Renium)
    }

    fn runs_luau(self) -> bool {
        matches!(self, Part::Scripts | Part::Renium)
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
    /// In the frame that is read now, and how often.
    now: f64,
    now_times: u64,
    /// What it took in the frames that nobody asked for.
    elsewhere: f64,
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
    /// When it began, in milliseconds since the recording did.
    at: f64,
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
            at: 0.0,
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

    fn second(&self) -> f64 {
        self.at / 1000.0
    }

    /// What Studio and Renium did in it, which players do without.
    fn foreign(&self) -> f64 {
        self.split[Part::Studio as usize] + self.split[Part::Renium as usize]
    }

    /// What the CPU did for the game: its work without what Studio and Renium did.
    fn game(&self) -> f64 {
        self.cpu() - self.foreign()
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
    /// The frames that nobody asked for, beside which the others are told.
    rest: Vec<Row>,
    /// One in how many of those was read.
    step: usize,
    /// How far the moment has come that was asked for.
    open: Open,
    /// The numbers of its frames.
    held: HashSet<u32>,
    /// When the first frame began, in milliseconds.
    began: Option<f64>,
    /// The names that a table over time has columns for, or that its lines are of.
    columns: Vec<bool>,
    lines: Vec<bool>,
    /// What each frame took by column, and the names of the lines it belongs to.
    cells: Vec<BTreeMap<u32, Cell>>,
    named: Vec<Vec<u32>>,
    /// How much every frame has of what the worst are chosen by.
    ranks: Vec<f64>,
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

/// How often something ran in a frame: to a tenth, and a rare thing to its digits.
fn often(times: f64) -> f64 {
    match times < 0.1 {
        true => rounded(times),
        false => rounded((times * 10.0).round() / 10.0),
    }
}

/// The functions that the script profile saw at work under such a name, each
/// with the milliseconds it took of a frame.
fn functions(profile: Option<&Vec<Value>>, mask: &str, top: usize) -> Vec<String> {
    let of_script = |script: &Value| {
        let path = script["script"].as_str().unwrap_or_default().to_owned();
        let functions = script["functions"].as_array().into_iter().flatten();
        let functions = functions.filter_map(|function| {
            let (name, ms) = function.as_str()?.rsplit_once(' ')?;
            let whole = format!("{path}.{name}");
            matches(mask, &whole).then(|| (ms.parse().unwrap_or(0.0), whole))
        });
        Vec::from_iter(functions)
    };
    let mut found = Vec::from_iter(profile.into_iter().flatten().flat_map(of_script));
    found.sort_by(|a: &(f64, String), b| b.0.total_cmp(&a.0));
    let told = found.into_iter().take(top);
    told.map(|(ms, name)| format!("{ms} {name} (sampled)"))
        .collect()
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

/// What a frame took in the scopes of one name.
#[derive(Default, Clone)]
struct Cell {
    ms: f64,
    times: u64,
    /// The numbers its labels name, added up.
    says: BTreeMap<String, f64>,
}

impl Cell {
    fn add(&mut self, other: &Self) {
        self.ms += other.ms;
        self.times += other.times;
        for (key, value) in &other.says {
            *self.says.entry(key.clone()).or_default() += value;
        }
    }

    /// The same for one of so many frames.
    fn words(&self, frames: f64) -> String {
        let mut text = rounded(self.ms / frames).to_string();
        let times = self.times as f64 / frames;
        if times != 1.0 {
            text += &format!(" x{}", often(times));
        }
        let says = self.says.iter().filter(|(_, sum)| **sum > 0.0).take(3);
        let says = says.map(|(key, sum)| format!("{key} {}", rounded(sum / frames)));
        let says = Vec::from_iter(says).join(", ");
        if !says.is_empty() {
            text += &format!(" [{says}]");
        }
        text
    }
}

/// A timer as the study knows it, whatever number a segment gave it.
struct Scope<'a> {
    name: u32,
    timer: &'a Timer,
    carrier: bool,
    /// A job or an event of the window. What no scope in it explains is told.
    job: bool,
    script: bool,
    parallel: bool,
    /// What it is for, by what the scope around it is for.
    parts: [Part; EVERY_PART.len()],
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
    pub fn new() -> Self {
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
        study.add(bytes, question)?;
        Ok(study)
    }

    /// Adds another capture, in which the turns go on.
    pub fn add_turns(&mut self, bytes: &[u8], first: u32, whose: Whose) -> Result<()> {
        self.add(bytes, &by_turns(first, whose, true))
    }

    fn add(&mut self, bytes: &[u8], question: &Question) -> Result<()> {
        self.whose = question.whose;
        self.walk = Walk::default();
        let capture = Capture::open(bytes)?;
        for index in 0..capture.segments.len() {
            let mut segment = capture.segment(index)?;
            segment.leave_out(question.first);
            self.segment(segment, question);
        }
        Ok(())
    }

    /// The timers of a segment, by the numbers that it gave them.
    fn scopes_of<'a>(&mut self, segment: &'a Segment) -> HashMap<u32, Scope<'a>> {
        let timers = segment.timers.iter();
        timers
            .map(|(id, timer)| {
                let scope = Scope {
                    name: self.name(&match timer.name.strip_prefix(SCRIPT) {
                        Some(name) => name.to_owned(),
                        None if timer.user => format!("'{}'", timer.name),
                        None => format!("{}/{}", timer.group, timer.name),
                    }),
                    carrier: carrier(timer),
                    job: match timer.group.as_str() {
                        "Jobs" => timer.name.contains('('),
                        group => group == "Qt",
                    },
                    script: timer.name.starts_with(SCRIPT),
                    parallel: timer.name == "resumeVMThreads",
                    parts: EVERY_PART.map(|outer| Part::of(timer, outer)),
                    timer,
                };
                (*id, scope)
            })
            .collect()
    }

    fn segment(&mut self, mut segment: Segment, question: &Question) {
        let counters = std::mem::take(&mut segment.counters);
        let gpu = gpu_times(&counters);
        if self.platform.is_empty() {
            self.platform = std::mem::take(&mut segment.platform);
        }
        let scopes = self.scopes_of(&segment);
        self.mark_names(question);
        // The scopes that the moment depends on, by the names it gives them.
        let edges = question
            .during
            .into_iter()
            .flat_map(|moment| moment.names());
        let edges = edges.map(|mask| {
            let named = scopes.iter();
            let named = named.filter(|(_, scope)| matches(mask, &self.names[scope.name as usize]));
            (mask, HashSet::from_iter(named.map(|(id, _)| *id)))
        });
        let edges: HashMap<&str, HashSet<u32>> = edges.collect();
        // What is usual beside a single frame, some of them tell.
        let step = match question.asks_one() && question.during.is_none() {
            true => {
                let logged: usize = segment.frames.iter().map(Frame::logged).sum();
                let step = (segment.frames.len() / BESIDE).max(logged / LOGGED_BESIDE);
                step.max(1)
            }
            false => 1,
        };
        self.step = self.step.max(step);
        for (index, frame) in segment.frames.iter().enumerate() {
            self.first.get_or_insert(frame.id);
            self.last = frame.id;
            let threads = self.walk.frame(&segment, frame);
            if !question.numbers(frame.id) && index % step > 0 {
                continue;
            }
            let kept = self.walk.kept;
            let mut row = Row::new(&segment, frame, &gpu);
            let begin = frame.begin as f64 * segment.cpu_ms;
            row.at = begin - *self.began.get_or_insert(begin);
            let ran = |mask: &str| {
                let spans = threads.iter().flat_map(|thread| &thread.spans);
                let ids = &edges[mask];
                !ids.is_empty() && spans.into_iter().any(|span| ids.contains(&span.timer))
            };
            let time = (row.second(), (row.at + row.ms) / 1000.0);
            let asked = question.numbers(frame.id)
                && question
                    .during
                    .is_none_or(|moment| moment.holds(&mut self.open, time, ran));
            if asked && question.during.is_some() {
                self.held.insert(frame.id);
            }
            if asked && kept < KEPT {
                let (frames, all, longest) = self.lost;
                self.lost = (frames + 1, all + row.ms, longest.max(row.ms));
            }
            let known = self.walk.follows && kept >= KEPT;
            if !(known || asked && question.asks_one()) {
                continue;
            }
            if asked && kept < 1.0 {
                let (frames, most) = self.partial;
                self.partial = (frames + 1, most.max(1.0 - kept));
            }
            if row.ms > 0.0 {
                self.frame(&segment, &scopes, (row, asked), &threads, question);
            }
        }
        // A segment begins with samples of the frames before it.
        let Some(first) = self.first else { return };
        let held = &self.held;
        let asked = |frame: &u32| {
            question.numbers(*frame) && (question.during.is_none() || held.contains(frame))
        };
        for Counter { path, samples } in counters {
            let known = self.counters.entry(path).or_default();
            let last = known.last().map(|(frame, _)| *frame);
            known.extend(
                samples
                    .into_iter()
                    .filter(|(frame, _)| *frame >= first && Some(*frame) > last && asked(frame)),
            );
        }
    }

    /// Which of the names known by now a table over time is about.
    fn mark_names(&mut self, question: &Question) {
        let mask = question.scope.filter(|_| question.tells_frames());
        for name in &self.names[self.columns.len()..] {
            self.columns
                .push(mask.is_some_and(|mask| matches(mask, name)));
        }
        let mask = match question.each {
            Some(Each::Ran(mask)) => Some(mask),
            _ => None,
        };
        for name in &self.names[self.lines.len()..] {
            self.lines
                .push(mask.is_some_and(|mask| matches(mask, name)));
        }
    }

    fn frame(
        &mut self,
        segment: &Segment,
        scopes: &HashMap<u32, Scope>,
        (mut row, asked): (Row, bool),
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
                let part = scope.parts[outer_part as usize];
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
                        self.tell((segment, span), (place, part), (&mut row, asked));
                    }
                }
                if parallel && counted && asked && (scope.script || scope.timer.user) {
                    add_runs([Some(place), script], span, &mut ends, &mut runs);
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
            if asked {
                self.events(thread, &places);
            }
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
        self.end_frame((row, asked), touched, question);
    }

    /// Adds what the labels of a stay in a scope tell to the scope and the frame.
    fn tell(
        &mut self,
        (segment, span): (&Segment, &Span),
        (place, part): (u32, Part),
        (row, asked): (&mut Row, bool),
    ) {
        let way = self.draws(place);
        if !asked && way == 0.0 {
            return;
        }
        let node = &mut self.nodes[place as usize];
        let name = node.name;
        let drawn = match asked {
            true => node.label(segment, span, part),
            false => drawn_by(segment, span, part),
        };
        row.drawn = [0, 1].map(|at| row.drawn[at] + drawn[at] * way);
        if asked && self.columns.get(name as usize) == Some(&true) {
            self.say(segment, span, (name, part));
        }
    }

    /// Adds the numbers of a scope's labels to this frame of a table over time.
    fn say(&mut self, segment: &Segment, span: &Span, (name, part): (u32, Part)) {
        if self.cells.len() <= self.rows.len() {
            self.cells.push(BTreeMap::new());
        }
        let cell = self.cells[self.rows.len()].entry(name).or_default();
        let texts = span.labels.iter().filter_map(|label| segment.label(*label));
        for (key, value) in texts.filter(|_| !part.runs_luau()).flat_map(numbers) {
            *cell.says.entry(key).or_default() += value;
        }
    }

    /// How what a scope drew counts for its frame: the whole picture with its
    /// shadows, which no scope of theirs counts, but without Roblox's own panels.
    /// A server draws only in Studio.
    fn draws(&self, place: u32) -> f64 {
        match self.title(place) {
            _ if self.whose == Whose::Server => 0.0,
            "Render/Scene" => 1.0,
            title if title.ends_with(PANELS) => -1.0,
            _ => 0.0,
        }
    }

    /// Adds a stay in a scope to this frame.
    fn stay(&mut self, place: u32, length: f64, touched: &mut Vec<u32>) {
        let node = &mut self.nodes[place as usize];
        if node.now_times == 0 {
            touched.push(place);
        }
        node.now += length;
        node.now_times += 1;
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
                        && let (node, part, _) = places[span as usize]
                        && part.runs_luau()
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
    fn end_frame(&mut self, (mut row, asked): (Row, bool), touched: Vec<u32>, question: &Question) {
        let mut group = None;
        for node in &touched {
            let node = &mut self.nodes[*node as usize];
            match marked(&self.names[node.name as usize]) {
                Some(Mark::Number(number)) if asked => {
                    self.marks.push((number, self.rows.len()));
                    group = Some(number).filter(|_| question.turns);
                }
                Some(Mark::Event) => {
                    self.event = Some(row.at);
                    self.events += 1;
                }
                _ => {}
            }
            if !asked {
                node.elsewhere += node.now;
                continue;
            }
            node.ms += node.now;
            node.times += node.now_times;
            if node.now > node.worst {
                (node.worst, node.worst_frame) = (node.now, row.id);
            }
        }
        if let Some(event) = self.event {
            let since = (row.at - event) / 1000.0;
            row.since = Some(since);
            group = Some(question.step_of(since));
        }
        if asked {
            self.keep_frame(&row, &touched, group, question);
        }
        for node in touched {
            let node = &mut self.nodes[node as usize];
            (node.now, node.now_times) = (0.0, 0);
        }
        match asked {
            true => self.rows.push(row),
            false => self.rest.push(row),
        }
    }

    /// Keeps what a frame took by scope where that is told by itself: for a step
    /// or a turn, for one of the worst frames and for a table over time.
    fn keep_frame(
        &mut self,
        row: &Row,
        touched: &[u32],
        group: Option<usize>,
        question: &Question,
    ) {
        if let Some(group) = group {
            let taken = self.taken.entry(group).or_default();
            for node in touched {
                *taken.entry(*node).or_default() += self.nodes[*node as usize].now;
            }
        }
        let most = match question.worst {
            Some(_) => question.top,
            None => SLOW_FRAMES,
        };
        let much = self.much(row, touched, question.worst.map(|(worst, _)| worst));
        if self.slow.len() < most || self.slow.last().is_some_and(|last| last.1 < much) {
            let scopes = touched
                .iter()
                .map(|node| (*node, self.nodes[*node as usize].now))
                .collect();
            let after = self.slow.partition_point(|known| known.1 >= much);
            self.slow.insert(after, (self.rows.len(), much, scopes));
            self.slow.truncate(most);
        }
        if question.worst.is_some() {
            self.ranks.push(much);
        }
        if !question.tells_frames() {
            return;
        }
        self.mark_names(question);
        self.cells.resize_with(self.rows.len() + 1, BTreeMap::new);
        let mut named = Vec::new();
        for node in touched {
            // A script stands beside the threads as well.
            if self.nodes[*node as usize].parent == SCRIPTS {
                continue;
            }
            let name = self.nodes[*node as usize].name;
            if self.lines[name as usize] && !named.contains(&name) {
                named.push(name);
            }
            let same = |outer: u32| self.nodes[outer as usize].name == name;
            if self.columns[name as usize] && !self.within(*node, same) {
                let Node { now, now_times, .. } = self.nodes[*node as usize];
                let cell = self.cells[self.rows.len()].entry(name).or_default();
                cell.ms += now;
                cell.times += now_times;
            }
        }
        self.named.push(named);
    }

    /// Whether one of the scopes around this one is so.
    fn within(&self, node: u32, is: impl Fn(u32) -> bool) -> bool {
        let mut outer = self.nodes[node as usize].parent;
        while outer > SCRIPTS {
            if is(outer) {
                return true;
            }
            outer = self.nodes[outer as usize].parent;
        }
        false
    }

    /// How much a frame has of what the worst ones are chosen by.
    fn much(&self, row: &Row, touched: &[u32], worst: Option<&Worst>) -> f64 {
        match worst {
            None => self.length(row) - row.foreign(),
            Some(Worst::Frame) => self.length(row),
            Some(Worst::Game) => row.game(),
            Some(Worst::Gpu) => row.gpu.unwrap_or(0.0),
            Some(Worst::Part(part)) => row.split[*part],
            Some(Worst::Scope(mask)) => {
                let is = |node: u32| matches(mask, self.title(node));
                let nodes = touched.iter().copied();
                let nodes = nodes.filter(|node| self.nodes[*node as usize].parent != SCRIPTS);
                nodes
                    .filter(|node| is(*node) && !self.within(*node, is))
                    .map(|node| self.nodes[node as usize].now)
                    .sum()
            }
        }
    }

    /// How long a frame was: on a server, without what it waited.
    fn length(&self, row: &Row) -> f64 {
        match self.whose {
            Whose::Server => row.cpu(),
            _ => row.ms,
        }
    }
}

/// The draw calls and triangles that a number of a label adds.
fn drew(drawn: &mut [f64; 2], key: &str, value: f64) {
    match key {
        DRAW_CALLS | "Batches" => drawn[0] += value,
        TRIANGLES | "Triangles" => drawn[1] += value,
        _ => {}
    }
}

/// The draw calls and triangles that a stay is labelled with.
fn drawn_by(segment: &Segment, span: &Span, part: Part) -> [f64; 2] {
    let mut drawn = [0.0; 2];
    if part == Part::Render {
        let texts = span.labels.iter().filter_map(|label| segment.label(*label));
        for (key, value) in texts.flat_map(numbers) {
            drew(&mut drawn, &key, value);
        }
    }
    drawn
}

/// The time of the GPU by frame. Some graphics drivers time a frame as a whole,
/// not its scopes.
fn gpu_times(counters: &[Counter]) -> HashMap<u32, f64> {
    counters
        .iter()
        .filter(|counter| counter.path == GPU_TIME)
        .flat_map(|counter| &counter.samples)
        .filter(|(_, time)| *time > 0.0)
        .map(|(frame, time)| (*frame, time / 1000.0))
        .collect()
}

impl Row {
    fn new(segment: &Segment, frame: &Frame, gpu: &HashMap<u32, f64>) -> Self {
        Self {
            id: frame.id,
            at: 0.0,
            ms: frame.end.saturating_sub(frame.begin) as f64 * segment.cpu_ms,
            split: [0.0; PARTS.len()],
            gpu: gpu.get(&frame.id).copied(),
            drawn: [0.0; 2],
            since: None,
        }
    }
}

impl Node {
    /// Counts what a stay is labelled with, and gives its draw calls and
    /// triangles.
    fn label(&mut self, segment: &Segment, span: &Span, part: Part) -> [f64; 2] {
        let mut drawn = [0.0; 2];
        let mut texts = span.labels.iter().filter_map(|label| segment.label(*label));
        if part.runs_luau() {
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
                drew(&mut drawn, &key, value);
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

/// A server does nothing for its game while it draws its window or talks to
/// Renium.
fn leave_window_out(changes: &mut [(i64, usize, Part)]) {
    let foreign = |part: Part| part.draws() || part.foreign();
    for (.., part) in changes.iter_mut().filter(|(.., part)| foreign(*part)) {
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
        let outer = self.nodes[at.parent as usize].part;
        if at.part == Part::Studio && outer != Part::Studio || self.title(node).ends_with(PANELS) {
            text += " (not the game's)";
        }
        let times = at.times as f64 / frames;
        if !(0.9..1.5).contains(&times) {
            text += &format!(" x{}", often(times));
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
            .filter(|(_, tally)| at.part.runs_luau() || tally.sum > 0.0)
            .take(3)
            .map(|(key, tally)| match at.part.runs_luau() {
                true => format!("{key} x{}", rounded(tally.times as f64 / self.frames())),
                false => format!("{key} {}", rounded(tally.sum / tally.times as f64)),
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
            own if own.part.runs_luau() => (0, node),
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
                let whose = match self.nodes[nodes[0] as usize].part {
                    Part::Studio => "Studio's own, ",
                    Part::Renium => "Renium's, ",
                    _ => "",
                };
                let usual = nodes.into_iter().map(&usual).sum();
                let (more, usual) = (rounded(more), rounded(usual));
                (more, format!("+{more} {path} ({whose}usually {usual})"))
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

    /// What drawing one view took, by pass, the most draw calls first, and how
    /// much of the picture is not the game's.
    fn passes(&self, top: usize) -> Vec<String> {
        // Of each pass on the CPU and on the GPU: draw calls, triangles, instances
        // and milliseconds.
        let mut passes: HashMap<&str, [[f64; 4]; 2]> = HashMap::default();
        let is_panels = |node: u32| self.title(node).ends_with(PANELS);
        let mut panels: f64 = 0.0;
        for (index, node) in self.nodes.iter().enumerate() {
            let draws = node.number(DRAW_CALLS) / self.frames();
            if node.part != Part::Render || draws <= 0.0 {
                continue;
            }
            let index = index as u32;
            if is_panels(index) {
                panels = panels.max(draws);
                continue;
            }
            if self.within(index, is_panels) {
                continue;
            }
            let title = self.title(index);
            let gpu = title.strip_prefix("GPU/");
            let name = gpu.unwrap_or_else(|| title.trim_start_matches("Render/"));
            let sums = &mut passes.entry(name).or_default()[usize::from(gpu.is_some())];
            let numbers = [TRIANGLES, "InstanceCount"].map(|key| node.number(key) / self.frames());
            let took = [draws, numbers[0], numbers[1], node.ms / self.frames()];
            for (sum, took) in sums.iter_mut().zip(took) {
                *sum += took;
            }
        }
        // Both name the same draw calls.
        let mut passes = Vec::from_iter(passes.into_iter().map(|(name, [cpu, gpu])| {
            let [draws, triangles, instances] = [0, 1, 2].map(|at| cpu[at].max(gpu[at]).round());
            let mut line =
                format!("{name}: {draws} draw calls, {triangles} triangles, {instances} instances");
            for (side, ms) in [("CPU", cpu[3]), ("GPU", gpu[3])] {
                if ms > 0.0 {
                    line += &format!(", {side} {} ms", rounded(ms));
                }
            }
            (draws, line)
        }));
        passes.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let panels = (panels >= 0.5).then(|| {
            format!(
                "not the game's: {} draw calls of Studio's and Roblox's own panels",
                panels.round()
            )
        });
        let passes = passes.into_iter().take(top).map(|(_, line)| line);
        passes.chain(panels).collect()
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

    /// Names a filter found nothing for, with the nearest there are. A capture
    /// also has the names of what never ran in it.
    fn unknown(kind: &str, mask: &str, names: impl Iterator<Item = String>) -> anyhow::Error {
        let names = Vec::from_iter(names.filter(|name| !name.contains(RUNNER)));
        let idle = names.iter().filter(|name| matches(mask, name)).take(5);
        let idle = Vec::from_iter(idle.map(String::as_str));
        if !idle.is_empty() {
            let idle = idle.join(", ");
            return anyhow::anyhow!(
                "Nothing that '{mask}' matches ran in these frames; the capture only names {idle}"
            );
        }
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
                if matches(mask, self.title(node)) && !self.title(node).contains(RUNNER) {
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
                let mut told = json!({
                    "scope": name,
                    "ms": rounded(total(&nodes) / self.frames()),
                    "worstMs": worst.map(|node| rounded(node.worst)),
                    "worstFrame": worst.map(|node| node.worst_frame),
                    "callers": callers,
                    "inside": self.lines(tree, own.get(..1).unwrap_or(&nodes[..1]), top),
                });
                if !self.rest.is_empty() {
                    let all = nodes
                        .iter()
                        .map(|node| self.nodes[*node as usize].elsewhere);
                    let all: f64 = all.sum();
                    told["msInOtherFrames"] = json!(rounded(all / self.rest.len() as f64));
                }
                told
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
    /// Its times are those of the whole recording, so some frames of it have only
    /// the paths.
    fn scripts(
        &self,
        tree: &[Vec<u32>],
        profile: Option<&Vec<Value>>,
        top: usize,
        whole: bool,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let mut others = Vec::new();
        let functions = |scripts: &[&Value]| {
            let functions = scripts
                .iter()
                .filter_map(|script| script["functions"].as_array());
            let functions: Vec<_> = functions.flatten().filter_map(Value::as_str).collect();
            (whole && !functions.is_empty())
                .then(|| format!("  functions: {}", functions.join(", ")))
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
        for module in modules.into_iter().filter(|_| whole) {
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
        let whole = question.asks_all();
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
            answer["scripts"] = json!(self.scripts(&tree, profile, question.top, whole));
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
            let share = |work: &[f64]| rounded(over(work, question.budget));
            let own = |row: &Row| row.work().map(|_| row.game().max(row.gpu.unwrap_or(0.0)));
            let own = share(&known(&self.rows, own).unwrap_or_default());
            let share = share(&work);
            let mut told = format!(
                "{share}% of the frames need more than {} ms",
                question.budget
            );
            if own < share && self.whose != Whose::Server {
                told += &format!(", {own}% without what Studio and Renium did in them");
            }
            answer["overBudget"] = json!(told);
        }
        if !self.rest.is_empty() {
            self.beside(&tree, question, &mut answer);
        }
        if question.every {
            let rows = self.rows.iter().enumerate();
            answer["everyFrame"] = rows.map(|(index, row)| self.every(index, row)).collect();
        }
        if question.each.is_some() {
            answer["each"] = json!(self.table(question)?);
            return Ok(answer);
        }
        if question.worst.is_some() {
            return Ok(answer);
        }
        if let Some(mask) = question.scope {
            let functions = functions(profile, mask, question.top);
            match self.scopes(&tree, mask, question.top) {
                Err(error) if functions.is_empty() => return Err(error),
                found => answer["scopes"] = found.unwrap_or_default(),
            }
            if !functions.is_empty() {
                answer["functions"] = json!(functions);
            }
            return Ok(answer);
        }
        let roots = &tree[0];
        answer["scopes"] = json!(self.lines(&tree, roots, question.top * 2));
        answer["scripts"] = json!(self.scripts(&tree, profile, question.top, whole));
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
        if let Some(told) = self.not_the_games() {
            answer["notTheGames"] = json!(told);
        }
        let slowest = self.slow.iter().map(|(row, _, taken)| {
            let row = &self.rows[*row];
            let longer = self.longer(&tree, row, taken);
            let mut told = json!({"frame": row.id, "s": rounded(row.second()), "ms": rounded(self.length(row)), "gpuMs": shown_gpu(row.gpu), "split": split_words(&row.split), "longer": longer});
            if let Some(since) = row.since {
                told["sinceEvent"] = json!(rounded(since));
            }
            told
        });
        answer["slowestFrames"] = slowest.collect();
        Ok(answer)
    }

    /// The long frames that Studio or Renium made long, not the game.
    fn not_the_games(&self) -> Option<String> {
        let usual = quantile(self.rows.iter().map(|row| self.length(row)).collect(), 0.5);
        let long = |row: &&Row| {
            let ms = self.length(row);
            ms > usual * 1.5 && row.foreign() > (ms - usual) / 2.0
        };
        let mut long = Vec::from_iter(self.rows.iter().filter(long));
        long.sort_by(|a, b| self.length(b).total_cmp(&self.length(a)));
        let told = long.iter().take(SLOW_FRAMES).map(|row| {
            let [studio, renium] =
                [Part::Studio, Part::Renium].map(|part| rounded(row.split[part as usize]));
            format!(
                "{} at {} s {} ms (Renium {renium}, Studio {studio})",
                row.id,
                rounded(row.second()),
                rounded(self.length(row))
            )
        });
        let told = Vec::from_iter(told).join(", ");
        (!long.is_empty()).then(|| {
            format!(
                "{} long frames come from Renium, the chunks you run included, or from Studio itself, so no player has them: {told}",
                long.len()
            )
        })
    }

    /// What a frame took longer than all of them do on average.
    fn longer(&self, tree: &[Vec<u32>], row: &Row, taken: &HashMap<u32, f64>) -> Vec<String> {
        let frames = self.frames() + self.rest.len() as f64;
        let waiting = |row: &Row| row.split[Part::Waiting as usize];
        let waits: f64 = self.rows.iter().chain(&self.rest).map(waiting).sum();
        self.excess(
            tree,
            |node| taken.get(&node).copied().unwrap_or(0.0),
            |node| (self.ms(node) + self.nodes[node as usize].elsewhere) / frames,
            waiting(row) - waits / frames,
        )
    }

    /// Tells the frames of a moment beside the others of the recording.
    fn beside(&self, tree: &[Vec<u32>], question: &Question, answer: &mut Value) {
        let rest = Vec::from_iter(&self.rest);
        let read = match self.step {
            0 | 1 => String::new(),
            step => format!("1 in {step}: "),
        };
        answer["otherFrames"] = json!(read + &self.line(&rest, question.budget));
        if self.open.times > 0 {
            answer["times"] = json!(self.open.times);
        }
        if question.asks_one() || self.rows.is_empty() {
            return;
        }
        let others = rest.len() as f64;
        let of = |rows: &mut dyn ExactSizeIterator<Item = &Row>| {
            let count = rows.len() as f64;
            let sums = rows.fold([0.0; 2], |[ms, waits], row| {
                [ms + row.ms, waits + row.split[Part::Waiting as usize]]
            });
            sums.map(|sum| sum / count)
        };
        let ([ms, waits], [other_ms, other_waits]) =
            (of(&mut self.rows.iter()), of(&mut self.rest.iter()));
        // A frame cap makes a frame with less work wait more, not last longer.
        let waited = (waits - other_waits).min(ms - other_ms);
        let longer = self.excess(
            tree,
            |node| self.ms(node) / self.frames(),
            |node| self.nodes[node as usize].elsewhere / others,
            waited,
        );
        answer["longer"] = json!(longer);
    }

    /// A frame for a file, which has room for the numbers.
    fn every(&self, index: usize, row: &Row) -> Value {
        let mut told = json!({"frame": row.id, "s": rounded(row.second()), "ms": rounded(row.ms), "gpuMs": shown_gpu(row.gpu), "splitMs": shown_split(&row.split)});
        if let Some(cells) = self.cells.get(index) {
            let cells = cells.iter().map(|(name, cell)| {
                let mut told = json!({"ms": rounded(cell.ms), "times": cell.times});
                if !cell.says.is_empty() {
                    told["says"] = json!(cell.says);
                }
                (self.names[*name as usize].clone(), told)
            });
            told["scopes"] = cells.collect::<Map<_, _>>().into();
        }
        told
    }

    /// The frames one by one, by time or by the label that ran in them, with what
    /// the scopes asked for took in each.
    fn table(&self, question: &Question) -> Result<Vec<String>> {
        let mut lines: Vec<(String, Vec<usize>)> = Vec::new();
        let head = match question.each {
            Some(Each::Ran(mask)) => {
                let mut places: HashMap<u32, usize> = HashMap::default();
                let mut without = Vec::new();
                for (row, names) in self.named.iter().enumerate() {
                    for name in names {
                        let place = *places.entry(*name).or_insert_with(|| {
                            let label = self.names[*name as usize].trim_matches('\'');
                            lines.push((label.to_owned(), Vec::new()));
                            lines.len() - 1
                        });
                        lines[place].1.push(row);
                    }
                    if names.is_empty() {
                        without.push(row);
                    }
                }
                if lines.is_empty() {
                    return Err(Self::unknown("scope", mask, self.names.iter().cloned()));
                }
                if !without.is_empty() {
                    lines.push(("without any".into(), without));
                }
                "label: frames ms longest gpuMs"
            }
            Some(Each::Seconds(step)) => {
                for (row, at) in self.rows.iter().map(Row::second).enumerate() {
                    // What began a rounding error before a step belongs to it.
                    let label = rounded((at / step + 1e-6).floor() * step).to_string();
                    match lines.last_mut() {
                        Some((last, rows)) if *last == label => rows.push(row),
                        _ => lines.push((label, vec![row])),
                    }
                }
                "second: frames ms longest gpuMs"
            }
            _ => {
                let rows = self.rows.iter().enumerate();
                lines.extend(rows.map(|(index, row)| (row.id.to_string(), vec![index])));
                "frame: second ms gpuMs"
            }
        };
        let columns = self.shown_columns(question)?;
        let mut table = vec![head.to_owned()];
        match question.scope {
            Some(_) => {
                for name in &columns {
                    table[0] += &format!(" | {}", self.names[*name as usize]);
                }
            }
            None => table[0] += " | split",
        }
        let more = lines.len().saturating_sub(MOST_LINES);
        for (label, rows) in lines.into_iter().take(MOST_LINES) {
            table.push(self.table_line(&label, &rows, question, &columns));
        }
        if more > 0 {
            table.push(format!(
                "... {more} more lines: --during FROM..TO or --frame FROM-TO takes a part, --each SECONDS puts frames together, --out FILE has every frame"
            ));
        }
        Ok(table)
    }

    /// The names of the scopes that a table has columns for, the longest first.
    fn shown_columns(&self, question: &Question) -> Result<Vec<u32>> {
        let Some(mask) = question.scope else {
            return Ok(Vec::new());
        };
        let mut sums: HashMap<u32, f64> = HashMap::default();
        for (name, cell) in self.cells.iter().flatten() {
            *sums.entry(*name).or_default() += cell.ms;
        }
        if sums.is_empty() {
            return Err(Self::unknown("scope", mask, self.names.iter().cloned()));
        }
        let mut names = Vec::from_iter(sums);
        names.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let names = names.into_iter().take(question.top);
        Ok(names.map(|(name, _)| name).collect())
    }

    fn table_line(
        &self,
        label: &str,
        rows: &[usize],
        question: &Question,
        columns: &[u32],
    ) -> String {
        let count = rows.len() as f64;
        let of = |value: &dyn Fn(&Row) -> f64| mean(rows.iter().map(|row| value(&self.rows[*row])));
        let ms = rounded(of(&|row| row.ms));
        let gpu = match rows.iter().all(|row| self.rows[*row].gpu.is_some()) {
            true => rounded(of(&|row| row.gpu.unwrap_or(0.0))).to_string(),
            false => "-".into(),
        };
        let mut line = match question.each {
            Some(Each::Frame) => format!("{label}: {} {ms} {gpu}", rounded(of(&Row::second))),
            _ => {
                let longest = rows.iter().map(|row| self.rows[*row].ms);
                let longest = rounded(longest.fold(0.0, f64::max));
                format!("{label}: {} {ms} {longest} {gpu}", rows.len())
            }
        };
        if question.scope.is_none() {
            let split = std::array::from_fn(|part| of(&|row| row.split[part]));
            return line + " | " + &split_words(&split);
        }
        for name in columns {
            let mut sum = Cell::default();
            for cell in rows.iter().filter_map(|row| self.cells[*row].get(name)) {
                sum.add(cell);
            }
            line += " | ";
            line += &match sum.times {
                0 => "-".to_owned(),
                _ => sum.words(count),
            };
        }
        line
    }

    /// The frames that have the most of something, each with its contents.
    fn worst(
        &self,
        segments: impl Iterator<Item = Result<Segment>>,
        question: &Question,
        name: &str,
        profile: Option<&Vec<Value>>,
    ) -> Result<Value> {
        let shown = Vec::from_iter(self.slow.iter().filter(|(_, much, _)| *much > 0.0));
        if shown.is_empty() {
            return Err(Self::unknown("scope", name, self.names.iter().cloned()));
        }
        let tree = self.tree();
        let ids = Vec::from_iter(shown.iter().map(|(row, ..)| self.rows[*row].id));
        let mut lines = Vec::new();
        for ((row, much, taken), alone) in
            shown.into_iter().zip(self.alone(segments, &ids, question)?)
        {
            let row = &self.rows[*row];
            lines.push(format!(
                "frame {} at {} s: {} ms {name}, {} ms in all ({})",
                row.id,
                rounded(row.second()),
                rounded(*much),
                rounded(row.ms),
                split_words(&row.split)
            ));
            let longer = self.longer(&tree, row, taken);
            let inside = alone.tree();
            lines.extend(longer.into_iter().map(|line| format!("  {line}")));
            let scopes = alone.lines(&inside, &inside[0], INSIDE_LINES);
            lines.extend(scopes.into_iter().map(|line| format!("  {line}")));
            let scripts = alone.scripts(&inside, profile, INSIDE_SCRIPTS, false);
            if !scripts.is_empty() {
                lines.push("  its scripts".into());
                lines.extend(scripts.into_iter().map(|line| format!("    {line}")));
            }
        }
        let spread =
            [0.5, 0.95, 0.99, 1.0].map(|share| rounded(quantile(self.ranks.clone(), share)));
        let [p50, p95, p99, max] = spread;
        Ok(json!({
            "msInAFrame": {"p50": p50, "p95": p95, "p99": p99, "max": max},
            "frames": lines,
        }))
    }

    /// What some frames did, each by itself.
    fn alone(
        &self,
        segments: impl Iterator<Item = Result<Segment>>,
        ids: &[u32],
        question: &Question,
    ) -> Result<Vec<Self>> {
        let question = Question {
            top: question.top,
            whose: question.whose,
            thread: question.thread,
            ..Question::default()
        };
        let mut studies = Vec::from_iter(ids.iter().map(|_| {
            let mut study = Self::new();
            study.whose = self.whose;
            study
        }));
        let last = ids.iter().max().copied().unwrap_or(0);
        let mut walk = Walk::default();
        for segment in segments {
            let segment = segment?;
            for frame in segment.frames.iter().take_while(|frame| frame.id <= last) {
                let threads = walk.frame(&segment, frame);
                if let Some(at) = ids.iter().position(|id| *id == frame.id) {
                    let study = &mut studies[at];
                    let scopes = study.scopes_of(&segment);
                    let row = Row::new(&segment, frame, &HashMap::default());
                    study.frame(&segment, &scopes, (row, true), &threads, &question);
                }
            }
            if segment.frames.last().is_some_and(|frame| frame.id >= last) {
                break;
            }
        }
        Ok(studies.into_iter().map(Self::summed).collect())
    }

    /// What the scopes mean that an answer names, those it names first.
    fn meanings(&self, answer: &Value, top: usize) -> Vec<String> {
        let shown = answer.to_string();
        let named = |name: &&String| {
            let goes_on = |c: char| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '/');
            let mut found = memchr::memmem::find_iter(shown.as_bytes(), name.as_bytes());
            found.find(|at| !shown[at + name.len()..].starts_with(goes_on))
        };
        let known = self.names.iter().filter(|name| name.contains('/'));
        let mut known = Vec::from_iter(known.filter_map(|name| Some((named(&name)?, name))));
        known.sort_unstable();
        // Several scopes of one job or step share a sentence.
        let mut told: Vec<(Vec<&str>, &str)> = Vec::new();
        for (_, name) in known {
            let Some(meaning) = super::meaning::of(name) else {
                continue;
            };
            match told.iter().position(|(_, known)| *known == meaning) {
                Some(at) => told[at].0.push(name),
                None if told.len() < top => told.push((vec![name], meaning)),
                None => break,
            }
        }
        let told = told.into_iter();
        told.map(|(names, meaning)| format!("{}: {meaning}", names.join(", ")))
            .collect()
    }
}

/// Adds what ran in parallel to the entries it counts to, but not what ran inside
/// of another run of the same entry.
fn add_runs(
    nodes: [Option<u32>; 2],
    span: &Span,
    ends: &mut HashMap<u32, i64>,
    runs: &mut Vec<Run>,
) {
    let (begin, end) = (span.begin, span.end);
    for node in nodes.into_iter().flatten() {
        let last = ends.entry(node).or_insert(i64::MIN);
        if end > *last {
            *last = end;
            runs.push(Run { node, begin, end });
        }
    }
}

/// The parts of a frame in words, the longest first.
fn split_words(split: &[f64; PARTS.len()]) -> String {
    let mut parts: Vec<_> = PARTS.iter().zip(split).collect();
    parts.sort_by(|a, b| b.1.total_cmp(a.1));
    let parts = parts.iter().filter(|(_, ms)| **ms >= 0.1);
    let parts = parts.map(|((_, name), ms)| format!("{name} {}", rounded(**ms)));
    Vec::from_iter(parts).join(", ")
}

/// The frames of a whole capture, each turn of its variants also by scope.
pub(super) fn frames(bytes: &[u8], first: u32, whose: Whose, turns: bool) -> Result<Study> {
    Study::of(bytes, &by_turns(first, whose, turns))
}

fn by_turns<'a>(first: u32, whose: Whose, turns: bool) -> Question<'a> {
    Question {
        top: 1,
        first,
        whose,
        turns,
        ..Question::default()
    }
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
    if let (Some((from, to)), Some(first)) = (question.frame, study.first) {
        ensure!(
            !study.rows.is_empty() || (from <= study.last && to >= first),
            "{} is not in this capture; it holds {first} to {}",
            match from == to {
                true => format!("Frame {from}"),
                false => format!("Frame {from} to {to}"),
            },
            study.last
        );
    }
    if let Some(moment) = question.during
        && study.rows.is_empty()
        && study.first.is_some()
    {
        for name in moment.names() {
            if !study.names.iter().any(|known| matches(name, known)) {
                return Err(Study::unknown("scope", name, study.names.into_iter()));
            }
        }
        let length = study
            .rest
            .last()
            .map_or(0.0, |row| (row.at + row.ms) / 1000.0);
        let lost = match study.lost.0 {
            0 => String::new(),
            lost => format!(", and {lost} frames in it did more than Studio's recorder keeps"),
        };
        bail!(
            "No recorded frame is in that time: the recording lasts {} s{lost}",
            rounded(length)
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
    let study = study.summed();
    let profile = measured["scripts"].as_array();
    let mut answer = study.answer(question, profile)?;
    if let Some((_, name)) = question.worst {
        let capture = Capture::open(bytes)?;
        let segments = (0..capture.segments.len()).map(|index| capture.segment(index));
        answer["worst"] = study.worst(segments, question, name, profile)?;
    }
    if !question.asks_all() && question.counter.is_none() {
        let means = study.meanings(&answer, question.top);
        if !means.is_empty() {
            answer["means"] = json!(means);
        }
    }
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
        const TIMERS: [(&str, &str); 6] = [
            ("Render", "Prepare"),
            ("Script", "Script_Pets"),
            ("Runtime", "Sleep"),
            ("Physics", "worldStep"),
            ("User", "popper"),
            ("User", "never"),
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
    fn an_answer_explains_the_scopes_it_names_and_what_went_over_the_network() {
        let question = question(None);
        let mut study = Study::new();
        study.segment(recorded(question.first), &question);
        for (sent, kind, bytes) in [
            (false, 1, 2048),
            (false, 2, 1024),
            (false, 12, 1),
            (false, 17, 4096),
            (true, 3, 512),
            (true, 12, 1024),
            (true, 99, 1024),
        ] {
            study.traffic.insert((sent, kind), (1, bytes));
        }
        assert_eq!(
            study.traffic(1.0),
            json!({
                "receivedKbPerSecond": {"physics": 3.0, "streaming": 4.0},
                "sentKbPerSecond": {"input": 0.5, "remotes": 1.0, "data": 1.0},
            })
        );
        let study = study.summed();
        let named = json!({"scopes": ["4 Render/Prepare", "2 Physics/worldStep"], "other": "Render/PrepareAll"});
        let told = study.meanings(&named, 10);
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told[0].starts_with("Render/Prepare: Top-level preparation"));
        assert!(told[1].starts_with("Physics/worldStep: One full physics"));
        assert_eq!(study.meanings(&named, 1), told[..1]);
        let longer = json!({"scopes": ["Render/PrepareAll"]});
        assert_eq!(study.meanings(&longer, 10), [""; 0]);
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
            ("Render", "Perform"),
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
            json!({"physics": 1.0, "render": 7.0, "waiting": 7.0})
        );
        assert_eq!(
            answer["slowestFrames"][0]["longer"],
            json!(["+15 main > Render/Perform (usually 8)"])
        );
        assert!(answer["scopes"].to_string().contains("Http/Request"));
    }

    #[test]
    fn a_frame_that_renium_made_long_is_not_one_of_the_games() {
        use Did::{Enter, Leave};
        let timers = [("Script", "Script_Pets"), ("Script", RENIUM)];
        let frame = |(pets, renium): (u64, u64)| {
            let main = vec![
                Enter(0, 0),
                Leave(pets, 0),
                Enter(pets, 1),
                Leave(pets + renium, 1),
            ];
            (pets + renium, vec![main])
        };
        let made_long = [(400, 0), (400, 10), (400, 900), (400, 10), (400, 2400)].map(frame);
        let mut study = Study::new();
        study.segment(sample(&timers, &["RBX Main"], &made_long), &question(None));
        let told = study.summed().not_the_games().unwrap();
        let longest = told.split_once("28 ms").unwrap();
        assert!(longest.1.contains("13 ms"), "the longest first: {told}");

        let frames = [(400, 0), (400, 10), (900, 0), (400, 10), (400, 2400)].map(frame);
        let mut study = Study::new();
        study.segment(sample(&timers, &["RBX Main"], &frames), &question(None));
        let answer = study.summed().answer(&question(None), None).unwrap();
        let slowest = &answer["slowestFrames"][0];
        assert_eq!(
            (&slowest["ms"], &slowest["split"]),
            (&json!(9.0), &json!("scripts 9")),
            "{answer}"
        );
        let told = answer["notTheGames"].as_str().unwrap();
        assert!(
            told.starts_with("1 long frames") && told.contains(" 28 ms (Renium 24, Studio 0)"),
            "{told}"
        );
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
    fn a_study_says_what_the_frames_took_and_what_made_one_longer() {
        let profile = json!([{"script": "Workspace.Pets", "ms": 1, "functions": ["step:4 0.9"]}]);
        let of = |scope| studied(Some(scope), profile.as_array().cloned());
        let function = json!(["0.9 Workspace.Pets.step:4 (sampled)"]);
        assert_eq!(of("Pets.step").unwrap()["functions"], function);
        assert_eq!(of("Prepare").unwrap()["functions"], Value::Null);
        assert!(of("Pets.fly").is_err());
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
        let idle = studied(Some("nev*"), None).unwrap_err().to_string();
        assert!(idle.ends_with("the capture only names 'never'"), "{idle}");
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
    fn a_comparison_tells_where_the_memory_of_both_settled() {
        let holds = |settled: f64, peak: f64| {
            let mut study = Study::new();
            let samples = [peak, settled, settled, settled].map(|mb| (0, mb * 1048576.0));
            study.counters.insert("memory/total".into(), samples.into());
            study
        };
        let pairs = [0.0, 1.0].map(|more| [holds(100.0 + more, 300.0), holds(150.0 + more, 300.0)]);
        let mut result = json!({"answer": "Neither wins"});
        super::super::compare::add_memory(&mut result, &pairs);
        assert_eq!(
            result["answer"],
            "Neither wins. CPU memory: B settles at 50 MB more, 150.5 instead of 100.5"
        );
        assert_eq!(result["memoryMb"]["cpu"]["settled"]["difference"], 50.0);
        assert_eq!(result["memoryMb"]["cpu"]["peak"]["difference"], 0.0);
        assert!(result["memoryMb"]["gpu"].is_null());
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
    fn segment_of(marks: &[&str], did: &[(Option<usize>, u64, u64)]) -> Segment {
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
        sample(&timers, &["RBX Main"], &Vec::from_iter(frames))
    }

    fn frames_of(marks: &[&str], did: &[(Option<usize>, u64, u64)], question: &Question) -> Study {
        let mut study = Study::new();
        study.segment(segment_of(marks, did), question);
        study
    }

    #[test]
    fn a_moment_is_told_beside_the_frames_around_it() {
        use super::super::Moment;
        let marks = ["boom", "over"];
        let quiet = [(None, 500, 0); 4];
        let boom = [(Some(0), 500, 2000), (None, 500, 2000), (Some(1), 500, 0)];
        let frames = [&quiet[..], &boom, &quiet, &boom, &quiet].concat();
        let moment = Moment::read("'boom'..'over'").unwrap();
        let asked = Question {
            during: Some(&moment),
            ..question(None)
        };
        let answer = frames_of(&marks, &frames, &asked).summed();
        let answer = answer.answer(&asked, None).unwrap();
        assert_eq!(
            (&answer["frames"], &answer["times"]),
            (&json!(6), &json!(2))
        );
        assert_eq!(
            answer["otherFrames"],
            "11 frames, p50 10 ms, p95 10, longest 10, CPU 5, 640 draw calls, 1.2M triangles"
        );
        assert_eq!(answer["longer"], json!(["+13.33 main > Boom (usually 0)"]));

        let scope = Question {
            scope: Some("boom"),
            ..asked
        };
        let answer = frames_of(&marks, &frames, &scope).summed();
        let answer = answer.answer(&scope, None).unwrap();
        let of = |scope: &Value| (scope["scope"].clone(), scope["msInOtherFrames"].clone());
        assert_eq!(of(&answer["scopes"][0]), (json!("Boom"), json!(0.0)));
    }

    #[test]
    fn a_moment_may_begin_with_the_recording_and_has_its_own_counters() {
        use super::super::Moment;
        let frames = [(None, 500, 0), (Some(0), 500, 0), (None, 500, 0)];
        let frames = [&frames[..], &[(None, 500, 0); 2]].concat();
        let told = |moment: &str| {
            let moment = Moment::read(moment).unwrap();
            let question = Question {
                during: Some(&moment),
                ..question(None)
            };
            let mut segment = segment_of(&["boom"], &frames);
            segment.counters.push(Counter {
                path: "memory/total".into(),
                samples: (1..=5).map(|frame| (frame, f64::from(frame))).collect(),
            });
            let mut study = Study::new();
            study.segment(segment, &question);
            let counted = study.counters("memory/total", 1).unwrap();
            let answer = study.summed().answer(&question, None).unwrap();
            (
                answer["frames"].clone(),
                counted["counters"][0]["mean"].clone(),
            )
        };
        // The first frame only shows which scopes were open.
        assert_eq!(told("..0.025"), (json!(2), json!(2.0)));
        assert_eq!(told("boom"), (json!(1), json!(2.0)));
        assert_eq!(told("'boom'.."), (json!(4), json!(3.5)));
    }

    #[test]
    fn a_single_frame_is_told_beside_some_of_the_others() {
        let frames = [(None, 500, 0); BESIDE * 3];
        let others = |frame| {
            let question = Question {
                frame: Some(frame),
                ..question(None)
            };
            let study = frames_of(&[], &frames, &question).summed();
            let answer = study.answer(&question, None).unwrap();
            let others = answer["otherFrames"].as_str().unwrap();
            others.split(" frames").next().unwrap().to_owned()
        };
        assert_eq!([others((7, 7)), others((7, 8))], ["1 in 3: 18", "57"]);
    }

    #[test]
    fn what_is_drawn_is_told_by_pass_without_the_panels_of_roblox() {
        use Did::{Enter, Leave, Says};
        let timers = [
            ("Render", "Scene"),
            ("Render", "Id_Opaque"),
            ("Render", "Scene2D"),
            ("Render", "Id_Screen"),
            ("Render", "Prepare"),
        ];
        let frame = || {
            let main = vec![
                Enter(0, 0),
                Says("DrawCount 100 TriCount 2000"),
                Enter(10, 1),
                Says("DrawCount 40 TriCount 900 InstanceCount 7"),
                Leave(50, 1),
                Leave(100, 0),
                Enter(100, 2),
                Says("DrawCount 30 TriCount 60"),
                Enter(110, 3),
                Says("DrawCount 25 TriCount 50"),
                Leave(120, 3),
                Leave(150, 2),
                Enter(150, 4),
                Leave(200, 4),
            ];
            (200, vec![main])
        };
        let frames = [frame(), frame()];
        let mut study = Study::new();
        study.segment(sample(&timers, &["RBX Main"], &frames), &question(None));
        let study = study.summed();
        assert_eq!(
            study.passes(5),
            [
                "Scene: 100 draw calls, 2000 triangles, 0 instances, CPU 1 ms",
                "Id_Opaque: 40 draw calls, 900 triangles, 7 instances, CPU 0.4 ms",
                "not the game's: 30 draw calls of Studio's and Roblox's own panels",
            ]
        );
        let line = study.line(&Vec::from_iter(&study.rows), 16.7);
        assert!(line.contains(", 70 draw calls, "), "{line}");
        let without = frames_of(&[], &[(None, 500, 0); 2], &question(None)).summed();
        assert_eq!(without.passes(5), [""; 0]);
    }

    #[test]
    fn scopes_say_what_they_are_labelled_with_and_count_once_inside_themselves() {
        use Did::{Enter, Leave, Says};
        let timers = [
            ("Script", "Script_Pets"),
            ("LuaBridge", "$index"),
            ("Physics", "worldStep"),
            ("User", "step"),
        ];
        let frame = || {
            let main = vec![
                Enter(0, 0),
                Enter(0, 1),
                Says("Parent"),
                Says("Part"),
                Leave(100, 1),
                Leave(200, 0),
                Enter(200, 2),
                Says("Contacts 12"),
                Leave(500, 2),
                Enter(500, 3),
                Enter(600, 3),
                Leave(700, 3),
                Leave(800, 3),
            ];
            (1000, vec![main])
        };
        let told = |scope| {
            let question = question(scope);
            let mut study = Study::new();
            let frames = [frame(), frame()];
            study.segment(sample(&timers, &["RBX Main"], &frames), &question);
            study.summed().answer(&question, None).unwrap()
        };
        let all = told(None);
        for (told, label) in [
            ("scopes", " [Contacts 12]"),
            ("scripts", "[Part.Parent x1]"),
        ] {
            let told = all[told].to_string();
            assert!(told.contains(label), "{told}");
        }
        assert!(all["everyFrame"][0].get("scopes").is_none(), "{all}");
        let step = told(Some("'step'"));
        let step = &step["everyFrame"][0]["scopes"]["'step'"];
        assert_eq!(*step, json!({"ms": 3.0, "times": 1}));
    }

    #[test]
    fn a_long_frame_names_each_script_and_one_step_of_the_engine_once() {
        use Did::{Enter, Leave};
        let timers = [
            ("Script", "Script_Pets"),
            ("Script", "Script_Toys"),
            ("User", "walk"),
            ("Physics", "worldStep"),
        ];
        // The step goes from a worker to the main thread in the long frame.
        let frame = |(pets, toys, step, moves): (u64, u64, u64, bool)| {
            let mut main = vec![
                Enter(0, 0),
                Enter(0, 2),
                Leave(pets, 2),
                Leave(pets, 0),
                Enter(pets, 1),
                Enter(pets, 2),
                Leave(pets + toys, 2),
                Leave(pets + toys, 1),
            ];
            let did = pets + toys;
            let own = [Enter(did, 3), Leave(did + step, 3)];
            let worker = match moves {
                true => {
                    main.extend(own);
                    Vec::new()
                }
                false => Vec::from(own),
            };
            (did + step, vec![main, worker])
        };
        let usual = (100, 100, 300, false);
        let frames = [usual, usual, usual, usual, (500, 400, 1000, true)].map(frame);
        let mut study = Study::new();
        let threads = ["RBX Main", "RBX Worker 1"];
        study.segment(sample(&timers, &threads, &frames), &question(None));
        let answer = study.summed().answer(&question(None), None).unwrap();
        assert_eq!(
            answer["slowestFrames"][0]["longer"],
            json!([
                "+5.25 main > Physics/worldStep (usually 4.75)",
                "+3 main > Pets > 'walk' (usually 2)",
                "+2.25 main > Toys > 'walk' (usually 1.75)",
            ])
        );
    }

    #[test]
    fn how_often_something_ran_is_told_to_a_tenth_or_as_far_as_it_needs() {
        assert_eq!([2.349, 0.0123, 0.1].map(often), [2.3, 0.012, 0.1]);
    }

    #[test]
    fn a_table_has_a_line_for_a_frame_a_time_or_a_label() {
        use super::super::Each;
        let marks = ["MARK_calm", "MARK_wave"];
        let calm = (Some(0), 500, 0);
        let frames = [calm, calm, (Some(1), 500, 1000), calm, (None, 300, 0)];
        let table = |each: &str, scope| {
            let each = Each::read(each).unwrap();
            let question = Question {
                each: Some(&each),
                ..question(scope)
            };
            let study = frames_of(&marks, &frames, &question).summed();
            let answer = study.answer(&question, None).unwrap();
            (answer["each"].clone(), answer["everyFrame"].clone())
        };
        let (lines, every) = table("frame", Some("scene|script_boom|boom"));
        assert_eq!(
            lines,
            json!([
                "frame: second ms gpuMs | Render/Scene | Boom",
                "2: 0.01 10 - | 5 [Batches 640, Triangles 1200000] | -",
                "3: 0.02 20 - | 5 [Batches 640, Triangles 1200000] | 10",
                "4: 0.04 10 - | 5 [Batches 640, Triangles 1200000] | -",
                "5: 0.05 10 - | 3 [Batches 640, Triangles 1200000] | -",
            ])
        );
        assert_eq!(every[1]["scopes"]["Boom"], json!({"ms": 10.0, "times": 1}));
        assert_eq!(
            every[1]["scopes"]["Render/Scene"]["says"],
            json!({"Batches": 640.0, "Triangles": 1_200_000.0})
        );
        assert_eq!(
            table("MARK_*", None).0,
            json!([
                "label: frames ms longest gpuMs | split",
                "MARK_calm: 2 10 10 - | render 5, waiting 4.99",
                "MARK_wave: 1 20 20 - | scripts 10, render 5, waiting 4.99",
                "without any: 1 10 10 - | waiting 7, render 3",
            ])
        );
        assert_eq!(
            table("0.02", Some("boom")).0,
            json!([
                "second: frames ms longest gpuMs | Boom",
                "0: 1 10 10 - | -",
                "0.02: 1 20 20 - | 10",
                "0.04: 2 10 10 - | -",
            ])
        );
        for (word, number) in [("second", "1"), ("0.02s", "0.02")] {
            assert_eq!(table(word, None), table(number, None));
        }

        let each = Each::read("frame").unwrap();
        let question = Question {
            each: Some(&each),
            ..question(None)
        };
        let study = frames_of(&marks, &[calm; MOST_LINES + 3], &question).summed();
        let answer = study.answer(&question, None).unwrap();
        let lines = answer["each"].as_array().unwrap();
        assert_eq!(lines.len(), MOST_LINES + 2);
        let last = lines[MOST_LINES + 1].as_str().unwrap();
        assert!(last.starts_with("... 2 more lines: --during "), "{last}");
    }

    #[test]
    fn the_worst_frames_of_the_game_are_not_those_of_studio_or_renium() {
        use super::super::Worst;
        use Did::{Enter, Leave};
        let timers = [
            ("Qt", "$Event"),
            ("Script", "Script_Renium"),
            ("LuaBridge", "$index"),
            ("Script", "Script_Pets"),
            ("User", "walk"),
        ];
        // Each frame has 1 ms of the script and one thing that takes longer.
        let frame = |(long, took): (usize, u64)| {
            let mut main = vec![Enter(0, 3), Leave(100, 3), Enter(100, long)];
            if long == 1 {
                main.extend([Enter(100, 2), Leave(100 + took, 2)]);
            } else if long == 3 {
                main.extend([Enter(100, 4), Leave(100 + took, 4)]);
            }
            main.push(Leave(100 + took, long));
            (2000, vec![main])
        };
        let frames = [(3, 10), (3, 10), (0, 1500), (1, 1200), (3, 600), (3, 400)].map(frame);
        let segment = || sample(&timers, &["RBX Main"], &frames);
        let worst = |by: &str| {
            let read = Worst::read(by).unwrap();
            let question = Question {
                worst: Some((&read, by)),
                top: 2,
                ..question(None)
            };
            let mut study = Study::new();
            study.segment(segment(), &question);
            let study = study.summed();
            study.worst([Ok(segment())].into_iter(), &question, by, None)
        };
        let lines = |by: &str| {
            let worst = worst(by).unwrap();
            let lines = worst["frames"].as_array().unwrap().iter();
            Vec::from_iter(lines.map(|line| line.as_str().unwrap().to_owned()))
        };
        let studio = lines("frame");
        assert!(
            studio[0].starts_with("frame 2 at 0.02 s: 20 ms frame"),
            "{studio:?}"
        );
        for by in ["game", "scripts", "pets"] {
            let lines = lines(by);
            let named = lines.iter().filter(|line| line.starts_with("frame "));
            let named = Vec::from_iter(named.map(|line| line.split(" ms ").next().unwrap()));
            assert_eq!(
                named,
                ["frame 5 at 0.08 s: 7", "frame 6 at 0.1 s: 5"],
                "{by}"
            );
            assert!(
                lines.iter().any(|line| line.contains("6 'walk'")),
                "{lines:?}"
            );
        }
        let pets = worst("pets").unwrap();
        assert_eq!(
            [&pets["msInAFrame"]["p50"], &pets["msInAFrame"]["max"]],
            [&json!(1.1), &json!(7.0)],
            "{pets}"
        );
        // What took longer than in the other frames, then all that it did.
        let first = lines("pets");
        let first = first.iter().take_while(|line| !line.starts_with("frame 6"));
        assert_eq!(
            Vec::from_iter(first),
            [
                "frame 5 at 0.08 s: 7 ms pets, 20 ms in all (waiting 13, scripts 7)",
                "  +3.98 main > Pets > 'walk' (usually 2.02)",
                "  +1.42 waiting for the display, the GPU or other programs on this computer",
                "  7 main > Pets",
                "  its scripts",
                "    7 Pets x2",
                "      6 'walk'",
            ]
        );
        assert!(lines("studio")[0].starts_with("frame 3 at 0.04 s: 15 ms studio"));
        assert!(lines("renium")[0].starts_with("frame 4 at 0.06 s: 12 ms renium"));
        assert!(worst("doors").unwrap_err().to_string().contains("doors"));
    }

    #[test]
    fn the_worst_frames_of_a_server_hold_nothing_that_its_window_draws() {
        use super::super::Worst;
        let inside = |whose| {
            let read = Worst::read("scripts").unwrap();
            let question = Question {
                worst: Some((&read, "scripts")),
                whose,
                ..question(None)
            };
            let mut study = Study::new();
            study.whose = whose;
            study.segment(recorded(2), &question);
            let study = study.summed();
            let worst = study.worst([Ok(recorded(2))].into_iter(), &question, "scripts", None);
            worst.unwrap()["frames"].to_string()
        };
        let [window, server] = [Whose::default(), Whose::Server].map(inside);
        assert!(
            window.contains("Pets") && window.contains("Prepare"),
            "{window}"
        );
        assert!(
            server.contains("Pets") && !server.contains("Prepare"),
            "{server}"
        );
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
                "all: 100 FPS, CPU 5.01 ms",
                "half: 100 FPS (same ±0), CPU 3.01 ms (-2 ±0)",
                "same: 100 FPS (same ±0), CPU 5.01 ms (same ±0)"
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
    fn scopes_of_one_thread_and_counters_of_one_kind_can_be_asked_for() {
        let told = |mut question: Question, thread| {
            question.thread = thread;
            let mut study = Study::new();
            study.segment(recorded(question.first), &question);
            study.summed().answer(&question, None).unwrap()["scopes"].to_string()
        };
        assert!(told(question(Some("worldStep")), Some("workers")).contains("worldStep"));
        let of_main = told(question(None), Some("main"));
        assert!(of_main.contains("Pets"), "{of_main}");
        let of_workers = told(question(None), Some("workers"));
        assert!(!of_workers.contains("Pets"), "{of_workers}");

        let mut segment = recorded(2);
        segment.counters = ["memorygpu/mesh", "memory/total"]
            .map(|path| Counter {
                path: path.into(),
                samples: vec![(3, 5.0)],
            })
            .into();
        let mut study = Study::new();
        study.segment(segment, &question(None));
        let asked = Question {
            counter: Some("memorygpu/"),
            ..question(None)
        };
        let told = study.summed().answer(&asked, None).unwrap().to_string();
        assert!(
            told.contains("memorygpu/mesh") && !told.contains("memory/total"),
            "{told}"
        );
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
