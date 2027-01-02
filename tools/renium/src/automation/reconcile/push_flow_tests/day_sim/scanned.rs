//! Days while another program holds each file that was just written, as a virus
//! scan does.

use super::*;
use notify::Watcher;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What looks into the files that a command writes, until it is dropped.
pub(super) struct Scan {
    /// Held by a look, and whether looks go on.
    turn: Arc<(Mutex<()>, AtomicBool)>,
    _watcher: notify::RecommendedWatcher,
}

impl Scan {
    fn of(root: &Path) -> Result<Self> {
        const HELD_FOR: Duration = Duration::from_millis(15);
        const SHARE_READ: u32 = 1;
        let turn = Arc::new((Mutex::new(()), AtomicBool::new(true)));
        let (sender, written) = std::sync::mpsc::channel::<PathBuf>();
        let on = turn.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                for path in event.into_iter().flat_map(|event| event.paths) {
                    if on.1.load(Ordering::Acquire) {
                        let _ = sender.send(path);
                    }
                }
            })?;
        watcher.watch(root, notify::RecursiveMode::Recursive)?;
        // Nobody else writes, moves or deletes what it has open.
        let mut look = fs::OpenOptions::new();
        look.read(true).share_mode(SHARE_READ);
        let scans = turn.clone();
        std::thread::spawn(move || {
            while let Ok(first) = written.recv() {
                let _turn = scans.0.lock_recover();
                if !scans.1.load(Ordering::Acquire) {
                    continue;
                }
                let paths = std::iter::once(first).chain(written.try_iter());
                let held = paths.filter_map(|path| look.open(path).ok());
                let held = held.collect::<Vec<_>>();
                std::thread::sleep(HELD_FOR);
                drop(held);
            }
        });
        Ok(Self {
            turn,
            _watcher: watcher,
        })
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.turn.1.store(false, Ordering::Release);
        drop(self.turn.0.lock_recover());
    }
}

thread_local! {
    static SCANNED: Cell<bool> = const { Cell::new(false) };
}

/// The scan beside a day of this thread, if it has one.
pub(super) fn scan_of(root: &Path) -> Result<Option<Scan>> {
    SCANNED.get().then(|| Scan::of(root)).transpose()
}

#[test]
fn a_scan_of_what_was_just_written_ends_no_pull_or_push() {
    run_seeds_and(12, &[], |seed, log| {
        SCANNED.set(true);
        let _after = crate::system::files::OnDrop::new(|| SCANNED.set(false));
        run_day(seed, [false; 4], log).map_err(|error| told(&error))
    });
}
