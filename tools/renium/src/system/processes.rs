//! The programs that run on this computer.
use anyhow::{Context, Result, bail};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;

pub(crate) struct Process {
    pub(crate) pid: u32,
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
/// and at which words of an entry the process, its parent and its name stand.
struct Listing {
    class: i32,
    bytes: usize,
    pid: usize,
    parent: usize,
    name: usize,
}

/// Without their threads, which takes a hundredth of the time. Only newer
/// versions of Windows have it, and none documents it.
const BRIEF: Listing = Listing {
    class: 252,
    bytes: 1 << 17,
    pid: 1,
    parent: 2,
    name: 4,
};

const FULL: Listing = Listing {
    class: SystemProcessInformation,
    bytes: 1 << 21,
    pid: 10,
    parent: 11,
    name: 7,
};

pub(crate) fn running() -> Result<Vec<Process>> {
    static NO_BRIEF: AtomicBool = AtomicBool::new(false);
    if !NO_BRIEF.load(Ordering::Relaxed) {
        if let Ok(running) = BRIEF.read() {
            return Ok(running);
        }
        NO_BRIEF.store(true, Ordering::Relaxed);
    }
    FULL.read()
}

impl Listing {
    fn read(&self) -> Result<Vec<Process>> {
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
    fn entries(&self, told: &[u64]) -> Option<Vec<Process>> {
        let unit = |at: usize| Some((told.get(at / 4)? >> (at % 4 * 16)) as u16);
        let mut running = Vec::new();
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
            running.push(Process {
                pid: word(self.pid)? as u32,
                parent: word(self.parent)? as u32,
                name,
            });
            match word(0)? as u32 as usize / 8 {
                0 => break,
                next => at += next,
            }
        }
        let own = std::process::id();
        running
            .iter()
            .any(|process| process.pid == own)
            .then_some(running)
    }
}

#[test]
fn both_listings_name_this_program_and_who_started_it() {
    let mut started = crate::tests::support::sleeper();
    let own = std::env::current_exe().unwrap();
    let own = own.file_name().unwrap().to_string_lossy();
    let mut listings = vec![running().unwrap(), FULL.read().unwrap()];
    listings.extend(BRIEF.read());
    for running in listings {
        let of = |pid| running.iter().find(|process| process.pid == pid).unwrap();
        assert_eq!(of(std::process::id()).name, own);
        assert_eq!(of(started.id()).parent, std::process::id());
        assert!(of(started.id()).name.eq_ignore_ascii_case("ping.exe"));
    }
    started.kill().unwrap();
    started.wait().unwrap();
}
