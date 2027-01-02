//! Puts a new version in place of the old one. All of it is written beside
//! what it replaces first, and every file then takes the place of the old one in
//! one step: whenever an update is cut off, a whole program lies there. What was
//! there lies aside until everything has worked. Folders stay, as a terminal may
//! stand in one. Windows does not remove a program that runs, so what is left
//! then goes at a later start.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, bail};

use crate::app::timing::current_millis;
use crate::system::files::retry_while_denied;

pub(super) const NEXT: &str = ".renium-core-next-";
const PREVIOUS: &str = ".renium-core-previous-";
/// Renium 0.7.9 and older left programs that still ran under this name.
const MAPPED: &str = ".renium-mapped_";

#[derive(Default)]
pub(super) struct Swap {
    /// What is written and where it goes.
    written: Vec<(PathBuf, PathBuf)>,
    /// What the new version has no more.
    dropped: Vec<PathBuf>,
    /// What was replaced and where the old one lies, None where none was.
    replaced: Vec<(PathBuf, Option<PathBuf>)>,
    /// Guides that another program kept from being replaced.
    held: Vec<PathBuf>,
}

impl Swap {
    pub(super) fn is_empty(&self) -> bool {
        self.written.is_empty()
    }

    pub(super) fn held(&self) -> &[PathBuf] {
        &self.held
    }

    /// Takes the file `source`, or every file of that folder, for `target`.
    pub(super) fn add(&mut self, source: &Path, target: &Path) -> Result<()> {
        if source.is_dir() {
            for entry in fs::read_dir(source)? {
                let name = entry?.file_name();
                self.add(&source.join(&name), &target.join(&name))?;
            }
            return Ok(());
        }
        let parent = target.parent().context("An update needs a folder")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
        let next = beside(target, NEXT);
        self.written.push((next.clone(), target.to_path_buf()));
        let written = if is_program(source) && fs::hard_link(source, &next).is_ok() {
            Ok(())
        } else {
            fs::copy(source, &next).and_then(|_| {
                if is_guide(source) {
                    return Ok(());
                }
                fs::File::options().write(true).open(&next)?.sync_all()
            })
        };
        written.with_context(|| format!("Failed to write {}", next.display()))
    }

    /// Removes the file `target` with the update.
    #[cfg(windows)]
    pub(super) fn drop_file(&mut self, target: PathBuf) {
        self.dropped.push(target);
    }

    /// Removes the files in and below the folder `target` that `source` does not
    /// have.
    pub(super) fn drop_others(&mut self, source: &Path, target: &Path) {
        for entry in fs::read_dir(target).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let ours = name.to_str().is_some_and(is_of_update);
            // A link leads to files that are not Renium's.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                self.drop_others(&source.join(&name), &entry.path());
            } else if kind.is_file() && !ours && !source.join(&name).exists() {
                self.dropped.push(entry.path());
            }
        }
    }

    /// The programs come last: until then the old one still applies the update
    /// again after one that was cut off.
    pub(super) fn put(&mut self) -> Result<()> {
        self.written.sort_by_key(|(_, target)| is_program(target));
        while let Some((next, target)) = self.written.first() {
            let (next, target) = (next.clone(), target.clone());
            match replace(&next, &target) {
                Ok(aside) => self.replaced.push((target, aside)),
                Err(_) if is_guide(&target) => {
                    discard(&next);
                    self.held.push(target);
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Failed to install {}", target.display()));
                }
            }
            self.written.remove(0);
        }
        for target in std::mem::take(&mut self.dropped) {
            let aside = beside(&target, PREVIOUS);
            if fs::rename(&target, &aside).is_ok() {
                self.replaced.push((target, Some(aside)));
            }
        }
        Ok(())
    }

    /// Puts back what `put` replaced.
    pub(super) fn go_back(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        for (target, aside) in std::mem::take(&mut self.replaced).into_iter().rev() {
            let restored = match &aside {
                Some(aside) => replace(aside, &target),
                None => {
                    let spare = beside(&target, NEXT);
                    move_path(&target, &spare).map(|()| Some(spare))
                }
            };
            match restored {
                Ok(Some(new)) => self.written.push((new, target)),
                Ok(None) => {}
                Err(error) => {
                    let lies = aside.map_or(String::new(), |aside| {
                        format!(", the old one lies at {}", aside.display())
                    });
                    errors.push(format!("{}: {error}{lies}", target.display()));
                }
            }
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

fn is_program(path: &Path) -> bool {
    let name = path.file_name().and_then(OsStr::to_str);
    name.is_some_and(|name| ["renium", "renium.exe", "rbx.exe"].contains(&name))
}

fn is_guide(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("md"))
}

pub(super) fn beside(target: &Path, prefix: &str) -> PathBuf {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let (pid, now) = (std::process::id(), current_millis());
    target.with_file_name(format!("{prefix}{pid}-{now}-{number}"))
}

/// Puts the file `new` at `target` in one step and returns where the one that
/// lay there is now. Windows replaces a program that runs only while the old
/// one has another name, too.
fn replace(new: &Path, target: &Path) -> io::Result<Option<PathBuf>> {
    if !target.exists() {
        return move_path(new, target).map(|()| None);
    }
    let aside = beside(target, PREVIOUS);
    let kept = fs::hard_link(target, &aside).is_ok()
        || (!cfg!(windows) && fs::copy(target, &aside).is_ok());
    let tries = if is_guide(target) { 40 } else { 300 };
    let replaced = retry_while_denied(tries, || {
        let replaced = if kept {
            fs::rename(new, target)
        } else {
            Err(io::Error::other("the old file could not be kept"))
        };
        match replaced {
            Ok(()) => Ok(aside.clone()),
            Err(_) if cfg!(windows) => replace_in_two_steps(new, target),
            Err(error) => Err(error),
        }
    });
    if replaced.as_ref().ok() != Some(&aside) {
        discard(&aside);
    }
    replaced.map(Some)
}

/// For a disk without second names. `new` moves once before, so that nothing is
/// missing at `target` while another program still holds it.
fn replace_in_two_steps(new: &Path, target: &Path) -> io::Result<PathBuf> {
    let free = beside(target, NEXT);
    fs::rename(new, &free)?;
    move_path(&free, new)?;
    let aside = beside(target, PREVIOUS);
    fs::rename(target, &aside)?;
    if let Err(error) = fs::rename(new, target) {
        move_path(&aside, target)?;
        return Err(error);
    }
    Ok(aside)
}

/// Tries again while Windows denies it: a virus scanner holds a new program
/// while it asks its server, Defender for up to 10 s, and Studio the plugin
/// while it reads it.
fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    retry_while_denied(300, || fs::rename(from, to))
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

pub(super) fn discard_left_in_and_below(folder: &Path) {
    for entry in walkdir::WalkDir::new(folder).into_iter().flatten() {
        if entry.file_type().is_dir() {
            discard_left_behind(entry.path());
        }
    }
}

fn is_left_behind(name: &str) -> bool {
    match written_by(name) {
        Some(rest) => rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse().ok())
            .is_some_and(|pid| !crate::daemon::is_process_alive(pid)),
        None => name.starts_with(MAPPED) && name.ends_with(".exe"),
    }
}

fn is_of_update(name: &str) -> bool {
    written_by(name).is_some()
}

fn written_by(name: &str) -> Option<&str> {
    let prefixes = [NEXT, PREVIOUS];
    prefixes.iter().find_map(|prefix| name.strip_prefix(prefix))
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let root = crate::tests::support::temp_dir(name);
        for (file, text) in [
            ("bin/renium", "old"),
            ("bin/guides/sync.md", "old"),
            ("Renium.rbxm", "old"),
            ("stage/core/renium", "new"),
            ("stage/core/guides/new.md", "new"),
            ("bin/guides/best/old.md", "old"),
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
        swap.drop_others(&root.join("stage/core/guides"), &root.join("bin/guides"));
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
    fn an_update_clears_nothing_that_a_folder_of_renium_links_to() {
        let root = folder("swap-linked");
        let own = root.join("own");
        fs::create_dir(&own).unwrap();
        fs::write(own.join("notes.md"), "mine").unwrap();
        let link = root.join("bin/guides/linked");
        crate::automation::reconcile::create_symlink(&own, &link, true).unwrap();
        let mut swap = swap(&root);
        swap.put().unwrap();
        drop(swap);
        assert_eq!(fs::read_to_string(own.join("notes.md")).unwrap(), "mine");
        assert!(link.exists());
    }

    #[test]
    fn an_update_that_fails_puts_everything_back() {
        let root = folder("swap-back");
        let mut swap = swap(&root);
        let program = root.join("bin/renium");
        let waits = swap.written.iter().find(|(_, target)| *target == program);
        fs::remove_file(&waits.unwrap().0).unwrap();
        assert!(swap.put().is_err());
        swap.go_back().unwrap();
        drop(swap);
        let old = [
            "Renium.rbxm old",
            "bin/guides/best/old.md old",
            "bin/guides/sync.md old",
            "bin/renium old",
        ];
        assert_eq!(files(&root), old);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_program_is_there_all_the_time_while_another_one_holds_the_new() {
        let root = folder("swap-held");
        let mut swap = swap(&root);
        let program = root.join("bin/renium");
        let waits = swap.written.iter().find(|(_, target)| *target == program);
        let held = hold(&waits.unwrap().0);
        let put = thread::spawn(move || swap.put().map(|()| swap));
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(300) {
            assert!(program.exists());
        }
        drop(held);
        drop(put.join().unwrap().unwrap());
        assert_eq!(fs::read_to_string(program).unwrap(), "new");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_guide_that_another_program_holds_stays_and_the_rest_is_new() {
        let root = folder("swap-guide");
        fs::write(root.join("stage/core/guides/sync.md"), "new").unwrap();
        let mut swap = swap(&root);
        let guide = root.join("bin/guides/sync.md");
        let held = hold(&guide);
        swap.put().unwrap();
        let stays = cfg!(windows);
        assert_eq!(swap.held().contains(&guide), stays);
        drop((held, swap));
        let text = if stays { "old" } else { "new" };
        assert_eq!(fs::read_to_string(&guide).unwrap(), text);
        assert_eq!(fs::read_to_string(root.join("bin/renium")).unwrap(), "new");
        fs::remove_dir_all(root).unwrap();
    }

    /// Reads `path` as a program does that lets nobody move it meanwhile.
    fn hold(path: &Path) -> fs::File {
        let mut options = fs::File::options();
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1);
        options.read(true).open(path).unwrap()
    }

    #[test]
    fn a_disk_without_second_names_gets_the_new_program_too() {
        let root = folder("swap-steps");
        let (new, program) = (root.join("stage/core/renium"), root.join("bin/renium"));
        let aside = replace_in_two_steps(&new, &program).unwrap();
        assert_eq!(fs::read_to_string(program).unwrap(), "new");
        assert_eq!(fs::read_to_string(aside).unwrap(), "old");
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
        let deep = root.join("guides/best");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join(&left[0]), "").unwrap();
        fs::write(deep.join("sync.md"), "").unwrap();
        discard_left_in_and_below(&root.join("guides"));
        assert_eq!(files(&deep), ["sync.md "]);
        let there = |name: &String| root.join(name).exists();
        assert!(kept.iter().all(there));
        assert!(!left.iter().any(there));
    }
}
