use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use anyhow::{Context, Result};
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Linux also reports files that were only opened. A watcher that reads the
/// files it is told about would wake itself with that forever.
fn only_read(event: &notify::Result<Event>) -> bool {
    event.as_ref().is_ok_and(|event| {
        matches!(event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
    })
}

pub(crate) struct FileWatcher {
    watcher: RecommendedWatcher,
    receiver: mpsc::Receiver<notify::Result<Event>>,
    overflowed: Arc<AtomicBool>,
    roots: BTreeMap<PathBuf, bool>,
}

impl FileWatcher {
    pub(crate) fn new(capacity: usize) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let overflowed = Arc::new(AtomicBool::new(false));
        let callback_overflowed = Arc::clone(&overflowed);
        let watcher = notify::recommended_watcher(move |event| {
            if only_read(&event) {
                return;
            }
            match sender.try_send(event) {
                Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    callback_overflowed.store(true, Ordering::Release);
                }
            }
        })?;
        Ok(Self {
            watcher,
            receiver,
            overflowed,
            roots: BTreeMap::new(),
        })
    }

    pub(crate) fn set_inputs(
        &mut self,
        files: &BTreeSet<PathBuf>,
        directories: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        let mut roots = BTreeMap::new();
        for (input, recursive) in files
            .iter()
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
                    *recursive && ancestor != *root && root.starts_with(ancestor)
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
        self.roots
            .retain(|root, recursive| roots.get(root) == Some(recursive));
        for (root, recursive) in &roots {
            if self.roots.get(root) == Some(recursive) {
                continue;
            }
            self.watcher
                .watch(
                    root,
                    if *recursive {
                        RecursiveMode::Recursive
                    } else {
                        RecursiveMode::NonRecursive
                    },
                )
                .with_context(|| format!("Failed to watch {}", root.display()))?;
            self.roots.insert(root.clone(), *recursive);
        }
        Ok(())
    }

    pub(crate) fn receiver(&self) -> &mpsc::Receiver<notify::Result<Event>> {
        &self.receiver
    }

    pub(crate) fn take_overflowed(&self) -> bool {
        self.overflowed.swap(false, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reading_a_watched_file_wakes_nobody() {
        let folder = crate::tests::support::temp_dir("watch-reads");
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
        std::fs::remove_dir_all(folder).unwrap();
    }
}
