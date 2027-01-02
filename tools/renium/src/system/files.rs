use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::app::timing::current_millis;
use crate::daemon::is_process_alive;
use crate::system::LockRecover;
use crate::system::contents;
use crate::system::listing::Kind;

pub(crate) const SERVICE_SETTINGS_FILE_NAME: &str = "__roblox_sync_settings.renium";

static EXECUTABLE: OnceLock<PathBuf> = OnceLock::new();

/// The file of the running program, found once: an update puts another file in
/// its place, and Linux then gives the name the old one had last.
pub(crate) fn resolved_current_executable() -> io::Result<PathBuf> {
    if let Some(known) = EXECUTABLE.get() {
        return Ok(known.clone());
    }
    Ok(count_as(still_there(std::env::current_exe()?)))
}

/// From here on this process counts as the one of `program`, unless its own was
/// asked for before. Tells which one it is.
pub(crate) fn count_as(program: PathBuf) -> PathBuf {
    let program = fs::canonicalize(&program).unwrap_or(program);
    EXECUTABLE.get_or_init(|| program).clone()
}

/// Linux names the file of a program so once another one lies in its place.
fn still_there(program: PathBuf) -> PathBuf {
    let named = program.to_str();
    let place = named.and_then(|name| name.strip_suffix(" (deleted)"));
    match place.map(PathBuf::from) {
        Some(place) if !program.exists() && place.is_file() => place,
        _ => program,
    }
}

/// Linux tells names in upper and lower case apart.
#[cfg(not(target_os = "linux"))]
#[test]
fn a_file_is_known_by_its_name_on_disk_also_below_a_linked_folder() {
    let root = crate::tests::support::temp_dir("spelled-otherwise");
    let [packages, shared] = ["packages", "Shared"].map(|name| root.join(name));
    fs::create_dir(&packages).unwrap();
    fs::write(packages.join("Door.luau"), "").unwrap();
    crate::automation::reconcile::create_symlink(&packages, &shared, true).unwrap();
    for folder in ["packages", "Shared"] {
        let told = ["Door.luau", "door.luau", "Gate.luau"]
            .map(|name| is_spelled_otherwise(&root, &root.join(folder).join(name)));
        assert_eq!(told, [false, true, false], "{folder}");
    }
    #[cfg(windows)]
    assert!(entry_on_disk(&packages.join("Gate.luau")).is_err());
}

/// The end of an older update runs from a copy that is thrown away.
#[test]
fn what_an_update_starts_runs_from_the_installed_program() {
    if !crate::tests::support::runs_in_its_own_process(
        "system::files::what_an_update_starts_runs_from_the_installed_program",
    ) {
        return;
    }
    let installed = crate::tests::support::temp_dir("installed-program").join("renium");
    fs::write(&installed, "").unwrap();
    let installed = fs::canonicalize(installed).unwrap();
    assert_eq!(count_as(installed.clone()), installed);
    assert_eq!(resolved_current_executable().unwrap(), installed);
}

#[test]
fn a_replaced_program_is_found_in_its_place() {
    let folder = crate::tests::support::temp_dir("replaced-program");
    let (place, named) = (folder.join("renium"), folder.join("renium (deleted)"));
    assert_eq!(still_there(named.clone()), named);
    fs::write(&place, "new").unwrap();
    assert_eq!(still_there(named.clone()), place);
    fs::write(&named, "its own name").unwrap();
    assert_eq!(still_there(named.clone()), named);
}

pub(crate) struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    pub(crate) fn new(action: F) -> Self {
        Self(Some(action))
    }

    pub(crate) fn run(&mut self) {
        if let Some(action) = self.0.take() {
            action();
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        self.run();
    }
}

/// What was read of a listed entry; None where it is gone since.
pub(crate) fn unless_gone<T>(read: io::Result<T>) -> io::Result<Option<T>> {
    match read {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

/// When a program of an installation came here. The Nix store gives every file
/// the same date, the first second of 1970, so there it is when it was put there.
pub(crate) fn came_at(file: &fs::Metadata) -> io::Result<SystemTime> {
    let written = file.modified()?;
    #[cfg(unix)]
    if written < SystemTime::UNIX_EPOCH + Duration::from_secs(24 * 60 * 60) {
        use std::os::unix::fs::MetadataExt;
        let (seconds, rest) = (file.ctime().max(0) as u64, file.ctime_nsec() as u32);
        return Ok(SystemTime::UNIX_EPOCH + Duration::new(seconds, rest));
    }
    Ok(written)
}

/// Whether nothing is at `path`, also at a second look (`still_gone`).
pub(crate) fn is_gone(path: &Path) -> bool {
    !path.exists() && !still_gone(Path::new("."), vec![path]).is_empty()
}

/// The text of the file at `path`; None where there is none.
pub(crate) fn read_if_there(path: &Path) -> Result<Option<String>> {
    let read = || unless_gone(fs::read_to_string(path));
    let text = match read() {
        Ok(None) if !is_gone(path) => read(),
        text => text,
    };
    text.with_context(|| format!("Failed to read {}", path.display()))
}

/// An archive made with another code page unpacks such names on Linux.
pub(crate) fn check_utf8_name(path: &Path) -> Result<()> {
    anyhow::ensure!(
        path.to_str().is_some(),
        "The name of {} is not UTF-8, so Renium cannot sync it. Rename it",
        path.display()
    );
    Ok(())
}

pub(crate) fn home_directory() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|home| home.is_dir())
}

pub(crate) fn service_settings_path(service_dir: &Path) -> PathBuf {
    crate::project::storage::settings_path(service_dir)
        .unwrap_or_else(|| service_dir.join(SERVICE_SETTINGS_FILE_NAME))
}

pub(crate) fn is_service_settings_file_name(name: &str) -> bool {
    ends_with_ignore_ascii_case(name, ".renium")
}

pub(crate) fn path_extension_is(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|expected| extension.eq_ignore_ascii_case(expected))
        })
}

pub(crate) fn ends_with_ignore_ascii_case(value: &str, suffix: &str) -> bool {
    value
        .get(value.len().saturating_sub(suffix.len())..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

pub(crate) fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        key.make_ascii_lowercase();
        key = key.replace('\\', "/");
    }
    key
}

/// Whether what `path` finds has another name below `root` that differs in upper
/// and lower case alone: Windows and the Mac find what was renamed so by its
/// old name too.
pub(crate) fn is_spelled_otherwise(root: &Path, path: &Path) -> bool {
    if !cfg!(any(windows, target_os = "macos")) || !path.starts_with(root) {
        return false;
    }
    let mut below = path.ancestors().take_while(|at| *at != root);
    below.any(|at| {
        let held = at.file_name().zip(name_on_disk(at));
        held.is_some_and(|(name, held)| {
            let [name, held] = [name, &held].map(|name| name.to_string_lossy());
            name != held && name.to_lowercase() == held.to_lowercase()
        })
    })
}

/// The name that the folder of `path` has it under.
#[cfg(windows)]
fn name_on_disk(path: &Path) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;

    let name = entry_on_disk(path).ok()?.cFileName;
    let end = name.iter().position(|unit| *unit == 0)?;
    Some(std::ffi::OsString::from_wide(&name[..end]))
}

#[cfg(not(windows))]
fn name_on_disk(path: &Path) -> Option<std::ffi::OsString> {
    let real = fs::canonicalize(path).ok()?;
    real.file_name().map(std::ffi::OsStr::to_os_string)
}

/// What the folder of `path` tells of it, without opening it.
#[cfg(windows)]
pub(crate) fn entry_on_disk(
    path: &Path,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::WIN32_FIND_DATAW> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};

    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut found = unsafe { std::mem::zeroed::<WIN32_FIND_DATAW>() };
    let search = unsafe { FindFirstFileW(name.as_ptr(), &mut found) };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    unsafe { FindClose(search) };
    Ok(found)
}

pub(crate) fn exact_path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A path as one word of a command that every shell takes.
pub(crate) fn path_word(path: &Path) -> String {
    crate::app::mcp::checks::quoted(&exact_path_key(path))
}

/// A name that says which process gave it, and that no other has.
pub(crate) fn unique_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let (stamp, process) = (current_millis(), std::process::id());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{process}-{stamp}-{count}")
}

pub(crate) fn create_unique_directory(parent: &Path, prefix: &str) -> Result<PathBuf> {
    create_new_directory(parent, |_| unique_name(prefix))
}

/// Makes the first folder of those `named` gives a number from 0 on that
/// `parent` does not hold yet.
pub(crate) fn create_new_directory(
    parent: &Path,
    named: impl Fn(u32) -> String,
) -> Result<PathBuf> {
    const LIMIT: Duration = Duration::from_secs(2);
    let started = Instant::now();
    let mut number = 0;
    loop {
        let path = parent.join(named(number));
        number += 1;
        // Another command removes the parent when it was the last to use it. While it
        // happens a Mac calls that an invalid argument, and Windows denies access.
        match fs::create_dir_all(parent).and_then(|()| fs::create_dir(&path)) {
            Ok(()) => return Ok(path),
            Err(error)
                if started.elapsed() < LIMIT
                    && ([io::ErrorKind::AlreadyExists, io::ErrorKind::NotFound]
                        .contains(&error.kind())
                        || cfg!(target_os = "macos")
                            && error.kind() == io::ErrorKind::InvalidInput
                        || cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied) =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to create {}", path.display()));
            }
        }
    }
}

const TRASH_PREFIX: &str = ".renium-trash-";

/// A folder in a project's `.renium` where a pull prepares its files. It is
/// on the disk of the project, since they are renamed into place.
pub(crate) const EXPORT_STAGE_PREFIX: &str = "export-";

/// The deletions `discard_directory` started that may still be running.
static PENDING_DISCARDS: Mutex<Vec<Discard>> = Mutex::new(Vec::new());

struct Discard {
    parent: PathBuf,
    deletion: JoinHandle<()>,
}

/// Removes a directory tree without making the caller wait for it. The tree is
/// renamed aside, which is instant on one volume, and deleted on a background
/// thread: with antivirus scanning, deleting a staged copy of a large project
/// takes seconds on Windows. Trees left by processes that died before their
/// deletion finished are swept here too, and so are the export stages of such
/// processes, except one that files were moved aside into.
pub(crate) fn discard_directory(path: &Path) {
    let Some(parent) = path.parent() else {
        let _ = fs::remove_dir_all(path);
        return;
    };
    let target = moved_to_trash(path, parent).unwrap_or_else(|_| path.to_path_buf());
    remove_in_background(target, parent.to_path_buf());
}

/// Has nothing stand at `path` any more when it returns, for what is written
/// there next. The deletion goes on in `parent`, as that of
/// `discard_directory` does.
pub(crate) fn clear_directory(path: &Path, parent: &Path) -> Result<()> {
    match moved_to_trash(path, parent) {
        Ok(trash) => {
            remove_in_background(trash, parent.to_path_buf());
            Ok(())
        }
        Err(_) => reach(path, |at| fs::remove_dir_all(at)),
    }
}

fn moved_to_trash(path: &Path, parent: &Path) -> io::Result<PathBuf> {
    let trash = parent.join(unique_name(TRASH_PREFIX));
    fs::rename(path, &trash)?;
    Ok(trash)
}

fn remove_in_background(target: PathBuf, parent: PathBuf) {
    let (background_target, background_parent) = (target.clone(), parent.clone());
    let spawned = std::thread::Builder::new()
        .name("renium-discard".to_string())
        .spawn(move || {
            remove_folder(&background_target);
            sweep_abandoned_trash(&background_parent);
            remove_empty_staging(&background_parent);
        });
    match spawned {
        Ok(deletion) => {
            let mut pending = PENDING_DISCARDS.lock_recover();
            pending.retain(|running| !running.deletion.is_finished());
            pending.push(Discard { parent, deletion });
        }
        Err(_) => remove_folder(&target),
    }
}

/// The files that a thread of the pool takes at once. Waking another one costs
/// as much as several files do, which Windows takes longer to open.
pub(crate) const FILES_PER_TASK: usize = if cfg!(windows) { 8 } else { 64 };

/// `FILES_PER_TASK` for folders that are listed.
pub(crate) const FOLDERS_PER_TASK: usize = if cfg!(windows) { 4 } else { 24 };

/// Has the file at `target` hold what the one at `source` does, `alike` with its
/// date and on a Unix its permissions. A file that is there is written over: a
/// new one takes Windows several times as long. A save that lands meanwhile is
/// let in, which `fs::copy` does not do there.
pub(crate) fn copy_over(source: &Path, target: &Path, alike: bool) -> io::Result<()> {
    const READ_WHOLE: u64 = 1 << 20;
    let mut input = File::open(source)?;
    let about = input.metadata()?;
    let create = || match File::create(target) {
        // One that cannot be written over can still be replaced.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            fs::remove_file(target)?;
            File::create(target)
        }
        made => made,
    };
    let mut held = Vec::new();
    if about.len() <= READ_WHOLE {
        held.reserve_exact(about.len() as usize + 1);
        input.read_to_end(&mut held)?;
    }
    let mut output = create()?;
    output.write_all(&held)?;
    io::copy(&mut input, &mut output)?;
    if alike {
        #[cfg(unix)]
        output.set_permissions(about.permissions())?;
        output.set_modified(about.modified()?)?;
    }
    drop(output);
    if held.len() as u64 == about.len() {
        contents::note_own(target, &held);
    }
    Ok(())
}

/// Removes a folder, those in it on several threads: the disk answers for one
/// file at a time, and most of the time goes into waiting for it.
fn remove_folder(folder: &Path) {
    fn remove(folder: &Path) -> io::Result<()> {
        let (mut folders, mut others) = (Vec::new(), Vec::new());
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            match entry.file_type()?.is_dir() {
                true => folders.push(entry.path()),
                false => others.push(entry.path()),
            }
        }
        folders
            .into_par_iter()
            .try_for_each(|folder| remove(&folder))?;
        (others.into_par_iter().with_min_len(FILES_PER_TASK)).try_for_each(fs::remove_file)?;
        fs::remove_dir(folder)
    }
    if remove(folder).is_err() {
        let _ = fs::remove_dir_all(folder);
    }
}

/// Removes the folder of staged copies in a project's `.renium` once it holds
/// none, and that one where nothing else is in it.
fn remove_empty_staging(folder: &Path) {
    let is_staging = |name: &OsStr| name == "build-staging" || name == "nested-syncback";
    if folder.file_name().is_some_and(is_staging)
        && fs::remove_dir(folder).is_ok()
        && let Some(metadata) = folder.parent()
    {
        let _ = fs::remove_dir(metadata);
    }
}

/// Waits for the deletions `discard_directory` started. The process calls
/// this before it exits: exiting stops the background threads, and a tree
/// they had not finished deleting would stay on disk.
pub(crate) fn wait_for_discards() {
    wait_for_discards_in(|_| true);
}

/// Waits for those deletions that a look into a project could still see. A
/// process that goes on calls this when a command of it is done.
pub(crate) fn wait_for_discards_in_projects() {
    let temporary = std::env::temp_dir();
    wait_for_discards_in(|parent| parent != temporary);
}

fn wait_for_discards_in(is_awaited: impl Fn(&Path) -> bool) {
    // Another caller waits here until the deletions this one took have ended.
    let mut pending = PENDING_DISCARDS.lock_recover();
    for discard in pending.extract_if(.., |discard| is_awaited(&discard.parent)) {
        let _ = discard.deletion.join();
    }
}

/// The folders below the system's temporary one that a process keeps staged
/// copies of projects in.
pub(crate) const KEPT_STAGE_PREFIX: &str = "renium-projection-";

/// Those of them that a process left when it ended (`left_copy`).
pub(crate) const LEFT_STAGE_PREFIX: &str = "renium-composed-";

/// How long one is there that nobody takes.
const LEFT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Whether a path is that of such a copy or in one.
pub(crate) fn is_kept_stage(path: &Path) -> bool {
    path.iter()
        .any(|part| part.to_string_lossy().starts_with(KEPT_STAGE_PREFIX))
}

/// Removes what processes that were killed left in `parent`, while this one
/// goes on.
pub(crate) fn sweep_abandoned(parent: PathBuf) {
    let sweep = std::thread::Builder::new().name("renium-sweep".to_string());
    let _ = sweep.spawn(move || sweep_abandoned_trash(&parent));
}

fn sweep_abandoned_trash(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let is_own = parent.ends_with(".renium");
    let current_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(LEFT_STAGE_PREFIX) {
            let written = entry.metadata().and_then(|folder| folder.modified()).ok();
            let age = written.and_then(|written| written.elapsed().ok());
            // Under another name first: a process may want it just now.
            if age.is_some_and(|age| age > LEFT_FOR)
                && let Ok(trash) = moved_to_trash(&entry.path(), parent)
            {
                remove_folder(&trash);
            }
            continue;
        }
        let Some(pid) = name
            .to_str()
            .and_then(|value| {
                let left = [TRASH_PREFIX, KEPT_STAGE_PREFIX];
                let left = left.iter().find_map(|prefix| value.strip_prefix(prefix));
                left.or_else(|| {
                    value
                        .strip_prefix(EXPORT_STAGE_PREFIX)
                        .filter(|_| is_own && !entry.path().join("previous").exists())
                })
            })
            .and_then(|value| value.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != current_pid && !is_process_alive(pid) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) fn case_folded_path_key(path: &Path) -> String {
    exact_path_key(path).to_lowercase()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let digits = bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    digits
        .map(|digit| char::from(b"0123456789abcdef"[usize::from(digit)]))
        .collect()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// `sha256_hex` of a file, read a piece at a time.
pub(crate) fn file_sha256_hex(path: &Path) -> Result<String> {
    let unread = || format!("Could not read {}", path.display());
    let mut file = File::open(path).with_context(unread)?;
    let mut digest = Sha256::new();
    let mut piece = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut piece).with_context(unread)?;
        if read == 0 {
            return Ok(hex(&digest.finalize()));
        }
        digest.update(&piece[..read]);
    }
}

pub(crate) fn read_json_file<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice(json).with_context(|| format!("Invalid JSON in {}", path.display()))
}

pub(crate) fn read_file_if_present(path: &Path) -> Result<Option<Vec<u8>>> {
    if path.is_file() {
        reach(path, |at| fs::read(at)).map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) fn create_output_writer(path: &Path) -> Result<BufWriter<File>> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    File::create(path)
        .map(BufWriter::new)
        .with_context(|| format!("Failed to write {}", path.display()))
}

pub(crate) fn write_json_file<T: Serialize>(path: &Path, value: &T, compact: bool) -> Result<()> {
    if compact {
        write_json_streaming(path, value)
    } else {
        write_utf8_file(path, &pretty_json_text(value)?)
    }
}

/// The text `write_json_file` writes for `value` when not compact.
pub(crate) fn pretty_json_text<T: Serialize>(value: &T) -> Result<String> {
    let value =
        serde_json::to_value(value).context("Failed to convert JSON value for formatting")?;
    let mut serialized = String::new();
    write_pretty_json_value(&value, 0, &mut serialized)?;
    serialized.push('\n');
    Ok(serialized)
}

fn write_pretty_json_value(value: &Value, indent: usize, out: &mut String) -> Result<()> {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return Ok(());
            }

            out.push('{');
            out.push('\n');
            for (index, (key, child)) in map.iter().enumerate() {
                push_json_indent(out, indent + 1);
                out.push_str(&serde_json::to_string(key).context("Failed to serialize JSON key")?);
                out.push_str(": ");
                write_pretty_json_value(child, indent + 1, out)?;
                if index + 1 < map.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_json_indent(out, indent);
            out.push('}');
            Ok(())
        }
        Value::Array(array) => {
            if array.is_empty() {
                out.push_str("[]");
                return Ok(());
            }

            if is_inline_numeric_array(array) {
                out.push('[');
                for (index, item) in array.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(
                        &serde_json::to_string(item)
                            .context("Failed to serialize numeric array value")?,
                    );
                }
                out.push(']');
                return Ok(());
            }

            out.push('[');
            out.push('\n');
            for (index, item) in array.iter().enumerate() {
                push_json_indent(out, indent + 1);
                write_pretty_json_value(item, indent + 1, out)?;
                if index + 1 < array.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_json_indent(out, indent);
            out.push(']');
            Ok(())
        }
        _ => {
            out.push_str(&serde_json::to_string(value).context("Failed to serialize JSON value")?);
            Ok(())
        }
    }
}

fn is_inline_numeric_array(array: &[Value]) -> bool {
    !array.is_empty()
        && array.iter().all(|value| match value {
            Value::Number(_) => true,
            Value::Array(child) => is_inline_numeric_array(child),
            _ => false,
        })
}

fn push_json_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

/// Writes a file that the user or another program keeps too. It may be a link
/// into a folder of settings and closed to other users, and stays so.
pub(crate) fn write_shared_file(path: &Path, content: &str) -> Result<()> {
    let path = &canonical_path(path).unwrap_or_else(|_| path.to_path_buf());
    let temp_path = temp_path_for(path);
    let written = unless_gone(fs::copy(path, &temp_path))
        .and_then(|_| fs::write(&temp_path, content))
        .with_context(|| format!("Failed to write {}", path.display()));
    if written.is_err() {
        let _ = fs::remove_file(&temp_path);
        return written;
    }
    publish_temp(&temp_path, path)
}

pub(crate) fn write_utf8_file(path: &Path, content: &str) -> Result<()> {
    write_bytes_if_changed(path, content.as_bytes())
}

/// `fs::create_dir_all`, which takes Windows six times as long as this look
/// where the folder is there already.
pub(crate) fn make_folder(folder: impl AsRef<Path>) -> Result<()> {
    let folder = folder.as_ref();
    match folder.is_dir() {
        true => Ok(()),
        false => retry_denied(|| fs::create_dir_all(folder))
            .with_context(|| format!("Failed to create {}", folder.display())),
    }
}

pub(crate) fn write_bytes_if_changed(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        make_folder(parent)?;
    }

    write_bytes_if_changed_in_existing_dir(path, content)
}

pub(crate) fn write_bytes_if_changed_in_existing_dir(path: &Path, content: &[u8]) -> Result<()> {
    let prepared = PreparedFile::of(path, content)?;
    prepared.map_or(Ok(()), PreparedFile::publish)?;
    contents::note_own(path, content);
    Ok(())
}

/// A file that is written, but not in its place yet. It goes again where it
/// never gets there.
pub(crate) struct PreparedFile {
    temp_path: PathBuf,
    path: PathBuf,
    was_readonly: bool,
}

impl PreparedFile {
    /// None where `path`, in a folder that exists, holds the `content` already.
    pub(crate) fn of(path: &Path, content: &[u8]) -> Result<Option<Self>> {
        let (contents_match, was_readonly) = file_contents_match(path, content)?;
        if contents_match {
            return Ok(None);
        }
        let prepared = Self {
            temp_path: temp_path_for(path),
            path: path.to_path_buf(),
            was_readonly,
        };
        fs::write(&prepared.temp_path, content)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok(Some(prepared))
    }

    pub(crate) fn publish(mut self) -> Result<()> {
        let temp_path = std::mem::take(&mut self.temp_path);
        publish_temp_with_permissions(&temp_path, &self.path, self.was_readonly)
    }
}

impl Drop for PreparedFile {
    fn drop(&mut self) {
        if !self.temp_path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.temp_path);
        }
    }
}

/// The local state of the project `folder` is in, which Git leaves out, and
/// where in that project `folder` is. None outside a project, and for a folder
/// of such a state.
pub(crate) fn local_state_of(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let folder = std::path::absolute(folder).ok()?;
    if folder.iter().any(|name| name == ".renium") {
        return None;
    }
    let root = folder
        .ancestors()
        .find(|root| root.join(".renium/.gitignore").is_file())?;
    let inside = folder.strip_prefix(root).ok()?.to_path_buf();
    Some((root.join(".renium"), inside))
}

/// What was found for a folder in the last two seconds, so that a command
/// looks once for all the files it writes there: a pull writes hundreds of
/// scripts into one directory, and listing it again for each of them made the
/// work grow with the square of its files.
#[derive(Default)]
pub(crate) struct Recent(Mutex<HashMap<PathBuf, (std::time::Instant, PathBuf)>>);

impl Recent {
    /// What `find` finds for `folder`, and whether it was looked for now.
    pub(crate) fn get(
        &self,
        folder: &Path,
        find: impl FnOnce() -> io::Result<PathBuf>,
    ) -> io::Result<(PathBuf, bool)> {
        let now = std::time::Instant::now();
        let recent = |at: std::time::Instant| {
            now.saturating_duration_since(at) < std::time::Duration::from_secs(2)
        };
        if let Some((at, found)) = self.0.lock_recover().get(folder)
            && recent(*at)
            && found.is_dir()
        {
            return Ok((found.clone(), false));
        }
        let found = find()?;
        let mut all = self.0.lock_recover();
        all.retain(|_, (at, _)| recent(*at));
        all.insert(folder.to_path_buf(), (now, found.clone()));
        Ok((found, true))
    }
}

const TEMP_SUFFIX: &str = ".renium-tmp";

/// Where the temporary files of `folder` go.
pub(crate) fn temp_folder(folder: &Path) -> PathBuf {
    static FOUND: LazyLock<Recent> = LazyLock::new(Default::default);
    let state =
        || Ok(local_state_of(folder).map_or_else(|| folder.to_path_buf(), |(state, _)| state));
    let Ok((temps, new)) = FOUND.get(folder, state) else {
        return folder.to_path_buf();
    };
    if new {
        remove_stale_temps(folder);
        if temps != folder {
            temp_folder(&temps);
        }
    }
    temps
}

/// Removes the temporary files a process that no longer runs left in `folder`.
fn remove_stale_temps(folder: &Path) {
    let Ok(entries) = fs::read_dir(Path::new(".").join(folder)) else {
        return;
    };
    let current_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        // `<file>.<pid>-<sequence>.renium-tmp`, as `temp_path_for` names it.
        let Some((_, owner)) = name
            .strip_suffix(TEMP_SUFFIX)
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        let Some(pid) = owner
            .split_once('-')
            .and_then(|(value, _)| value.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != current_pid && !is_process_alive(pid) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Puts the file written at `temp_path` in the place of `path` in one step: a
/// reader finds the old file or the new one, also where this process ends here.
pub(crate) fn publish_temp(temp_path: &Path, path: &Path) -> Result<()> {
    let was_readonly = fs::metadata(path).is_ok_and(|meta| meta.permissions().readonly());
    publish_temp_with_permissions(temp_path, path, was_readonly)
}

fn publish_temp_with_permissions(temp_path: &Path, path: &Path, was_readonly: bool) -> Result<()> {
    contents::forget_own(path);
    let replaced = replace_file(temp_path, &written_place(path), was_readonly);
    if replaced.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    replaced.with_context(|| format!("Failed to write {}", path.display()))
}

/// Where a file goes that is to stand at `path`: a link to a file of the
/// project stays one.
pub(crate) fn written_place(path: &Path) -> Cow<'_, Path> {
    let entry = fs::symlink_metadata(path).ok();
    let is_through = entry.is_some_and(|entry| {
        entry.is_symlink() && Kind::at(path, entry.file_type()) == Some(Kind::File)
    });
    let real = is_through.then(|| canonical_path(path).ok()).flatten();
    real.map_or(Cow::Borrowed(path), Cow::Owned)
}

/// Puts the file `from` in the place of `path`, or leaves both as they are.
pub(crate) fn replace_file(from: &Path, path: &Path, was_readonly: bool) -> Result<()> {
    if was_readonly {
        set_path_readonly(path, false)?;
    }
    let renamed = rename_with_retries(from, path);
    if was_readonly {
        let _ = set_path_readonly(path, true);
    }
    renamed.map_err(|error| held_open(error, path))
}

/// The `error` of replacing or removing the file at `path`, with the programs
/// that keep it open.
fn held_open(error: io::Error, path: &Path) -> anyhow::Error {
    #[cfg(windows)]
    if is_denied(&error) {
        let holders = super::holders::holders(path).join(", ");
        if !holders.is_empty() {
            return anyhow::Error::from(error).context(format!(
                "{holders} keeps the file open; close it there, then run this again"
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    error.into()
}

/// Windows refuses to replace a file another process holds open for a
/// moment (an antivirus scan of the file just written, a reader that has not
/// closed yet) with "Access is denied"; the replacement is retried briefly.
/// With its log full it did so for up to 2.6 s. One that is mapped into memory,
/// as by a scan that goes on after it closed the file, it replaces only once
/// the file has a second name.
fn rename_with_retries(from: &Path, to: &Path) -> io::Result<()> {
    let rename = || match fs::rename(from, to) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let beside = to.with_file_name(from.file_name().unwrap_or_default());
            let moved = copy_flushed(from, &beside).and_then(|()| fs::rename(&beside, to));
            let _ = fs::remove_file(if moved.is_ok() { from } else { &beside });
            moved
        }
        renamed => renamed,
    };
    let mut second_name = None;
    let renamed = retry_while_denied(100, || match rename() {
        Err(error) if is_denied(&error) && second_name.is_none() => {
            let name = second_name.insert(aside_of(to));
            fs::hard_link(to, name).map_err(|_| error)?;
            rename()
        }
        renamed => renamed,
    });
    second_name.into_iter().for_each(remove_once_free);
    renamed
}

/// Where the file at `path` goes until it can be removed.
fn aside_of(path: &Path) -> PathBuf {
    temp_path_for(&path.with_file_name("replaced"))
}

/// Removes a file of ours that Windows may not let go yet, without waiting for
/// it. One that outlasts this process goes with the next (`remove_stale_temps`).
fn remove_once_free(path: PathBuf) {
    if fs::remove_file(&path).is_err_and(|error| is_denied(&error)) {
        std::thread::spawn(move || retry_while_denied(1200, || fs::remove_file(&path)));
    }
}

/// `fs::remove_file` also for a file that is mapped into memory, which Windows
/// lets nobody remove but moves.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error)
            if is_denied(&error) && fs::symlink_metadata(path).is_ok_and(|it| it.is_file()) =>
        {
            let aside = aside_of(path);
            fs::rename(path, &aside).map_err(|_| error)?;
            remove_once_free(aside);
            Ok(())
        }
        removed => removed,
    }
}

/// Copies a file to another volume than the project's local state is on.
fn copy_flushed(from: &Path, to: &Path) -> io::Result<()> {
    let mut copy = File::create(to)?;
    io::copy(&mut File::open(from)?, &mut copy)?;
    copy.set_permissions(fs::metadata(from)?.permissions())?;
    force_to_disk(&copy)
}

/// Has the disk hold what was written to `file`. The tests leave that to the
/// system: their folders go with them, and thousands of forced writes a run
/// only wear the disk.
pub(crate) fn force_to_disk(file: &File) -> io::Result<()> {
    #[cfg(test)]
    {
        FORCED.set(FORCED.get() + 1);
        FORCED_BY_ALL.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    if cfg!(test) {
        return Ok(());
    }
    file.sync_all()
}

#[cfg(test)]
pub(crate) static FORCED_BY_ALL: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    /// How many files this thread had the disk hold.
    pub(crate) static FORCED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What `act` answers once Windows no longer denies it, asked for a second:
/// it denies access to a file held open for a moment or about to be gone.
pub(crate) fn retry_denied<T>(act: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_while_denied(20, act)
}

/// What `act` does with the file or folder at `path`, which it names where that
/// fails. A virus scan may still hold what was just written there.
pub(crate) fn reach<T>(path: impl AsRef<Path>, act: impl Fn(&Path) -> io::Result<T>) -> Result<T> {
    let path = path.as_ref();
    retry_denied(|| act(path)).with_context(|| format!("Could not access {}", path.display()))
}

/// Whether Windows denies it, as it does while a file is held open: with
/// "Access is denied" or, where the one that reads it shares it with nobody
/// who moves it, with a sharing violation.
fn is_denied(error: &io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied
            || error.raw_os_error() == Some(SHARING_VIOLATION))
}

pub(crate) fn retry_while_denied<T>(
    tries: u32,
    mut act: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match act() {
            Err(error) if is_denied(&error) && attempt < tries => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            outcome => return outcome,
        }
    }
}

/// Whether a file can be missing for a moment while it is replaced
/// (`still_gone`); the tests act as if it could everywhere.
pub(crate) const FILES_GO_FOR_A_MOMENT: bool = cfg!(any(windows, test));

#[cfg(test)]
thread_local! {
    /// What happens beside this test thread while `still_gone` waits.
    static WHILE_GONE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// Takes a file away until this test thread takes a second look, as while it
/// is replaced.
#[cfg(test)]
pub(crate) fn away_for_a_moment(file: &Path) {
    let (file, away) = (file.to_path_buf(), temp_path_for(file));
    fs::rename(&file, &away).unwrap();
    WHILE_GONE.set(Some(Box::new(move || fs::rename(away, file).unwrap())));
}

/// Those of `gone`, files that the project at `root` had, that are not there
/// on a second look. While NTFS waits for room in its log, a file that is
/// replaced has no name, for up to 400 ms. A small write of our own waits for
/// the same room, and the file is mostly back after it; one that Renium
/// replaces is waited for as long as what takes its place is there.
pub(crate) fn still_gone<P: AsRef<Path>>(root: &Path, mut gone: Vec<P>) -> Vec<P> {
    if gone.is_empty() || !FILES_GO_FOR_A_MOMENT {
        return gone;
    }
    let small = temp_path_for(&root.join(&gone[0]));
    let _ = fs::write(&small, b"").and_then(|()| fs::remove_file(&small));
    #[cfg(test)]
    if let Some(happens) = WHILE_GONE.take() {
        happens();
    }
    for _ in 0..100 {
        let mut temps = files_in(small.parent());
        temps.retain(|temp| temp.ends_with(TEMP_SUFFIX));
        let mut there = HashMap::new();
        gone.retain(|path| {
            let folder = path.as_ref().parent();
            let files = there.entry(folder.map(Path::to_path_buf));
            let files =
                files.or_insert_with(|| files_in(folder.map(|path| root.join(path)).as_deref()));
            !files.contains(&name_of(path.as_ref()))
        });
        let replaced = |path: &P| {
            let name = name_of(path.as_ref());
            temps.iter().any(|temp| temp.starts_with(&name))
        };
        if temps.is_empty() || !gone.iter().any(replaced) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    gone
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The names of the files in a folder.
fn files_in(folder: Option<&Path>) -> HashSet<String> {
    let entries = folder.and_then(|folder| fs::read_dir(folder).ok());
    (entries.into_iter().flatten().flatten())
        .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// Moves `from` to `to` without replacing what is there, which fails with
/// `AlreadyExists`. A file is linked under its new name, which never
/// replaces, and its old name is removed after; an old name that cannot go
/// stays. A directory or a link, or a file on a volume that links none, is
/// renamed once nothing is found at `to`: that rename replaces what is
/// saved there in the instant between the two.
pub(crate) fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(from)?.is_file() {
        match fs::hard_link(from, to) {
            Ok(()) => {
                let _ = fs::remove_file(from);
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
            Err(_) => {}
        }
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

#[cfg(test)]
thread_local! {
    /// Whether two paths can change places on the volume of this test thread.
    pub(crate) static EXCHANGES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Has what is at `path` and what is at `other` change places in one step, in
/// which nobody finds either missing. Windows and some volumes cannot. A
/// watcher of `path` on Linux is told that something left it and then that
/// something came, as after two renames, for `path` is named first.
pub(crate) fn exchange(path: &Path, other: &Path) -> io::Result<()> {
    #[cfg(test)]
    if !EXCHANGES.get() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes());
        let (path, other) = (name(path)?, name(other)?);
        #[cfg(target_os = "linux")]
        let failed = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                path.as_ptr(),
                libc::AT_FDCWD,
                other.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        };
        #[cfg(target_os = "macos")]
        let failed = unsafe { libc::renamex_np(path.as_ptr(), other.as_ptr(), libc::RENAME_SWAP) };
        if failed == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, other);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// A name for a file of this process that becomes `path` once it is written.
/// In a project it is out of sight of Git, which would add the file or stop
/// where it is gone again, and beside `path` elsewhere.
pub(crate) fn temp_path_for(path: &Path) -> PathBuf {
    static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(format!(".{}-{sequence}{TEMP_SUFFIX}", std::process::id()));
    temp_folder(path.parent().unwrap_or(Path::new(""))).join(name)
}

fn file_contents_match(path: &Path, content: &[u8]) -> Result<(bool, bool)> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((false, false)),
        Err(err) => return Err(err).with_context(|| format!("Failed to stat {}", path.display())),
    };
    let was_readonly = metadata.permissions().readonly();

    if metadata.len() != content.len() as u64 {
        return Ok((false, was_readonly));
    }

    const COMPARE_BUF_SIZE: usize = 1024 * 1024;
    let file = File::open(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let mut reader = BufReader::with_capacity(COMPARE_BUF_SIZE, file);
    let mut offset = 0usize;
    let mut buffer = vec![0u8; COMPARE_BUF_SIZE.min(content.len())];
    while offset < content.len() {
        let want = (content.len() - offset).min(buffer.len());
        reader
            .read_exact(&mut buffer[..want])
            .with_context(|| format!("Failed to read {}", path.display()))?;
        if buffer[..want] != content[offset..offset + want] {
            return Ok((false, was_readonly));
        }
        offset += want;
    }

    Ok((true, was_readonly))
}

pub(crate) fn write_json_streaming<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_json_streaming_inner(path, value, true)
}

pub(crate) fn write_staged_json_streaming<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_json_streaming_inner(path, value, false)
}

fn write_json_streaming_inner<T: Serialize>(path: &Path, value: &T, durable: bool) -> Result<()> {
    let temp_path = temp_path_for(path);
    let result = (|| -> Result<()> {
        let file = create_with_folder(&temp_path, path)?;
        let mut writer = BufWriter::with_capacity(1024 * 1024, file);
        serde_json::to_writer(&mut writer, value).context("Failed to serialize JSON")?;
        writer
            .write_all(b"\n")
            .with_context(|| format!("Failed to write {}", temp_path.display()))?;
        writer
            .flush()
            .with_context(|| format!("Failed to write {}", temp_path.display()))?;
        if durable {
            force_to_disk(writer.get_ref())
                .with_context(|| format!("Failed to write {}", temp_path.display()))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    publish_temp(&temp_path, path)
}

pub(crate) fn atomic_write_file(path: &Path, content: &[u8]) -> Result<()> {
    atomic_write_parts(path, [content])
}

/// `atomic_write_file` without waiting for the disk, which takes 5 to 60 ms:
/// for what Renium noted of a sync, whose reader takes a file that a power
/// cut left torn for no note, and for what only counts while a process runs.
pub(crate) fn atomic_write_note(path: &Path, content: &[u8]) -> Result<()> {
    publish_temp(&write_temp(path, [content], false)?, path)
}

/// What is to stand at a path, written but not in its place yet.
pub(crate) struct Prepared(PathBuf);

impl Prepared {
    pub(crate) fn new(path: &Path, content: &[u8], durable: bool) -> Result<Self> {
        write_temp(path, [content], durable).map(Self)
    }
}

/// Has the disk hold the file at `path` as it is now.
pub(crate) fn settle_file(path: &Path) -> io::Result<()> {
    // Windows only does so for who may write.
    let file = File::options().read(true).write(cfg!(windows)).open(path)?;
    force_to_disk(&file)
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// `atomic_write_file` of what was `prepared` where the file at `path` is one
/// that `check` accepts. A save that lands while the file is replaced is put
/// back, with the error of `check`, which is asked again about what was replaced.
pub(crate) fn atomic_write_file_if(
    prepared: &Prepared,
    path: &Path,
    content: &[u8],
    check: impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    let linked = temp_path_for(path);
    let written = replace_if(&prepared.0, &linked, path, content, check);
    let _ = fs::remove_file(&linked);
    written
}

fn replace_if(
    temp_path: &Path,
    linked: &Path,
    path: &Path,
    content: &[u8],
    check: impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    check(path)?;
    let place = written_place(path);
    let replaced = match fs::symlink_metadata(&place) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return match move_no_replace(temp_path, &place) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    check(path)?;
                    publish_temp(temp_path, path)
                }
                moved => moved.with_context(|| format!("Failed to write {}", path.display())),
            };
        }
        Ok(meta) if meta.is_file() && !meta.permissions().readonly() => {
            if exchange(&place, temp_path).is_ok() {
                temp_path
            } else if fs::hard_link(&place, linked).is_ok() {
                // Programs on Windows save into the file itself, which the
                // second name still shows once the first is replaced.
                publish_temp(temp_path, path)?;
                linked
            } else {
                return publish_temp(temp_path, path);
            }
        }
        _ => return publish_temp(temp_path, path),
    };
    let checked = check(replaced);
    if checked.is_err() && file_contents_match(&place, content)?.0 {
        replace_file(replaced, &place, false)?;
    }
    checked
}

/// Removes the file at `path` where `check` accepts it. A save that lands
/// meanwhile is put back, as `atomic_write_file_if` does.
pub(crate) fn remove_file_if(path: &Path, check: impl Fn(&Path) -> Result<()>) -> Result<()> {
    check(path)?;
    let removed = temp_path_for(path);
    let is_file = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
    if is_file && fs::rename(path, &removed).is_ok() {
        let checked = check(&removed);
        if checked.is_err() {
            match move_no_replace(&removed, path) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                    return Err(error).with_context(|| {
                        format!("{} is kept as {}", path.display(), removed.display())
                    });
                }
                _ => {}
            }
        }
        let _ = fs::remove_file(&removed);
        return checked;
    }
    reach(path, |path| unless_gone(remove_file(path)))?;
    Ok(())
}

/// `atomic_write_file` of `parts` one after another, without joining them.
pub(crate) fn atomic_write_parts<'a>(
    path: &Path,
    parts: impl IntoIterator<Item = &'a [u8]>,
) -> Result<()> {
    publish_temp(&write_temp(path, parts, true)?, path)
}

/// Creates `temp_path`, which becomes `path`, and the folder of that. Another
/// command removes a folder of `.renium` that it finds empty.
fn create_with_folder(temp_path: &Path, path: &Path) -> Result<File> {
    let make_folder = || match path.parent() {
        Some(parent) => fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display())),
        None => Ok(()),
    };
    make_folder()?;
    let mut file = File::create(temp_path);
    if (file.as_ref()).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        make_folder()?;
        file = File::create(temp_path);
    }
    file.with_context(|| format!("Failed to create {}", temp_path.display()))
}

/// Writes `parts` to a temporary file, which is to become `path`.
fn write_temp<'a>(
    path: &Path,
    parts: impl IntoIterator<Item = &'a [u8]>,
    durable: bool,
) -> Result<PathBuf> {
    let temp_path = temp_path_for(path);
    let result = (|| -> Result<()> {
        let mut file = create_with_folder(&temp_path, path)?;
        for part in parts {
            file.write_all(part)
                .with_context(|| format!("Failed to write {}", temp_path.display()))?;
        }
        if durable {
            force_to_disk(&file)
                .with_context(|| format!("Failed to write {}", temp_path.display()))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(temp_path)
}

pub(crate) fn sanitize_name(input: &str) -> String {
    sanitized_name(input).into_owned()
}

/// `sanitize_name`, which leaves nearly every name as it is.
pub(crate) fn sanitized_name(input: &str) -> Cow<'_, str> {
    let plain = |byte: u8| {
        (b' '..0x7f).contains(&byte)
            && !matches!(
                byte,
                b'<' | b'>' | b':' | b'"' | b'/' | b'\\' | b'|' | b'?' | b'*'
            )
    };
    let bytes = input.as_bytes();
    if (1..=100).contains(&bytes.len())
        && bytes.iter().copied().all(plain)
        && !matches!(bytes.last(), Some(b' ' | b'.'))
        && !is_windows_reserved_name(input)
    {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let invalid = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        if invalid || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_end_matches([' ', '.']);
    // Linux takes 255 bytes for a file name, an ending and a temporary one included.
    let mut bytes = 0;
    let fits = |ch: &char| {
        bytes += ch.len_utf8();
        bytes <= 200
    };
    let capped: String = trimmed.chars().take(100).take_while(fits).collect();
    let capped = capped.trim_end_matches([' ', '.']);
    let mut final_name = if capped.is_empty() {
        "_".to_string()
    } else {
        capped.to_string()
    };

    if is_windows_reserved_name(&final_name) {
        final_name.insert(0, '_');
    }
    Cow::Owned(final_name)
}

pub(crate) fn sanitize_ascii_identifier(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let is =
        |names: &[&str], name: &str| names.iter().any(|known| known.eq_ignore_ascii_case(name));
    match stem.len() {
        3 => is(&["CON", "PRN", "AUX", "NUL"], stem),
        4 => matches!(stem.as_bytes()[3], b'1'..=b'9') && is(&["COM", "LPT"], &stem[..3]),
        _ => false,
    }
}

pub(crate) fn normalized_child_stem_key(value: &str) -> String {
    if value.is_ascii() {
        let mut key = value.to_ascii_lowercase();
        if key.contains('\\') {
            key = key.replace('\\', "/");
        }
        return key;
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\\' {
            out.push('/');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// The stem of an instance's files beside those of its siblings before it:
/// `used_stem_keys` are theirs, and `next_suffix_by_base` the next number for
/// each that more than one of them would have.
pub(crate) fn unique_child_stem(
    raw_name: &str,
    class_name: &str,
    used_stem_keys: &mut AHashSet<String>,
    next_suffix_by_base: &mut AHashMap<String, usize>,
) -> String {
    let base = sanitized_name(raw_name);
    let base_key = normalized_child_stem_key(&base);
    // `init.*` names the containing directory's own script, and a module's file
    // `Name.server.luau` would be of the Script `Name`.
    let kind = [".server", ".client", ".plugin", ".run-client"]
        .iter()
        .find_map(|kind| base_key.strip_suffix(kind));
    let of_another =
        kind.unwrap_or(&base_key) == "init" || class_name == "ModuleScript" && kind.is_some();
    if !of_another && !used_stem_keys.contains(&base_key) {
        used_stem_keys.insert(base_key);
        return base.into_owned();
    }

    let next_suffix = next_suffix_by_base.entry(base_key).or_insert(2);
    loop {
        let candidate = format!("{}_{}", base, *next_suffix);
        *next_suffix += 1;
        if used_stem_keys.insert(normalized_child_stem_key(&candidate)) {
            return candidate;
        }
    }
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub(crate) fn fnv1a_hex(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a(bytes))
}

pub(crate) fn absolutize_under(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        as_in_project(root, path.to_path_buf())
    } else {
        root.join(path)
    }
}

/// The projects that map files beside themselves (`"$path": "../shared"`), with
/// how many folders above them those are. Such a file goes by its path from the
/// project, `project/../shared/A.luau`, so that it has one below the project's
/// folder as every other file has.
static REACHES: RwLock<BTreeMap<PathBuf, usize>> = RwLock::new(BTreeMap::new());

pub(crate) fn note_reach(root: &Path, above: usize) {
    if above > reach_of(root) {
        let mut reaches = REACHES.write().unwrap_or_else(PoisonError::into_inner);
        reaches.insert(root.to_path_buf(), above);
    }
}

pub(crate) fn forget_reach(root: &Path) {
    let mut reaches = REACHES.write().unwrap_or_else(PoisonError::into_inner);
    reaches.retain(|of, _| !of.starts_with(root));
}

/// How many folders above the project at `root` the files begin that it maps.
pub(crate) fn reach_of(root: &Path) -> usize {
    let reaches = REACHES.read().unwrap_or_else(PoisonError::into_inner);
    reaches.get(root).copied().unwrap_or_default()
}

/// Whether the `relative` path of a file of the project at `root` leads no
/// further out of it than what the project maps.
pub(crate) fn is_within_reach(root: &Path, relative: &Path) -> bool {
    let mut parts = relative.components().peekable();
    let mut above = 0;
    while parts.next_if_eq(&Component::ParentDir).is_some() {
        above += 1;
    }
    let is_named = parts.peek().is_some();
    is_named && above <= reach_of(root) && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// The path that a file has in the project at `root` where it is beside that
/// and the project maps files there.
pub(crate) fn as_in_project(root: &Path, path: PathBuf) -> PathBuf {
    if path.starts_with(root) {
        return path;
    }
    let around = root.ancestors().take(reach_of(root) + 1).enumerate();
    for (above, folder) in around.skip(1) {
        if let Ok(below) = path.strip_prefix(folder) {
            let mut named = root.to_path_buf();
            named.extend((0..above).map(|_| ".."));
            named.extend(below);
            return named;
        }
    }
    path
}

/// The folder in `folder` where a copy of the project at `root` has its files
/// under their paths from there. Those beside the project are in `folder` too.
pub(crate) fn copy_root(folder: &Path, root: &Path) -> PathBuf {
    match reach_of(root) {
        0 => folder.to_path_buf(),
        reach => copy_with_reach(folder, root, reach),
    }
}

fn copy_with_reach(folder: &Path, root: &Path, reach: usize) -> PathBuf {
    let above = root.ancestors().take(reach + 1).collect::<Vec<_>>();
    let names = (above.iter().rev()).map(|at| at.file_name().unwrap_or(OsStr::new("root")));
    let copy = folder.join(names.collect::<PathBuf>());
    note_reach(&copy, reach);
    copy
}

/// Notes the reach of a project that a process which has ended made a copy of
/// in `folder`, from where that copy is.
pub(crate) fn note_reach_of_copy(folder: &Path, root: &Path) {
    let reaches = 1..root.components().count();
    if folder.join(root.file_name().unwrap_or_default()).is_dir() {
        return;
    }
    for reach in reaches {
        let copy = copy_with_reach(folder, root, reach);
        if copy.is_dir() {
            return note_reach(root, reach);
        }
        forget_reach(&copy);
    }
}

/// A place file's path as Studio is launched with it and reports it: absolute,
/// without `.` or `..`, with Windows 8.3 names written out. Elsewhere Studio
/// gets the file that a link leads to, as `/tmp` and `/var` are links on macOS.
pub(crate) fn place_file_path(path: &Path) -> PathBuf {
    let path = expand_short_names(absolutize_for_daemon(path));
    if cfg!(not(windows)) && path_extension_is(&path, &["rbxl", "rbxlx"]) {
        return fs::canonicalize(&path).unwrap_or(path);
    }
    path
}

/// The absolute form of a path that the daemon or Studio compares as text. A
/// relative path starts at the working directory, and `.` and `..` are resolved
/// by name, as the shell that typed them reads them. From a project that maps
/// files beside itself they lead to the path these have in it.
pub(crate) fn absolutize_for_daemon(path: &Path) -> PathBuf {
    let (resolved, from) = resolve_by_name(path);
    match from {
        Some(project) => as_in_project(&project, resolved),
        None => resolved,
    }
}

/// `path` without `.` and `..`, and the first project among `REACHES` that it
/// leads out of.
pub(crate) fn resolve_by_name(path: &Path) -> (PathBuf, Option<PathBuf>) {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let (mut resolved, mut from) = (PathBuf::new(), None);
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let below_a_name = matches!(
                    resolved.components().next_back(),
                    Some(std::path::Component::Normal(_))
                );
                if below_a_name {
                    if from.is_none() && reach_of(&resolved) > 0 {
                        from = Some(resolved.clone());
                    }
                    resolved.pop();
                } else if !absolute.has_root() {
                    resolved.push("..");
                }
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    (resolved, from)
}

/// Windows 8.3 names (`SUPERW~1`) name the same folder as the long form that
/// loaded projects register. The longest existing ancestor is expanded; the
/// rest is kept as given.
#[cfg(windows)]
pub(crate) fn expand_short_names(path: PathBuf) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;

    if !path.as_os_str().to_string_lossy().contains('~') {
        return path;
    }
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    loop {
        let wide = existing
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut buffer = vec![0u16; 260];
        loop {
            let length = unsafe {
                GetLongPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
            } as usize;
            if length == 0 {
                break;
            }
            if length < buffer.len() {
                buffer.truncate(length);
                let mut long = PathBuf::from(OsString::from_wide(&buffer));
                long.extend(rest.iter().rev());
                return long;
            }
            buffer.resize(length, 0);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path,
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn expand_short_names(path: PathBuf) -> PathBuf {
    path
}

pub(crate) fn validate_filesystem_instance_name(raw: &str, label: &str) -> Result<()> {
    if raw.is_empty() {
        bail!("{label} cannot be empty");
    }
    if sanitize_name(raw) != raw {
        bail!(
            "{label} must be one filesystem-safe Roblox instance name, not a path or reserved name: {raw:?}"
        );
    }
    Ok(())
}

pub(crate) fn set_path_readonly(path: &Path, readonly: bool) -> Result<()> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    let mut perms = meta.permissions();
    if perms.readonly() == readonly {
        return Ok(());
    }
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms)
        .with_context(|| format!("Failed to set permissions on {}", path.display()))
}

pub(crate) fn ensure_existing_ancestor_inside(
    root: &Path,
    target: &Path,
    label: &str,
) -> Result<()> {
    if !target.starts_with(root) {
        bail!(
            "{label} must stay inside {}: {}",
            root.display(),
            target.display()
        );
    }
    if fs::symlink_metadata(root).is_err() {
        return Ok(());
    }

    let real_root =
        canonical_path(root).with_context(|| format!("Failed to resolve {}", root.display()))?;
    let mut ancestor = target;
    while fs::symlink_metadata(ancestor).is_err() {
        ancestor = ancestor
            .parent()
            .with_context(|| format!("{label} has no existing parent: {}", target.display()))?;
    }
    let ancestor = canonical_path(ancestor)
        .with_context(|| format!("Failed to resolve {}", ancestor.display()))?;
    let below = target.strip_prefix(root).unwrap_or(target);
    let goes_up = below
        .components()
        .any(|part| part == std::path::Component::ParentDir);
    let crosses_link = || {
        let mut inside = target.ancestors().take_while(|at| *at != root);
        inside.any(|at| {
            let entry = fs::symlink_metadata(at).ok();
            entry.and_then(|entry| Kind::at(at, entry.file_type())) == Some(Kind::Link)
        })
    };
    if !ancestor.starts_with(&real_root) && (goes_up || crosses_link()) {
        bail!(
            "{label} resolves outside {}: {}",
            root.display(),
            ancestor.display()
        );
    }
    Ok(())
}

pub(crate) fn strip_extended_prefix(path: PathBuf) -> PathBuf {
    if cfg!(windows)
        && let Some(text) = path.to_str()
    {
        if let Some(stripped) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            let bytes = stripped.as_bytes();
            if bytes.len() >= 2 && bytes[1] == b':' {
                return PathBuf::from(stripped);
            }
        }
    }
    path
}

pub(crate) fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    Ok(strip_extended_prefix(fs::canonicalize(path)?))
}

pub(crate) fn resolve_existing_project_root(path: &Path) -> Result<PathBuf> {
    canonical_path(path)
        .with_context(|| format!("Failed to resolve project root: {}", path.display()))
}

pub(crate) fn resolve_project_root_if_present(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Ok(path.to_path_buf());
    }
    resolve_existing_project_root(path)
}

pub(crate) fn resolve_link_project_root(raw: &Path) -> Result<PathBuf> {
    Ok(strip_extended_prefix(resolve_project_root_if_present(raw)?))
}

#[cfg(test)]
mod reach_tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn two_files_change_places_or_both_stay() {
        let folder = crate::tests::support::temp_dir("exchanged");
        let [one, other] = ["one", "other"].map(|name| folder.join(name));
        fs::write(&one, "1").unwrap();
        assert!(exchange(&one, &other).is_err());
        fs::write(&other, "2").unwrap();
        exchange(&one, &other).unwrap();
        let held = [one, other].map(|path| fs::read_to_string(path).unwrap());
        assert_eq!(held, ["2", "1"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_deleted_without_what_it_leads_to() {
        let folder = crate::tests::support::temp_dir("deleted-link");
        let [file, link] = ["file", "link"].map(|name| folder.join(name));
        fs::write(&file, "text").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        remove_file_if(&link, |_| Ok(())).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "text");
    }

    #[test]
    fn only_a_module_named_as_a_file_of_another_kind_gets_a_number() {
        let stem = |name: &str, class: &str| {
            unique_child_stem(name, class, &mut AHashSet::new(), &mut AHashMap::new())
        };
        for (name, class, given) in [
            ("Main.server", "ModuleScript", "Main.server_2"),
            ("Main.server", "Script", "Main.server"),
            ("Main.server", "Folder", "Main.server"),
            ("Main", "ModuleScript", "Main"),
            ("Init", "Folder", "Init_2"),
        ] {
            assert_eq!(stem(name, class), given, "{name} {class}");
        }
    }

    /// The short form of a folder, also above something that is not there
    /// yet, is the folder that projects are known by.
    #[cfg(windows)]
    #[test]
    fn a_short_windows_name_is_the_folder_it_stands_for() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

        let long = PathBuf::from(std::env::var_os("ProgramFiles").unwrap());
        let wide = long.as_os_str().encode_wide().chain([0]);
        let wide = wide.collect::<Vec<_>>();
        let mut short = vec![0u16; 260];
        let length = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), 260) };
        short.truncate(length as usize);
        let short = PathBuf::from(std::ffi::OsString::from_wide(&short));
        assert!(short.to_string_lossy().contains('~'), "{}", short.display());
        let store = Path::new("Later").join("Workspace.renium");
        assert_eq!(expand_short_names(short.join(&store)), long.join(&store));
        assert_eq!(place_file_path(&short), long);
    }

    /// A file takes the place of a link to a folder, which keeps what it has.
    #[cfg(unix)]
    #[test]
    fn a_file_takes_the_place_of_a_link_to_a_folder() {
        let root = crate::tests::support::temp_dir("link-to-folder");
        fs::create_dir(root.join("folder")).unwrap();
        fs::write(root.join("folder/kept"), "").unwrap();
        fs::write(root.join("default.project.json"), r#"{"tree":{}}"#).unwrap();
        let file = root.join("Main.luau");
        std::os::unix::fs::symlink("folder", &file).unwrap();
        write_utf8_file(&file, "return 1").unwrap();
        assert!(fs::symlink_metadata(&file).unwrap().is_file());
        assert!(root.join("folder/kept").is_file());
    }

    /// As a virus scan leaves a file that it closed and still looks through.
    #[cfg(windows)]
    #[test]
    fn a_file_mapped_into_memory_is_replaced_and_removed_at_once() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use std::ptr::null;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
        };
        // Wine replaces no such file, whatever it is named.
        if crate::tests::support::is_wine() {
            return;
        }
        let root = crate::tests::support::project_dir("mapped");
        fs::create_dir_all(root.join(".renium")).unwrap();
        fs::write(root.join(".renium/.gitignore"), "*").unwrap();
        let file = root.join("Main.luau");
        let map = || {
            let file = File::open(&file).unwrap();
            // SAFETY: the view is only ever unmapped.
            unsafe {
                let held = file.as_raw_handle();
                let mapping = CreateFileMappingW(held, null(), PAGE_READONLY, 0, 0, null());
                assert!(!mapping.is_null());
                let _closed = OwnedHandle::from_raw_handle(mapping);
                let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
                assert!(!view.Value.is_null());
                view
            }
        };
        fs::write(&file, "old").unwrap();
        let started = Instant::now();
        let first = map();
        write_utf8_file(&file, "new").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        let second = map();
        remove_file(&file).unwrap();
        assert!(!file.exists());
        fs::write(&file, "again").unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        for view in [first, second] {
            unsafe { UnmapViewOfFile(view) };
        }
        let left = || files_in(Some(&root.join(".renium"))).len() > 1;
        while left() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!left(), "{:?}", files_in(Some(&root.join(".renium"))));
    }

    /// What another program reads is moved aside and replaced once it is done.
    #[test]
    fn a_file_that_is_read_for_a_moment_is_moved_and_replaced() {
        let folder = crate::tests::support::temp_dir("read-for-a-moment");
        let [file, aside, next] = ["a.luau", "aside.luau", "next.luau"].map(|n| folder.join(n));
        let read_for_a_moment = || {
            let mut options = File::options();
            #[cfg(windows)]
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1);
            let held = options.read(true).open(&file).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                drop(held);
            })
        };
        fs::write(&file, "old").unwrap();
        fs::write(&next, "new").unwrap();
        let reader = read_for_a_moment();
        retry_denied(|| fs::rename(&file, &aside)).unwrap();
        reader.join().unwrap();
        fs::rename(&aside, &file).unwrap();
        let reader = read_for_a_moment();
        replace_file(&next, &file, false).unwrap();
        reader.join().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }

    #[test]
    fn a_wait_for_deletions_ends_when_nothing_of_them_is_left() {
        let folder = crate::tests::support::temp_dir("discards");
        for wait in [wait_for_discards, wait_for_discards_in_projects] {
            let staged = folder.join("staged");
            fs::create_dir(&staged).unwrap();
            for number in 0..2000 {
                fs::write(staged.join(number.to_string()), "").unwrap();
            }
            discard_directory(&staged);
            wait();
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        }
    }

    #[test]
    fn a_state_folder_that_went_is_not_used_again() {
        let project = crate::tests::support::temp_dir("state-went");
        let state = project.join(".renium");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join(".gitignore"), "*").unwrap();
        assert_eq!(temp_folder(&project), state);
        fs::remove_dir_all(&state).unwrap();
        assert_eq!(temp_folder(&project), project);
        write_bytes_if_changed(&project.join("a.txt"), b"a").unwrap();
    }

    #[test]
    fn files_beside_a_project_go_by_their_path_from_it() {
        let repo = crate::tests::support::temp_dir("reach").join("repo");
        let lobby = repo.join("places").join("lobby");
        let named = |path: &str| absolutize_for_daemon(&lobby.join(path));
        assert_eq!(named("../../shared"), repo.join("shared"));
        note_reach(&lobby, 2);
        let shared = lobby.join("..").join("..").join("shared");
        assert_eq!(named("../../shared"), shared);
        assert_eq!(
            named("../../places/../shared/./A.luau"),
            shared.join("A.luau")
        );
        assert_eq!(named("../common"), lobby.join("..").join("common"));
        assert_eq!(named("../lobby/src"), lobby.join("src"));
        assert_eq!(named("src/../lib"), lobby.join("lib"));
        let above = lobby.join("../../../else");
        assert_eq!(absolutize_for_daemon(&above), repo.with_file_name("else"));

        let file = repo.join("shared").join("A.luau");
        assert_eq!(absolutize_for_daemon(&file), file);
        assert_eq!(as_in_project(&lobby, file.clone()), shared.join("A.luau"));
        assert_eq!(as_in_project(&repo, file.clone()), file);

        for (path, within) in [
            ("src/A.luau", true),
            ("../../shared/A.luau", true),
            ("../../../else", false),
            ("src/../../common", false),
            ("..", false),
            ("", false),
        ] {
            assert_eq!(is_within_reach(&lobby, Path::new(path)), within, "{path}");
        }
        assert!(!is_within_reach(&repo, Path::new("../else")));

        let copy = copy_root(Path::new("copies"), &lobby);
        assert_eq!(copy, Path::new("copies").join("repo/places/lobby"));
        forget_reach(&repo);
        assert_eq!(named("../../shared"), repo.join("shared"));
        assert_eq!(copy_root(Path::new("copies"), &lobby), Path::new("copies"));
    }

    #[test]
    fn a_file_that_never_gets_into_its_place_leaves_nothing_beside_it() {
        let folder = crate::tests::support::temp_dir("prepared-file");
        let path = folder.join("store.renium");
        fs::write(&path, "held").unwrap();
        let count = || fs::read_dir(&folder).unwrap().count();
        let prepared = PreparedFile::of(&path, b"next").unwrap();
        assert!(prepared.is_some());
        assert_eq!(count(), 2);
        drop(prepared);
        assert_eq!(count(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"held");
    }
}
