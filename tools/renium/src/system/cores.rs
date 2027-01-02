//! Holds a program that is measured on processors that share a cache. Where a
//! computer has several such groups, a program runs faster or slower on each,
//! and the system moves it between them as it likes. What Renium works out
//! meanwhile keeps to the other processors.
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::LockRecover;
use crate::app::update;

/// How many processors a group has at least to have room for all that Studio
/// does at once.
const ENOUGH: usize = 12;

/// How often work that gives way looks for a measurement.
const LOOK: Duration = Duration::from_millis(250);

/// Processors that share a cache of so many bytes.
#[derive(Clone, Debug, PartialEq)]
struct Group {
    bytes: u64,
    processors: Vec<usize>,
}

/// Where a program is held and was before, with no `group` where it is measured
/// but not held. It is in a file as well, by which work of other processes gives
/// way, and the next background process lets go of what one held that did not end
/// well.
#[derive(Deserialize, Serialize)]
struct Hold {
    identity: String,
    /// The process that holds it, and how many measurements want that.
    by: u32,
    users: usize,
    /// Whether it is held also while nobody measures it.
    #[serde(default)]
    stays: bool,
    before: Vec<usize>,
    group: Vec<usize>,
}

static HOLDS: Mutex<BTreeMap<u32, Hold>> = Mutex::new(BTreeMap::new());
static GROUPS: OnceLock<Vec<Group>> = OnceLock::new();

/// Keeps a program where it is held until the last of these goes.
pub(crate) struct Held {
    pid: u32,
    processors: Vec<usize>,
}

fn notes() -> Result<PathBuf> {
    let state = match cfg!(test) {
        true => std::env::temp_dir().join(format!("renium-held-{}", std::process::id())),
        false => update::lifecycle_state_dir()?,
    };
    Ok(state.join("held-processors"))
}

/// Holds a program that is measured, unless the computer has one group or
/// somebody has chosen the processors of this program already.
pub(crate) fn hold(pid: u32) -> Option<Held> {
    let mut holds = HOLDS.lock_recover();
    let processors = take(&mut holds, pid, |hold| hold.users += 1)?;
    Some(Held { pid, processors })
}

/// Keeps a slowed player where a measured one is held, for as long as it is slow:
/// on another group, or on a sleeping one, the same slowness would be another.
pub(crate) fn stay(pid: u32, stays: bool) {
    let mut holds = HOLDS.lock_recover();
    if stays || holds.contains_key(&pid) {
        take(&mut holds, pid, |hold| hold.stays = stays);
        end(&mut holds, pid);
    }
}

/// Changes who wants a program held, and holds it when nobody did yet.
fn take(
    holds: &mut BTreeMap<u32, Hold>,
    pid: u32,
    change: impl FnOnce(&mut Hold),
) -> Option<Vec<usize>> {
    if let Some(hold) = holds.get_mut(&pid) {
        change(hold);
        let _ = hold.note(pid);
        return Some(hold.group.clone());
    }
    // A chunk that goes on timing outlives a Studio that is closed meanwhile.
    holds.retain(|pid, hold| {
        hold.lives(*pid) || {
            forget(*pid);
            false
        }
    });
    let mut hold = Hold {
        identity: update::process_start_identity(pid)?,
        by: std::process::id(),
        users: 0,
        stays: false,
        before: platform::allowed(pid).unwrap_or_default(),
        group: Vec::new(),
    };
    change(&mut hold);
    let groups = GROUPS.get_or_init(platform::groups).clone();
    let used = holds
        .values()
        .filter(|other| other.users > 0 && !hold.stays);
    let used = used.map(|hold| &hold.group[..]);
    hold.group = choose(groups, &hold.before, used, &platform::asleep()).unwrap_or_default();
    hold.note(pid).ok()?;
    if !hold.group.is_empty() && !platform::keep_on(pid, &hold.before, &hold.group) {
        hold.group.clear();
        hold.note(pid).ok()?;
    }
    let processors = hold.group.clone();
    holds.insert(pid, hold);
    Some(processors)
}

/// Lets go of a program that nobody wants held any more.
fn end(holds: &mut BTreeMap<u32, Hold>, pid: u32) {
    let unwanted = |hold: &Hold| hold.users == 0 && !hold.stays;
    if holds.get(&pid).is_some_and(unwanted)
        && let Some(hold) = holds.remove(&pid)
    {
        hold.let_go(pid);
        forget(pid);
    }
}

/// The processors of everything that is measured now.
fn measured() -> Option<Vec<usize>> {
    let notes = fs::read_dir(notes().ok()?).ok()?.flatten();
    let holds = notes.filter_map(|note| {
        let (pid, hold) = read(&note.path())?;
        let is_measured = hold.users > 0 && crate::daemon::is_process_alive(hold.by);
        (is_measured && hold.lives(pid)).then_some(hold.group)
    });
    holds.reduce(|all, group| [all, group].concat())
}

/// Keeps the work of a process off what is measured on this computer, which it
/// would slow down, until what this returns is dropped.
pub(crate) fn give_way(pid: u32) -> mpsc::Sender<()> {
    static ALL: OnceLock<Vec<usize>> = OnceLock::new();
    let all = ALL.get_or_init(|| platform::allowed(std::process::id()).unwrap_or_default());
    let (works, ended) = mpsc::channel();
    thread::spawn(move || {
        let mut given = None;
        loop {
            let goes_on = ended.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout);
            let to = goes_on.then(measured).flatten();
            if to != given {
                platform::give_way(pid, all, to.as_deref());
                given = to;
            }
            if !goes_on {
                return;
            }
        }
    });
    works
}

/// The share of the processors for work beside a measurement. On more, also on
/// others than those of the measured program, it slows that down.
#[cfg(not(target_os = "macos"))]
const BESIDE: usize = 8;

/// The last whole cores of `all`, off those that are `measured` on where others
/// are left.
#[cfg(not(target_os = "macos"))]
fn beside(all: &[usize], measured: &[usize], core: impl Fn(usize) -> usize) -> Vec<usize> {
    let free = |one: &usize| !measured.contains(one);
    let mut free = Vec::from_iter(all.iter().copied().filter(free));
    if free.is_empty() {
        free = all.to_vec();
    }
    let mut cores = Vec::from_iter(free.iter().map(|one| core(*one)));
    cores.sort_unstable();
    cores.dedup();
    let threads = free.len().div_ceil(cores.len().max(1)).max(1);
    let wanted = all.len().div_ceil(BESIDE * threads);
    let last = cores.split_off(cores.len().saturating_sub(wanted));
    free.retain(|one| last.contains(&core(*one)));
    free
}

/// The processors a program had before it was held.
#[cfg(windows)]
pub(crate) fn before(pid: u32) -> Option<Vec<usize>> {
    HOLDS
        .lock_recover()
        .get(&pid)
        .map(|hold| hold.before.clone())
        .filter(|before| !before.is_empty())
}

/// Lets go of what a background process held that is gone.
pub(crate) fn release_left() -> Result<()> {
    let Ok(notes) = fs::read_dir(notes()?) else {
        return Ok(());
    };
    for note in notes.flatten().map(|note| note.path()) {
        if let Some((pid, hold)) = read(&note) {
            if hold.by != std::process::id() && crate::daemon::is_process_alive(hold.by) {
                continue;
            }
            hold.let_go(pid);
        }
        let _ = fs::remove_file(note);
    }
    Ok(())
}

/// The program that a note is about, and where it is held.
fn read(note: &Path) -> Option<(u32, Hold)> {
    let pid = note.file_stem()?.to_str()?.parse().ok()?;
    Some((pid, serde_json::from_slice(&fs::read(note).ok()?).ok()?))
}

fn forget(pid: u32) {
    if let Ok(notes) = notes() {
        let _ = fs::remove_file(notes.join(format!("{pid}.json")));
    }
}

impl Hold {
    fn note(&self, pid: u32) -> Result<()> {
        let notes = notes()?;
        fs::create_dir_all(&notes)?;
        fs::write(notes.join(format!("{pid}.json")), serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// Whether the program still runs.
    fn lives(&self, pid: u32) -> bool {
        update::process_start_identity(pid).as_deref() == Some(&self.identity)
    }

    /// Unless somebody has chosen other processors meanwhile.
    fn let_go(&self, pid: u32) {
        if self.lives(pid) && platform::allowed(pid).as_ref() == Some(&self.group) {
            platform::keep_on(pid, &self.group, &self.before);
        }
    }
}

impl Held {
    pub(crate) fn processors(&self) -> Option<Vec<usize>> {
        Some(self.processors.clone()).filter(|held| !held.is_empty())
    }

    pub(crate) fn said(&self) -> Option<String> {
        let groups = GROUPS.get()?;
        let on = self.processors()?;
        let all = groups.iter().map(|group| group.processors.len());
        let (held, all) = (ranges(&on), all.sum::<usize>());
        let mut said = format!(
            "Studio was held on {held} of {all} meanwhile, which share a cache: compare only with numbers from the same ones"
        );
        let asleep = platform::asleep();
        let most = groups.iter().map(|group| awake(&group.processors, &asleep));
        if 2 * awake(&on, &asleep) < most.max()? {
            said.push_str(
                ". The system has put most of them to sleep since, so Studio was slower than it can be: measure again",
            );
        }
        Some(said)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut holds = HOLDS.lock_recover();
        if holds.contains_key(&self.pid) {
            take(&mut holds, self.pid, |hold| hold.users -= 1);
            end(&mut holds, self.pid);
        }
    }
}

/// What a program has worked, and how much of that on the fast processors of a
/// computer that has slower ones beside them.
pub(crate) type Worked = [f64; 2];

pub(crate) fn worked(pid: u32) -> Option<Worked> {
    platform::worked(pid)
}

/// How much of its work since `before` a program did on the slow processors.
pub(crate) fn slowed(before: Worked, now: Worked) -> Option<String> {
    let [all, fast] = [now[0] - before[0], now[1] - before[1]];
    let share = ((all - fast) * 100.0 / all).round();
    (share >= 10.0).then(|| {
        format!(
            "Studio did {share}% of its work on the efficiency cores, which are slower: compare only with what has about the same share"
        )
    })
}

fn awake(processors: &[usize], asleep: &[usize]) -> usize {
    (processors.iter())
        .filter(|one| !asleep.contains(one))
        .count()
}

/// The group with the largest cache of those that have room and hold the fewest
/// programs already. One that the system lets sleep is left out: it wakes one or
/// two of its processors for a program held there, and all of that shares those.
fn choose<'a>(
    mut groups: Vec<Group>,
    allowed: &[usize],
    used: impl Iterator<Item = &'a [usize]>,
    asleep: &[usize],
) -> Option<Vec<usize>> {
    for group in &mut groups {
        group.processors.retain(|one| allowed.contains(one));
    }
    groups.retain(|group| !group.processors.is_empty());
    if groups.len() < 2 {
        return None;
    }
    let used = Vec::from_iter(used);
    let most = groups.iter().map(|group| awake(&group.processors, asleep));
    let most = most.max()?;
    groups.retain(|group| {
        group.processors.len() >= ENOUGH && 2 * awake(&group.processors, asleep) >= most
    });
    let best = groups.into_iter().min_by_key(|group| {
        let users = used.iter().filter(|used| **used == group.processors);
        (
            users.count(),
            Reverse(group.bytes),
            group.processors.first().copied(),
        )
    })?;
    Some(best.processors)
}

/// `0-15` or `0-7,16-23`.
fn ranges(processors: &[usize]) -> String {
    let runs = processors.chunk_by(|one, next| one + 1 == *next);
    let said = runs.map(|run| match run {
        [one] => one.to_string(),
        _ => format!("{}-{}", run[0], run[run.len() - 1]),
    });
    Vec::from_iter(said).join(",")
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Group;
    use std::fs;

    /// The numbers of `0-7,16-23`.
    pub(super) fn listed(text: &str) -> Vec<usize> {
        let parts = text.trim().split(',').filter_map(|part| {
            let (from, to) = part.split_once('-').unwrap_or((part, part));
            Some(from.parse().ok()?..=to.parse().ok()?)
        });
        parts.flatten().collect()
    }

    pub(super) fn groups() -> Vec<Group> {
        let mut groups = Vec::new();
        for processor in 0..libc::CPU_SETSIZE as usize {
            let about = format!("/sys/devices/system/cpu/cpu{processor}/cache/index3");
            let read = |name: &str| fs::read_to_string(format!("{about}/{name}")).ok();
            let Some((shared, size)) = read("shared_cpu_list").zip(read("size")) else {
                continue;
            };
            let processors = listed(&shared);
            if processors.first() == Some(&processor) {
                let kilobytes = size.trim().trim_end_matches('K').parse::<u64>();
                groups.push(Group {
                    bytes: kilobytes.unwrap_or_default() << 10,
                    processors,
                });
            }
        }
        groups
    }

    fn of(thread: i32) -> Option<libc::cpu_set_t> {
        // SAFETY: the kernel writes no more than the size it is given into the set.
        unsafe {
            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
            (libc::sched_getaffinity(thread, size_of_val(&set), &mut set) == 0).then_some(set)
        }
    }

    fn set(thread: i32, to: &libc::cpu_set_t) -> bool {
        // SAFETY: the kernel reads the set, which outlives the call.
        unsafe { libc::sched_setaffinity(thread, size_of_val(to), to) == 0 }
    }

    fn numbers(set: &libc::cpu_set_t) -> Vec<usize> {
        // SAFETY: every number is below the size of the set.
        let has = |one: &usize| unsafe { libc::CPU_ISSET(*one, set) };
        (0..libc::CPU_SETSIZE as usize).filter(has).collect()
    }

    pub(super) fn allowed(pid: u32) -> Option<Vec<usize>> {
        of(pid as i32).as_ref().map(numbers)
    }

    /// Linux wakes the processors a program is held on.
    pub(super) fn asleep() -> Vec<usize> {
        Vec::new()
    }

    /// The two processors of a core are often far apart in their numbers.
    fn core(processor: usize) -> usize {
        let core = format!("/sys/devices/system/cpu/cpu{processor}/topology/thread_siblings_list");
        let both = fs::read_to_string(core).unwrap_or_default();
        listed(&both).first().copied().unwrap_or(processor)
    }

    pub(super) fn give_way(pid: u32, all: &[usize], measured: Option<&[usize]>) {
        let to = measured.map_or(all.to_vec(), |on| super::beside(all, on, core));
        if let Some(now) = allowed(pid) {
            keep_on(pid, &now, &to);
        }
    }

    fn threads(pid: u32) -> Vec<i32> {
        let listed = fs::read_dir(format!("/proc/{pid}/task"));
        let named = listed.into_iter().flatten().flatten();
        named
            .filter_map(|thread| thread.file_name().to_str()?.parse().ok())
            .collect()
    }

    /// Moves the threads that are where most of them are; one that has
    /// processors of its own keeps them.
    pub(super) fn keep_on(pid: u32, from: &[usize], to: &[usize]) -> bool {
        // SAFETY: every number is below the size of the set.
        let wanted = unsafe {
            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
            for one in to {
                libc::CPU_SET(*one, &mut set);
            }
            set
        };
        // A thread starts others where it is itself, so one that has not moved yet
        // may have started some meanwhile.
        for _ in 0..3 {
            for thread in threads(pid) {
                if of(thread).is_some_and(|now| numbers(&now) == from) {
                    set(thread, &wanted);
                }
            }
        }
        allowed(pid).is_some_and(|now| now == to)
    }

    pub(super) fn worked(_: u32) -> Option<super::Worked> {
        None
    }
}

#[cfg(windows)]
mod platform {
    use super::Group;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, GetSystemCpuSetInformation, RelationCache,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessAffinityMask, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SET_INFORMATION, SetProcessAffinityMask,
    };

    fn numbers(mask: usize) -> Vec<usize> {
        let set = |one: &usize| mask >> one & 1 == 1;
        (0..usize::BITS as usize).filter(set).collect()
    }

    /// The caches of level 3 in what Windows tells: the length of each entry
    /// stands at 4, the level at 8, the size at 12, the processors at 40 and at
    /// 48 which 64 of them those are.
    fn read(told: &[u8]) -> Vec<Group> {
        let number = |at: usize, long: usize| {
            let mut bytes = [0; 8];
            bytes[..long].copy_from_slice(told.get(at..at + long)?);
            Some(u64::from_le_bytes(bytes))
        };
        let mut groups = Vec::new();
        let mut at = 0;
        while let Some(length) = number(at + 4, 4).filter(|length| *length >= 50) {
            let (Some(3), Some(bytes), Some(mask), Some(part)) = (
                number(at + 8, 1),
                number(at + 12, 4),
                number(at + 40, 8),
                number(at + 48, 2),
            ) else {
                at += length as usize;
                continue;
            };
            // A mask of a process holds the first 64 processors alone.
            if part != 0 {
                return Vec::new();
            }
            let processors = numbers(mask as usize);
            groups.push(Group { bytes, processors });
            at += length as usize;
        }
        groups
    }

    /// What a function of Windows tells that writes up to a length, and without
    /// room only how long it has to be.
    fn told(ask: impl Fn(*mut u64, &mut u32) -> i32) -> Vec<u8> {
        let mut length = 0;
        ask(std::ptr::null_mut(), &mut length);
        let mut told = vec![0u64; (length as usize).div_ceil(8)];
        if ask(told.as_mut_ptr(), &mut length) == 0 {
            return Vec::new();
        }
        let bytes = told.iter().flat_map(|word| word.to_le_bytes());
        bytes.take(length as usize).collect()
    }

    fn caches() -> Vec<u8> {
        // SAFETY: `into` has room for `length` bytes.
        told(|into, length| unsafe {
            GetLogicalProcessorInformationEx(RelationCache, into.cast(), length)
        })
    }

    pub(super) fn groups() -> Vec<Group> {
        read(&caches())
    }

    /// The sleeping ones in what Windows tells: the length of each entry stands at
    /// 0, the number of the processor at 14, and at 19 whether it sleeps.
    fn sleeping(told: &[u8]) -> Vec<usize> {
        let mut processors = Vec::new();
        let mut left = told;
        while let Some([a, b, c, d]) = left.first_chunk().copied() {
            let length = u32::from_le_bytes([a, b, c, d]) as usize;
            let Some((entry, next)) = left.split_at_checked(length).filter(|_| length > 19) else {
                break;
            };
            if entry[19] & 1 == 1 {
                processors.push(entry[14].into());
            }
            left = next;
        }
        processors
    }

    fn processors() -> Vec<u8> {
        // SAFETY: `into` has room for `length` bytes.
        told(|into, length| unsafe {
            GetSystemCpuSetInformation(into.cast(), *length, length, std::ptr::null_mut(), 0)
        })
    }

    pub(super) fn asleep() -> Vec<usize> {
        sleeping(&processors())
    }

    fn open(pid: u32) -> Option<OwnedHandle> {
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION;
        // SAFETY: a handle that is not null is ours alone.
        unsafe {
            let handle = OpenProcess(rights, 0, pid);
            (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
        }
    }

    fn mask(pid: u32) -> Option<usize> {
        let process = open(pid)?;
        let (mut own, mut all) = (0, 0);
        // SAFETY: both numbers are written before they are read.
        let read = unsafe { GetProcessAffinityMask(process.as_raw_handle(), &mut own, &mut all) };
        (read != 0 && own != 0).then_some(own)
    }

    fn set(pid: u32, mask: usize) -> bool {
        // SAFETY: the handle is open for as long as the call takes.
        open(pid).is_some_and(|process| unsafe {
            SetProcessAffinityMask(process.as_raw_handle(), mask) != 0
        })
    }

    pub(super) fn allowed(pid: u32) -> Option<Vec<usize>> {
        mask(pid).map(numbers)
    }

    pub(super) fn keep_on(pid: u32, _: &[usize], to: &[usize]) -> bool {
        set(pid, to.iter().fold(0, |mask, one| mask | 1 << one))
    }

    /// The two processors of a core follow each other.
    pub(super) fn give_way(pid: u32, all: &[usize], measured: Option<&[usize]>) {
        let to = measured.map_or(all.to_vec(), |on| super::beside(all, on, |one| one / 2));
        keep_on(pid, all, &to);
    }

    pub(super) fn worked(_: u32) -> Option<super::Worked> {
        None
    }

    #[test]
    fn the_caches_that_windows_tells_are_read() {
        let entry = |level: u8, bytes: u32, mask: u64| {
            let mut entry = vec![0; 56];
            entry[0] = 2;
            entry[4] = 56;
            entry[8] = level;
            entry[12..16].copy_from_slice(&bytes.to_le_bytes());
            entry[40..48].copy_from_slice(&mask.to_le_bytes());
            entry
        };
        let told = [
            entry(1, 48 << 10, 3),
            entry(3, 96 << 20, 0xffff),
            entry(3, 32 << 20, 0xffff_0000),
        ];
        let group = |bytes, processors: std::ops::Range<usize>| Group {
            bytes,
            processors: processors.collect(),
        };
        let [first, second] = [group(96 << 20, 0..16), group(32 << 20, 16..32)];
        assert_eq!(read(&told.concat()), [first, second]);
        // Not every computer has a cache of level 3.
        let mut all = caches();
        assert_eq!(read(&all), groups());
        let length = usize::from(all[4]);
        all.chunks_mut(length).for_each(|one| one[8] = 3);
        let own = allowed(std::process::id()).unwrap();
        let cached = read(&all).into_iter().flat_map(|group| group.processors);
        let cached = Vec::from_iter(cached);
        assert!(!own.is_empty() && own.iter().all(|one| cached.contains(one)));

        let mut all = processors();
        let length = all[0] as usize;
        all.chunks_mut(length).for_each(|one| one[19] |= 1);
        let asleep = sleeping(&all);
        assert!(own.iter().all(|one| asleep.contains(one)));
    }

    #[test]
    fn the_sleep_that_windows_tells_is_read() {
        let entry = |processor: u8, flags: u8| {
            let mut entry = vec![0; 32];
            entry[0] = 32;
            entry[14] = processor;
            entry[19] = flags;
            entry
        };
        let told = [entry(0, 1), entry(1, 0), entry(2, 3), entry(3, 2)];
        assert_eq!(sleeping(&told.concat()), [0, 2]);
        assert!(sleeping(&told.concat()[..20]).is_empty() && sleeping(&[]).is_empty());
        let all = std::thread::available_parallelism().unwrap().get();
        assert!(asleep().len() < all.max(2));
    }
}

/// macOS lets nobody choose the processors of a program.
#[cfg(target_os = "macos")]
mod platform {
    use super::Group;

    pub(super) fn groups() -> Vec<Group> {
        Vec::new()
    }

    pub(super) fn allowed(_: u32) -> Option<Vec<usize>> {
        None
    }

    pub(super) fn asleep() -> Vec<usize> {
        Vec::new()
    }

    pub(super) fn keep_on(_: u32, _: &[usize], _: &[usize]) -> bool {
        false
    }

    /// Work in the background runs on the slow processors.
    pub(super) fn give_way(pid: u32, _: &[usize], measured: Option<&[usize]>) {
        let to = if measured.is_some() {
            libc::PRIO_DARWIN_BG
        } else {
            0
        };
        // SAFETY: the call takes numbers alone.
        unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, pid, to) };
    }

    /// The kernel counts in a unit of its own, which a share does without.
    pub(super) fn worked(pid: u32) -> Option<super::Worked> {
        /// `RUSAGE_INFO_V6`: 16 bytes, then numbers of 8. The first two are the
        /// time in programs and in the kernel, and from the 37th on that on the
        /// fast processors.
        const VERSION: i32 = 6;
        const FAST: usize = 2 + 36;
        let mut told = [0u64; 64];
        // SAFETY: version 6 writes 464 bytes, and there is room for 512.
        let read = unsafe { libc::proc_pid_rusage(pid as i32, VERSION, told.as_mut_ptr().cast()) };
        let sum = |at: usize| (told[at] + told[at + 1]) as f64;
        (read == 0).then(|| [sum(2), sum(FAST)])
    }

    #[test]
    fn work_beside_a_measurement_is_in_the_background_until_that_ends() {
        let mut work = crate::tests::support::sleeper();
        // The system tells `getpriority` of this process alone.
        let priority = || {
            let pid = work.id().to_string();
            let mut ps = std::process::Command::new("ps");
            let told = ps.args(["-o", "pri=", "-p", &pid]).output().unwrap().stdout;
            String::from_utf8_lossy(&told)
                .trim()
                .parse::<u32>()
                .unwrap()
        };
        let before = priority();
        give_way(work.id(), &[], Some(&[]));
        assert!(priority() < before);
        give_way(work.id(), &[], None);
        assert_eq!(priority(), before);
        work.kill().unwrap();
        work.wait().unwrap();
    }

    #[test]
    fn the_time_on_the_fast_processors_is_part_of_all() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while std::time::Instant::now() < until {}
        let [all, fast] = worked(std::process::id()).unwrap();
        assert!(all > 0.0 && (0.0..=all).contains(&fast), "{fast} of {all}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_works_in_the_background_while_another_is_measured() {
        let mut other = crate::tests::support::sleeper();
        let pid = other.id();
        // `getpriority` tells of no other process whether it stands back.
        let priority = || {
            let told = std::process::Command::new("ps")
                .args(["-o", "pri=", "-p", &pid.to_string()])
                .output();
            let told = String::from_utf8(told.unwrap().stdout).unwrap();
            told.trim().parse::<i32>().unwrap()
        };
        let usual = priority();
        platform::give_way(pid, &[], Some(&[]));
        assert!(priority() < usual);
        platform::give_way(pid, &[], None);
        assert_eq!(priority(), usual);
        other.kill().unwrap();
        other.wait().unwrap();
    }

    fn group(bytes: u64, from: usize, count: usize) -> Group {
        Group {
            bytes,
            processors: (from..from + count).collect(),
        }
    }

    #[test]
    fn a_program_is_held_where_most_cache_is_and_fewest_are() {
        let all = Vec::from_iter(0..32);
        let halves = || vec![group(32, 16, 16), group(96, 0, 16)];
        let [large, small] = [Vec::from_iter(0..16), Vec::from_iter(16..32)];
        let none = std::iter::empty;
        let chosen = |used: &[&[usize]], asleep: &[usize]| {
            choose(halves(), &all, used.iter().copied(), asleep).unwrap()
        };
        assert_eq!(chosen(&[], &[]), large);
        assert_eq!(chosen(&[&large], &[]), small);
        assert_eq!(chosen(&[], &large[2..]), small, "the large one sleeps");
        assert_eq!(chosen(&[&small], &large), small, "two share what is awake");
        assert_eq!(chosen(&[], &all[8..]), large);
        assert_eq!(chosen(&[], &[&all[4..16], &all[20..]].concat()), large);
        assert_eq!(chosen(&[], &all), large);
        assert_eq!(
            choose(halves(), &small, none(), &[]),
            None,
            "somebody chose"
        );
        assert_eq!(choose(vec![group(96, 0, 32)], &all, none(), &[]), None);
        let quarters = [0, 8, 16, 24].map(|from| group(16, from, 8));
        assert_eq!(choose(quarters.into(), &all, none(), &[]), None, "no room");
        assert_eq!(slowed([10.0, 8.0], [20.0, 17.5]), None);
        let said = slowed([10.0, 8.0], [20.0, 14.0]).unwrap();
        assert!(said.starts_with("Studio did 40% "), "{said}");
        assert_eq!(ranges(&large), "0-15");
        assert_eq!(ranges(&[0, 1, 2, 16, 18, 19]), "0-2,16,18-19");
    }

    #[test]
    fn numbers_from_held_processors_say_which_they_were() {
        if !crate::tests::support::runs_in_its_own_process(
            "system::cores::tests::numbers_from_held_processors_say_which_they_were",
        ) {
            return;
        }
        let held = |processors: &[usize]| Held {
            pid: 0,
            processors: processors.to_vec(),
        };
        let on = Vec::from_iter(0..8);
        assert_eq!(held(&on).processors(), Some(on.clone()));
        assert_eq!(held(&[]).processors(), None);
        assert!(GROUPS.set(vec![group(96, 0, 8), group(32, 8, 8)]).is_ok());
        let said = held(&on).said().unwrap();
        assert!(said.starts_with("Studio was held on 0-7 of 16 "), "{said}");
        assert_eq!(held(&[]).said(), None, "nothing was held");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn work_keeps_off_the_processors_that_are_measured_on() {
        let all = Vec::from_iter(0..32);
        let half = |one| one / 2;
        assert_eq!(beside(&all, &all[..16], half), [28, 29, 30, 31]);
        assert_eq!(beside(&all, &all[16..], half), [12, 13, 14, 15]);
        assert_eq!(beside(&all, &[], half), [28, 29, 30, 31]);
        assert_eq!(beside(&all, &all, |one| one % 16), [14, 15, 30, 31]);
        assert_eq!(beside(&all[..4], &[], half), [2, 3]);
        // Eight cores with two threads before eight with one.
        let mixed = |one| if one < 16 { one / 2 } else { one - 8 };
        assert_eq!(beside(&all[..24], &[], mixed), [22, 23]);
        assert_eq!(beside(&[5], &[], half), [5]);
        assert!(beside(&[], &[], half).is_empty());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_program_that_is_held_gets_its_processors_back() {
        struct Waits(std::process::Child);
        impl Drop for Waits {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut waits =
            crate::system::tools::hidden_command(if cfg!(windows) { "cmd" } else { "sleep" });
        waits.args(if cfg!(windows) { ["/k"] } else { ["60"] });
        waits.stdin(std::process::Stdio::piped());
        waits.stdout(std::process::Stdio::null());
        waits.stderr(std::process::Stdio::null());
        let child = Waits(waits.spawn().unwrap());
        let pid = child.0.id();
        let now = || platform::allowed(pid).unwrap();
        let all = now();
        let held = hold(pid).unwrap();
        println!("{:?}", held.said());
        #[cfg(windows)]
        assert_eq!(before(pid).as_ref(), Some(&all));
        if let Some(on) = held.processors() {
            assert!((ENOUGH..all.len()).contains(&on.len()));
            assert_eq!(now(), on);
        }
        let other = Waits(waits.spawn().unwrap());
        let given = || platform::allowed(other.0.id()).unwrap();
        let becomes = |is: &dyn Fn(usize) -> bool| {
            let until = std::time::Instant::now() + LOOK * 40;
            while !is(given().len()) {
                assert!(std::time::Instant::now() < until, "{:?}", given());
                thread::sleep(LOOK / 5);
            }
        };
        let works = give_way(other.0.id());
        if all.len() > 2 {
            becomes(&|now| now < all.len());
        }
        drop(held);
        becomes(&|now| now == all.len());
        drop(works);
        assert_eq!(now(), all);
        // A computer with one processor has nothing to choose from.
        let Some((_, group)) = all.split_first().filter(|(_, group)| !group.is_empty()) else {
            return;
        };
        let held = |by, users| {
            let hold = Hold {
                identity: update::process_start_identity(pid).unwrap(),
                by,
                users,
                stays: false,
                before: all.clone(),
                group: group.to_vec(),
            };
            hold.note(pid).unwrap();
            assert!(platform::keep_on(pid, &all, group));
            assert_eq!(now(), group);
            hold
        };
        HOLDS.lock_recover().insert(pid, held(0, 1));
        let (one, two) = (
            hold(pid).unwrap(),
            Held {
                pid,
                processors: group.to_vec(),
            },
        );
        assert_eq!(one.processors, group);
        drop(one);
        assert_eq!(now(), group, "another measurement goes on");
        drop(two);
        assert_eq!(now(), all);

        HOLDS.lock_recover().insert(pid, held(0, 0));
        stay(pid, true);
        assert_eq!(measured(), None, "a slow player that nobody measures");
        drop(hold(pid).unwrap());
        assert_eq!(now(), group, "it is still slow");
        let beside = hold(other.0.id()).unwrap();
        stay(pid, false);
        assert_eq!(now(), all);
        drop(beside);

        held(std::process::id(), 1);
        release_left().unwrap();
        assert_eq!(now(), all, "nobody holds it any more");
        let note = notes().unwrap().join(format!("{pid}.json"));
        assert!(!note.exists());

        let gone = held(0, 1);
        HOLDS.lock_recover().insert(0, gone);
        fs::rename(&note, note.with_file_name("0.json")).unwrap();
        assert_eq!(measured(), None, "a program that ended is not measured");
        drop(hold(pid).unwrap());
        assert!(HOLDS.lock_recover().is_empty());
        assert!(!note.with_file_name("0.json").exists());

        let hold = held(0, 1);
        assert!(platform::keep_on(pid, group, &all[..1]));
        hold.let_go(pid);
        assert_eq!(now(), &all[..1], "somebody chose others meanwhile");
        fs::remove_dir_all(notes().unwrap().parent().unwrap()).unwrap();
    }
}
