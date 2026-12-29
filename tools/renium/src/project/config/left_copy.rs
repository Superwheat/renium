//! The composed copy of a project that a process leaves when it ends, for the
//! next one that reads or pushes the project. It has one owner at a time: who
//! takes it gives it a name of its own first.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::projection::stamps_below;
use super::{
    CachedProjection, LoadedProject, ProjectScriptNaming, ProjectionInputStamp, ProjectionInputs,
    StageRecord, StageRoot, script_namings_below, take_script_namings,
};
#[cfg(windows)]
use crate::system::LockRecover;
use crate::system::files::{
    KEPT_STAGE_PREFIX, LEFT_STAGE_PREFIX, canonical_path, resolved_current_executable, sha256_hex,
    unique_name,
};

/// The file in a left copy that tells what it is of.
const RECORD: &str = "left.mpk";

/// A file written this shortly before its time was read may have changed once
/// more without another time.
const SETTLED: Duration = Duration::from_secs(2);

/// Two readings of when the computer started differ by less than this.
const SAME_START: Duration = Duration::from_secs(10);

/// What must still be as it was for a left copy to be of use.
#[derive(PartialEq, Serialize, Deserialize)]
struct LeftOf {
    /// The length and the time of the program: another one may compose
    /// something else.
    program: (u64, SystemTime),
    project: PathBuf,
    project_hash: String,
}

#[derive(Serialize, Deserialize)]
struct Left {
    of: LeftOf,
    /// When the computer started: after a crash a file may lack what was
    /// written to it.
    started: SystemTime,
    inputs: Arc<ProjectionInputs>,
    root: PathBuf,
    services: BTreeMap<String, Arc<StageRecord>>,
    namings: Vec<(PathBuf, ProjectScriptNaming)>,
    /// The files of the copy: a system cleans old ones out of the temporary
    /// folder one by one.
    files: Vec<(PathBuf, ProjectionInputStamp)>,
    /// What its scripts were copied from.
    #[cfg(windows)]
    copied: Vec<(PathBuf, PathBuf)>,
}

impl LeftOf {
    fn now(project: &Path, project_hash: &str) -> Result<Self> {
        let program = fs::metadata(resolved_current_executable()?)?;
        Ok(Self {
            program: (program.len(), program.modified()?),
            project: project.to_path_buf(),
            project_hash: project_hash.to_string(),
        })
    }
}

pub(super) fn place(project: &Path) -> PathBuf {
    let project = sha256_hex(project.to_string_lossy().as_bytes());
    env::temp_dir().join(format!("{LEFT_STAGE_PREFIX}{}", &project[..16]))
}

fn files_of(copy: &Path) -> Vec<(PathBuf, ProjectionInputStamp)> {
    let files = stamps_below(copy).into_iter();
    let files = files.map(|(file, stamp)| match file.strip_prefix(copy) {
        Ok(below) => (below.to_path_buf(), stamp),
        Err(_) => (file, stamp),
    });
    let mut files = files.collect::<Vec<_>>();
    files.sort_unstable_by(|(file, _), (other, _)| file.cmp(other));
    files
}

#[cfg(windows)]
fn copied_into(copy: &Path) -> Vec<(PathBuf, PathBuf)> {
    let copied = super::COPIED_FROM.lock_recover();
    let below = copied.iter().filter_map(|(script, source)| {
        let script = script.strip_prefix(copy).ok()?;
        Some((script.to_path_buf(), source.clone()))
    });
    below.collect()
}

fn started() -> SystemTime {
    #[cfg(windows)]
    // SAFETY: the call takes nothing and only reads a counter.
    let running = Duration::from_millis(unsafe {
        windows_sys::Win32::System::SystemInformation::GetTickCount64()
    });
    #[cfg(unix)]
    let running = {
        #[cfg(target_os = "linux")]
        const RUNNING: libc::clockid_t = libc::CLOCK_BOOTTIME;
        #[cfg(not(target_os = "linux"))]
        const RUNNING: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the call writes only the one structure it is given.
        unsafe { libc::clock_gettime(RUNNING, &raw mut time) };
        Duration::from_secs(time.tv_sec.unsigned_abs())
    };
    (SystemTime::now().checked_sub(running)).unwrap_or(UNIX_EPOCH)
}

/// Whether nobody else can have written the folder: the temporary folder may
/// be that of every user.
fn is_own(folder: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid only reads the id of this process's user.
        let user = unsafe { libc::geteuid() };
        fs::symlink_metadata(folder).is_ok_and(|folder| folder.is_dir() && folder.uid() == user)
    }
    #[cfg(windows)]
    folder.is_dir()
}

/// Leaves the copy to the next process, unless a command still reads it or
/// one is there already.
pub(super) fn leave(project: &Path, kept: CachedProjection) -> Result<()> {
    if kept.services.is_empty() || Arc::strong_count(&kept.copy) > 1 {
        return Ok(());
    }
    let _span = crate::app::profile::span("composed copy left");
    let folder = &kept.copy.0;
    let left = Left {
        of: LeftOf::now(project, &kept.project_hash)?,
        started: started(),
        namings: script_namings_below(folder),
        files: (kept.left_files).unwrap_or_else(|| files_of(folder)),
        #[cfg(windows)]
        copied: copied_into(folder),
        inputs: kept.inputs,
        root: kept.root,
        services: kept.services,
    };
    fs::write(folder.join(RECORD), rmp_serde::to_vec(&left)?)?;
    fs::rename(folder, place(project)).context("Another copy is there")
}

/// The copy that a process left of this project under `key`, now this one's.
pub(super) fn take(
    loaded: &LoadedProject,
    key: &Path,
    project_hash: &str,
) -> Option<CachedProjection> {
    let left = place(key);
    if !is_own(&left) {
        return None;
    }
    let _span = crate::app::profile::span("left copy taken");
    let folder = env::temp_dir().join(unique_name(KEPT_STAGE_PREFIX));
    fs::rename(left, &folder).ok()?;
    if !is_own(&folder) {
        return None;
    }
    let copy = StageRoot::of(loaded, canonical_path(&folder).unwrap_or(folder));
    let record = copy.0.join(RECORD);
    let left = rmp_serde::from_slice::<Left>(&fs::read(&record).ok()?).ok()?;
    fs::remove_file(&record).ok()?;
    let start = started();
    let since = (start.duration_since(left.started)).unwrap_or_else(|error| error.duration());
    if since > SAME_START
        || left.of != LeftOf::now(key, project_hash).ok()?
        || left.files != files_of(&copy.0)
    {
        return None;
    }
    #[cfg(windows)]
    super::COPIED_FROM
        .lock_recover()
        .extend((left.copied.into_iter()).map(|(script, source)| (copy.0.join(script), source)));
    take_script_namings(&copy.0, left.namings);
    let mut inputs = Arc::into_inner(left.inputs)?;
    let taken = inputs.taken;
    for stamp in inputs.stamps.values_mut() {
        if let ProjectionInputStamp::File(_, written) = stamp
            && written.is_none_or(|written| written + SETTLED > taken)
        {
            *written = None;
        }
    }
    Some(CachedProjection {
        copy: Arc::new(copy),
        root: left.root,
        project_hash: project_hash.to_string(),
        inputs: Arc::new(inputs),
        services: left.services,
        standing: BTreeMap::new(),
        left_files: Some(left.files),
    })
}
