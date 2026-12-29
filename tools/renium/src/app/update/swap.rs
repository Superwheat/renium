//! Puts a new version in place of the old one. All of it is written beside
//! what it replaces first, so the install itself is a few renames, and what was
//! there lies aside until everything has worked. Windows renames a program that
//! runs but does not remove it, so what is left then goes at a later start.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};

use crate::app::timing::current_millis;
use crate::system::files::retry_while_denied;

const NEXT: &str = ".renium-core-next-";
const PREVIOUS: &str = ".renium-core-previous-";
/// Renium 0.7.9 and older left programs that still ran under this name.
const MAPPED: &str = ".renium-mapped_";

#[derive(Default)]
pub(super) struct Swap {
    /// What is written and where it goes.
    written: Vec<(PathBuf, PathBuf)>,
    /// What was replaced and where the old one lies, None where none was.
    replaced: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Swap {
    pub(super) fn is_empty(&self) -> bool {
        self.written.is_empty()
    }

    /// Takes the file or folder `source` for `target` and returns where it
    /// waits.
    pub(super) fn add(&mut self, source: &Path, target: &Path) -> Result<PathBuf> {
        self.add_with(target, |next| {
            if move_path(source, next).is_ok() {
                Ok(())
            } else if source.is_dir() {
                copy_directory(source, next)
            } else {
                fs::copy(source, next).map(|_| ())
            }
        })
    }

    pub(super) fn add_with(
        &mut self,
        target: &Path,
        write: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<PathBuf> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        let next = beside(target, NEXT);
        self.written.push((next.clone(), target.to_path_buf()));
        write(&next).with_context(|| format!("Failed to write {}", next.display()))?;
        Ok(next)
    }

    pub(super) fn put(&mut self) -> Result<()> {
        while let Some((next, target)) = self.written.first() {
            let aside = target.exists().then(|| beside(target, PREVIOUS));
            if let Some(aside) = &aside {
                move_path(target, aside)
                    .with_context(|| format!("Failed to move {} aside", target.display()))?;
            }
            self.replaced.push((target.clone(), aside));
            move_path(next, target)
                .with_context(|| format!("Failed to install {}", target.display()))?;
            self.written.remove(0);
        }
        Ok(())
    }

    /// Puts back what `put` replaced.
    pub(super) fn go_back(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        for (target, aside) in std::mem::take(&mut self.replaced).into_iter().rev() {
            let spare = beside(&target, NEXT);
            let restored = if target.exists() {
                move_path(&target, &spare)
            } else {
                Ok(())
            };
            let restored = restored.and_then(|()| match &aside {
                Some(aside) => move_path(aside, &target),
                None => Ok(()),
            });
            if let Err(error) = restored {
                let lies = aside.map_or(String::new(), |aside| {
                    format!(", the old one lies at {}", aside.display())
                });
                errors.push(format!("{}: {error}{lies}", target.display()));
            }
            self.written.push((spare, target));
        }
        if !errors.is_empty() {
            bail!("Not everything could be put back: {}", errors.join("; "));
        }
        Ok(())
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        let next = self.written.iter().map(|(next, _)| next);
        let aside = self.replaced.iter().filter_map(|(_, aside)| aside.as_ref());
        next.chain(aside).for_each(|path| discard(path));
    }
}

fn beside(target: &Path, prefix: &str) -> PathBuf {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let (pid, now) = (std::process::id(), current_millis());
    target.with_file_name(format!("{prefix}{pid}-{now}-{number}"))
}

/// Moves programs once Windows no longer denies it: a virus scanner holds a new
/// one while it asks its server, Defender for up to 10 s, and Studio the plugin
/// while it reads it.
fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    const SHARING_VIOLATION: i32 = 32;
    retry_while_denied(300, || {
        fs::rename(from, to).map_err(|error| match error.raw_os_error() {
            Some(SHARING_VIOLATION) if cfg!(windows) => {
                io::Error::new(io::ErrorKind::PermissionDenied, error)
            }
            _ => error,
        })
    })
}

pub(super) fn copy_directory(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_directory(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

/// Removes what of `path` can be removed.
fn discard(path: &Path) {
    for entry in walkdir::WalkDir::new(path).contents_first(true) {
        let Ok(entry) = entry else { continue };
        let _ = if entry.file_type().is_dir() {
            fs::remove_dir(entry.path())
        } else {
            fs::remove_file(entry.path())
        };
    }
}

/// Removes what earlier updates left in `folder`, a program that has ended
/// since or the files of an update that was cut off.
pub(super) fn discard_left_behind(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_left_behind) {
            discard(&entry.path());
        }
    }
}

fn is_left_behind(name: &str) -> bool {
    let of_update = [NEXT, PREVIOUS]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix));
    match of_update {
        Some(rest) => rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse().ok())
            .is_some_and(|pid| !crate::daemon::is_process_alive(pid)),
        None => name.starts_with(MAPPED) && name.ends_with(".exe"),
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let root = crate::tests::support::temp_dir(name);
        for (file, text) in [
            ("bin/renium", "old"),
            ("bin/guides/sync.md", "old"),
            ("Renium.rbxm", "old"),
            ("stage/core/renium", "new"),
            ("stage/core/guides/new.md", "new"),
            ("stage/Renium.rbxm", "new"),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        root
    }

    fn files(root: &Path) -> Vec<String> {
        let mut files = walkdir::WalkDir::new(root)
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| {
                let path = entry.path().strip_prefix(root).unwrap();
                let text = fs::read_to_string(entry.path()).unwrap();
                format!("{} {text}", path.to_str().unwrap().replace('\\', "/"))
            })
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    fn swap(root: &Path) -> Swap {
        let mut swap = Swap::default();
        swap.add(&root.join("stage/core"), &root.join("bin"))
            .unwrap();
        swap.add(&root.join("stage/Renium.rbxm"), &root.join("Renium.rbxm"))
            .unwrap();
        fs::remove_dir_all(root.join("stage")).unwrap();
        swap
    }

    #[test]
    fn an_update_leaves_nothing_of_the_old_version_and_nothing_of_itself() {
        let root = folder("swap-put");
        let mut swap = swap(&root);
        swap.put().unwrap();
        drop(swap);
        let new = ["Renium.rbxm new", "bin/guides/new.md new", "bin/renium new"];
        assert_eq!(files(&root), new);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_update_that_fails_puts_everything_back() {
        let root = folder("swap-back");
        let mut swap = swap(&root);
        fs::remove_file(&swap.written[1].0).unwrap();
        assert!(swap.put().is_err());
        swap.go_back().unwrap();
        drop(swap);
        let old = [
            "Renium.rbxm old",
            "bin/guides/sync.md old",
            "bin/renium old",
        ];
        assert_eq!(files(&root), old);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_program_waits_for_one_that_reads_it() {
        let root = folder("swap-held");
        let mut swap = swap(&root);
        let held = fs::File::open(swap.written[0].0.join("renium")).unwrap();
        let reader = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        let put = swap.put();
        reader.join().unwrap();
        put.unwrap();
        assert_eq!(fs::read_to_string(root.join("bin/renium")).unwrap(), "new");
        drop(swap);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_what_an_ended_update_left_is_removed() {
        let root = crate::tests::support::temp_dir("swap-left");
        let mut ended = crate::tests::support::sleeper();
        ended.kill().unwrap();
        ended.wait().unwrap();
        let (own, ended) = (std::process::id(), ended.id());
        let kept = [
            format!("{PREVIOUS}{own}-1-0"),
            format!("{NEXT}{own}-1-1"),
            format!("{NEXT}mine"),
            "bin".to_string(),
        ];
        let left = [
            format!("{PREVIOUS}{ended}-1"),
            format!("{NEXT}{ended}-1-0"),
            format!("{MAPPED}1_2_3.exe"),
        ];
        for name in kept.iter().chain(&left) {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("renium"), "").unwrap();
        }
        discard_left_behind(&root);
        let there = |name: &String| root.join(name).exists();
        assert!(kept.iter().all(there));
        assert!(!left.iter().any(there));
        fs::remove_dir_all(root).unwrap();
    }
}
