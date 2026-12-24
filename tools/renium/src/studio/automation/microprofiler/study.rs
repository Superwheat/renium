//! What a capture says about its frames: where the time of each went, what the
//! slow ones did more, and the scopes, scripts, draw calls and traffic behind it.
use super::gprx::{Capture, Counter, Segment, Span, ThreadFrame, Timer, Walk};
use super::{Question, Whose};
use ahash::HashMap;
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};

const SLOW_FRAMES: usize = 3;
const SCRIPT: &str = "Script_";
/// The node that holds every script once, beside the threads they ran on.
const SCRIPTS: u32 = 1;
/// The scopes that mark a switch to one of two variants.
pub(in crate::studio::automation) const VARIANTS: [&str; 2] = ["renium a", "renium b"];
/// Begins the label of a frame that shows a scene without one thing.
const VIEW: &str = "'renium:";
/// What a live server has for one of its heartbeats, 60 a second.
const LIVE_HEARTBEAT_MS: f64 = 1000.0 / 60.0;
const GPU_TIME: &str = "frame_stats/basic/gpu_device_time_microsec";
const MAX_LABELS: usize = 64;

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
}

#[derive(Clone)]
pub(super) struct Row {
    id: u32,
    pub ms: f64,
    split: [f64; PARTS.len()],
    pub gpu: f64,
}

impl Row {
    #[cfg(test)]
    pub fn of(cpu: f64, gpu: f64) -> Self {
        let mut split = [0.0; PARTS.len()];
        split[Part::Waiting as usize] = 16.0 - cpu;
        Self {
            id: 0,
            ms: 16.0,
            split,
            gpu,
        }
    }

    pub fn cpu(&self) -> f64 {
        self.ms - self.split[Part::Waiting as usize]
    }
}

#[derive(Default)]
struct Study {
    nodes: Vec<Node>,
    names: Vec<String>,
    name_ids: HashMap<String, u32>,
    children: HashMap<(u32, u32), u32>,
    rows: Vec<Row>,
    walk: Walk,
    whose: Whose,
    /// How many frames were not recorded whole, all their time and the longest.
    lost: (u32, f64, f64),
    /// Where the frames of each variant begin, and whether it is B.
    turns: Vec<(bool, usize)>,
    /// The view of a scene that a frame shows.
    views: Vec<(usize, usize)>,
    slow: Vec<(usize, f64, HashMap<u32, f64>)>,
    traffic: HashMap<(bool, u8), (u64, u64)>,
    counters: HashMap<String, Vec<f64>>,
    first: Option<u32>,
    last: u32,
}

pub(super) fn rounded(value: f64) -> f64 {
    let scale = if value.abs() < 10.0 { 1000.0 } else { 100.0 };
    (value * scale).round() / scale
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
    script: bool,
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
        let mut earlier = question.earlier;
        for index in 0..capture.segments.len() {
            let mut segment = capture.segment(index)?;
            segment.leave_out(&mut earlier);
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
                    script,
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
            .map(|(frame, time)| (*frame, time / 1000.0))
            .collect();
        for frame in &segment.frames {
            self.first.get_or_insert(frame.id);
            self.last = frame.id;
            let threads = self.walk.frame(&segment, frame);
            let ms = frame.end.saturating_sub(frame.begin) as f64 * segment.cpu_ms;
            if !self.walk.whole {
                let (frames, all, longest) = self.lost;
                self.lost = (frames + 1, all + ms, longest.max(ms));
            }
            let known = self.walk.follows && self.walk.whole;
            if question.frame.map_or(!known, |id| id != frame.id) {
                continue;
            }
            if ms > 0.0 {
                let gpu = gpu.get(&frame.id).copied().unwrap_or(0.0);
                self.frame(&segment, &scopes, (frame.id, ms, gpu), &threads, question);
            }
        }
        for Counter { path, samples } in counters {
            let known = self.counters.entry(path).or_default();
            known.extend(samples.into_iter().map(|(_, value)| value));
        }
    }

    fn frame(
        &mut self,
        segment: &Segment,
        scopes: &HashMap<u32, Scope>,
        (id, ms, whole_gpu): (u32, f64, f64),
        threads: &[ThreadFrame],
        question: &Question,
    ) {
        let mut touched = Vec::new();
        let mut changes: Vec<(i64, usize, Part)> = Vec::new();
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
            let place = shown;
            let shown = self.name(shown);
            let root = self.node(0, shown, Part::Other);
            // A server's heartbeat does not wait for the threads beside its jobs,
            // such as those of files and connections.
            let timed =
                !thread.gpu && (self.whose != Whose::Server || matches!(place, "main" | "workers"));
            let scale = match thread.gpu {
                true => segment.gpu_ms,
                false => segment.cpu_ms,
            };
            let mut places = Vec::with_capacity(thread.spans.len());
            let mut open: Vec<usize> = Vec::new();
            // When each job ended, and what it did outside of the scopes in it.
            let mut jobs: Vec<(u32, i64, f64)> = Vec::new();
            for (index, span) in thread.spans.iter().enumerate() {
                let (outer, outer_part) = match span.parent {
                    Some(parent) => places[parent as usize],
                    None => (root, Part::Other),
                };
                let Some(scope) = scopes.get(&span.timer) else {
                    places.push((outer, outer_part));
                    continue;
                };
                let part = Part::of(&scope.timer, outer_part);
                if timed {
                    while open.last().map(|top| *top as u32) != span.parent
                        && let Some(top) = open.pop()
                    {
                        let below = open.last().map_or(Part::Idle, |index| places[*index].1);
                        changes.push((thread.spans[top].end, slot, below));
                    }
                    changes.push((span.begin, slot, part));
                    open.push(index);
                }
                let again = scope.script && self.nodes[outer as usize].name == scope.name;
                let length = (span.end - span.begin).max(0) as f64 * scale;
                if scope.carrier || again {
                    if scope.timer.group == "Jobs" && scope.timer.name.contains('(') {
                        jobs.push((scope.name, span.end, length));
                    }
                    let outer = match part {
                        Part::Background if outer_part != part => {
                            let name = self.name("background");
                            self.node(0, name, part)
                        }
                        _ => outer,
                    };
                    places.push((outer, part));
                    continue;
                }
                if outer == root
                    && let Some((_, end, own)) = jobs.last_mut()
                    && span.begin < *end
                {
                    *own -= length;
                }
                if thread.gpu && span.parent.is_none() {
                    gpu += length;
                }
                let mut place = outer;
                // A script has one entry for all the places it runs from.
                for outer in [Some(outer), scope.script.then_some(SCRIPTS)] {
                    let Some(outer) = outer else { continue };
                    place = self.node(outer, scope.name, part);
                    if !counted {
                        continue;
                    }
                    let node = &mut self.nodes[place as usize];
                    if node.now == 0.0 {
                        touched.push(place);
                    }
                    node.now += length;
                    node.times += 1;
                    node.label(segment, span, part);
                }
                places.push((place, part));
            }
            while let Some(top) = open.pop() {
                let below = open.last().map_or(Part::Idle, |index| places[*index].1);
                changes.push((thread.spans[top].end, slot, below));
            }
            for (name, _, own) in jobs.into_iter().filter(|job| counted && job.2 > 0.0) {
                let place = self.node(root, name, Part::Other);
                let node = &mut self.nodes[place as usize];
                if node.now == 0.0 {
                    touched.push(place);
                }
                node.now += own;
                node.times += 1;
            }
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
                            && let (node, Part::Scripts) = places[span as usize]
                        {
                            self.nodes[node as usize].allocated += event.extra >> 32;
                        }
                    }
                    _ => {}
                }
            }
        }
        if self.whose == Whose::Server {
            for (.., part) in &mut changes {
                if part.draws() {
                    *part = Part::Waiting;
                }
            }
        }
        changes.sort_by_key(|(at, ..)| *at);
        let length = (ms / segment.cpu_ms) as i64;
        let split = split(&changes, threads.len() + 1, length).map(|ticks| ticks * segment.cpu_ms);
        if gpu == 0.0 {
            gpu = whole_gpu;
        }
        self.end_frame(Row { id, ms, split, gpu }, touched);
    }

    /// Adds a frame that took `touched` scopes to what is known of them.
    fn end_frame(&mut self, row: Row, touched: Vec<u32>) {
        for node in &touched {
            let node = &mut self.nodes[*node as usize];
            if self.names[node.name as usize].starts_with("'renium ") {
                let b = self.names[node.name as usize].trim_matches('\'') == VARIANTS[1];
                self.turns.push((b, self.rows.len()));
            }
            if let Some(view) = self.names[node.name as usize].strip_prefix(VIEW)
                && let Ok(view) = view.trim_end_matches('\'').parse()
            {
                self.views.push((view, self.rows.len()));
            }
            node.ms += node.now;
            if node.now > node.worst {
                (node.worst, node.worst_frame) = (node.now, row.id);
            }
        }
        let length = match self.whose {
            Whose::Server => row.cpu(),
            _ => row.ms,
        };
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
}

impl Node {
    fn label(&mut self, segment: &Segment, span: &Span, part: Part) {
        let mut texts = span.labels.iter().filter_map(|label| segment.label(*label));
        if part == Part::Scripts {
            // An engine call from a script names the member and the class.
            match (texts.next(), texts.next()) {
                (Some(member), Some(class)) => self.count(format!("{class}.{member}"), 0.0),
                (Some(label), None) => self.count(label.to_owned(), 0.0),
                _ => {}
            }
            return;
        }
        for text in texts {
            for (key, value) in numbers(text) {
                self.count(key, value);
            }
        }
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

/// Gives every moment of a frame to what it was for: what the main thread does,
/// while that waits what the other threads do, and else the wait itself.
fn split(changes: &[(i64, usize, Part)], threads: usize, length: i64) -> [f64; PARTS.len()] {
    let mut now = vec![Part::Idle; threads];
    let mut working = [0u32; PARTS.len()];
    let mut split = [0.0; PARTS.len()];
    let mut last = 0;
    for (at, slot, part) in changes.iter().copied().chain([(length, 1, Part::Idle)]) {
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

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len().max(1) as f64;
    values.sum::<f64>() / count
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

    /// The scopes that made a frame longer than the others, each followed down
    /// to where the time went.
    fn excess(&self, tree: &[Vec<u32>], taken: &HashMap<u32, f64>, waited: f64) -> Vec<String> {
        let frames = self.frames();
        let more = |node: u32| taken.get(&node).copied().unwrap_or(0.0) - self.ms(node) / frames;
        let mut found: Vec<(f64, String)> = Vec::new();
        if waited >= 0.3 {
            let text = "waiting for the display, the GPU or other programs on this computer";
            found.push((waited, format!("+{} {text}", rounded(waited))));
        }
        for root in &tree[0] {
            for child in &tree[*root as usize] {
                let mut node = *child;
                while let Some(next) = tree[node as usize]
                    .iter()
                    .copied()
                    .max_by(|a, b| more(*a).total_cmp(&more(*b)))
                    .filter(|next| more(*next) >= more(node) * 0.6)
                {
                    node = next;
                }
                if more(node) >= 0.3 {
                    let usual = rounded(self.ms(node) / frames);
                    let text = format!(
                        "+{} {} (usually {usual})",
                        rounded(more(node)),
                        self.path(node)
                    );
                    found.push((more(node), text));
                }
            }
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.into_iter().take(3).map(|(_, text)| text).collect()
    }

    /// The largest counters under a path, in megabytes.
    fn largest(&self, path: &str, top: usize) -> Value {
        let mut sizes: Vec<_> = self
            .counters
            .iter()
            .filter_map(|(name, values)| {
                Some((name.strip_prefix(path)?, *values.last()? / 1048576.0))
            })
            .filter(|(_, mb)| *mb >= 1.0)
            .collect();
        sizes.sort_by(|a, b| b.1.total_cmp(&a.1));
        sizes
            .into_iter()
            .take(top)
            .map(|(name, mb)| json!(format!("{name} {}", rounded(mb))))
            .collect()
    }

    /// What drawing one view took, by pass, the most draw calls first.
    fn passes(&self, top: usize) -> Vec<String> {
        let mut passes: HashMap<&str, [f64; 4]> = HashMap::default();
        for (index, node) in self.nodes.iter().enumerate() {
            if node.part == Part::Render
                && node.number("DrawCount") > 0.0
                && !self.title(index as u32).ends_with("/Scene2D")
            {
                let sums = passes.entry(self.title(index as u32)).or_default();
                for (sum, key) in sums
                    .iter_mut()
                    .zip(["DrawCount", "TriCount", "InstanceCount"])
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

    fn limit(&self, ms: f64, split: &[f64; PARTS.len()], gpu: f64) -> String {
        let waiting = split[Part::Waiting as usize];
        let cpu = ms - waiting;
        if waiting > ms * 0.1 && gpu > ms * 0.85 {
            return format!(
                "The GPU: it works {} of the {} ms of a frame, the CPU {}",
                rounded(gpu),
                rounded(ms),
                rounded(cpu)
            );
        }
        if waiting <= ms * 0.1 {
            let (name, most) = longest(split);
            return format!(
                "The CPU: it works {} of the {} ms of a frame, {} of them for {name}",
                rounded(cpu),
                rounded(ms),
                rounded(most)
            );
        }
        let gpu = match gpu > 0.0 {
            true => format!(", the GPU's {} ms {:.0}", rounded(gpu), 1000.0 / gpu),
            false => String::new(),
        };
        format!(
            "A frame cap or the display: {} of the {} ms of a frame are waiting. The CPU's {} ms would allow {:.0} fps{gpu}",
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
            .filter(|(_, values)| values.iter().any(|value| *value != 0.0))
            .take(top)
            .map(|(path, values)| {
                let most = values.iter().copied().fold(f64::MIN, f64::max);
                json!({"path": path, "mean": rounded(mean(values.iter().copied())), "max": rounded(most), "last": values.last()})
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
        for node in &tree[SCRIPTS as usize] {
            let title = self.title(*node);
            let known: Vec<_> = profile
                .into_iter()
                .flatten()
                .filter(|script| {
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
            let functions: Vec<_> = known
                .iter()
                .filter_map(|script| script["functions"].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !functions.is_empty() {
                lines.push(format!("  functions: {}", functions.join(", ")));
            }
            lines.extend(inside);
        }
        let rest: f64 = others.iter().map(|(ms, _)| ms).sum();
        if rest >= 0.005 && self.whose != Whose::SharedServer {
            let names: Vec<_> = others
                .iter()
                .take(4)
                .map(|(ms, name)| format!("{name} {}", rounded(*ms)))
                .collect();
            lines.push(format!(
                "{} scripts this side's script profile does not name (the other side's, Roblox's, plugins'): {}",
                rounded(rest),
                names.join(", ")
            ));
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
        if let (frames @ 1.., all, longest) = self.lost {
            answer["leftOut"] = json!({
                "frames": frames,
                "seconds": rounded(all / 1000.0),
                "longestMs": rounded(longest),
                "why": "they did more than the recorder keeps of one frame, so no other number here counts them",
            });
        }
        if self.whose == Whose::SharedServer {
            answer["limit"] = json!(
                "Unknown: server, client and Edit share one process in this Play, and their frames cannot be told apart. Only what is the server's own is here. `rbx play -r -p 1 --mode play` gives the server a process of its own, where this measures all its work in each heartbeat"
            );
            answer["scripts"] = json!(self.scripts(&tree, profile, question.top));
            return Ok(answer);
        }
        let gpu = match self.whose {
            Whose::Server => 0.0,
            _ => mean(self.rows.iter().map(|row| row.gpu)),
        };
        let spread = |value: fn(&Row) -> f64| {
            let mut sorted: Vec<f64> = self.rows.iter().map(value).collect();
            sorted.sort_by(f64::total_cmp);
            let at =
                |share: f64| rounded(sorted[(sorted.len() as f64 * share).ceil() as usize - 1]);
            let mean = rounded(mean(sorted.iter().copied()));
            json!({"mean": mean, "p50": at(0.5), "p95": at(0.95), "max": at(1.0)})
        };
        answer["frameMs"] = spread(|row| row.ms);
        answer["splitMs"] = shown_split(&split);
        answer["limit"] = json!(self.limit(ms, &split, gpu));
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
        if gpu > 0.0 {
            answer["gpuMs"] = json!(rounded(gpu));
        }
        if question.every {
            answer["everyFrame"] = self
                .rows
                .iter()
                .map(|row| json!({"frame": row.id, "ms": rounded(row.ms), "gpuMs": rounded(row.gpu), "splitMs": shown_split(&row.split)}))
                .collect();
        }
        if let Some(mask) = question.scope {
            answer["scopes"] = self.scopes(&tree, mask, question.top)?;
            return Ok(answer);
        }
        let roots = &tree[0];
        answer["scopes"] = json!(self.lines(&tree, roots, question.top * 2));
        answer["scripts"] = json!(self.scripts(&tree, profile, question.top));
        answer["network"] = self.traffic(ms * self.frames() / 1000.0);
        answer["memoryMb"] = json!({"cpu": self.largest("memory/", question.top / 2 + 1)});
        if self.whose != Whose::Server {
            answer["render"] = json!(self.passes(question.top));
            answer["memoryMb"]["gpu"] = self.largest("memorygpu/", question.top / 2 + 1);
        }
        answer["slowestFrames"] = self
            .slow
            .iter()
            .map(|(row, ms, taken)| {
                let row = &self.rows[*row];
                let mut parts: Vec<_> = PARTS.iter().zip(row.split).collect();
                parts.sort_by(|a, b| b.1.total_cmp(&a.1));
                let parts: Vec<_> = parts
                    .iter()
                    .filter(|(_, ms)| *ms >= 0.1)
                    .map(|((_, name), ms)| format!("{name} {}", rounded(*ms)))
                    .collect();
                let waiting = Part::Waiting as usize;
                let longer = self.excess(&tree, taken, row.split[waiting] - split[waiting]);
                json!({"frame": row.id, "ms": rounded(*ms), "gpuMs": (self.whose != Whose::Server).then(|| rounded(row.gpu)), "split": parts.join(", "), "longer": longer})
            })
            .collect();
        Ok(answer)
    }
}

fn frames_of(bytes: &[u8], earlier: u64) -> Result<Study> {
    let question = Question {
        top: 1,
        earlier,
        ..Question::default()
    };
    Study::of(bytes, &question)
}

/// The frames of a whole capture.
pub(super) fn rows(bytes: &[u8], earlier: u64) -> Result<Vec<Row>> {
    Ok(frames_of(bytes, earlier)?.rows)
}

/// The frames of a capture in which two variants took turns, a pair of turns
/// each. The first quarter of a turn is what the switch itself did.
pub(super) fn turns(bytes: &[u8], earlier: u64) -> Result<Vec<(Vec<Row>, Vec<Row>)>> {
    let Study { rows, turns, .. } = frames_of(bytes, earlier)?;
    let ends = turns.iter().skip(1).map(|(_, start)| *start);
    let turns: Vec<_> = turns
        .iter()
        .zip(ends)
        .map(|((b, start), end)| (*b, rows[start + (end - start).div_ceil(4)..end].to_vec()))
        .collect();
    Ok(turns
        .chunks_exact(2)
        .filter(|pair| pair[0].0 != pair[1].0 && pair.iter().all(|(_, rows)| !rows.is_empty()))
        .map(|pair| match pair[0].0 {
            false => (pair[0].1.clone(), pair[1].1.clone()),
            true => (pair[1].1.clone(), pair[0].1.clone()),
        })
        .collect())
}

/// The frames of a turn of a scene by view, 0 with everything.
pub(super) type Turn = HashMap<usize, Vec<Row>>;

fn scene_turns(study: &Study) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for (view, row) in &study.views {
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

/// The turns of a recorded scene.
pub(super) fn views(bytes: &[u8], earlier: u64) -> Result<Vec<Turn>> {
    Ok(scene_turns(&frames_of(bytes, earlier)?))
}

pub(super) fn study(
    bytes: &[u8],
    question: &Question,
    profile: Option<&Vec<Value>>,
) -> Result<Value> {
    let study = Study::of(bytes, question)?;
    if let (Some(frame), Some(first)) = (question.frame, study.first) {
        ensure!(
            !study.rows.is_empty(),
            "Frame {frame} is not in this capture; it holds {first} to {}",
            study.last
        );
    }
    ensure!(
        !study.rows.is_empty(),
        "The capture holds no whole frame; measure longer with `rbx perf --seconds 5`"
    );
    study.summed().answer(question, profile)
}

#[cfg(test)]
mod tests {
    use super::super::gprx::{Did, sample};
    use super::*;

    fn question(scope: Option<&str>) -> Question<'_> {
        Question {
            top: 10,
            scope,
            earlier: 1,
            every: true,
            ..Question::default()
        }
    }

    /// Frames of 10 ms, the last of 20: the main thread renders and runs a
    /// script, then sleeps, and physics goes on beside it.
    fn studied(scope: Option<&str>, profile: Option<Vec<Value>>) -> Result<Value> {
        let question = question(scope);
        let mut study = Study::new();
        study.segment(recorded(&mut question.earlier.clone()), &question);
        study.summed().answer(&question, profile.as_ref())
    }

    fn recorded(earlier: &mut u64) -> Segment {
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
        segment.leave_out(earlier);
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
            study.segment(recorded(&mut 1), &question);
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
        let limit = shared["limit"].as_str().unwrap();
        assert!(limit.contains("`rbx play -r -p 1 --mode play`"), "{limit}");
        assert!(shared["scripts"][0].as_str().unwrap().contains("Pets"));
        for name in ["frameMs", "splitMs", "scopes", "slowestFrames", "memoryMb"] {
            assert!(shared[name].is_null(), "{name}");
        }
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
    fn frames_from_before_and_frames_not_recorded_whole_are_told_apart() {
        let question = question(None);
        let mut study = Study::new();
        let mut segment = recorded(&mut 0);
        // The profiler was off before the third frame, and lost one after it.
        for frame in &mut segment.frames[2..] {
            frame.absolute += 500;
        }
        segment.leave_out(&mut 0);
        assert_eq!(segment.frames.len(), 4);
        segment.frames[1].whole = false;
        study.segment(segment, &question);
        let study = study.summed().answer(&question, None).unwrap();
        // The one after a lost frame does not know what was open.
        assert_eq!(study["frames"], 1);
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
        assert_eq!(study["frames"], 2);
        assert_eq!(study["leftOut"]["frames"], 1);
        assert_eq!(study["splitMs"]["scripts"], 1.0);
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
        let (sure, words) = super::super::compare::cost(&beside);
        assert_eq!((sure, words.as_str()), (3.0, "GPU 0 ±0 ms, CPU 3 ±0 ms"));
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
        assert!(limit.starts_with("A frame cap or the display: 3.75 of the 12.5 ms"));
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

        let pets = &studied(Some("pet*"), None).unwrap()["scopes"][0];
        assert_eq!(pets["callers"], json!(["3.5 main > Render/Prepare > Pets"]));
        assert_eq!(pets["inside"][1], "  0.2 'popper' allocates 4 KB");
        let missing = studied(Some("popperr"), None).unwrap_err().to_string();
        assert!(missing.contains("near it: 'popper'"), "{missing}");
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
