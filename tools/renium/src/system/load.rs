//! What the programs on this computer take of its processors and graphics card.
use std::collections::HashMap;
use std::time::Instant;

#[cfg(windows)]
use super::processes::busy;

/// How much of the processors, and of the graphics card, others have to take to
/// be told.
const TOLD: f64 = 0.1;
const NAMED: usize = 3;

struct Program {
    name: String,
    /// The seconds of a processor it has taken since it started.
    seconds: f64,
}

pub(crate) struct Load {
    at: Instant,
    programs: HashMap<u32, Program>,
    busy: Option<f64>,
    /// The processors that what is measured is held on.
    on: Option<Vec<usize>>,
    #[cfg(windows)]
    card: Option<super::card::Counter>,
}

impl Load {
    pub(crate) fn now(on: Option<Vec<usize>>) -> Self {
        Self {
            #[cfg(windows)]
            card: super::card::Counter::open(),
            at: Instant::now(),
            busy: busy(on.as_deref()),
            on,
            programs: programs(),
        }
    }

    /// What programs other than `own` have taken since then, when it is enough to
    /// slow down the others.
    pub(crate) fn others(self, own: &[u32]) -> Option<String> {
        let passed = self.at.elapsed().as_secs_f64();
        let cores = match &self.on {
            Some(on) => on.len(),
            None => std::thread::available_parallelism().ok()?.get(),
        } as f64;
        let since = |(pid, program): (u32, Program)| {
            let before = (self.programs.get(&pid)).filter(|before| before.name == program.name);
            let before = before.map_or(0.0, |before| before.seconds);
            (pid, program.name, (program.seconds - before) / passed)
        };
        let ran = Vec::from_iter(programs().into_iter().map(since));
        let all = self
            .busy
            .zip(busy(self.on.as_deref()))
            .map(|(then, now)| (now - then) / passed);
        #[cfg(windows)]
        let card = self.card.and_then(|card| card.others(own));
        #[cfg(not(windows))]
        let card = None;
        let told = match (self.on, all) {
            (Some(_), Some(all)) => told_beside(ran, all, own, cores),
            _ => told(ran, all, own, cores),
        };
        let told = told.into_iter().chain(card);
        let told = Vec::from_iter(told);
        (!told.is_empty()).then(|| told.join("; "))
    }
}

/// The processors that others took, by the time of each program and of `all`.
fn told(ran: Vec<(u32, String, f64)>, all: Option<f64>, own: &[u32], cores: f64) -> Option<String> {
    let known: f64 = ran.iter().map(|(.., took)| took).sum();
    let (own, others): (Vec<_>, Vec<_>) = ran
        .into_iter()
        .partition(|(pid, name, _)| own.contains(pid) || name == "wineserver");
    let own: f64 = own.iter().map(|(.., took)| took).sum();
    let all = all.unwrap_or(known).max(known);
    if all - own < cores * TOLD {
        return None;
    }
    let mut names = most(others.into_iter().map(|(_, name, took)| (name, took)));
    names.retain(|(_, took)| *took >= 0.1);
    // Those that ended meanwhile are in no list any more.
    names.push(("programs that ended".to_owned(), all - known));
    let names = names.iter().filter(|(_, took)| *took >= 0.1);
    let names = names.map(|(name, took)| format!("{name} {took:.1}"));
    Some(format!(
        "other programs took {:.1} of the {cores} processors: {}",
        (all - own).min(cores),
        Vec::from_iter(names).join(", ")
    ))
}

/// The same where `own` has only some of the processors, of which `all` tells.
fn told_beside(ran: Vec<(u32, String, f64)>, all: f64, own: &[u32], cores: f64) -> Option<String> {
    let (own, others): (Vec<_>, Vec<_>) = ran.into_iter().partition(|(pid, ..)| own.contains(pid));
    let took = all - own.iter().map(|(.., took)| took).sum::<f64>();
    let mut names = most(others.into_iter().map(|(_, name, took)| (name, took)));
    names.retain(|(_, took)| *took >= 0.1);
    let names = names.iter().map(|(name, took)| format!("{name} {took:.1}"));
    (took >= cores * TOLD).then(|| {
        format!(
            "other programs took {took:.1} of the {cores} processors that Studio was held on; most on the whole computer: {}",
            Vec::from_iter(names).join(", ")
        )
    })
}

/// The names that took most, each of all its processes.
pub(super) fn most(took: impl Iterator<Item = (String, f64)>) -> Vec<(String, f64)> {
    let mut sums = HashMap::<String, f64>::new();
    for (name, took) in took {
        *sums.entry(name).or_default() += took;
    }
    let mut sums = Vec::from_iter(sums);
    sums.sort_by(|a, b| b.1.total_cmp(&a.1));
    sums.truncate(NAMED);
    sums
}

#[cfg(windows)]
fn programs() -> HashMap<u32, Program> {
    let running = super::processes::with_use().unwrap_or_default();
    // Process 0 is what the processors do while nothing runs.
    let running = running.into_iter().filter(|(process, _)| process.pid != 0);
    running
        .map(|(process, used)| {
            let (name, seconds) = (process.name, used.seconds);
            (process.pid, Program { name, seconds })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn programs() -> HashMap<u32, Program> {
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let read = |entry: std::fs::DirEntry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        let (name, rest) = stat.split_once('(')?.1.rsplit_once(')')?;
        let times = rest.split_whitespace().skip(11).take(2);
        let seconds = times
            .map_while(|time| time.parse::<f64>().ok())
            .sum::<f64>()
            / ticks();
        // The kernel names what each of its threads works on.
        let name = name.split('/').next()?.to_owned();
        Some((pid, Program { name, seconds }))
    };
    processes.filter_map(read).collect()
}

#[cfg(target_os = "linux")]
fn ticks() -> f64 {
    // SAFETY: sysconf only reads.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }
}

/// The seconds that all processors together have worked, or these of them.
#[cfg(target_os = "linux")]
fn busy(on: Option<&[usize]>) -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let worked = |line: &str| {
        let (name, times) = line.split_once(' ')?;
        let number = name.strip_prefix("cpu")?;
        match on {
            None => number.is_empty(),
            Some(on) => on.contains(&number.parse().ok()?),
        }
        .then_some(())?;
        let times = times.split_whitespace();
        let times = Vec::from_iter(times.map_while(|time| time.parse::<f64>().ok()));
        // User, nice and system, then idle and what waits for a disk, then interrupts.
        let worked = times.iter().take(3).chain(times.iter().skip(5).take(3));
        Some(worked.sum::<f64>())
    };
    Some(stat.lines().filter_map(worked).sum::<f64>() / ticks())
}

#[cfg(target_os = "macos")]
fn programs() -> HashMap<u32, Program> {
    let mut list = std::process::Command::new("/bin/ps");
    let listed = list.args(["-axo", "pid=,time=,comm="]).output();
    let listed = listed.map(|listed| listed.stdout).unwrap_or_default();
    let read = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (time, name) = rest.trim_start().split_once(' ')?;
        let (minutes, seconds) = time.rsplit_once(':')?;
        let seconds = minutes.parse::<f64>().ok()? * 60.0 + seconds.parse::<f64>().ok()?;
        let name = name.rsplit('/').next()?.trim().to_owned();
        Some((pid.parse().ok()?, Program { name, seconds }))
    };
    String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(read)
        .collect()
}

#[cfg(target_os = "macos")]
fn busy(_: Option<&[usize]>) -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn others_are_named_when_they_take_much_of_the_processors() {
        let ran = |other: f64| {
            [
                (1, "game", 3.0),
                (2, "render", other),
                (3, "render", 1.0),
                (4, "mail", 0.02),
            ]
            .map(|(pid, name, took)| (pid, name.to_owned(), took))
            .to_vec()
        };
        assert!(told(ran(0.2), None, &[1], 16.0).is_none());
        assert_eq!(
            told(ran(4.0), Some(10.5), &[1], 16.0).as_deref(),
            Some(
                "other programs took 7.5 of the 16 processors: render 5.0, programs that ended 2.5"
            )
        );
        // Both clocks are read one after the other.
        assert_eq!(
            told(ran(15.0), Some(19.5), &[1], 16.0).as_deref(),
            Some(
                "other programs took 16.0 of the 16 processors: render 16.0, programs that ended 0.5"
            )
        );
    }

    #[test]
    fn others_count_only_where_a_held_program_runs() {
        let ran = |other: f64| {
            let ran = [(1, "game", 3.0), (2, "render", other)];
            Vec::from(ran.map(|(pid, name, took)| (pid, name.to_owned(), took)))
        };
        assert_eq!(told_beside(ran(14.0), 3.2, &[1], 16.0), None);
        assert_eq!(
            told_beside(ran(14.0), 5.5, &[1], 16.0).as_deref(),
            Some(
                "other programs took 2.5 of the 16 processors that Studio was held on; most on the whole computer: render 14.0"
            )
        );
    }

    #[test]
    fn the_time_of_a_program_grows_while_it_works() {
        let own = || programs().remove(&std::process::id()).unwrap();
        let (before, all) = (own(), busy(None));
        let until = Instant::now() + std::time::Duration::from_millis(300);
        while Instant::now() < until {}
        let after = own();
        assert!(!after.name.is_empty() && after.name == before.name);
        assert!((0.01..60.0).contains(&(after.seconds - before.seconds)));
        assert!(all.is_none_or(|all| busy(None).unwrap() > all));
        assert!(!programs().contains_key(&0));
        assert_eq!(all.is_none(), cfg!(target_os = "macos"));
        if let Some(all) = busy(None) {
            let one = busy(Some(&[0])).unwrap();
            assert!(0.0 < one && one <= all, "{one} of {all}");
        }
    }
}
