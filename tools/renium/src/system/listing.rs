//! The files below a folder of sources, listed once for all that one read of
//! a project asks about them.

use std::any::Any;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ahash::AHashSet;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::system::files::{FOLDERS_PER_TASK, exact_path_key, is_kept_stage, unless_gone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Folder,
    File,
    Link,
}

impl Kind {
    pub(crate) fn of(kind: fs::FileType) -> Option<Self> {
        match kind {
            of if of.is_symlink() => Some(Self::Link),
            of if of.is_dir() => Some(Self::Folder),
            of if of.is_file() => Some(Self::File),
            _ => None,
        }
    }

    /// What stands at `path`, or where a link there leads.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        Self::of(fs::metadata(path).ok()?.file_type())
    }
}

/// What a walk of folders that follows no links finds, each kind in the order
/// of the paths, without what Renium keeps for itself in a project.
#[derive(Default)]
pub(crate) struct Listing {
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    links: Vec<PathBuf>,
    /// The folders that could not be read, and why.
    unread: Vec<(PathBuf, String)>,
}

/// What was read while `ListedOnce` lives.
#[derive(Default)]
struct Held {
    listings: Vec<Arc<Listing>>,
    /// What `held_once` read, each with what was asked for.
    answers: Vec<Box<dyn Any>>,
}

thread_local! {
    static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

/// While it lives, this thread lists each folder once and reads once what goes
/// through `held_once`: for what reads the files of a project and changes none
/// of them. The private copies it makes of them, which it does change, are not
/// among them.
pub(crate) struct ListedOnce {
    outermost: bool,
    of_this_thread: PhantomData<*const ()>,
}

impl ListedOnce {
    pub(crate) fn begin() -> Self {
        let outermost = HELD.with_borrow_mut(|held| {
            let first = held.is_none();
            held.get_or_insert_default();
            first
        });
        Self {
            outermost,
            of_this_thread: PhantomData,
        }
    }
}

impl Drop for ListedOnce {
    fn drop(&mut self) {
        if self.outermost {
            HELD.set(None);
        }
    }
}

/// Each listing reads the folders again from here on: this thread is about to
/// change files, or looks for what others changed.
pub(crate) fn stop_holding() {
    HELD.set(None);
}

/// The folders are listed anew from here on: this thread changed files.
pub(crate) fn list_again() {
    HELD.with_borrow_mut(|held| held.iter_mut().for_each(|held| *held = Held::default()));
}

/// What `held_once` gave is read again from here on: this thread wrote files
/// that were there before. The listings stand.
pub(crate) fn read_again() {
    HELD.with_borrow_mut(|held| held.iter_mut().for_each(|held| held.answers.clear()));
}

/// What `read` gives for `asked`, read once while `ListedOnce` lives, unless
/// it no longer `stands`.
pub(crate) fn held_once<K: PartialEq + 'static, T: Clone + 'static>(
    asked: K,
    stands: impl Fn(&T) -> bool,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let found = HELD.with_borrow(|held| {
        let answers = held.iter().flat_map(|held| held.answers.iter().rev());
        let mut answers = answers.filter_map(|held| held.downcast_ref::<(K, T)>());
        answers.find_map(|(known, answer)| (*known == asked).then(|| answer.clone()))
    });
    if let Some(found) = found.filter(stands) {
        return Ok(found);
    }
    let answer = read()?;
    HELD.with_borrow_mut(|held| {
        if let Some(held) = held {
            held.answers.push(Box::new((asked, answer.clone())));
        }
    });
    Ok(answer)
}

pub(crate) fn is_private(path: &Path) -> bool {
    path.iter().any(|part| part == ".renium")
}

/// What stands at and below `paths` of the folder `root`, each place once, by
/// its path there.
pub(crate) fn standing_at<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<Vec<(PathBuf, Kind)>> {
    let (mut single, mut folders) = (Vec::new(), Vec::new());
    for path in paths.into_iter().collect::<BTreeSet<_>>() {
        let at = root.join(path);
        let look = unless_gone(fs::symlink_metadata(&at));
        let look = look.with_context(|| format!("Failed to inspect {}", at.display()))?;
        match look.map(|found| Kind::of(found.file_type())) {
            Some(Some(Kind::Folder)) => folders.push(at),
            Some(Some(kind)) => single.push((at, kind)),
            Some(None) => bail!("Unsupported project entry {}", at.display()),
            None => {}
        }
    }
    let held = |folder: &PathBuf| Listing::held(std::slice::from_ref(folder));
    let listing = Listing::of_all(folders.iter().filter(|folder| held(folder).is_none()));
    let mut listed = Vec::<(PathBuf, Arc<Listing>)>::new();
    for folder in folders {
        let holds = |(above, listing): &(PathBuf, Arc<Listing>)| {
            folder.starts_with(above) && listing.lists(&folder)
        };
        if !listed.iter().any(holds) {
            // One below a link is in no walk of the folder that holds the link.
            let listing = match held(&folder) {
                Some(held) => held,
                None if listing.lists(&folder) => Arc::clone(&listing),
                None => Listing::of(&folder),
            };
            listed.push((folder, listing));
        }
    }
    single.retain(|(at, _)| !listed.iter().any(|(_, listing)| listing.holds(at)));
    let single = single.iter().map(|(at, kind)| (at, *kind));
    let mut standing = Vec::with_capacity(listing.files.len() + listing.folders.len());
    let below = listed.iter().map(|(folder, listing)| {
        let files = listing.all_under(folder)?;
        let kinds = [
            (files, Kind::File),
            (listing.folders_under(folder), Kind::Folder),
            (listing.links_under(folder), Kind::Link),
        ];
        anyhow::Ok(kinds)
    });
    let below = below.collect::<Result<Vec<_>>>()?;
    let below = (below.into_iter().flatten())
        .flat_map(|(paths, kind)| paths.iter().map(move |at| (at, kind)));
    for (at, kind) in single.chain(below) {
        standing.push((at.strip_prefix(root)?.to_path_buf(), kind));
    }
    Ok(standing)
}

/// Those of `paths`, which are in order, that are `folder` or below it.
fn below<'a>(paths: &'a [PathBuf], folder: &Path) -> &'a [PathBuf] {
    let from = paths.partition_point(|path| path.as_path() < folder);
    let count = paths[from..].partition_point(|path| path.starts_with(folder));
    &paths[from..from + count]
}

fn among(paths: &[PathBuf], path: &Path) -> bool {
    paths
        .binary_search_by(|known| known.as_path().cmp(path))
        .is_ok()
}

impl Listing {
    pub(crate) fn of(folder: &Path) -> Arc<Self> {
        Self::of_all([folder])
    }

    pub(crate) fn of_all(folders: impl IntoIterator<Item = impl AsRef<Path>>) -> Arc<Self> {
        let folders = folders
            .into_iter()
            .map(|folder| folder.as_ref().to_path_buf());
        let mut folders = folders.collect::<Vec<_>>();
        folders.sort_unstable();
        folders.dedup_by(|folder, above| folder.starts_with(above));
        if let Some(held) = Self::held(&folders) {
            return held;
        }
        let _span = crate::app::profile::span("folders listed");
        let read = Arc::new(Self::read(&folders));
        HELD.with_borrow_mut(|held| {
            if let Some(held) = held
                && !(folders.iter()).any(|folder| is_private(folder) || is_kept_stage(folder))
            {
                held.listings.push(Arc::clone(&read));
            }
        });
        read
    }

    /// The listing of a folder as it stands now, whatever this thread holds.
    pub(crate) fn anew(folder: &Path) -> Self {
        Self::read(&[folder.to_path_buf()])
    }

    /// What stands in `folder` itself.
    pub(crate) fn level(folder: &Path) -> Result<Self> {
        let entries =
            entries_of(folder).with_context(|| format!("Failed to read {}", folder.display()))?;
        let mut listing = Self::default();
        for (name, kind) in entries {
            let paths = match kind {
                Kind::Folder => &mut listing.folders,
                Kind::File => &mut listing.files,
                Kind::Link => &mut listing.links,
            };
            paths.push(folder.join(name));
        }
        Ok(listing)
    }

    /// The listing this thread holds of `folders` (`ListedOnce`).
    fn held(folders: &[impl AsRef<Path>]) -> Option<Arc<Self>> {
        HELD.with_borrow(|held| {
            let mut held = held.iter().flat_map(|held| &held.listings);
            let lists = |listing: &&Arc<Self>| folders.iter().all(|at| listing.lists(at.as_ref()));
            held.find(lists).cloned()
        })
    }

    /// The files below `folder`, where this thread holds a listing of it.
    pub(crate) fn held_files(folder: &Path) -> Option<ListedFiles> {
        Some(ListedFiles::of(&*Self::held(&[folder])?, folder))
    }

    /// The files below `folder`, where every folder there could be read.
    pub(crate) fn all_under(&self, folder: &Path) -> Result<&[PathBuf]> {
        if let Some((unread, error)) = (self.unread.iter()).find(|(at, _)| at.starts_with(folder)) {
            bail!("Failed to walk {}: {error}", unread.display());
        }
        Ok(self.under(folder))
    }

    /// The folders below `folder`, itself among them.
    pub(crate) fn folders_under(&self, folder: &Path) -> &[PathBuf] {
        below(&self.folders, folder)
    }

    /// The files below `folder` that could be found.
    pub(crate) fn under(&self, folder: &Path) -> &[PathBuf] {
        below(&self.files, folder)
    }

    /// The links below `folder`, which no listing follows.
    pub(crate) fn links_under(&self, folder: &Path) -> &[PathBuf] {
        below(&self.links, folder)
    }

    pub(crate) fn has(&self, file: &Path) -> bool {
        among(&self.files, file)
    }

    pub(crate) fn lists(&self, folder: &Path) -> bool {
        among(&self.folders, folder)
    }

    fn holds(&self, path: &Path) -> bool {
        self.has(path) || among(&self.links, path)
    }

    /// Reads the folders of each depth at once: opening each one is what a
    /// large tree spends its time on.
    fn read(roots: &[PathBuf]) -> Self {
        let mut listing = Self::default();
        let (mut read, mut depth) = (Vec::new(), roots.to_vec());
        while !depth.is_empty() {
            let folders = depth.into_par_iter().with_min_len(FOLDERS_PER_TASK);
            let entries = folders.map(|folder| {
                let entries = entries_of(&folder);
                (folder, entries)
            });
            let mut entries_by_folder = Vec::new();
            depth = Vec::new();
            for (folder, entries) in entries.collect::<Vec<_>>() {
                let entries = entries.unwrap_or_else(|error| {
                    listing.unread.push((folder.clone(), error.to_string()));
                    Vec::new()
                });
                let below = (entries.iter()).filter(|(_, kind)| *kind == Kind::Folder);
                depth.extend(below.map(|(name, _)| folder.join(name)));
                entries_by_folder.push((folder, entries));
            }
            read.push(entries_by_folder.into_iter());
        }
        if let Some((roots, deeper)) = read.split_first_mut() {
            roots.for_each(|root| take_in(&mut listing, root, deeper));
        }
        listing
    }
}

/// The files below a folder as they were listed, for who asks after many.
#[derive(Default)]
pub(crate) struct ListedFiles {
    folder: PathBuf,
    files: AHashSet<PathBuf>,
    /// The files in small letters, for a system to which a name in other ones
    /// is the same.
    small: OnceLock<AHashSet<String>>,
    /// Whether something was not read, or is a link, which may lead to a file.
    may_hold_more: bool,
}

impl ListedFiles {
    pub(crate) fn of(listing: &Listing, folder: &Path) -> Self {
        let unread = || (listing.unread.iter()).any(|(at, _)| at.starts_with(folder));
        Self {
            folder: folder.to_path_buf(),
            files: listing.under(folder).iter().cloned().collect(),
            small: OnceLock::new(),
            may_hold_more: !listing.links_under(folder).is_empty() || unread(),
        }
    }

    /// Those of a folder that could not be read.
    pub(crate) fn unknown(folder: &Path) -> Self {
        Self {
            folder: folder.to_path_buf(),
            may_hold_more: true,
            ..Self::default()
        }
    }

    /// Whether a file, or a link to one, stands at `path`.
    pub(crate) fn has(&self, path: &Path) -> bool {
        self.files.contains(path) || self.may_have(path) && path.is_file()
    }

    fn may_have(&self, path: &Path) -> bool {
        let Ok(name) = path.strip_prefix(&self.folder) else {
            return true;
        };
        self.may_hold_more
            || !name.as_os_str().is_ascii()
            || (self.small)
                .get_or_init(|| {
                    self.files
                        .iter()
                        .map(|file| in_small_letters(file))
                        .collect()
                })
                .contains(&in_small_letters(path))
    }
}

fn in_small_letters(path: &Path) -> String {
    let mut text = exact_path_key(path);
    text.make_ascii_lowercase();
    text
}

/// The name of what stands in a folder, in order.
type Entries = Vec<(OsString, Kind)>;

fn entries_of(folder: &Path) -> std::io::Result<Entries> {
    let mut found = Vec::new();
    for entry in unless_gone(fs::read_dir(folder))?.into_iter().flatten() {
        let entry = entry?;
        let kind = unless_gone(entry.file_type())?.and_then(Kind::of);
        let name = entry.file_name();
        found.extend(kind.filter(|_| name != ".renium").map(|kind| (name, kind)));
    }
    found.sort_unstable_by(|(name, _), (other, _)| name.cmp(other));
    Ok(found)
}

/// Adds what stands in a folder and in those below it, whose entries stand next
/// in `deeper`, in the order of the paths.
fn take_in(
    listing: &mut Listing,
    (folder, entries): (PathBuf, Entries),
    deeper: &mut [std::vec::IntoIter<(PathBuf, Entries)>],
) {
    listing.folders.push(folder.clone());
    for (name, kind) in entries {
        match kind {
            Kind::File => listing.files.push(folder.join(name)),
            Kind::Link => listing.links.push(folder.join(name)),
            Kind::Folder => {
                if let Some((next, deeper)) = deeper.split_first_mut()
                    && let Some(below) = next.next()
                {
                    take_in(listing, below, deeper);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_listed_once_while_a_read_lasts_and_in_the_order_of_its_paths() {
        let root = crate::tests::support::temp_dir("listing");
        let put = |file: &str| {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        };
        for file in [
            "b.luau",
            "a/z.luau",
            "a/b/c.luau",
            "a.luau",
            "a b/x.luau",
            "c/d/e/f.luau",
        ] {
            put(file);
        }
        let names = |listing: &Listing, folder: &Path| {
            let files = listing.under(folder).iter();
            files
                .map(|file| file.strip_prefix(&root).unwrap().to_path_buf())
                .collect::<Vec<_>>()
        };
        let mut walked = walkdir::WalkDir::new(&root)
            .into_iter()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.path().strip_prefix(&root).unwrap().to_path_buf())
            .collect::<Vec<_>>();
        walked.sort();
        let listing = Listing::of(&root);
        assert_eq!(names(&listing, &root), walked);
        assert_eq!(names(&listing, &root.join("a")).len(), 2);
        assert!(names(&listing, &root.join("a/b/c.luau")).len() == 1);
        assert!(listing.has(&root.join("a b/x.luau")) && !listing.has(&root.join("a b")));

        put("new.luau");
        assert!(Listing::of(&root).has(&root.join("new.luau")));
        let outer = ListedOnce::begin();
        let held = Listing::of(&root);
        put("a/later.luau");
        {
            let _inner = ListedOnce::begin();
            assert!(Arc::ptr_eq(&held, &Listing::of(&root.join("a"))));
        }
        assert!(Arc::ptr_eq(&held, &Listing::of(&root)));
        list_again();
        Listing::of(&root.join("a"));
        put("a/latest.luau");
        put("c/latest.luau");
        let folders = ["a", "c"].map(PathBuf::from);
        let standing = standing_at(&root, &folders).unwrap();
        let has = |file: &str| standing.iter().any(|(at, _)| at == Path::new(file));
        assert!(has("a/later.luau") && !has("a/latest.luau") && has("c/latest.luau"));
        let copy = root.join(".renium/copy");
        fs::create_dir_all(&copy).unwrap();
        assert!(Listing::of(&copy).files.is_empty());
        put(".renium/copy/filled.luau");
        assert!(Listing::of(&copy).has(&copy.join("filled.luau")));
        list_again();
        assert!(Listing::of(&root).has(&root.join("a/later.luau")));
        drop(outer);
        put("last.luau");
        assert!(Listing::of(&root).has(&root.join("last.luau")));
        assert!(Listing::of(&root.join("gone")).files.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_listed_where_it_is_asked_for_itself() {
        let root = crate::tests::support::temp_dir("listing-links");
        let elsewhere = crate::tests::support::temp_dir("listing-elsewhere");
        fs::write(elsewhere.join("a.luau"), "").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("Shared")).unwrap();
        let _once = ListedOnce::begin();
        assert!(Listing::of(&root).files.is_empty());
        let linked = Listing::of(&root.join("Shared"));
        assert!(linked.has(&root.join("Shared/a.luau")));
        list_again();
        fs::create_dir(elsewhere.join("Deep")).unwrap();
        fs::write(elsewhere.join("Deep/b.luau"), "").unwrap();
        fs::create_dir(root.join(".renium")).unwrap();
        fs::write(root.join(".renium/state"), "").unwrap();
        let paths = ["", "Shared", "Shared/a.luau", "Shared/Deep", "gone"].map(PathBuf::from);
        let mut standing = standing_at(&root, &paths).unwrap();
        standing.sort_by(|(path, _), (other, _)| path.cmp(other));
        let expected = [
            ("", Kind::Folder),
            ("Shared", Kind::Link),
            ("Shared/Deep", Kind::Folder),
            ("Shared/Deep/b.luau", Kind::File),
            ("Shared/a.luau", Kind::File),
        ];
        assert_eq!(standing, expected.map(|(path, kind)| (path.into(), kind)));
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(elsewhere);
    }
}
