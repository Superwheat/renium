//! The scripts that a staged copy leaves at their sources, for a build or a
//! sourcemap, which only read them. `Listing`, `stands` and `read_script` find
//! them in the copy; what works on its files has them written there first.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use ahash::AHashMap;
use rayon::prelude::*;

use crate::system::files::{FILES_PER_TASK, exact_path_key, retry_denied};

/// A folder of a copy, and its scripts by the `key` of their names.
struct Folder {
    path: PathBuf,
    scripts: BTreeMap<String, Lent>,
}

struct Lent {
    name: OsString,
    source: PathBuf,
}

type Folders = AHashMap<String, Folder>;

static LENT: LazyLock<RwLock<Folders>> = LazyLock::new(RwLock::default);

/// The scripts of a staged service that the name of their row does not lead
/// to, by the ids of their rows.
pub(crate) type ScriptsOfRows = BTreeMap<String, PathBuf>;

/// These scripts of each service of a copy that has some, by the `key` of its
/// folder.
static OF_ROWS: RwLock<BTreeMap<String, ScriptsOfRows>> = RwLock::new(BTreeMap::new());

pub(crate) fn name_scripts_of_rows(service: &Path, scripts: ScriptsOfRows) {
    let mut named = OF_ROWS.write().unwrap_or_else(PoisonError::into_inner);
    match scripts.is_empty() {
        true => named.remove(&key(service)),
        false => named.insert(key(service), scripts),
    };
}

pub(super) fn forget_scripts_of_rows(copy: &Path) {
    let mut named = OF_ROWS.write().unwrap_or_else(PoisonError::into_inner);
    let copy = format!("{}/", key(copy));
    named.retain(|service, _| !service.starts_with(&copy));
}

pub(crate) fn scripts_of_rows(service: &Path) -> ScriptsOfRows {
    let named = OF_ROWS.read().unwrap_or_else(PoisonError::into_inner);
    if named.is_empty() {
        return BTreeMap::new();
    }
    let mut scripts = named.get(&key(service)).cloned().unwrap_or_default();
    scripts.retain(|_, script| stands(script));
    scripts
}

/// Whether the row of the `script` in a staged service has another name or
/// context than the script's file.
pub(crate) fn is_named_by_its_row(service: &Path, script: &Path) -> bool {
    let named = OF_ROWS.read().unwrap_or_else(PoisonError::into_inner);
    if named.is_empty() {
        return false;
    }
    let scripts = named.get(&key(service));
    scripts.is_some_and(|scripts| {
        let name = script.file_name();
        let mut alike = scripts.values().filter(|other| other.file_name() == name);
        alike.any(|other| key(other) == key(script))
    })
}

fn held() -> RwLockReadGuard<'static, Folders> {
    LENT.read().unwrap_or_else(PoisonError::into_inner)
}

fn changed() -> RwLockWriteGuard<'static, Folders> {
    LENT.write().unwrap_or_else(PoisonError::into_inner)
}

/// A path or a name as the system tells it from others.
fn key(path: impl AsRef<Path>) -> String {
    let mut key = exact_path_key(path.as_ref());
    // A push has the services of the copy at `.` in it.
    if key.contains("/./") {
        key = key.replace("/./", "/");
    }
    if cfg!(any(windows, target_os = "macos")) {
        key.make_ascii_lowercase();
    }
    key
}

/// Has each script of a copy stand for the source that is named before it.
pub(super) fn lend(scripts: impl IntoIterator<Item = (PathBuf, PathBuf)>) {
    let mut lent = changed();
    for (source, script) in scripts {
        let (Some(folder), Some(name)) = (script.parent(), script.file_name()) else {
            continue;
        };
        let folder = lent.entry(key(folder)).or_insert_with(|| Folder {
            path: folder.to_path_buf(),
            scripts: BTreeMap::new(),
        });
        let name = name.to_os_string();
        folder.scripts.insert(key(&name), Lent { name, source });
    }
}

/// The names of the scripts that `folder` holds so.
pub(crate) fn names_in(folder: &Path) -> Vec<OsString> {
    let lent = held();
    if lent.is_empty() {
        return Vec::new();
    }
    let scripts = lent.get(&key(folder)).map(|folder| folder.scripts.values());
    let names = scripts.into_iter().flatten();
    names.map(|script| script.name.clone()).collect()
}

fn at<T>(script: &Path, told: impl Fn(&Lent) -> T) -> Option<T> {
    let lent = held();
    if lent.is_empty() {
        return None;
    }
    let folder = lent.get(&key(script.parent()?))?;
    folder.scripts.get(&key(script.file_name()?)).map(told)
}

fn source_of(script: &Path) -> Option<PathBuf> {
    at(script, |script| script.source.clone())
}

/// Whether the script that `path` finds here has a name in another case.
pub(super) fn is_named_otherwise(path: &Path) -> bool {
    at(path, |script| path.file_name() != Some(&script.name)) == Some(true)
}

/// Whether a file, or a script left at its source, stands at `path`.
pub(crate) fn stands(path: &Path) -> bool {
    source_of(path).is_some() || path.is_file()
}

pub(crate) fn read_script(path: &Path) -> io::Result<String> {
    fs::read_to_string(source_of(path).as_deref().unwrap_or(path))
}

/// The script at `path` is a file of the copy from here on, or is gone.
pub(super) fn take_back(path: &Path) {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let none = held().is_empty();
    if !none && let Some(folder) = changed().get_mut(&key(folder)) {
        folder.scripts.remove(&key(name));
    }
}

/// The script at `path` stands at `to` from here on.
pub(super) fn move_script(path: &Path, to: PathBuf) -> io::Result<()> {
    let Some(source) = source_of(path) else {
        return retry_denied(|| fs::rename(path, &to));
    };
    take_back(path);
    lend([(source, to)]);
    Ok(())
}

pub(super) fn take_back_below(folder: &Path) {
    let none = held().is_empty();
    if !none {
        changed().retain(|_, held| !held.path.starts_with(folder));
    }
}

/// The scripts of a folder of a copy that stand at their sources: each source,
/// and the script's path in that folder.
pub(super) fn below(folder: &Path) -> Vec<(PathBuf, PathBuf)> {
    let lent = held();
    let folders = lent
        .values()
        .filter_map(|held| Some((held.path.strip_prefix(folder).ok()?, &held.scripts)));
    let scripts = folders.flat_map(|(below, scripts)| {
        let scripts = scripts.values();
        scripts.map(|script| (script.source.clone(), below.join(&script.name)))
    });
    scripts.collect()
}

/// Writes the scripts of `copy` that stand at their sources. Says whether
/// there were any.
pub(super) fn write_out(copy: &Path) -> io::Result<bool> {
    let scripts = below(copy);
    let writes = scripts.par_iter().with_min_len(FILES_PER_TASK);
    writes.try_for_each(|(source, script)| {
        retry_denied(|| fs::copy(source, copy.join(script))).map(drop)
    })?;
    take_back_below(copy);
    Ok(!scripts.is_empty())
}
