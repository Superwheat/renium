//! Notices when the memory of this computer runs out, tells whoever works in a
//! Studio before one ends by it, and knows how much was free when one ended.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::app::output::log_global;
use crate::studio::bridge::BridgeServer;
use crate::studio::ending;
use crate::studio::headless::{self, Session};
use crate::system::held::{Holder, holders};
use crate::system::{LockRecover, Memory, memory};

/// Begins what Renium tells of the memory by itself.
pub(crate) const MARK: &str = "[memory] ";

const GB: u64 = 1 << 30;
/// Below this much free memory a Studio, or a test in it, can end at any
/// moment. A small computer runs with less.
const SHORT: u64 = 3 * GB / 2;
/// What a Play takes beyond that: its server and its game in one window, or
/// each window of a test with several players.
const A_PLAY: u64 = GB;
pub(crate) const A_STUDIO: u64 = 2 * GB;
/// What a program has to have grown by to be told.
const GREW: u64 = GB / 2;
/// Smaller programs are counted as nothing when growth is told.
const LISTED: u64 = GB / 20;
const TOLD: usize = 2;

const LOOK: Duration = Duration::from_secs(1);
const LIST: Duration = Duration::from_secs(60);
const LISTS: usize = 60;
/// While the memory runs out, programs are listed again after this long.
const LIST_SOON: Duration = Duration::from_secs(5);
/// How far back a look belongs to the end of a Studio.
const BEFORE_END: Duration = Duration::from_secs(5);
const START: Duration = Duration::from_secs(30);
const REMEMBERED: Duration = Duration::from_secs(3600);

/// What the programs held at one moment.
struct List {
    at: Instant,
    free: u64,
    programs: HashMap<String, u64>,
    studios: HashMap<u32, (String, u64)>,
}

struct Studio {
    /// When it was last seen running.
    seen: Instant,
    ended: bool,
    /// How much was free then, as the looks from before are not kept.
    told: Option<String>,
    /// Whether Renium closed it, so that nobody has to wonder.
    closed: bool,
    process: ending::Process,
    engine: Option<Session>,
    projects: HashSet<PathBuf>,
}

#[derive(Default)]
struct Watch {
    looks: VecDeque<(Instant, Memory)>,
    lists: VecDeque<List>,
    studios: HashMap<u32, Studio>,
    /// The free memory that each agent was last told of.
    told: HashMap<String, u64>,
    /// The requests being served, which hear of a shortage before they end.
    served: Vec<(super::NoticeSink, u32)>,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

/// `RENIUM_SHORT_MEMORY_MB` sets another limit for tests.
fn short(total: u64) -> u64 {
    static NAMED: LazyLock<Option<u64>> = LazyLock::new(|| {
        let named = std::env::var("RENIUM_SHORT_MEMORY_MB").ok()?;
        named.parse::<u64>().ok().map(|megabytes| megabytes << 20)
    });
    NAMED.unwrap_or_else(|| SHORT.min(total / 8))
}

/// How much of the memory stays free, so that no Studio ends.
pub(crate) fn kept_free(total: u64) -> u64 {
    short(total)
}

/// What each of these Studios holds with the windows of its test.
pub(crate) fn held_by(studios: &[u32]) -> HashMap<u32, u64> {
    if studios.is_empty() {
        return HashMap::new();
    }
    let held = holders(false).into_iter();
    let held = held.map(|holder| (holder.pid, holder.bytes));
    let held = held.collect::<HashMap<_, _>>();
    let of = |pid: &u32| own(*pid).iter().filter_map(|pid| held.get(pid)).sum();
    studios.iter().map(|pid| (*pid, of(pid))).collect()
}

fn is_short(memory: &Memory) -> bool {
    memory.free < short(memory.total)
}

/// Looks at the memory for as long as the daemon runs.
pub(crate) fn watch(bridge: Arc<BridgeServer>) {
    *WATCH.lock_recover() = Some(Watch::default());
    std::thread::spawn(move || {
        while bridge.alive.load(std::sync::atomic::Ordering::Relaxed) {
            look(&bridge);
            crate::studio::line::look_after(|window| {
                let edit = crate::studio::bridge::BridgeTarget::Edit;
                bridge.studio_pid_for_runtime(edit, window).ok()
            });
            std::thread::sleep(LOOK);
        }
    });
}

fn look(bridge: &BridgeServer) {
    let (now, memory) = (Instant::now(), memory());
    let (lists, gone) = {
        let mut watch = WATCH.lock_recover();
        let Some(watch) = watch.as_mut() else { return };
        // Asked for under the lock, it has every Studio that `connects` noted.
        let running = bridge.studio_pids().into_iter().filter(|(_, runs)| *runs);
        let running = HashSet::from_iter(running.map(|(pid, _)| pid));
        let gone = watch.look(now, memory, &running).into_iter();
        let gone = gone.filter_map(|pid| Some((pid, watch.lost(pid)?)));
        let gone = Vec::from_iter(gone);
        (watch.wants_list(now, memory), gone)
    };
    for (pid, why) in gone {
        log_global(
            1,
            format_args!("[renium] Studio {pid} ended, not by Renium. {why}"),
        );
    }
    if lists {
        list(now, memory);
    }
    if is_short(&memory) {
        tell_served(memory);
    }
}

/// Lists the programs, which takes a few milliseconds.
fn list(now: Instant, memory: Memory) {
    let held = holders(memory.promised);
    if let Some(watch) = WATCH.lock_recover().as_mut() {
        watch.list(now, memory.free, held);
    }
}

/// Tells those whose command runs on, once.
fn tell_served(memory: Memory) {
    let due = {
        let mut watch = WATCH.lock_recover();
        let Some(watch) = watch.as_mut() else { return };
        watch.served.retain(|(sink, _)| sink.is_open());
        let served = watch.served.clone().into_iter();
        served
            .filter(|(sink, _)| sink.caller.hears && watch.is_due(&sink.caller.agent, memory.free))
            .collect::<Vec<_>>()
    };
    if !due.is_empty() {
        list(Instant::now(), memory);
    }
    for (sink, pid) in due {
        let own = own(pid);
        let text = with(|watch| {
            watch.told.insert(sink.caller.agent.clone(), memory.free);
            watch.warning(&memory, &own)
        });
        if let Some(text) = text {
            log_global(3, format_args!("[renium] {}", &text[MARK.len()..]));
            sink.send(|id| crate::automation::Response::notice(id, &text));
        }
    }
}

fn with<T>(work: impl FnOnce(&mut Watch) -> T) -> Option<T> {
    WATCH.lock_recover().as_mut().map(work)
}

/// A Studio and the windows of the test that it runs.
fn own(pid: u32) -> Vec<u32> {
    crate::studio::automation::monitor::of_game(pid)
}

/// Notes that the request of this thread works for `project` in the Studio
/// `pid`, and has it hear of a shortage while it runs.
pub(crate) fn serves(pid: u32, project: &Path) {
    let sink = super::request_sink();
    with(|watch| {
        let studio = watch.studio(pid);
        studio.projects.insert(project.to_path_buf());
        watch.served.retain(|(sink, _)| sink.is_open());
        watch.served.extend(sink.map(|sink| (sink, pid)));
    });
}

/// Tells the caller of this thread's request, beside its answer, when the
/// memory runs out.
pub(crate) fn tell(pid: u32) {
    let Some(caller) = super::request_caller().filter(|caller| caller.hears) else {
        return;
    };
    let memory = memory();
    let due = |watch: &mut Watch| is_short(&memory) && watch.is_due(&caller.agent, memory.free);
    if with(due) != Some(true) {
        return;
    }
    list(Instant::now(), memory);
    let own = own(pid);
    let text = with(|watch| {
        watch.told.insert(caller.agent, memory.free);
        watch.warning(&memory, &own)
    });
    super::emit_last_notice(&text.unwrap_or_default());
}

/// Tells before a Play starts in `windows` of its own.
pub(crate) fn before_play(pid: Option<u32>, windows: Option<u64>) {
    before(
        pid,
        A_PLAY * windows.unwrap_or(1),
        "for this Play, so it or Studio",
    );
}

/// Tells before a Studio starts, which a command also does without the daemon.
pub(crate) fn before_studio() {
    before(None, A_STUDIO, "for a Studio, so it");
}

fn before(pid: Option<u32>, more: u64, what: &str) {
    let memory = memory();
    if memory.free >= short(memory.total) + more {
        return;
    }
    let own = pid.map(own).unwrap_or_default();
    let agent = super::request_caller().unwrap_or_default().agent;
    let (now, programs) = (Instant::now(), holders(memory.promised));
    let held = {
        let mut watch = WATCH.lock_recover();
        let mut unwatched = Watch::default();
        let watch = watch.as_mut().unwrap_or(&mut unwatched);
        watch.list(now, memory.free, programs);
        if is_short(&memory) {
            watch.told.insert(agent, memory.free);
        }
        watch.held(&own, true)
    };
    super::tell(&format!(
        "{MARK}Only {} are free {what} can end at any moment. {held}",
        free(&memory)
    ));
}

/// How much memory is free, and what the Studio `pid` holds of it.
pub(crate) fn summary(pid: u32) -> Option<String> {
    with(|_| ())?;
    list(Instant::now(), memory());
    known(&own(pid))
}

/// The same for these windows, by a list of the programs that is seconds old
/// and has them all.
pub(crate) fn known(own: &[u32]) -> Option<String> {
    let memory = memory();
    let is_old = with(|watch| {
        for pid in own {
            watch.studio(*pid);
        }
        watch.lists.back().is_none_or(|last| {
            let lacks = own.iter().any(|pid| !last.studios.contains_key(pid));
            last.at.elapsed() >= if lacks { LOOK } else { LIST_SOON }
        })
    })?;
    if is_old {
        list(Instant::now(), memory);
    }
    let held = with(|watch| watch.held(own, is_short(&memory)))?;
    let told = format!("{}. {held}", free(&memory).replace("of memory", "free"));
    (memory.total > 0 && !own.is_empty()).then(|| told.trim_end().to_owned())
}

/// Notes a Studio whose plugin has connected, so that its end is told however
/// soon it comes.
pub(crate) fn connects(pid: u32) {
    with(|watch| {
        watch.studio(pid);
    });
}

/// Notes that Renium itself ends this Studio.
pub(crate) fn closes(pid: u32) {
    with(|watch| {
        watch.studio(pid).closed = true;
    });
}

/// Why a Studio ended that Renium did not close, and how much memory was free.
pub(crate) fn before_end(pid: u32) -> Option<String> {
    if crate::daemon::is_process_alive(pid) {
        return None;
    }
    #[cfg(target_os = "linux")]
    crate::studio::native::serializer::await_exit_code(pid);
    with(|watch| watch.lost(pid))?
}

/// How the last Studio of a project ended, unless Renium closed it.
pub(crate) fn lost(project: &Path) -> Option<String> {
    with(|watch| {
        let of_project = watch.studios.iter();
        let of_project = of_project.filter(|(_, studio)| studio.projects.contains(project));
        let (pid, last) = of_project.max_by_key(|(_, studio)| studio.seen)?;
        let ago = last.seen.elapsed();
        if last.closed || ago > REMEMBERED {
            return None;
        }
        let ago = told_time(ago);
        // Its process needs a moment more to end.
        if last.engine.as_ref().is_some_and(Session::closed_unused) {
            return Some(format!(
                "Nobody used it for a while, so its Studio closed {ago} ago."
            ));
        }
        if crate::daemon::is_process_alive(*pid) {
            return None;
        }
        let why = watch.lost(*pid)?;
        Some(format!("Its Studio ended {ago} ago, not by Renium. {why}"))
    })?
}

/// What the memory has to do with a start that has just failed.
pub(crate) fn at_start() -> String {
    let told = with(|watch| {
        let since = Instant::now().checked_sub(START)?;
        Some(shortage(&watch.lowest(since, Instant::now())?))
    });
    told.flatten().unwrap_or_default()
}

/// What a computer tells that ran out of memory.
pub(crate) fn shortage(lowest: &Memory) -> String {
    match is_short(lowest) {
        true => format!(" Only {} were free then.", free(lowest)),
        false => String::new(),
    }
}

impl Studio {
    fn new(pid: u32) -> Self {
        Self {
            process: ending::Process::of(pid),
            engine: headless::of(pid),
            seen: Instant::now(),
            ended: false,
            told: None,
            closed: false,
            projects: HashSet::new(),
        }
    }
}

impl Watch {
    fn studio(&mut self, pid: u32) -> &mut Studio {
        let studio = self.studios.entry(pid);
        studio.or_insert_with(|| Studio::new(pid))
    }

    /// Returns the Studios that have ended since the last look.
    fn look(&mut self, now: Instant, memory: Memory, running: &HashSet<u32>) -> Vec<u32> {
        for pid in running {
            self.studio(*pid);
        }
        let mut gone = Vec::new();
        for (pid, studio) in &mut self.studios {
            let ended = !running.contains(pid);
            if !ended {
                studio.seen = now;
            } else if !studio.ended {
                gone.push(*pid);
            }
            studio.ended = ended;
        }
        for pid in &gone {
            let told = self.at_end(*pid);
            self.studios
                .entry(*pid)
                .and_modify(|studio| studio.told = told);
        }
        self.studios
            .retain(|_, studio| now.duration_since(studio.seen) < REMEMBERED);
        self.looks.push_back((now, memory));
        let kept = (START.as_secs() / LOOK.as_secs()) as usize * 2;
        self.looks.drain(..self.looks.len().saturating_sub(kept));
        if memory.free > short(memory.total) * 2 {
            self.told.clear();
        }
        gone
    }

    /// Why this Studio ended, unless Renium closed it or nobody used it.
    fn lost(&self, pid: u32) -> Option<String> {
        let studio = self.studios.get(&pid).filter(|studio| !studio.closed)?;
        if studio.engine.as_ref().is_some_and(Session::closed_unused) {
            return None;
        }
        let told = [studio.process.why(), self.at_end(pid)];
        let told = Vec::from_iter(told.into_iter().flatten());
        (!told.is_empty()).then(|| told.join(" "))
    }

    /// Every minute while a Studio runs, and soon once the memory runs out.
    fn wants_list(&self, now: Instant, memory: Memory) -> bool {
        if self.studios.values().all(|studio| studio.ended) {
            return false;
        }
        self.lists.back().is_none_or(|last| {
            let passed = now.duration_since(last.at);
            let falls = memory.free < last.free.saturating_sub(GREW / 2);
            passed >= LIST || passed >= LIST_SOON && is_short(&memory) && falls
        })
    }

    fn list(&mut self, at: Instant, free: u64, held: Vec<Holder>) {
        let mut programs = HashMap::<String, u64>::new();
        let mut studios = HashMap::new();
        for holder in held {
            if self.studios.contains_key(&holder.pid) {
                studios.insert(holder.pid, (holder.name.clone(), holder.bytes));
            }
            *programs.entry(holder.name).or_default() += holder.bytes;
        }
        programs.retain(|_, bytes| *bytes >= LISTED);
        self.lists.push_back(List {
            at,
            free,
            programs,
            studios,
        });
        self.lists.drain(..self.lists.len().saturating_sub(LISTS));
    }

    fn is_due(&self, agent: &str, free: u64) -> bool {
        self.told.get(agent).is_none_or(|told| free < told / 2)
    }

    fn lowest(&self, from: Instant, to: Instant) -> Option<Memory> {
        let looks = self.looks.iter().filter(|(at, _)| (from..=to).contains(at));
        looks
            .min_by_key(|(_, memory)| memory.free)
            .map(|(_, memory)| *memory)
    }

    fn warning(&self, memory: &Memory, own: &[u32]) -> String {
        format!(
            "{MARK}Only {} are free, so Studio or a test in it can end at any moment. {}",
            free(memory),
            self.held(own, true)
        )
    }

    fn at_end(&self, pid: u32) -> Option<String> {
        let studio = self.studios.get(&pid)?;
        if studio.told.is_some() {
            return studio.told.clone();
        }
        let seen = studio.seen;
        let from = seen.checked_sub(BEFORE_END).unwrap_or(seen);
        let lowest = self.lowest(from, seen)?;
        Some(match is_short(&lowest) {
            true => format!(
                "Only {} were free just before. {}",
                free(&lowest),
                self.held_at(seen, &[pid], true, "held")
            ),
            false => format!(
                "{} were free just before, so it did not run out of memory.",
                free(&lowest)
            ),
        })
    }

    fn held(&self, own: &[u32], others: bool) -> String {
        self.held_at(Instant::now(), own, others, "holds")
    }

    /// What the windows `own` held at a moment, and the programs beside them
    /// that held most or grew most.
    fn held_at(&self, at: Instant, own: &[u32], others: bool, holds: &str) -> String {
        let Some(last) = self.lists.iter().rposition(|list| list.at <= at) else {
            return String::new();
        };
        let list = &self.lists[last];
        let sum = |list: &List| {
            let own = own.iter().filter_map(|pid| list.studios.get(pid));
            own.map(|(_, bytes)| bytes).sum::<u64>()
        };
        let edit = own.iter().min_by_key(|pid| {
            let first = self
                .lists
                .iter()
                .position(|list| list.studios.contains_key(pid));
            first.unwrap_or(usize::MAX)
        });
        let mut parts = Vec::new();
        let mut kept = false;
        if let (held @ 1.., Some(edit)) = (sum(list), edit) {
            let runs = |list: &List| list.studios.contains_key(edit).then(|| sum(list));
            parts.push(format!(
                "Studio {holds} {} GB{}",
                gb(held),
                told_growth(self.grown(last, &runs))
            ));
            let alone = |list: &List| list.studios.get(edit).map(|(_, bytes)| *bytes);
            let grew = self.grown(last, &alone);
            kept = others && holds == "holds" && grew.is_some_and(|(grew, _)| grew >= GB);
        }
        if others {
            parts.extend(self.beside(last, own));
        }
        let mut text = parts.join(", ");
        if !text.is_empty() {
            text.push('.');
        }
        if kept {
            text.push_str(" `rbx ro` opens Studio anew, without what earlier Plays left in it.");
        }
        text
    }

    /// What `of` tells of the programs by the list `last` has grown by, and
    /// since when, where that is much.
    fn grown(&self, last: usize, of: &dyn Fn(&List) -> Option<u64>) -> Option<(u64, Duration)> {
        let list = &self.lists[last];
        let told = self.lists.range(..=last).rev();
        let told = told.filter_map(|list| Some((of(list)?, list.at)));
        let (least, since) = told.min_by_key(|(bytes, _)| *bytes)?;
        let grew = of(list)?.saturating_sub(least);
        (grew >= GREW).then(|| (grew, list.at.duration_since(since)))
    }

    fn beside(&self, last: usize, own: &[u32]) -> Vec<String> {
        let list = &self.lists[last];
        let of = |list: &List, name: &str| {
            let all = list.programs.get(name).copied().unwrap_or(0);
            let own = own.iter().filter_map(|pid| list.studios.get(pid));
            let own = own.filter(|(studio, _)| studio == name);
            all.saturating_sub(own.map(|(_, bytes)| bytes).sum())
        };
        let names = list.programs.keys();
        let programs = names.map(|name| {
            let bytes = of(list, name);
            (name, bytes, self.grown(last, &|list| Some(of(list, name))))
        });
        let mut programs = Vec::from_iter(programs.filter(|(_, bytes, _)| *bytes >= LISTED));
        programs.sort_by_key(|(name, bytes, _)| (std::cmp::Reverse(*bytes), *name));
        let most = programs.iter().filter(|(.., grew)| grew.is_some());
        let most = most.max_by_key(|(.., grew)| grew.map(|(grew, _)| grew));
        let most = most.map(|(name, ..)| (*name).clone());
        let programs = programs.into_iter().enumerate();
        programs
            .filter(|(place, (name, ..))| *place < TOLD || Some(*name) == most.as_ref())
            .map(|(_, (name, bytes, grew))| format!("{name} {}{}", gb(bytes), told_growth(grew)))
            .collect()
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GB as f64)
}

fn told_growth(grew: Option<(u64, Duration)>) -> String {
    grew.map_or(String::new(), |(grew, ago)| {
        format!(" (+{} in {})", gb(grew), told_time(ago))
    })
}

fn free(memory: &Memory) -> String {
    let total = (memory.total as f64 / GB as f64).round();
    format!("{} of {total} GB of memory", gb(memory.free))
}

fn told_time(passed: Duration) -> String {
    match passed.as_secs() {
        seconds @ ..100 => format!("{seconds} s"),
        seconds => format!("{} min", (seconds + 30) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOTAL: u64 = 32 * GB;

    fn memory(tenths: u64) -> Memory {
        Memory {
            free: GB / 10 * tenths,
            total: TOTAL,
            promised: false,
        }
    }

    fn held(programs: &[(u32, &str, u64)]) -> Vec<Holder> {
        let holder = |(pid, name, tenths): &(u32, &str, u64)| Holder {
            pid: *pid,
            name: (*name).to_owned(),
            bytes: GB / 10 * tenths,
        };
        programs.iter().map(holder).collect()
    }

    /// A Studio whose memory a Play has grown, while another program took what
    /// was left.
    fn watched() -> (Watch, Instant) {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut watch = Watch::default();
        let studio = HashSet::from([7]);
        watch.look(start, memory(120), &studio);
        assert!(watch.wants_list(start, memory(120)));
        let first = [(7, "Studio", 20), (8, "Studio", 30), (9, "browser", 25)];
        watch.list(start, memory(120).free, held(&first));
        assert!(!watch.wants_list(at(30), memory(120)));
        assert!(watch.wants_list(at(60), memory(120)));
        watch.look(at(720), memory(12), &studio);
        assert!(watch.wants_list(at(720), memory(12)));
        let more = [(9, "browser", 26), (10, "machine", 29), (11, "mail", 27)];
        let own = [(7, "Studio", 35), (8, "Studio", 30)];
        let all = [own.as_slice(), &more].concat();
        watch.list(at(720), memory(12).free, held(&all));
        assert!(!watch.wants_list(at(730), memory(11)));
        assert!(watch.wants_list(at(730), memory(4)));
        (watch, start)
    }

    #[test]
    fn a_shortage_names_what_holds_and_what_took_the_memory() {
        let (watch, start) = watched();
        let now = start + Duration::from_secs(720);
        assert_eq!(
            watch.held_at(now, &[7], true, "holds"),
            "Studio holds 3.5 GB (+1.5 in 12 min), Studio 3.0, machine 2.9 (+2.9 in 12 min). `rbx ro` opens Studio anew, without what earlier Plays left in it."
        );
        assert_eq!(
            watch.held_at(now, &[7], false, "holds"),
            "Studio holds 3.5 GB (+1.5 in 12 min)."
        );
        assert_eq!(
            watch.held_at(start, &[7], true, "holds"),
            "Studio holds 2.0 GB, Studio 3.0, browser 2.5."
        );
    }

    #[test]
    fn a_studio_that_is_gone_tells_what_was_free_before() {
        let (mut watch, start) = watched();
        let at = |seconds| start + Duration::from_secs(seconds);
        watch.look(at(723), memory(4), &HashSet::from([7]));
        // Its own memory is free again after it.
        watch.look(at(724), memory(60), &HashSet::new());
        let seen = watch.studios[&7].seen;
        assert_eq!((seen, watch.studios[&7].ended), (at(723), true));
        let told = watch.at_end(7).unwrap();
        assert!(
            told.starts_with("Only 0.4 of 32 GB of memory were free just before. Studio held 3.5"),
            "{told}"
        );
        for seconds in 725..900 {
            watch.look(at(seconds), memory(60), &HashSet::new());
        }
        assert_eq!(watch.at_end(7).unwrap(), told);
        let mut watch = Watch::default();
        watch.studio(8);
        assert_eq!(watch.look(start, memory(120), &HashSet::from([7])), [8]);
        assert_eq!(
            watch.at_end(7).unwrap(),
            "12.0 of 32 GB of memory were free just before, so it did not run out of memory."
        );
    }

    #[test]
    fn an_agent_hears_of_a_shortage_once_until_it_gets_worse_or_is_over() {
        let (mut watch, start) = watched();
        assert!(watch.is_due("a", memory(12).free));
        watch.told.insert("a".to_owned(), memory(12).free);
        assert!(!watch.is_due("a", memory(8).free));
        assert!(watch.is_due("a", memory(5).free) && watch.is_due("b", memory(8).free));
        for (tenths, due) in [(20, false), (40, true)] {
            watch.look(
                start + Duration::from_secs(800),
                memory(tenths),
                &HashSet::new(),
            );
            assert_eq!(watch.is_due("a", memory(12).free), due);
        }
        assert_eq!(short(8 * GB), GB);
        assert!(is_short(&memory(14)) && !is_short(&memory(16)));
    }
}
