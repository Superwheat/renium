use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{Config, ErrorKind, Event, EventKind, PathOp, RecommendedWatcher, Watcher};

use crate::system::LockRecover;
use crate::system::files::{canonical_path, path_key};
use crate::system::listing::Listing;

type Sender = mpsc::SyncSender<notify::Result<Event>>;

/// Ends a wait for the next event, with one that names no path.
#[derive(Clone, Debug)]
pub(crate) struct Waker {
    sender: Weak<Sender>,
    #[cfg(target_os = "macos")]
    marks: Weak<MarkFolder>,
}

impl Waker {
    pub(crate) fn wake(&self) {
        if let Some(sender) = self.sender.upgrade() {
            // Where the queue is full, nobody waits.
            let _ = sender.try_send(Ok(Event::new(EventKind::Other)));
        }
    }

    /// Puts `mark` behind the events so far, as the tracker of one that names
    /// no path. Whether the queue took it, or a Mac will tell of it.
    pub(crate) fn mark(&self, mark: usize) -> bool {
        #[cfg(target_os = "macos")]
        if (self.marks.upgrade()).is_some_and(|folder| folder.write(mark)) {
            return true;
        }
        (self.sender.upgrade()).is_some_and(|sender| sender.try_send(Ok(marked(mark))).is_ok())
    }
}

fn marked(mark: usize) -> Event {
    Event::new(EventKind::Other).set_tracker(mark)
}

/// A Mac tells of a file up to a few tenths of a second after it was saved, in
/// the order in which files were, and of some at once out of order where the watch
/// began anew. So a mark is a file in this folder, and another one as soon as the
/// system told of that. Before the folder is watched, nothing would tell of it.
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct MarkFolder(PathBuf, AtomicBool);

#[cfg(target_os = "macos")]
impl MarkFolder {
    const SECOND: &str = "second";

    fn new() -> Self {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let temp = std::env::temp_dir();
        let temp = canonical_path(&temp).unwrap_or(temp);
        let folder = temp.join(format!("renium-marks-{}-{count}", std::process::id()));
        Self(folder, AtomicBool::new(false))
    }

    fn is_there(&self) -> bool {
        std::fs::create_dir_all(&self.0).is_ok()
    }

    fn write(&self, mark: usize) -> bool {
        self.1.load(Ordering::Acquire)
            && self.is_there()
            && std::fs::write(self.0.join(mark.to_string()), "1").is_ok()
    }

    /// Whether `event` is of this folder, whose mark goes on to the queue once.
    fn takes(&self, event: &Event, sender: &Sender) -> bool {
        let Some(path) = (event.paths.first()).filter(|path| path.starts_with(&self.0)) else {
            return false;
        };
        let mark = path
            .file_stem()
            .and_then(|mark| mark.to_str()?.parse().ok());
        if let Some(mark) = mark.filter(|_| path.exists()) {
            let is_done = match path.extension() {
                Some(_) => sender.try_send(Ok(marked(mark))).is_ok(),
                None => std::fs::write(path.with_extension(Self::SECOND), "1").is_ok(),
            };
            if is_done {
                let _ = std::fs::remove_file(path);
            }
        }
        true
    }

    /// Has the system tell again of the marks that did not come through.
    fn tell_again(&self) {
        for mark in (std::fs::read_dir(&self.0).into_iter().flatten()).flatten() {
            let _ = std::fs::write(mark.path(), "1");
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MarkFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct FileWatcher {
    watcher: RecommendedWatcher,
    receiver: mpsc::Receiver<notify::Result<Event>>,
    waker: Waker,
    lost: Arc<Lost>,
    #[cfg(target_os = "macos")]
    marks: Arc<MarkFolder>,
    roots: BTreeMap<PathBuf, bool>,
    /// The links below each folder of the inputs, and where they lead.
    links: BTreeMap<PathBuf, BTreeMap<PathBuf, PathBuf>>,
}

#[derive(Default)]
struct Lost {
    events: AtomicBool,
    /// Linux watches every folder by itself, and one it did not tell of or
    /// had no watch left for is not watched. A watch ends where it failed and
    /// with the folder it was begun for.
    folders: AtomicBool,
    inputs: Mutex<BTreeSet<PathBuf>>,
    /// What came or went since `take_overflowed`, which looks at it: Windows
    /// gives the next events before these are dealt with, and with a look at
    /// the disk for each of them that would never end.
    moved: Mutex<Vec<PathBuf>>,
    /// The links that lead to a file or folder, by its `path_key`.
    links: Mutex<HashMap<String, Vec<PathBuf>>>,
}

impl Lost {
    /// Whether another folder stands, or none, where one of the inputs did.
    fn takes_an_input(&self, event: &Event) -> bool {
        matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        ) && {
            (self.moved.lock_recover()).extend_from_slice(&event.paths);
            let inputs = self.inputs.lock_recover();
            (event.paths.iter()).any(|path| inputs.iter().any(|input| input.starts_with(path)))
        }
    }

    /// The places below links of what an event names where it really is.
    fn behind_links(&self, event: &Event) -> Vec<PathBuf> {
        let links = self.links.lock_recover();
        let mut places = Vec::new();
        for path in event.paths.iter().filter(|_| !links.is_empty()) {
            for above in path.ancestors() {
                let below = path.strip_prefix(above).unwrap_or(path);
                for link in links.get(&path_key(above)).into_iter().flatten() {
                    places.push(match below.as_os_str().is_empty() {
                        true => link.clone(),
                        false => link.join(below),
                    });
                }
            }
        }
        places
    }
}

/// Linux tells of every file opened for reading too: passed on, each look at a
/// changed file would be the next event.
fn pass_on(mut event: notify::Result<Event>, sender: &Sender, lost: &Lost) {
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
    if let Ok(event) = &mut event {
        event.paths.extend(lost.behind_links(event));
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

/// Why a change of what is watched failed, the one it was, and those after it.
type Refused = (notify::Error, Option<PathOp>, Vec<PathOp>);

/// Has `update` make the `changes`. Linux is given the folders below each one by
/// one, and one that is removed meanwhile ends that, so they are walked again
/// without it.
fn apply_all(
    mut changes: Vec<PathOp>,
    mut update: impl FnMut(Vec<PathOp>) -> Option<Refused>,
) -> Result<()> {
    let mut tries = 0;
    while let Some((source, origin, remaining)) = update(changes) {
        changes = remaining;
        match origin {
            Some(PathOp::Unwatch(_)) => {}
            Some(change) if is_gone(&source) && change.as_path().exists() && tries < 100 => {
                tries += 1;
                changes.insert(0, change);
            }
            Some(change) => {
                let root = change.as_path().display().to_string();
                return Err(watch_error(source).context(format!("Failed to watch {root}")));
            }
            None => return Err(watch_error(source)),
        }
    }
    Ok(())
}

impl FileWatcher {
    pub(crate) fn new(capacity: usize) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let sender = Arc::new(sender);
        #[cfg(target_os = "macos")]
        let marks = Arc::new(MarkFolder::new());
        let waker = Waker {
            sender: Arc::downgrade(&sender),
            #[cfg(target_os = "macos")]
            marks: Arc::downgrade(&marks),
        };
        let lost = Arc::new(Lost::default());
        let callback_lost = Arc::clone(&lost);
        #[cfg(target_os = "macos")]
        let callback_marks = Arc::clone(&marks);
        let watcher = RecommendedWatcher::new(
            move |event: notify::Result<Event>| {
                #[cfg(target_os = "macos")]
                if (event.as_ref()).is_ok_and(|event| callback_marks.takes(event, &sender)) {
                    return;
                }
                pass_on(event, &sender, &callback_lost)
            },
            Config::default().with_follow_symlinks(false),
        )
        .map_err(watch_error)?;
        Ok(Self {
            watcher,
            receiver,
            waker,
            lost,
            #[cfg(target_os = "macos")]
            marks,
            roots: BTreeMap::new(),
            links: BTreeMap::new(),
        })
    }

    /// Watches a folder that is new before the caller lists it: on Linux what
    /// arrives in between would go unseen.
    pub(crate) fn cover(&mut self, directory: &Path) -> Result<()> {
        if cfg!(target_os = "linux") {
            self.watch(vec![PathOp::watch_recursive(directory)])?;
        }
        Ok(())
    }

    /// All at once, as a Mac begins its watch of all folders anew each time.
    fn watch(&mut self, changes: Vec<PathOp>) -> Result<()> {
        apply_all(changes, |changes| {
            let refused = self.watcher.update_paths(changes).err()?;
            Some((refused.source, refused.origin, refused.remaining))
        })
    }

    /// Watches these inputs and no other, with what the links in them lead to,
    /// anew where the system told nothing of some folders or no longer tells of
    /// them. Windows goes on with a folder that was moved away, and only the one
    /// above it tells of that.
    pub(crate) fn set_inputs(
        &mut self,
        files: &BTreeSet<PathBuf>,
        directories: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        self.lost.inputs.lock_recover().clone_from(directories);
        let above = directories.iter().filter(|_| cfg!(windows));
        let inputs = (files.iter().chain(above))
            .map(|path| (path.parent().unwrap_or(path).to_path_buf(), false))
            .chain(directories.iter().map(|path| (path.clone(), true)));
        let inputs = inputs.collect::<Vec<_>>();
        let renewed = self.lost.folders.swap(false, Ordering::AcqRel);
        (self.links).retain(|folder, _| !renewed && directories.contains(folder));
        self.watch_only(&inputs, renewed)?;
        let mut found = false;
        for folder in directories {
            let is_above = |above: &PathBuf| above != folder && folder.starts_with(above);
            if self.links.contains_key(folder) || directories.iter().any(is_above) {
                continue;
            }
            let links = Listing::anew(folder).followed().into_iter();
            let links = links.filter_map(|link| Some((link.clone(), canonical_path(&link).ok()?)));
            let links = links.collect::<BTreeMap<_, _>>();
            found |= !links.is_empty();
            self.links.insert(folder.clone(), links);
        }
        if found {
            self.watch_only(&inputs, false)?;
        }
        let mut places = HashMap::<_, Vec<_>>::new();
        for (link, real) in self.links.values().flatten() {
            places.entry(path_key(real)).or_default().push(link.clone());
        }
        *self.lost.links.lock_recover() = places;
        Ok(())
    }

    /// Watches these files and folders, a folder with all in it where that is
    /// said, and what the known links in them lead to. Those watched already are
    /// watched anew where that is `renewed`.
    fn watch_only(&mut self, inputs: &[(PathBuf, bool)], renewed: bool) -> Result<()> {
        let real = self
            .links
            .values()
            .flatten()
            .map(|(_, real)| match real.is_dir() {
                true => (real.clone(), true),
                false => (real.parent().unwrap_or(real).to_path_buf(), false),
            });
        let mut roots = BTreeMap::new();
        for (input, recursive) in inputs.iter().cloned().chain(real) {
            let mut root = input.clone();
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
        #[cfg(target_os = "macos")]
        if self.marks.is_there() {
            roots.insert(self.marks.0.clone(), false);
        }
        let changes = self.changes_to(&roots, renewed);
        self.watch(changes)?;
        self.roots = roots;
        #[cfg(target_os = "macos")]
        {
            let watched = self.roots.contains_key(&self.marks.0);
            self.marks.1.store(watched, Ordering::Release);
            self.marks.tell_again();
        }
        Ok(())
    }

    /// What makes the watched folders be `roots`. Those that stay are all that
    /// is known as watched until it is done.
    fn changes_to(&mut self, roots: &BTreeMap<PathBuf, bool>, renewed: bool) -> Vec<PathOp> {
        let gone =
            (self.roots.iter()).filter(|(root, recursive)| roots.get(*root) != Some(*recursive));
        let mut changes = gone
            .map(|(root, _)| PathOp::unwatch(root))
            .collect::<Vec<_>>();
        self.roots
            .retain(|root, recursive| !renewed && roots.get(root) == Some(recursive));
        let new = (roots.iter()).filter(|(root, _)| !self.roots.contains_key(*root));
        changes.extend(new.map(|(root, recursive)| match recursive {
            true => PathOp::watch_recursive(root),
            false => PathOp::watch_non_recursive(root),
        }));
        changes
    }

    /// The next event. Windows ends a wait for one at a tick of its clock, of
    /// which there is one in 16 ms, and a sleep when it is due.
    pub(crate) fn next_within(
        &self,
        limit: Duration,
    ) -> std::result::Result<notify::Result<Event>, mpsc::RecvTimeoutError> {
        const TICK: Duration = Duration::from_millis(16);
        if !cfg!(windows) || limit >= TICK {
            return self.receiver.recv_timeout(limit);
        }
        let began = Instant::now();
        loop {
            match self.receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) if began.elapsed() < limit => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(mpsc::TryRecvError::Empty) => return Err(mpsc::RecvTimeoutError::Timeout),
                event => return event.map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            }
        }
    }

    pub(crate) fn receiver(&self) -> &mpsc::Receiver<notify::Result<Event>> {
        &self.receiver
    }

    pub(crate) fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// Whether there is more to see than what was told, as where a link came or
    /// went.
    pub(crate) fn take_overflowed(&self) -> bool {
        let held = |path: &Path| {
            self.links.values().any(|links| {
                let mut from = links.range::<Path, _>((Bound::Included(path), Bound::Unbounded));
                from.next().is_some_and(|(link, _)| link.starts_with(path))
            })
        };
        let moved = std::mem::take(&mut *self.lost.moved.lock_recover());
        if (moved.iter()).any(|path| held(path) || path.is_symlink() && path.exists()) {
            self.lost.folders.store(true, Ordering::Release);
            self.lost.events.store(true, Ordering::Release);
        }
        let overflowed = self.lost.events.swap(false, Ordering::AcqRel);
        #[cfg(target_os = "macos")]
        if overflowed {
            self.marks.tell_again();
        }
        overflowed
    }

    /// Drops what was told so far, for a caller that reads all files next. Of
    /// a folder that came, Linux may not know yet, so the next `set_inputs`
    /// goes through all of them.
    pub(crate) fn skip_told(&self) {
        let folders = (self.receiver.try_iter())
            .filter(|event| {
                (event.as_ref()).is_ok_and(|event| event.paths.iter().any(|path| path.is_dir()))
            })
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

    #[cfg(target_os = "linux")]
    #[test]
    fn where_linux_has_no_watch_left_the_setting_to_raise_is_named() {
        for (kind, setting) in [
            (ErrorKind::MaxFilesWatch, "max_user_watches"),
            (
                ErrorKind::Io(std::io::Error::from_raw_os_error(libc::EMFILE)),
                "max_user_instances",
            ),
        ] {
            let told = watch_error(notify::Error::new(kind)).to_string();
            let raises = format!("| sudo tee /etc/sysctl.d/90-{setting}.conf");
            assert!(told.contains(&raises), "{told}");
        }
        let other = watch_error(notify::Error::generic("no such disk")).to_string();
        assert!(!other.contains("sysctl"), "{other}");
    }

    #[test]
    fn only_what_is_not_there_has_a_watch_begin_again() {
        let of = |kind: std::io::ErrorKind| ErrorKind::Io(kind.into());
        for (kind, gone) in [
            (ErrorKind::PathNotFound, true),
            (of(std::io::ErrorKind::NotFound), true),
            (of(std::io::ErrorKind::PermissionDenied), false),
            (ErrorKind::MaxFilesWatch, false),
        ] {
            let error = notify::Error::new(kind);
            assert_eq!(is_gone(&error), gone, "{error:?}");
        }
    }

    #[test]
    fn a_watch_that_fails_begins_again_only_where_a_folder_below_it_went() {
        let root = crate::tests::support::temp_dir("watch-refused");
        let gone = || notify::Error::new(ErrorKind::PathNotFound);
        let full = || notify::Error::new(ErrorKind::MaxFilesWatch);
        let told = |changes: &[PathOp]| {
            let told = changes.iter().map(|change| {
                let name = change.as_path().strip_prefix(&root).unwrap();
                let watches = !matches!(change, PathOp::Unwatch(_));
                (watches, name.to_str().unwrap().to_owned())
            });
            told.collect::<Vec<_>>()
        };
        // How often the first change is refused, by what, and how often all are asked for.
        let refused = |first: PathOp, times: usize, error: &dyn Fn() -> notify::Error| {
            let mut asked = Vec::new();
            let next = PathOp::watch_recursive(root.join("next"));
            let outcome = apply_all(vec![first, next], |mut changes| {
                asked.push(told(&changes));
                if asked.len() > times {
                    return None;
                }
                let first = changes.remove(0);
                Some((error(), Some(first), changes))
            });
            (outcome.map_err(|error| format!("{error:#}")), asked)
        };
        let here = |name: &str| (true, name.to_owned());
        std::fs::create_dir(root.join("there")).unwrap();
        let there = || PathOp::watch_recursive(root.join("there"));
        let all = vec![here("there"), here("next")];
        assert_eq!(refused(there(), 3, &gone), (Ok(()), vec![all.clone(); 4]));
        let (outcome, asked) = refused(there(), usize::MAX, &gone);
        assert_eq!(asked, vec![all.clone(); 101]);
        let named = format!("Failed to watch {}", root.join("there").display());
        assert!(outcome.unwrap_err().contains(&named));
        let (outcome, asked) = refused(there(), 1, &full);
        assert_eq!(asked, [all]);
        assert!(outcome.unwrap_err().contains(&named));
        let (outcome, asked) = refused(PathOp::watch_recursive(root.join("went")), 1, &gone);
        assert_eq!(asked, [vec![here("went"), here("next")]]);
        assert!(outcome.unwrap_err().contains("went"));
        // What is no longer watched is no longer watched either way.
        let (outcome, asked) = refused(PathOp::unwatch(root.join("went")), 1, &full);
        assert_eq!(outcome, Ok(()));
        let unwatched = (false, "went".to_owned());
        assert_eq!(asked, [vec![unwatched, here("next")], vec![here("next")]]);
    }

    #[test]
    fn only_what_changed_is_watched_anew_and_what_left_no_longer() {
        let root = canonical_path(&crate::tests::support::temp_dir("watch-changes")).unwrap();
        let folders = ["old", "new"].map(|name| root.join(name));
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
        }
        let mut watcher = FileWatcher::new(64).unwrap();
        for folder in &folders {
            let inputs = BTreeSet::from([folder.clone()]);
            watcher.set_inputs(&BTreeSet::new(), &inputs).unwrap();
        }
        while (watcher.receiver())
            .recv_timeout(Duration::from_millis(300))
            .is_ok()
        {}
        // The one that left says nothing before the one that is watched does.
        std::fs::write(folders[0].join("a.luau"), "").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(folders[1].join("b.luau"), "").unwrap();
        let mut told = Vec::new();
        while !told.contains(&folders[1].join("b.luau")) {
            let event = watcher.receiver().recv_timeout(Duration::from_secs(10));
            told.extend(event.unwrap().unwrap().paths);
        }
        assert!(!told.contains(&folders[0].join("a.luau")), "{told:?}");

        let roots = watcher.roots.clone();
        assert!(roots.contains_key(&folders[1]) && !roots.contains_key(&folders[0]));
        assert!(watcher.changes_to(&roots, false).is_empty());
        assert_eq!(watcher.changes_to(&roots, true).len(), roots.len());
    }

    /// The caller lists the folder after this, and what came since is told.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_comes_into_a_new_folder_is_told_once_it_is_covered() {
        let root = crate::tests::support::temp_dir("watch-covered");
        std::fs::create_dir(root.join("below")).unwrap();
        let mut watcher = FileWatcher::new(64).unwrap();
        watcher.cover(&root).unwrap();
        let file = root.join("below/a.luau");
        std::fs::write(&file, "").unwrap();
        let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
        assert_eq!(told.unwrap().unwrap().paths, [file]);
    }

    /// A pull that just ended still removes the copy it staged.
    #[test]
    fn a_folder_that_goes_meanwhile_ends_no_watch() {
        let folder = crate::tests::support::temp_dir("watch-going");
        // A Mac goes through each change for every watch, for minutes after
        // thousands of both, and keeps all news of files late meanwhile.
        let rounds = if cfg!(target_os = "macos") { 20 } else { 2000 };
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
            let outcomes = (0..rounds)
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
        // A Mac may still tell of `root` itself, which is watched anew then.
        let lost = |watcher: &FileWatcher| watcher.lost.folders.load(Ordering::Acquire);
        assert!(lost(&watcher) || !cfg!(target_os = "linux"));
        watcher.receiver = receiver;
        watcher.set_inputs(&inputs.0, &inputs.1).unwrap();
        assert!(!lost(&watcher) || !cfg!(target_os = "linux"));
        watcher.skip_told();
        std::fs::write(folder.join("a.luau"), "return 1").unwrap();
        let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
        told.unwrap().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mark_comes_behind_the_news_of_files_saved_before_it() {
        let root = canonical_path(&crate::tests::support::temp_dir("watch-marks")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let mut watcher = FileWatcher::new(64).unwrap();
        let mut inputs = BTreeSet::from([root.join("src")]);
        watcher.set_inputs(&BTreeSet::new(), &inputs).unwrap();
        let waker = watcher.waker();
        let told_until = |watcher: &FileWatcher, mark: usize| {
            let mut told = BTreeSet::new();
            loop {
                let event = watcher.receiver().recv_timeout(Duration::from_secs(10));
                let event = event.unwrap().unwrap();
                if event.tracker() == Some(mark) {
                    return told;
                }
                told.extend(event.paths);
            }
        };
        for mark in 1..=100 {
            let file = root.join(format!("src/{mark}.luau"));
            std::fs::write(&file, "return 1").unwrap();
            assert!(waker.mark(mark));
            assert!(told_until(&watcher, mark).contains(&file), "{mark}");
        }
        // The watch begins anew with each other folder, one mark under way.
        for mark in 101..=130 {
            let folder = root.join(format!("more/{mark}"));
            let file = folder.join("Main.luau");
            std::fs::create_dir_all(&folder).unwrap();
            assert!(waker.mark(mark));
            inputs.insert(folder);
            watcher.set_inputs(&BTreeSet::new(), &inputs).unwrap();
            std::fs::write(&file, "return 1").unwrap();
            assert!(waker.mark(mark + 100));
            let told = told_until(&watcher, mark + 100);
            assert!(told.contains(&file), "{mark}");
        }
        // One that the queue had no room for.
        for file in 0..200 {
            std::fs::write(root.join(format!("src/more{file}.luau")), "").unwrap();
        }
        assert!(waker.mark(300));
        std::thread::sleep(Duration::from_secs(1));
        let told = watcher.receiver().try_iter().count();
        assert!(told <= 64, "{told}");
        assert!(watcher.take_overflowed());
        told_until(&watcher, 300);
        let folder = watcher.marks.0.clone();
        // A file goes right after its mark was told.
        let limit = Instant::now() + Duration::from_secs(10);
        while std::fs::read_dir(&folder).unwrap().count() > 0 {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(watcher);
        assert!(!folder.exists());
    }

    /// pnpm puts another link where the one to a package's older version was.
    #[cfg(unix)]
    #[test]
    fn a_change_behind_a_link_is_told_at_the_place_of_the_link() {
        use std::os::unix::fs::symlink;
        let root = crate::tests::support::temp_dir("watch-links");
        let root = canonical_path(&root).unwrap();
        for folder in [".git", "src", "one", "two"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("one/a.luau"), "").unwrap();
        symlink("../one", root.join("src/Folder")).unwrap();
        symlink("../one", root.join("src/Twin")).unwrap();
        symlink("../one/a.luau", root.join("src/File.luau")).unwrap();
        let mut watcher = FileWatcher::new(64).unwrap();
        let inputs = BTreeSet::from([root.join("src")]);
        watcher.set_inputs(&BTreeSet::new(), &inputs).unwrap();
        let until_told = |watcher: &FileWatcher, places: &[&str]| {
            let mut left = places.iter().map(|place| root.join(place));
            let mut left = left.by_ref().collect::<BTreeSet<_>>();
            while !left.is_empty() {
                let told = watcher.receiver().recv_timeout(Duration::from_secs(10));
                (told.unwrap().unwrap().paths.iter()).for_each(|path| _ = left.remove(path));
            }
        };
        std::fs::write(root.join("one/a.luau"), "return 1").unwrap();
        until_told(
            &watcher,
            &["src/Folder/a.luau", "src/Twin/a.luau", "src/File.luau"],
        );
        std::fs::remove_file(root.join("src/Folder")).unwrap();
        symlink("../two", root.join("src/Folder")).unwrap();
        until_told(&watcher, &["src/Folder"]);
        while !watcher.take_overflowed() {
            std::thread::sleep(Duration::from_millis(1));
        }
        watcher.set_inputs(&BTreeSet::new(), &inputs).unwrap();
        std::fs::write(root.join("two/b.luau"), "").unwrap();
        until_told(&watcher, &["src/Folder/b.luau"]);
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
