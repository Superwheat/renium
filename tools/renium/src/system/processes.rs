//! The programs that run on this computer.
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;

pub(crate) struct Process {
    pub(crate) pid: u32,
    /// The process that started it, 0 once another one has that number.
    pub(crate) parent: u32,
    /// Its program's file name.
    pub(crate) name: String,
}

impl Process {
    pub(crate) fn is_studio(&self) -> bool {
        crate::studio::is_studio_program(&self.name)
    }
}

/// How Windows lists processes: the class to ask for, the room it usually takes,
/// and at which words of an entry the process, its parent, a number that grows with
/// every start, its name, its time in programs and in Windows, and its memory stand.
struct Listing {
    class: i32,
    bytes: usize,
    pid: usize,
    parent: usize,
    start: usize,
    name: usize,
    times: [usize; 2],
    /// What it holds of the memory for itself, and what Windows promised it.
    memory: [usize; 2],
}

/// What a program has taken of the computer.
#[derive(Clone, Copy)]
pub(crate) struct Used {
    /// The seconds of a processor.
    pub(crate) seconds: f64,
    pub(crate) held: u64,
    pub(crate) promised: u64,
}

/// Without their threads, which takes a hundredth of the time. Only newer
/// versions of Windows have it, and none documents it.
const BRIEF: Listing = Listing {
    class: 252,
    bytes: 1 << 17,
    pid: 1,
    parent: 2,
    start: 3,
    name: 4,
    times: [0; 2],
    memory: [0; 2],
};

const FULL: Listing = Listing {
    class: SystemProcessInformation,
    bytes: 1 << 21,
    pid: 10,
    parent: 11,
    start: 4,
    name: 7,
    times: [5, 6],
    memory: [1, 25],
};

pub(crate) fn running() -> Result<Vec<Process>> {
    static NO_BRIEF: AtomicBool = AtomicBool::new(false);
    if !NO_BRIEF.load(Ordering::Relaxed) {
        if let Ok(running) = BRIEF.read() {
            return Ok(running.into_iter().map(|(process, _)| process).collect());
        }
        NO_BRIEF.store(true, Ordering::Relaxed);
    }
    let running = with_use()?.into_iter();
    Ok(running.map(|(process, _)| process).collect())
}

/// The programs with what each has taken.
pub(crate) fn with_use() -> Result<Vec<(Process, Used)>> {
    FULL.read()
}

/// The seconds that the processors were idle, and those that passed on all.
pub(crate) fn times() -> Option<(f64, f64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    const ZERO: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let [mut idle, mut kernel, mut user] = [ZERO; 3];
    // SAFETY: every FILETIME points to writable storage.
    let read = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0;
    let seconds = |time: FILETIME| {
        let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        ticks as f64 / TICKS
    };
    // The kernel's time holds the idle time.
    read.then(|| (seconds(idle), seconds(kernel) + seconds(user)))
}

/// The seconds that all processors together have worked, or these of them.
pub(super) fn busy(on: Option<&[usize]>) -> Option<f64> {
    use windows_sys::Wdk::System::SystemInformation::SystemProcessorPerformanceInformation;
    let Some(on) = on else {
        return times().map(|(idle, all)| all - idle);
    };
    /// The times idle, in the kernel, which holds that, and in programs, and three
    /// more numbers.
    type Times = [i64; 6];
    let mut told = [[0i64; 6]; 64];
    let mut length = 0;
    // SAFETY: Windows writes no more than the size it is given.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            told.as_mut_ptr().cast(),
            size_of_val(&told) as u32,
            &mut length,
        )
    };
    let worked = |[idle, kernel, programs, ..]: &Times| (kernel + programs - idle) as f64 / TICKS;
    let known = length as usize / size_of::<Times>();
    let of = |one: &usize| told[..known].get(*one).map(worked);
    (status >= 0).then(|| on.iter().filter_map(of).sum())
}

/// How often Windows counts in a second where it tells times.
const TICKS: f64 = 1e7;

impl Listing {
    fn read(&self) -> Result<Vec<(Process, Used)>> {
        let mut bytes = self.bytes;
        loop {
            let mut told = vec![0u64; bytes.div_ceil(8)];
            let mut needed = 0;
            let (into, room) = (told.as_mut_ptr().cast(), size_of_val(&told[..]) as u32);
            // SAFETY: Windows writes no more than `room` bytes into the buffer.
            let status = unsafe { NtQuerySystemInformation(self.class, into, room, &mut needed) };
            match status {
                0.. => {
                    return self
                        .entries(&told)
                        .context("Windows lists processes otherwise");
                }
                STATUS_INFO_LENGTH_MISMATCH => bytes = (bytes * 2).max(needed as usize),
                _ => bail!("Windows did not list the running programs ({status:#x})"),
            }
        }
    }

    /// The processes that `told` lists, none where this program is missing.
    fn entries(&self, told: &[u64]) -> Option<Vec<(Process, Used)>> {
        let unit = |at: usize| Some((told.get(at / 4)? >> (at % 4 * 16)) as u16);
        let mut running = Vec::new();
        let mut starts = HashMap::new();
        let mut at = 0;
        loop {
            let word = |index: usize| told.get(at + index).copied();
            let units = usize::from(word(self.name)? as u16) / 2;
            let name = (word(self.name + 1)? as usize).checked_sub(told.as_ptr() as usize);
            let name = match (units, name) {
                (0, _) => String::new(),
                (_, name) => {
                    let first = name? / 2;
                    let name = (first..first + units).map(unit);
                    String::from_utf16_lossy(&name.collect::<Option<Vec<_>>>()?)
                }
            };
            let process = Process {
                pid: word(self.pid)? as u32,
                parent: word(self.parent)? as u32,
                name,
            };
            starts.insert(process.pid, word(self.start)?);
            let [own, windows] = self.times.map(|at| word(at).unwrap_or(0) as f64 / TICKS);
            let [held, promised] = self.memory.map(|at| word(at).unwrap_or(0));
            let used = Used {
                seconds: own + windows,
                held,
                promised,
            };
            running.push((process, used));
            match word(0)? as u32 as usize / 8 {
                0 => break,
                next => at += next,
            }
        }
        forget_ended_parents(running.iter_mut().map(|(process, _)| process), &starts);
        let own = std::process::id();
        running
            .iter()
            .any(|(process, _)| process.pid == own)
            .then_some(running)
    }
}

/// Windows keeps the number of a parent that has ended and gives it to a later
/// process.
fn forget_ended_parents<'a>(
    running: impl Iterator<Item = &'a mut Process>,
    starts: &HashMap<u32, u64>,
) {
    for process in running {
        if starts.get(&process.parent) > starts.get(&process.pid) {
            process.parent = 0;
        }
    }
}

#[test]
fn a_process_with_the_number_of_an_ended_parent_is_no_parent() {
    let own = u64::from(std::process::id());
    let parents = |started: &[(u64, u64)]| {
        let entry = |(at, (pid, parent)): (usize, &(u64, u64))| {
            let next = if at + 1 < started.len() { 48 } else { 0 };
            [next, *pid, *parent, at as u64, 0, 0]
        };
        let told = Vec::from_iter(started.iter().enumerate().flat_map(entry));
        let running = BRIEF.entries(&told)?.into_iter();
        Some(Vec::from_iter(
            running.map(|(process, _)| u64::from(process.parent)),
        ))
    };
    // Started in this order, 701 by a process whose number 1977 now has. Windows
    // gives no such numbers.
    let started = [(5, 0), (701, 1977), (861, 701), (own, 9), (1977, own)];
    assert_eq!(parents(&started).unwrap(), [0, 0, 701, 9, own]);
    // A list without this program was read wrong.
    assert_eq!(parents(&started[..3]), None);
}

#[test]
fn both_listings_name_this_program_and_who_started_it() {
    let mut started = crate::tests::support::sleeper();
    let own = std::env::current_exe().unwrap();
    let own = own.file_name().unwrap().to_string_lossy();
    let mut listings = vec![FULL.read().unwrap()];
    listings.extend(BRIEF.read());
    for running in listings {
        let of = |pid| {
            &running
                .iter()
                .find(|(process, _)| process.pid == pid)
                .unwrap()
                .0
        };
        assert_eq!(of(std::process::id()).name, own);
        assert_eq!(of(started.id()).parent, std::process::id());
        assert!(of(started.id()).name.eq_ignore_ascii_case("ping.exe"));
    }
    started.kill().unwrap();
    started.wait().unwrap();
}
