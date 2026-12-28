use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};

use anyhow::{Context, Result, anyhow};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{Config, ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::system::LockRecover;

type Sender = mpsc::SyncSender<notify::Result<Event>>;

/// Ends a wait for the next event, with one that names no path.
#[derive(Clone, Debug)]
pub(crate) struct Waker(Weak<Sender>);

impl Waker {
    pub(crate) fn wake(&self) {
        if let Some(sender) = self.0.upgrade() {
            // Where the queue is full, nobody waits.
            let _ = sender.try_send(Ok(Event::new(EventKind::Other)));
        }
    }
}

pub(crate) struct FileWatcher {
    watcher: RecommendedWatcher,
    receiver: mpsc::Receiver<notify::Result<Event>>,
    waker: Waker,
    lost: Arc<Lost>,
    roots: BTreeMap<PathBuf, bool>,
}

#[derive(Default)]
struct Lost {
    events: AtomicBool,
    /// Linux watches every folder by itself, and one it did not tell of or
    /// had no watch left for is not watched. A watch ends where it failed and
    /// with the folder it was begun for.
    folders: AtomicBool,
    inputs: Mutex<BTreeSet<PathBuf>>,
}

impl Lost {
    /// Whether another folder stands, or none, where one of the inputs did.
    fn takes_an_input(&self, event: &Event) -> bool {
        matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        ) && {
            let inputs = self.inputs.lock_recover();
            (event.paths.iter()).any(|path| inputs.iter().any(|input| input.starts_with(path)))
        }
    }
}

/// Linux tells of every file opened for reading too: passed on, each look at a
/// changed file would be the next event.
fn pass_on(event: notify::Result<Event>, sender: &Sender, lost: &Lost) {
    let folders = match &event {
        Ok(event) if matches!(event.kind, EventKind::Access(access) if access != AccessKind::Close(AccessMode::Write)) =>
        {
            return;
        }
        Ok(event) => event.need_rescan() || lost.takes_an_input(event),
        Err(_) => true,
    };
    if folders {
        lost.folders.store(true, Ordering::Release);
        lost.events.store(true, Ordering::Release);
    }
    if let Err(mpsc::TrySendError::Full(_)) = sender.try_send(event) {
        lost.events.store(true, Ordering::Release);
    }
}

fn is_gone(error: &notify::Error) -> bool {
    match &error.kind {
        ErrorKind::PathNotFound => true,
        ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// Names the setting where Linux has no watch left for this user.
pub(crate) fn watch_error(error: notify::Error) -> anyhow::Error {
    #[cfg(target_os = "linux")]
    {
        let setting = match &error.kind {
            ErrorKind::MaxFilesWatch => Some(("max_user_watches", 1_048_576, "folders")),
            ErrorKind::Io(error) if error.raw_os_error() == Some(libc::EMFILE) => {
                Some(("max_user_instances", 1024, "programs"))
            }
            _ => None,
        };
        if let Some((setting, enough, what)) = setting {
            let limit = std::fs::read_to_string(format!("/proc/sys/fs/inotify/{setting}"))
                .ok()
                .and_then(|limit| limit.trim().parse::<u32>().ok())
                .unwrap_or_default();
            let enough = limit.saturating_mul(2).max(enough);
            return anyhow!(
                "Linux lets you watch no more {what} for changes (fs.inotify.{setting} is {limit}). Raise it: `echo fs.inotify.{setting}={enough} | sudo tee /etc/sysctl.d/90-{setting}.conf && sudo sysctl --system`"
            );
        }
    }
    anyhow!(error)
}

impl FileWatcher {
    pub(crate) fn new(capacity: usize) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let sender = Arc::new(sender);
        let waker = Waker(Arc::downgrade(&sender));
        let lost = Arc::new(Lost::default());
        let callback_lost = Arc::clone(&lost);
        let watcher = RecommendedWatcher::new(
            move |event| pass_on(event, &sender, &callback_lost),
            Config::default().with_follow_symlinks(false),
        )
        .map_err(watch_error)?;
        Ok(Self {
            watcher,
            receiver,
            waker,
            lost,
            roots: BTreeMap::new(),
        })
    }

    /// Watches a folder that is new before the caller lists it: on Linux what
    /// arrives in between would go unseen.
    pub(crate) fn cover(&mut self, directory: &Path) -> Result<()> {
        if cfg!(target_os = "linux") {
            self.watch(directory, RecursiveMode::Recursive)?;
        }
        Ok(())
    }

    /// Linux is given the folders below `root` one by one, and one that is
    /// removed meanwhile ends that, so they are walked again without it.
    fn watch(&mut self, root: &Path, mode: RecursiveMode) -> Result<()> {
        let mut outcome = self.watcher.watch(root, mode);
        for _ in 0..100 {
            if !outcome.as_ref().is_err_and(is_gone) || !root.exists() {
                break;
            }
            outcome = self.watcher.watch(root, mode);
        }
        outcome.map_err(watch_error)
    }

    /// Watches these inputs and no other, anew where the system told nothing of
    /// some folders or no longer tells of them. Windows goes on with a folder
    /// that was moved away, and only the one above it tells of that.
    pub(crate) fn set_inputs(
        &mut self,
        files: &BTreeSet<PathBuf>,
        directories: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        self.lost.inputs.lock_recover().clone_from(directories);
        let above = directories.iter().filter(|_| cfg!(windows));
        let mut roots = BTreeMap::new();
        for (input, recursive) in (files.iter().chain(above))
            .map(|path| (path.parent().unwrap_or(path.as_path()), false))
            .chain(directories.iter().map(|path| (path.as_path(), true)))
        {
            let mut root = input.to_path_buf();
            while !root.exists() {
                let Some(parent) = root.parent() else {
                    break;
                };
                root = parent.to_path_buf();
            }
            if !root.exists() {
                continue;
            }
            let recursive = recursive || root != input;
            roots
                .entry(root)
                .and_modify(|current| *current |= recursive)
                .or_insert(recursive);
        }
        let covered = roots
            .keys()
            .filter(|root| {
                roots.iter().any(|(ancestor, recursive)| {
                    let below = root.strip_prefix(ancestor).ok();
                    let is_below =
                        |path: &Path| path.iter().next().is_some_and(|name| name != "..");
                    *recursive && below.is_some_and(is_below)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        for root in covered {
            roots.remove(&root);
        }
        for (root, recursive) in &self.roots {
            if roots.get(root) != Some(recursive) {
                let _ = self.watcher.unwatch(root);
            }
        }
        let renewed = self.lost.folders.swap(false, Ordering::AcqRel);
        self.roots
            .retain(|root, recursive| !renewed && roots.get(root) == Some(recursive));
        for (root, recursive) in &roots {
            if self.roots.get(root) == Some(recursive) {
                continue;
            }
            let mode = match recursive {
                true => RecursiveMode::Recursive,
                false => RecursiveMode::NonRecursive,
            };
            self.watch(root, mode)
                .with_context(|| format!("Failed to watch {}", root.display()))?;
            self.roots.insert(root.clone(), *recursive);
        }
        Ok(())
    }

    pub(crate) fn receiver(&self) -> &mpsc::Receiver<notify::Result<Event>> {
        &self.receiver
    }

    pub(crate) fn waker(&self) -> Waker {
        self.waker.clone()
    }

    pub(crate) fn take_overflowed(&self) -> bool {
        self.lost.events.swap(false, Ordering::AcqRel)
    }

    /// Drops what was told so far, for a caller that reads all files next. Of
    /// a folder that came, Linux may not know yet, so the next `set_inputs`
    /// goes through all of them.
    pub(crate) fn skip_told(&self) {
        let is_folder = |path: &PathBuf| path.is_dir() && !path.is_symlink();
        let folders = (self.receiver.try_iter())
            .filter(|event| (event.as_ref()).is_ok_and(|event| event.paths.iter().any(is_folder)))
            .count();
        let overflowed = self.take_overflowed();
        if cfg!(target_os = "linux") && (overflowed || folders > 0) {
            self.lost.folders.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::Flag;
    use std::time::Duration;

    /// A pull that just ended still removes the copy it staged.
    #[test]
    fn a_folder_that_goes_meanwhile_ends_no_watch() {
        let folder = crate::tests::support::temp_dir("watch-going");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    std::fs::create_dir_all(folder.join("trash/game/src/shared")).unwrap();
                    std::fs::remove_dir_all(folder.join("trash")).unwrap();
                }
            });
            let mut watcher = FileWatcher::new(64).unwrap();
            let root = BTreeSet::from([folder.clone()]);
            let outcomes = (0..2000)
                .map(|_| {
                    watcher.set_inputs(&BTreeSet::new(), &BTreeSet::new())?;
                    watcher.set_inputs(&BTreeSet::new(), &root)
                })
                .collect::<Result<Vec<_>>>();
            done.store(true, Ordering::Release);
            outcomes.unwrap();
        });
    }

    #[test]
    fn a_watch_the_system_ended_begins_again() {
        let root = crate::tests::support::temp_dir("watch-ended");
        let folder = root.join("src");
        std::fs::create_dir(&folder).unwrap();
        let mut watcher = FileWatcher::new(64).unwrap();
        let inputs = (BTreeSet::new(), BTreeSet::from([folder.clone()]));
        watcher.set_inputs(&inputs.0, &inputs.1).unwrap();
        let (sender, _receiver) = mpsc::sync_channel(1);
        let failed = std::io::Error::from(std::io::ErrorKind::OutOfMemory);
        watcher.watcher.unwatch(&folder).unwrap();
        pass_on(Err(notify::Error::io(failed)), &sender, &watcher.lost);
        watcher.set_inputs(&inputs.0, &inputs.1).unwrap();
        while watcher.receiver().try_recv().is_ok() {}
        std::fs::write(folder.join("a.luau"), "return 1").unwrap();
        let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
        told.unwrap().unwrap();
    }

    #[test]
    fn a_folder_that_came_before_all_files_were_read_is_watched() {
        let root = crate::tests::support::temp_dir("watch-skipped");
        let mut watcher = FileWatcher::new(64).unwrap();
        let inputs = (BTreeSet::new(), BTreeSet::from([root.clone()]));
        watcher.set_inputs(&inputs.0, &inputs.1).unwrap();
        let folder = root.join("new");
        std::fs::create_dir(&folder).unwrap();
        let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
        let (sender, receiver) = mpsc::sync_channel(4);
        sender.send(told.unwrap()).unwrap();
        let receiver = std::mem::replace(&mut watcher.receiver, receiver);
        watcher.skip_told();
        assert!(watcher.receiver().try_recv().is_err());
        assert_eq!(
            watcher.lost.folders.load(Ordering::Acquire),
            cfg!(target_os = "linux")
        );
        watcher.receiver = receiver;
        watcher.set_inputs(&inputs.0, &inputs.1).unwrap();
        assert!(!watcher.lost.folders.load(Ordering::Acquire));
        watcher.skip_told();
        std::fs::write(folder.join("a.luau"), "return 1").unwrap();
        let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
        told.unwrap().unwrap();
    }

    #[test]
    fn a_wait_for_events_can_be_ended() {
        let watcher = FileWatcher::new(1).unwrap();
        let waker = watcher.waker();
        waker.wake();
        waker.wake();
        let woken = watcher.receiver().recv_timeout(Duration::from_secs(10));
        assert!(woken.unwrap().unwrap().paths.is_empty());
        assert!(watcher.receiver().try_recv().is_err());
        assert!(!watcher.take_overflowed());
        drop(watcher);
        waker.wake();
    }

    #[test]
    fn reading_a_watched_file_wakes_nobody() {
        let root = crate::tests::support::temp_dir("watch-reads");
        let folder = root.join("src");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.luau");
        std::fs::write(&file, "return 1").unwrap();
        let mut watcher = FileWatcher::new(64).unwrap();
        watcher
            .set_inputs(&BTreeSet::new(), &BTreeSet::from([folder.clone()]))
            .unwrap();
        while watcher
            .receiver()
            .recv_timeout(Duration::from_millis(300))
            .is_ok()
        {}
        std::fs::read(&file).unwrap();
        let woken = watcher.receiver().recv_timeout(Duration::from_millis(300));
        assert!(woken.is_err(), "{woken:?}");
        std::fs::write(&file, "return 2").unwrap();
        watcher
            .receiver()
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
    }

    #[test]
    fn what_the_system_lost_asks_for_a_scan_and_new_watches() {
        let dropped = || Event::new(EventKind::Other).set_flag(Flag::Rescan);
        let edit = || Event::new(EventKind::Modify(ModifyKind::Any));
        for (event, queued, events, folders) in [
            (Ok(edit()), 0, false, false),
            (Ok(edit()), 1, true, false),
            (Ok(dropped()), 0, true, true),
            (
                Err(notify::Error::new(ErrorKind::MaxFilesWatch)),
                0,
                true,
                true,
            ),
        ] {
            let (sender, receiver) = mpsc::sync_channel(1);
            for _ in 0..queued {
                sender.try_send(Ok(edit())).unwrap();
            }
            let lost = Lost::default();
            pass_on(event, &sender, &lost);
            assert_eq!(lost.events.load(Ordering::Acquire), events);
            assert_eq!(lost.folders.load(Ordering::Acquire), folders);
            assert!(receiver.try_recv().is_ok());
        }
    }
}
