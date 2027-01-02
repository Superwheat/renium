//! What the programs of Windows take of the graphics card.
use super::load::most;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::w;

/// How much of the graphics card others have to take to be told, in percent.
const TOLD: f64 = 10.0;

/// What each engine of a graphics card did for each program since it was opened.
pub(super) struct Counter {
    query: isize,
    counter: isize,
}

impl Counter {
    pub(super) fn open() -> Option<Self> {
        let mut query = 0;
        // SAFETY: the handle is written where it points to.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let mut opened = Self { query, counter: 0 };
        let path = w!("\\GPU Engine(*)\\Utilization Percentage");
        // SAFETY: the query is open until `opened` is dropped, and the path ends
        // with a zero.
        let counts = unsafe {
            PdhAddEnglishCounterW(query, path, 0, &mut opened.counter) == 0
                && PdhCollectQueryData(query) == 0
        };
        counts.then_some(opened)
    }

    pub(super) fn others(self, own: &[u32]) -> Option<String> {
        let mut took = Vec::<(u32, f64)>::new();
        for (engine, percent) in self.read()? {
            let mut parts = engine.split('_');
            let pid = parts.nth(1)?.parse().ok()?;
            if !own.contains(&pid) && !engine.contains("Video") && percent > 0.0 {
                took.push((pid, percent));
            }
        }
        // A program is told by the engine that it keeps busiest.
        took.sort_by(|a, b| (a.0, b.1).partial_cmp(&(b.0, a.1)).expect("numbers"));
        took.dedup_by_key(|(pid, _)| *pid);
        let all = took.iter().map(|(_, percent)| percent).sum::<f64>();
        let running = super::processes::running().ok()?;
        let name = |pid: u32| {
            let process = running.iter().find(|process| process.pid == pid);
            process.map_or("an ended program".to_owned(), |process| {
                process.name.clone()
            })
        };
        let names = most(took.into_iter().map(|(pid, percent)| (name(pid), percent)));
        let names = names.iter().filter(|(_, percent)| *percent >= 1.0);
        let names = names.map(|(name, percent)| format!("{name} {percent:.0}%"));
        (all >= TOLD).then(|| {
            format!(
                "other programs took {:.0}% of the graphics card: {}",
                all.min(100.0),
                Vec::from_iter(names).join(", ")
            )
        })
    }

    /// The name of each engine of each program with how busy it was, in percent.
    fn read(&self) -> Option<Vec<(String, f64)>> {
        let (mut bytes, mut count) = (0, 0);
        let read = |bytes: &mut u32, count: &mut u32, into| {
            // SAFETY: the counter is open, and `into` has room for `bytes`.
            unsafe {
                PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, bytes, count, into)
            }
        };
        // SAFETY: the query is open.
        if unsafe { PdhCollectQueryData(self.query) } != 0
            || read(&mut bytes, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA
        {
            return None;
        }
        let mut told = vec![0u64; (bytes as usize).div_ceil(8)];
        let items = told.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if read(&mut bytes, &mut count, items) != 0 {
            return None;
        }
        // SAFETY: Windows wrote `count` items to the front of the buffer, each with
        // a name in the same buffer that ends with a zero and a value as asked.
        let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
        let read = items.iter().map(|item| unsafe {
            let length = (0..).take_while(|at| *item.szName.add(*at) != 0).count();
            let name = std::slice::from_raw_parts(item.szName, length);
            let percent = item.FmtValue.Anonymous.doubleValue;
            (String::from_utf16_lossy(name), percent)
        });
        Some(read.collect())
    }
}

#[test]
fn the_graphics_card_is_asked_and_let_go_of() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let test = "system::card::the_graphics_card_is_asked_and_let_go_of";
    if crate::tests::support::is_wine() || !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    let handles = || {
        let mut count = 0;
        // SAFETY: the count is written where it points to.
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        count
    };
    let open = || Counter::open().unwrap();
    println!("{:?}", open().read().map(|told| told.len()));
    let before = handles();
    for _ in 0..20 {
        open();
    }
    println!("{before} {}", handles());
    assert!(handles() < before + 20);
}

impl Drop for Counter {
    fn drop(&mut self) {
        // SAFETY: the query was opened and is not used after this.
        unsafe { PdhCloseQuery(self.query) };
    }
}
