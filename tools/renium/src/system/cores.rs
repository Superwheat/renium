//! Holds a program that is measured on processors that share a cache. Where a
//! computer has several such groups, a program runs faster or slower on each,
//! and the system moves it between them as it likes.
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::LockRecover;
use crate::app::update;

/// How many processors a group has at least to have room for all that Studio
/// does at once.
const ENOUGH: usize = 12;

/// Processors that share a cache of so many bytes.
#[derive(Clone, Debug, PartialEq)]
struct Group {
    bytes: u64,
    processors: Vec<usize>,
}

/// Where a program is held and was before. It is in a file as well, by which the
/// next background process lets go of what one held that did not end well.
#[derive(Deserialize, Serialize)]
struct Hold {
    identity: String,
    /// The process that holds it, and how many measurements want that.
    by: u32,
    users: usize,
    before: Vec<usize>,
    group: Vec<usize>,
}

static HOLDS: Mutex<BTreeMap<u32, Hold>> = Mutex::new(BTreeMap::new());
static GROUPS: OnceLock<Vec<Group>> = OnceLock::new();

/// Keeps a program where it is held until the last of these goes.
pub(crate) struct Held {
    pid: u32,
    pub(crate) processors: Vec<usize>,
}

fn notes() -> Result<PathBuf> {
    let state = match cfg!(test) {
        true => std::env::temp_dir().join(format!("renium-held-{}", std::process::id())),
        false => update::lifecycle_state_dir()?,
    };
    Ok(state.join("held-processors"))
}

/// None where the computer has one group, or somebody has chosen the processors
/// of this program already.
pub(crate) fn hold(pid: u32) -> Option<Held> {
    let mut holds = HOLDS.lock_recover();
    if let Some(hold) = holds.get_mut(&pid) {
        hold.users += 1;
        let processors = hold.group.clone();
        return Some(Held { pid, processors });
    }
    let groups = GROUPS.get_or_init(platform::groups).clone();
    if groups.len() < 2 {
        return None;
    }
    let before = platform::allowed(pid)?;
    let group = choose(groups, &before, holds.values().map(|hold| &hold.group[..]))?;
    let hold = Hold {
        identity: update::process_start_identity(pid)?,
        by: std::process::id(),
        users: 1,
        before,
        group: group.clone(),
    };
    hold.note(pid).ok()?;
    if !platform::keep_on(pid, &hold.before, &group) {
        forget(pid);
        return None;
    }
    holds.insert(pid, hold);
    Some(Held {
        pid,
        processors: group,
    })
}

/// The processors a program had before it was held.
#[cfg(windows)]
pub(crate) fn before(pid: u32) -> Option<Vec<usize>> {
    HOLDS
        .lock_recover()
        .get(&pid)
        .map(|hold| hold.before.clone())
}

/// Lets go of what a background process held that is gone.
pub(crate) fn release_left() -> Result<()> {
    let Ok(notes) = fs::read_dir(notes()?) else {
        return Ok(());
    };
    for note in notes.flatten().map(|note| note.path()) {
        let pid = note
            .file_stem()
            .and_then(|name| name.to_str()?.parse().ok());
        let hold = fs::read(&note).ok();
        let hold = hold.and_then(|hold| serde_json::from_slice::<Hold>(&hold).ok());
        if let Some((pid, hold)) = pid.zip(hold) {
            if hold.by != std::process::id() && crate::daemon::is_process_alive(hold.by) {
                continue;
            }
            hold.let_go(pid);
        }
        let _ = fs::remove_file(note);
    }
    Ok(())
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

    /// Unless somebody has chosen other processors meanwhile.
    fn let_go(&self, pid: u32) {
        let same = update::process_start_identity(pid).as_deref() == Some(&self.identity);
        if same && platform::allowed(pid).as_ref() == Some(&self.group) {
            platform::keep_on(pid, &self.group, &self.before);
        }
    }
}

impl Held {
    pub(crate) fn said(&self) -> String {
        let groups = GROUPS.get().into_iter().flatten();
        format!(
            "Studio was held on {} of {} meanwhile, which share a cache: compare only with numbers from the same ones",
            ranges(&self.processors),
            groups.map(|group| group.processors.len()).sum::<usize>()
        )
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut holds = HOLDS.lock_recover();
        let Some(hold) = holds.get_mut(&self.pid) else {
            return;
        };
        hold.users -= 1;
        if hold.users == 0
            && let Some(hold) = holds.remove(&self.pid)
        {
            hold.let_go(self.pid);
            forget(self.pid);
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

/// The group with the largest cache of those that have room and hold the fewest
/// programs already.
fn choose<'a>(
    mut groups: Vec<Group>,
    allowed: &[usize],
    used: impl Iterator<Item = &'a [usize]>,
) -> Option<Vec<usize>> {
    for group in &mut groups {
        group.processors.retain(|one| allowed.contains(one));
    }
    groups.retain(|group| !group.processors.is_empty());
    if groups.len() < 2 {
        return None;
    }
    let used = Vec::from_iter(used);
    groups.retain(|group| group.processors.len() >= ENOUGH);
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
        GetLogicalProcessorInformationEx, RelationCache,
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

    pub(super) fn groups() -> Vec<Group> {
        let mut length = 0;
        // SAFETY: without a buffer Windows only tells how long it has to be.
        unsafe {
            GetLogicalProcessorInformationEx(RelationCache, std::ptr::null_mut(), &mut length);
        }
        let mut told = vec![0u64; (length as usize).div_ceil(8)];
        // SAFETY: the buffer has the length that Windows asked for.
        let filled = unsafe {
            GetLogicalProcessorInformationEx(RelationCache, told.as_mut_ptr().cast(), &mut length)
        };
        let bytes = told.iter().flat_map(|word| word.to_le_bytes());
        match filled {
            0 => Vec::new(),
            _ => read(&Vec::from_iter(bytes.take(length as usize))),
        }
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
        assert!(!allowed(std::process::id()).unwrap().is_empty());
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

    pub(super) fn keep_on(_: u32, _: &[usize], _: &[usize]) -> bool {
        false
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
        assert_eq!(choose(halves(), &all, none()), Some(large.clone()));
        let used = [&large[..]].into_iter();
        assert_eq!(choose(halves(), &all, used), Some(small.clone()));
        assert_eq!(choose(halves(), &small, none()), None, "somebody chose");
        assert_eq!(choose(vec![group(96, 0, 32)], &all, none()), None);
        let quarters = [0, 8, 16, 24].map(|from| group(16, from, 8));
        assert_eq!(choose(quarters.into(), &all, none()), None, "no room");
        assert_eq!(slowed([10.0, 8.0], [20.0, 17.5]), None);
        let said = slowed([10.0, 8.0], [20.0, 14.0]).unwrap();
        assert!(said.starts_with("Studio did 40% "), "{said}");
        assert_eq!(ranges(&large), "0-15");
        assert_eq!(ranges(&[0, 1, 2, 16, 18, 19]), "0-2,16,18-19");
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
        if let Some(held) = hold(pid) {
            println!("{}", held.said());
            assert!((ENOUGH..all.len()).contains(&held.processors.len()));
            assert_eq!(now(), held.processors);
        }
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

        held(std::process::id(), 1);
        release_left().unwrap();
        assert_eq!(now(), all, "nobody holds it any more");
        let note = notes().unwrap().join(format!("{pid}.json"));
        assert!(!note.exists());

        let hold = held(0, 1);
        assert!(platform::keep_on(pid, group, &all[..1]));
        hold.let_go(pid);
        assert_eq!(now(), &all[..1], "somebody chose others meanwhile");
        fs::remove_dir_all(notes().unwrap().parent().unwrap()).unwrap();
    }
}
