//! What the searches in Studio's program found, kept for the processes after
//! this one: every agent has a background process of its own, and on Linux
//! every Studio a helper, and each of them would search all of it again.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::system::files::{atomic_write_note, fnv1a, fnv1a_hex};

/// How long a program's folder stays that no search was added to.
const FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// More than a program's description of itself takes at its start.
const HEAD: u64 = 4096;

/// The file for what one search found.
pub(super) struct Kept(PathBuf);

impl Kept {
    /// Of a `search` that this build of Renium does in `program`.
    pub fn new(program: &Path, search: &impl Serialize) -> Option<Self> {
        static OWN: LazyLock<Option<Vec<u8>>> =
            LazyLock::new(|| about(&std::env::current_exe().ok()?).ok());
        if cfg!(test) {
            return None;
        }
        let folder = crate::app::update::user_data_dir().ok()?;
        let both = [OWN.as_deref()?, &about(program).ok()?].concat();
        Self::in_folder(&folder.join("native/found").join(fnv1a_hex(&both)), search)
    }

    fn in_folder(folder: &Path, search: &impl Serialize) -> Option<Self> {
        let search = rmp_serde::to_vec(search).ok()?;
        Some(Self(folder.join(fnv1a_hex(&search))))
    }

    pub fn read<T: DeserializeOwned>(&self) -> Option<T> {
        let file = fs::read(&self.0).ok()?;
        let (hash, found) = file.split_first_chunk()?;
        // A power cut can leave a file torn.
        (u64::from_le_bytes(*hash) == fnv1a(found)).then_some(())?;
        rmp_serde::from_slice(found).ok()
    }

    pub fn write(&self, found: &impl Serialize) -> Result<()> {
        let folder = self.0.parent().context("The file has a folder")?;
        if !folder.is_dir() {
            forget_old(folder.parent());
        }
        let found = rmp_serde::to_vec(found)?;
        let hash = fnv1a(&found).to_le_bytes();
        atomic_write_note(&self.0, &[&hash[..], &found].concat())
    }
}

fn forget_old(programs: Option<&Path>) {
    let folders = programs.and_then(|programs| fs::read_dir(programs).ok());
    for folder in folders.into_iter().flatten().flatten() {
        let added = folder.metadata().and_then(|folder| folder.modified());
        if added.is_ok_and(|added| added.elapsed().is_ok_and(|age| age > FOR)) {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
}

/// What tells a program from every other one.
fn about(path: &Path) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let of = file.metadata()?;
    let mut about = rmp_serde::to_vec(&(path, of.len(), of.modified()?))?;
    file.by_ref().take(HEAD).read_to_end(&mut about)?;
    Ok(about)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_search_found_is_there_for_the_next_process() -> Result<()> {
        let folder = crate::tests::support::temp_dir("found-in-studio");
        let kept = |build: &str, search: usize| {
            Kept::in_folder(&folder.join(build), &("clock", search)).context("A file for it")
        };
        assert_eq!(kept("a", 1)?.read::<Option<usize>>(), None);
        kept("a", 1)?.write(&Some(7))?;
        assert_eq!(kept("a", 1)?.read::<Option<usize>>(), Some(Some(7)));
        assert_eq!(kept("a", 2)?.read::<Option<usize>>(), None);
        assert_eq!(kept("b", 1)?.read::<Option<usize>>(), None);

        let torn = vec![0; fs::read(kept("a", 1)?.0)?.len()];
        fs::write(kept("a", 1)?.0, torn)?;
        assert_eq!(kept("a", 1)?.read::<Option<usize>>(), None);
        Ok(())
    }
}
