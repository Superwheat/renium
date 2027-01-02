//! The files below a folder of sources, listed once for all that one read of
//! a project asks about them.

use std::any::Any;
use std::cell::{LazyCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use ahash::AHashSet;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::project::config;
use crate::system::files::{
    FOLDERS_PER_TASK, canonical_path, exact_path_key, home_directory, is_kept_stage,
    is_spelled_otherwise, unless_gone,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Folder,
    File,
    /// One that is not followed (`Surroundings`).
    Link,
}

impl Kind {
    fn of(kind: fs::FileType) -> Option<Self> {
        match kind {
            of if of.is_symlink() => Some(Self::Link),
            of if of.is_dir() => Some(Self::Folder),
            of if of.is_file() => Some(Self::File),
            _ => None,
        }
    }

    /// What stands at `path`, or where a link there leads.
    pub(crate) fn behind(path: &Path) -> Option<Self> {
        Self::of(fs::metadata(path).ok()?.file_type())
    }

    /// What stands at `path`, whose own entry is a `kind`.
    pub(crate) fn at(path: &Path, kind: fs::FileType) -> Option<Self> {
        match Self::of(kind) {
            Some(Self::Link) => {
                let around = Surroundings::of(path.parent().unwrap_or(path));
                around.behind(path).or(Some(Self::Link))
            }
            kind => kind,
        }
    }
}

/// What decides whether the links in a folder stand for what they lead to, as
/// those that pnpm makes of packages do.
struct Surroundings {
    /// The project, repository or workspace the folder belongs to.
    whole: Option<PathBuf>,
    /// The folder and those above it, where they really are.
    above: Vec<PathBuf>,
}

impl Surroundings {
    fn of(folder: &Path) -> Self {
        const MARKS: [&str; 6] = [
            ".git",
            "pnpm-workspace.yaml",
            config::PROJECT_FILE_NAME,
            config::PROJECT_JSON_FILE_NAME,
            "default.project.json",
            "default.project.jsonc",
        ];
        let mut above = Vec::new();
        // What was moved aside there is kept as it was.
        if !is_private(folder) {
            above.extend(folder.ancestors().filter_map(|at| canonical_path(at).ok()));
        }
        let home = home_directory().and_then(|home| canonical_path(&home).ok());
        let around = above.first().into_iter().flat_map(|at| at.ancestors());
        let whole = around
            .take_while(|at| home.as_deref() != Some(*at))
            .filter(|at| MARKS.iter().any(|mark| at.join(mark).exists()))
            .last()
            .map(Path::to_path_buf);
        Self { whole, above }
    }

    /// What `link` leads to. None where it leads nowhere, back to a folder it
    /// stands in, or out of the whole and no project file names it.
    fn behind(&self, link: &Path) -> Option<Kind> {
        let real = (!self.above.is_empty()).then(|| canonical_path(link).ok())??;
        let is_within = (self.whole.as_ref()).is_some_and(|whole| real.starts_with(whole));
        let is_reachable = |from: &Path| config::ensure_reachable(from, &real, "").is_ok();
        let is_mapped = || {
            config::names_source(link)
                && (link.parent().into_iter().chain(self.whole.as_deref())).any(is_reachable)
        };
        if self.above.contains(&real) || !is_within && !is_mapped() {
            return None;
        }
        Kind::of(fs::metadata(real).ok()?.file_type())
    }
}

/// Whether `path` is a folder, or a link that stands for one.
pub(crate) fn is_folder(path: &Path) -> bool {
    let entry = fs::symlink_metadata(path).ok();
    entry.and_then(|entry| Kind::at(path, entry.file_type())) == Some(Kind::Folder)
}

/// Why what is behind `link` is not taken; None where it leads nowhere, as the
/// lock of an editor does.
pub(crate) fn link_refusal(link: &Path) -> Option<String> {
    let real = canonical_path(link).ok()?;
    let around = Surroundings::of(link.parent()?);
    let (link, to) = (link.display(), real.display());
    Some(match around.above.contains(&real) {
        true => format!("{link} is a symlink to {to}, a folder that it stands in. Remove it"),
        false => format!(
            "{link} is a symlink out of the project to {to}, which is not followed. Give the link a \"$path\" of its own in the project file to sync what is there"
        ),
    })
}

/// What a walk of folders finds, each kind in the order of the paths, without
/// what Renium keeps for itself in a project.
#[derive(Default)]
pub(crate) struct Listing {
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    links: Vec<PathBuf>,
    /// Those that are followed, among the files or folders too.
    followed: Vec<PathBuf>,
    /// The folders that could not be read, and why.
    unread: Vec<(PathBuf, String)>,
}

/// What was read while `ListedOnce` lives.
#[derive(Default)]
struct Held {
    /// The number of the `ListedOnce` it is of.
    number: u64,
    listings: Vec<Arc<Listing>>,
    /// What `held_once` read, each with what was asked for.
    answers: Answers,
    /// The same of `said_once`.
    said: Answers,
    /// The project files in the folders that were listed so far.
    projects: Vec<ListedProjects>,
    /// Whether this thread changes files by now (`stop_listing`).
    is_over: bool,
}

type Answers = Vec<Box<dyn Any>>;

struct ListedProjects {
    folders: Vec<PathBuf>,
    /// The links in them that were not followed.
    links: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl ListedProjects {
    fn under(&self, source: &Path) -> Option<Vec<PathBuf>> {
        let is_within = |folders: &[PathBuf]| folders.iter().any(|at| source.starts_with(at));
        let is_listed = is_within(&self.folders) && !is_within(&self.links);
        is_listed.then(|| below(&self.files, source).to_vec())
    }
}

impl Held {
    fn answers(&mut self) -> Option<&mut Answers> {
        (!self.is_over).then_some(&mut self.answers)
    }

    fn said(&mut self) -> Option<&mut Answers> {
        Some(&mut self.said)
    }

    fn ask_again(&mut self) {
        self.said.clear();
        self.projects.clear();
    }
}

thread_local! {
    static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
    /// The folders this thread listed, each time it did.
    #[cfg(test)]
    pub(crate) static LISTED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// While it lives, this thread lists each folder once and reads once what goes
/// through `held_once`: for what reads the files of a project and changes none
/// of them. The private copies it makes of them, which it does change, are not
/// among them.
pub(crate) struct ListedOnce {
    around: Around,
    of_this_thread: PhantomData<*const ()>,
}

/// What a `ListedOnce` began in.
enum Around {
    Nothing,
    /// One that `stop_listing` ended.
    Over,
    Another,
}

static BEGUN: AtomicU64 = AtomicU64::new(1);

/// The number of the `ListedOnce` that this thread has.
pub(crate) fn holding() -> Option<u64> {
    HELD.with_borrow(|held| {
        let held = held.as_ref().filter(|held| !held.is_over);
        held.map(|held| held.number)
    })
}

impl ListedOnce {
    pub(crate) fn begin() -> Self {
        let around = HELD.with_borrow_mut(|held| {
            let around = match held {
                None => Around::Nothing,
                Some(held) if held.is_over => Around::Over,
                Some(_) => return Around::Another,
            };
            let held = held.get_or_insert_default();
            held.number = BEGUN.fetch_add(1, Ordering::Relaxed);
            held.is_over = false;
            around
        });
        Self {
            around,
            of_this_thread: PhantomData,
        }
    }

    /// Of a whole request, which may change files: holds what `said_once`
    /// reads, and the listings only of each `begin` in it.
    pub(crate) fn of_request() -> Self {
        let held = Self::begin();
        if matches!(held.around, Around::Nothing) {
            stop_listing();
        }
        held
    }
}

impl Drop for ListedOnce {
    fn drop(&mut self) {
        match self.around {
            Around::Nothing => HELD.set(None),
            Around::Over => stop_listing(),
            Around::Another => {}
        }
    }
}

/// Each listing reads the folders again from here on: this thread is about to
/// change files, or looks for what others changed. What `said_once` read
/// stays until `list_again`, which changing a project file takes.
pub(crate) fn stop_listing() {
    HELD.with_borrow_mut(|held| {
        if let Some(held) = held {
            held.is_over = true;
            held.listings.clear();
            held.answers.clear();
        }
    });
}

/// The folders are listed anew from here on: this thread changed files.
pub(crate) fn list_again() {
    HELD.with_borrow_mut(|held| {
        if let Some(held) = held {
            held.listings.clear();
            held.answers.clear();
            held.ask_again();
        }
    });
}

/// What `held_once` gave is read again from here on, and what `said_once` did
/// where a project file is among the files that this thread wrote, all of them
/// there before. The listings stand.
pub(crate) fn read_again(with_projects: bool) {
    HELD.with_borrow_mut(|held| {
        if let Some(held) = held {
            held.answers.clear();
            if with_projects {
                held.ask_again();
            }
        }
    });
}

/// What `read` gives for `asked`, read once while `ListedOnce` lives, unless
/// it no longer `stands`.
pub(crate) fn held_once<K: PartialEq + 'static, T: Clone + 'static>(
    asked: K,
    stands: impl Fn(&T) -> bool,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    once(Held::answers, asked, stands, read)
}

/// `held_once` for what the project files in the folders of a project say,
/// which a whole request goes by, beyond `stop_listing` too.
pub(crate) fn said_once<K: PartialEq + 'static, T: Clone + 'static>(
    asked: K,
    stands: impl Fn(&T) -> bool,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    once(Held::said, asked, stands, read)
}

fn once<K: PartialEq + 'static, T: Clone + 'static>(
    answers: fn(&mut Held) -> Option<&mut Answers>,
    asked: K,
    stands: impl Fn(&T) -> bool,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let found = HELD.with_borrow_mut(|held| {
        let answers = held.as_mut().and_then(answers)?.iter().rev();
        let mut answers = answers.filter_map(|held| held.downcast_ref::<(K, T)>());
        answers.find_map(|(known, answer)| (*known == asked).then(|| answer.clone()))
    });
    if let Some(found) = found.filter(stands) {
        return Ok(found);
    }
    let answer = read()?;
    HELD.with_borrow_mut(|held| {
        if let Some(answers) = held.as_mut().and_then(answers) {
            answers.push(Box::new((asked, answer.clone())));
        }
    });
    Ok(answer)
}

pub(crate) fn is_private(path: &Path) -> bool {
    path.iter().any(|part| part == ".renium")
}

/// Those of `paths` that only another one of them is the name of now.
fn renamed_in_case<'a>(root: &Path, paths: &BTreeSet<&'a PathBuf>) -> HashSet<&'a PathBuf> {
    let mut renamed = HashSet::new();
    if !cfg!(any(windows, target_os = "macos")) {
        return renamed;
    }
    let mut known = HashMap::<String, &PathBuf>::new();
    for path in paths {
        let Some(twin) = known.insert(exact_path_key(path).to_lowercase(), path) else {
            continue;
        };
        let same = path.components().zip(twin.components());
        let same = same.take_while(|(name, other)| name == other);
        let shared = root.join(same.map(|(name, _)| name).collect::<PathBuf>());
        let is_old = |path: &&PathBuf| is_spelled_otherwise(&shared, &root.join(path));
        renamed.extend([*path, twin].into_iter().filter(is_old));
    }
    renamed
}

/// Those of `paths` of the folder `root` that are surely not there. Most of
/// those a plan asks about are not, and one read of a folder tells it for all
/// that would stand in it. What may be there under another spelling, and what
/// a folder with much more in it holds, is left to a look of its own.
fn surely_absent<'a>(root: &Path, paths: &BTreeSet<&'a PathBuf>) -> HashSet<&'a PathBuf> {
    let mut beside = HashMap::<&Path, Vec<(&PathBuf, &str)>>::new();
    for path in paths {
        let name = path.file_name().and_then(|name| name.to_str());
        let plain = |name: &&str| {
            name.is_ascii() && !name.contains(['~', ':']) && !name.ends_with(['.', ' '])
        };
        let name = name.filter(plain);
        if let (Some(name), Some(folder)) = (name, path.parent()) {
            beside.entry(folder).or_default().push((path, name));
        }
    }
    let mut absent = HashSet::new();
    for (folder, asked) in beside.into_iter().filter(|(_, asked)| asked.len() >= 4) {
        let most = asked.len() * 8;
        let there = match fs::read_dir(root.join(folder)) {
            Ok(entries) => (entries.take(most + 1))
                .map(|entry| entry.ok()?.file_name().into_string().ok())
                .map(|name| name.filter(|name| name.is_ascii()))
                .map(|name| name.map(|name| name.to_ascii_lowercase()))
                .collect::<Option<Vec<_>>>()
                .filter(|there| there.len() <= most),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(Vec::new()),
            Err(_) => None,
        };
        if let Some(there) = there {
            let there = there.into_iter().collect::<HashSet<_>>();
            let gone = asked.into_iter();
            let gone = gone.filter(|(_, name)| !there.contains(&name.to_ascii_lowercase()));
            absent.extend(gone.map(|(path, _)| path));
        }
    }
    absent
}

/// What stands at and below `paths` of the folder `root`, each place once, by
/// its path there.
pub(crate) fn standing_at<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<Vec<(PathBuf, Kind)>> {
    let (mut single, mut folders) = (Vec::new(), Vec::new());
    let paths = paths.into_iter().collect::<BTreeSet<_>>();
    let mut left_out = renamed_in_case(root, &paths);
    left_out.extend(surely_absent(root, &paths));
    for path in paths.into_iter().filter(|path| !left_out.contains(path)) {
        let at = root.join(path);
        let look = unless_gone(fs::symlink_metadata(&at));
        let look = look.with_context(|| format!("Failed to inspect {}", at.display()))?;
        match look.map(|found| Kind::at(&at, found.file_type())) {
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
    let is_listed = |at: &Path| {
        let mut listed = listed.iter();
        listed.any(|(folder, listing)| at.starts_with(folder) && listing.holds(at))
    };
    single.retain(|(at, _)| !is_listed(at));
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
        #[cfg(test)]
        LISTED.with_borrow_mut(|listed| listed.extend_from_slice(&folders));
        let read = Arc::new(Self::read(&folders));
        // What stands in a copy changes while a command works with it.
        let of_copy = |folder: &PathBuf| is_private(folder) || is_kept_stage(folder);
        if !folders.iter().any(of_copy) && Self::saw(folders, &read.files, &read.links) {
            HELD.with_borrow_mut(|held| {
                if let Some(held) = held.as_mut().filter(|held| !held.is_over) {
                    held.listings.push(Arc::clone(&read));
                }
            });
        }
        read
    }

    /// Has `projects_under` answer by a walk that found these `files` in
    /// `folders`, and `links` it may not have followed. False where nothing is
    /// held of them.
    pub(crate) fn saw<'a>(
        folders: Vec<PathBuf>,
        files: impl IntoIterator<Item = &'a PathBuf>,
        links: &[PathBuf],
    ) -> bool {
        HELD.with_borrow_mut(|held| {
            let Some(held) = held else {
                return false;
            };
            let files = files.into_iter();
            let files = files.filter(|file| config::is_nested_project_path(file));
            let mut files = files.cloned().collect::<Vec<_>>();
            files.sort_unstable();
            files.dedup();
            let links = links.to_vec();
            held.projects.push(ListedProjects {
                folders,
                links,
                files,
            });
            true
        })
    }

    /// The listing of a folder as it stands now, whatever this thread holds.
    pub(crate) fn anew(folder: &Path) -> Self {
        Self::read(&[folder.to_path_buf()])
    }

    /// `anew` of several folders, which may be one in another.
    pub(crate) fn all_anew(folders: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut folders = folders.into_iter().collect::<Vec<_>>();
        folders.sort_unstable();
        folders.dedup_by(|folder, above| folder.starts_with(above));
        Self::read(&folders)
    }

    /// What stands in `folder` itself.
    pub(crate) fn level(folder: &Path) -> Result<Self> {
        let entries =
            entries_of(folder).with_context(|| format!("Failed to read {}", folder.display()))?;
        let mut listing = Self::default();
        for (name, kind, _) in entries {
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

    /// The project files that `source` is or holds, by what was listed since
    /// the outermost `ListedOnce` began where that was there.
    pub(crate) fn projects_under(source: &Path) -> Vec<PathBuf> {
        let listed = HELD.with_borrow(|held| {
            let mut listed = held.iter().flat_map(|held| held.projects.iter().rev());
            listed.find_map(|projects| projects.under(source))
        });
        let listed = listed.or_else(|| source.is_file().then(|| vec![source.to_path_buf()]));
        let mut files = listed.unwrap_or_else(|| Self::of(source).under(source).to_vec());
        files.retain(|file| config::is_nested_project_path(file));
        files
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

    /// The links below `folder` that are not followed.
    pub(crate) fn links_under(&self, folder: &Path) -> &[PathBuf] {
        below(&self.links, folder)
    }

    /// The links that are followed.
    pub(crate) fn followed(self) -> Vec<PathBuf> {
        self.followed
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
        let roots = (roots.iter()).map(|root| (root.clone(), root.is_symlink(), None));
        let (mut read, mut depth) = (Vec::new(), roots.collect::<Vec<_>>());
        while !depth.is_empty() {
            let folders = depth.into_par_iter().with_min_len(FOLDERS_PER_TASK);
            let entries = folders.map(|(folder, is_link, parts)| {
                let parts = parts.or_else(|| is_link.then(|| parts_behind(&folder))?);
                let mut entries = entries_of(&folder);
                if let (Some(parts), Ok(entries)) = (&parts, &mut entries) {
                    entries.retain(|(name, ..)| leads_to_a_part(parts, &folder.join(name)));
                }
                (folder, parts, entries)
            });
            let mut entries_by_folder = Vec::new();
            depth = Vec::new();
            for (folder, parts, entries) in entries.collect::<Vec<_>>() {
                let entries = entries.unwrap_or_else(|error| {
                    listing.unread.push((folder.clone(), error.to_string()));
                    Vec::new()
                });
                let followed =
                    (entries.iter()).filter(|(_, kind, is_link)| *is_link && *kind != Kind::Link);
                (listing.followed).extend(followed.map(|(name, ..)| folder.join(name)));
                let below = (entries.iter()).filter(|(_, kind, _)| *kind == Kind::Folder);
                depth.extend(below.map(|(name, _, is_link)| {
                    let at = folder.join(name);
                    let is_part = |parts: &Parts| parts.iter().any(|part| at.starts_with(part));
                    let parts = parts.clone().filter(|parts| !is_part(parts));
                    (at, *is_link, parts)
                }));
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

/// The files and folders that a project is made of.
type Parts = Arc<BTreeSet<PathBuf>>;

/// Those of the project in the folder behind a link, for a package of a
/// workspace has its tools beside them, each with links to more.
fn parts_behind(link: &Path) -> Option<Parts> {
    let project = config::default_project_in(link)?;
    config::parts_of_project(&project).ok().map(Arc::new)
}

fn leads_to_a_part(parts: &Parts, at: &Path) -> bool {
    (parts.iter()).any(|part| part.starts_with(at) || at.starts_with(part))
}

/// The name of what stands in a folder and whether it is behind a link, in
/// order.
type Entries = Vec<(OsString, Kind, bool)>;

fn entries_of(folder: &Path) -> std::io::Result<Entries> {
    let around = LazyCell::new(|| Surroundings::of(folder));
    let mut found = Vec::new();
    for entry in unless_gone(fs::read_dir(folder))?.into_iter().flatten() {
        let entry = entry?;
        let Some(kind) = unless_gone(entry.file_type())?.and_then(Kind::of) else {
            continue;
        };
        let name = entry.file_name();
        if name != ".renium" && !is_apple_double(&entry.path()) {
            let behind = (kind == Kind::Link).then(|| around.behind(&entry.path()));
            let is_link = behind.is_some();
            found.push((name, behind.flatten().unwrap_or(kind), is_link));
        }
    }
    let lent = config::lent::names_in(folder);
    if !lent.is_empty() {
        found.retain(|(name, ..)| !lent.contains(name));
        found.extend(lent.into_iter().map(|name| (name, Kind::File, false)));
    }
    found.sort_unstable_by(|(name, ..), (other, ..)| name.cmp(other));
    Ok(found)
}

/// Whether macOS made this file for what a disk cannot keep with a file: one
/// stands beside each on some drives, and in archives made on a Mac.
pub(crate) fn is_apple_double(file: &Path) -> bool {
    let mut start = [0; 4];
    (file.file_name()).is_some_and(|name| name.as_encoded_bytes().starts_with(b"._"))
        && fs::File::open(file)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok()
        && start == [0, 5, 22, 7]
}

/// Adds what stands in a folder and in those below it, whose entries stand next
/// in `deeper`, in the order of the paths.
fn take_in(
    listing: &mut Listing,
    (folder, entries): (PathBuf, Entries),
    deeper: &mut [std::vec::IntoIter<(PathBuf, Entries)>],
) {
    listing.folders.push(folder.clone());
    for (name, kind, _) in entries {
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
    fn what_is_asked_about_beside_each_other_stands_as_each_look_tells() {
        let root = crate::tests::support::temp_dir("asked-beside");
        let put = |file: &str| {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        };
        for file in ["few/A.luau", "few/B.meta.json", "few/Kit/init.luau", "file"] {
            put(file);
        }
        for number in 0..120 {
            put(&format!("many/{number}.luau"));
        }
        put("other/\u{212a}it.luau");
        let names = [
            "A.luau",
            "a.LUAU",
            "B",
            "B.meta.json",
            "B.meta.jsonc",
            "Kit",
            "kit",
            "Kit.luau",
            "59.luau",
            "60.luau",
            "kit.luau",
            "A.luau.",
            "KIT~1",
            "\u{e9}.luau",
            "file",
        ];
        for folder in ["few", "many", "other", "gone", "gone/deeper", ""] {
            for asked in [&names[..3], &names[..]] {
                let asked = asked.iter().map(|name| Path::new(folder).join(name));
                let asked = asked.collect::<Vec<_>>();
                let absent = surely_absent(&root, &asked.iter().collect());
                for path in &asked {
                    let is_there = fs::symlink_metadata(root.join(path)).is_ok();
                    assert!(!is_there || !absent.contains(path), "{}", path.display());
                }
                let told = absent.len();
                match (folder, asked.len()) {
                    ("gone" | "gone/deeper", 15) => assert_eq!(told, 12),
                    ("few", 15) => assert_eq!(told, 7),
                    ("many" | "other", _) | (_, 3) => assert_eq!(told, 0),
                    _ => assert!(told > 0),
                }
            }
        }
    }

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
        assert!(listing.followed.is_empty(), "no link stands there");
        assert_eq!(names(&listing, &root), walked);
        assert_eq!(names(&listing, &root.join("a")).len(), 2);
        assert!(names(&listing, &root.join("a/b/c.luau")).len() == 1);
        assert!(listing.has(&root.join("a b/x.luau")) && !listing.has(&root.join("a b")));

        put("new.luau");
        let new = Listing::of(&root);
        assert!(new.has(&root.join("new.luau")));
        put("._named so.luau");
        fs::write(root.join("new.luau"), b"\0\x05\x16\x07 of its own").unwrap();
        fs::write(root.join("._new.luau"), b"\0\x05\x16\x07\0\x02\0\0Mac OS X").unwrap();
        assert_eq!(
            names(&Listing::of(&root), &root).len(),
            names(&new, &root).len() + 1
        );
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

    #[test]
    fn what_project_files_say_is_asked_once_in_a_request() {
        let said = |now: u8| said_once("said", |_| true, || Ok(now)).unwrap();
        let held = |now: u8| held_once("held", |_| true, || Ok(now)).unwrap();
        let outer = ListedOnce::begin();
        assert_eq!((said(1), held(1)), (1, 1));
        stop_listing();
        assert_eq!((said(2), held(2), holding()), (1, 2, None));
        let inner = ListedOnce::begin();
        assert_eq!((said(3), held(3), held(4)), (1, 3, 3));
        drop(inner);
        assert_eq!((said(4), held(4)), (1, 4));
        for (again, first) in [
            ((|| read_again(false)) as fn(), 1),
            (|| read_again(true), 5),
            (list_again, 6),
        ] {
            again();
            assert_eq!(said(if first == 1 { 4 } else { first }), first);
        }
        drop(outer);
        assert_eq!(said(7), 7);
        let request = ListedOnce::of_request();
        assert_eq!((said(8), said(9), held(8), held(9)), (8, 8, 8, 9));
        drop(request);
        assert_eq!(said(9), 9);
    }

    #[test]
    fn a_file_beside_a_listed_folder_stands_too() -> Result<()> {
        let root = crate::tests::support::temp_dir("beside-a-folder");
        fs::create_dir_all(root.join("src/New"))?;
        for file in ["src/New/In.luau", "src/New.txt"] {
            fs::write(root.join(file), "")?;
        }
        let _held = ListedOnce::begin();
        Listing::of(&root.join("src"));
        let paths = ["src/New", "src/New.txt"].map(PathBuf::from);
        let standing = standing_at(&root, &paths)?.into_iter();
        let standing = standing.map(|(at, _)| at).collect::<Vec<_>>();
        let expected = ["src/New.txt", "src/New/In.luau", "src/New"];
        assert_eq!(standing, expected.map(PathBuf::from));
        Ok(())
    }

    #[test]
    fn a_name_that_changed_in_case_alone_stands_once() {
        let root = crate::tests::support::temp_dir("listing-case");
        let put = |file: &str| {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), "").unwrap();
        };
        put("Src/config.luau");
        put("Src/kit/Tool.luau");
        let asked = ["Src/Config.luau", "Src/config.luau", "Src/Kit", "Src/kit"];
        let standing = standing_at(&root, &asked.map(PathBuf::from)).unwrap();
        let expected = [
            ("Src/config.luau", Kind::File),
            ("Src/kit/Tool.luau", Kind::File),
            ("Src/kit", Kind::Folder),
        ];
        assert_eq!(standing, expected.map(|(path, kind)| (path.into(), kind)));
        // A project file may name a folder in another case than the disk.
        if cfg!(windows) {
            let standing = standing_at(&root, &[PathBuf::from("SRC/config.luau")]).unwrap();
            assert_eq!(standing, [("SRC/config.luau".into(), Kind::File)]);
        }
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

    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_within_the_project_or_where_that_names_it() {
        let root = crate::tests::support::temp_dir("listing-followed");
        let elsewhere = crate::tests::support::temp_dir("listing-not-followed");
        let put = |file: &Path, text: &str| {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let link = |to: &Path, at: &str| {
            fs::create_dir_all(root.join(at).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to, root.join(at)).unwrap();
        };
        put(&elsewhere.join("a.luau"), "");
        put(&root.join("pnpm-workspace.yaml"), "");
        put(
            &root.join("game/default.project.json"),
            r#"{"tree":{"$className":"DataModel","ReplicatedStorage":{"named":{"$path":"named"}}}}"#,
        );
        put(
            &root.join("lib/default.project.json"),
            r#"{"name":"lib","tree":{"$path":"out"}}"#,
        );
        put(&root.join("lib/out/init.luau"), "");
        put(&root.join("lib/tools/not-a-part.luau"), "");
        let up = Path::new("../..");
        link(&up.join("lib"), "game/src/lib");
        link(&up.join("lib/out/init.luau"), "game/src/file.luau");
        link(&up.join("game"), "game/src/round");
        link(&elsewhere, "game/src/other");
        link(Path::new("gone"), "game/src/gone");
        link(&elsewhere, "game/named");
        let mut followed = Listing::anew(&root.join("game/src")).followed();
        followed.sort();
        let links = ["file.luau", "lib"].map(|name| root.join("game/src").join(name));
        assert_eq!(followed, links);
        let paths = ["game/src", "game/named"].map(PathBuf::from);
        let mut standing = standing_at(&root, &paths).unwrap();
        standing.sort_by(|(path, _), (other, _)| path.cmp(other));
        let expected = [
            ("game/named", Kind::Folder),
            ("game/named/a.luau", Kind::File),
            ("game/src", Kind::Folder),
            ("game/src/file.luau", Kind::File),
            ("game/src/gone", Kind::Link),
            ("game/src/lib", Kind::Folder),
            ("game/src/lib/default.project.json", Kind::File),
            ("game/src/lib/out", Kind::Folder),
            ("game/src/lib/out/init.luau", Kind::File),
            ("game/src/other", Kind::Link),
            ("game/src/round", Kind::Link),
        ];
        assert_eq!(standing, expected.map(|(path, kind)| (path.into(), kind)));
        let refusal = |link: &str| link_refusal(&root.join("game/src").join(link));
        assert!(refusal("other").unwrap().contains("out of the project"));
        assert!(refusal("round").unwrap().contains("stands in"));
        assert_eq!(refusal("gone"), None);
        let stays_inside = |path: &str| {
            crate::system::files::ensure_existing_ancestor_inside(&root, &root.join(path), "It")
        };
        stays_inside("game/named/new.luau").unwrap();
        for path in ["game/src/other/new.luau", "game/../../new.luau"] {
            assert!(stays_inside(path).is_err(), "{path}");
        }
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(elsewhere);
    }
}
