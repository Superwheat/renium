//! Which programs hold the memory of this computer.

pub(crate) struct Holder {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) bytes: u64,
}

/// Every program with what it holds for itself, or, where Windows runs out of
/// what it can promise, with what it was `promised`.
#[cfg(windows)]
pub(crate) fn holders(promised: bool) -> Vec<Holder> {
    let running = super::processes::with_use().unwrap_or_default();
    let holder = |(process, used): (super::processes::Process, super::processes::Used)| {
        let name = match process.name.rsplit_once('.') {
            Some((name, end)) if end.eq_ignore_ascii_case("exe") => name.to_owned(),
            _ => process.name,
        };
        Holder {
            pid: process.pid,
            name,
            bytes: if promised { used.promised } else { used.held },
        }
    };
    let running = running.into_iter().filter(|(process, _)| process.pid != 0);
    running.map(holder).collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn holders(_promised: bool) -> Vec<Holder> {
    // SAFETY: sysconf only reads.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let read = |entry: std::fs::DirEntry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let sizes = std::fs::read_to_string(entry.path().join("statm")).ok()?;
        let mut sizes = sizes.split(' ').skip(1).map_while(|size| size.parse().ok());
        let (resident, shared): (u64, u64) = (sizes.next()?, sizes.next()?);
        let bytes = resident.saturating_sub(shared) * page;
        if bytes == 0 {
            return None;
        }
        let name = std::fs::read_to_string(entry.path().join("comm")).ok()?;
        let name = name.trim_end().trim_end_matches(".exe").to_owned();
        Some(Holder { pid, name, bytes })
    };
    processes.filter_map(read).collect()
}

/// Those of this user: macOS tells nobody else's.
#[cfg(target_os = "macos")]
pub(crate) fn holders(_promised: bool) -> Vec<Holder> {
    let mut pids = vec![0i32; 1 << 14];
    // SAFETY: the kernel writes no more than the size it is given.
    let count = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            size_of_val(&pids[..]) as libc::c_int,
        )
    };
    pids.truncate(usize::try_from(count).unwrap_or_default());
    let read = |pid: i32| {
        let pid = u32::try_from(pid).ok().filter(|pid| *pid != 0)?;
        let bytes = footprint(pid)?;
        let info = crate::daemon::process_info(pid)?;
        let name = info.pbi_name.iter().take_while(|letter| **letter != 0);
        let name = Vec::from_iter(name.map(|letter| *letter as u8));
        let name = String::from_utf8_lossy(&name).into_owned();
        Some(Holder { pid, name, bytes })
    };
    pids.into_iter().filter_map(read).collect()
}

/// What Activity Monitor calls the memory of a process.
#[cfg(target_os = "macos")]
pub(crate) fn footprint(pid: u32) -> Option<u64> {
    // SAFETY: the structure is plain numbers, of the version that is asked for.
    unsafe {
        let mut usage: libc::rusage_info_v2 = std::mem::zeroed();
        let pid = libc::c_int::try_from(pid).ok()?;
        let out = (&raw mut usage).cast();
        let asked = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, out);
        (asked == 0).then_some(usage.ri_phys_footprint)
    }
}

#[test]
fn a_program_holds_what_it_has_written_to() {
    let test = "system::held::a_program_holds_what_it_has_written_to";
    if crate::tests::support::is_wine() || !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    let own = |promised| {
        let mut holders = holders(promised).into_iter();
        holders.find(|holder| holder.pid == std::process::id())
    };
    let kinds = [false, true].map(|promised| {
        let before = own(promised).unwrap();
        assert!(!before.name.is_empty() && !before.name.ends_with(".exe"));
        assert!(!before.name.contains('\0'), "{:?}", before.name);
        (promised, before.bytes)
    });
    let mut taken = std::hint::black_box(Vec::with_capacity(256 << 20));
    for written in [false, true] {
        if written {
            taken.resize(256 << 20, 1u8);
        }
        for (promised, before) in kinds {
            let counts = written || promised && cfg!(windows);
            let expected = if counts { 200..400 } else { 0..50 };
            let grown = own(promised).unwrap().bytes.saturating_sub(before) >> 20;
            assert!(
                expected.contains(&grown),
                "{promised}, {written}: {grown} MB of 256 were seen"
            );
        }
    }
    drop(std::hint::black_box(taken));
    assert!(holders(false).iter().all(|holder| holder.pid != 0));
    #[cfg(target_os = "macos")]
    assert_eq!(footprint(i32::MAX as u32), None);
}
