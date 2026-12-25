//! Cross-daemon exclusion for project operations and import publication.
//! The OS owns the lock lifetime: process death releases it without PID tests.
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use anyhow::{Context, Result};

pub(crate) struct ProjectAccess {
    _file: Rc<File>,
}

thread_local! {
    // Nested managed calls on the same thread share ownership. Rc prevents
    // transferring this reentrant guard to a different thread.
    static HELD: RefCell<HashMap<PathBuf, Weak<File>>> = RefCell::new(HashMap::new());
}

/// Opens a lock file of the project. It is never unlinked: another process
/// may already have it open. Reading is enough to lock one that another user
/// made, such as root in a container.
fn lock_file(root: &Path, name: &str) -> Result<File> {
    let path = root.join(".renium").join(name);
    let opened = File::open(&path).or_else(|_| {
        crate::project::version_control::ensure_renium_local_state_ignored(root)?;
        let mut options = File::options();
        let opened = options.create(true).truncate(false).write(true).open(&path);
        Ok::<_, anyhow::Error>(opened?)
    });
    opened.with_context(|| format!("Cannot open {}", path.display()))
}

/// Held from reading a script to writing it back, so that edits from several
/// processes follow each other. Nothing else is locked while it is held.
pub(crate) fn edit_scripts(root: &Path) -> Result<File> {
    let file = lock_file(root, "script-edits.lock")?;
    file.lock()
        .context("Cannot lock the project's scripts; nothing was written")?;
    crate::project::version_control::ensure_renium_local_state_ignored(root)?;
    Ok(file)
}

pub(crate) fn try_acquire(root: &Path) -> Result<Option<ProjectAccess>> {
    let root = fs::canonicalize(root).context("Cannot resolve the project lock directory")?;
    if let Some(file) = HELD.with(|held| held.borrow().get(&root).and_then(Weak::upgrade)) {
        return Ok(Some(ProjectAccess { _file: file }));
    }
    let file = lock_file(&root, "project-access.lock")?;
    match file.try_lock() {
        Ok(()) => {
            let file = Rc::new(file);
            HELD.with(|held| {
                let mut held = held.borrow_mut();
                held.retain(|_, file| file.strong_count() > 0);
                held.insert(root, Rc::downgrade(&file));
            });
            Ok(Some(ProjectAccess { _file: file }))
        }
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(error) => {
            Err(error).context("Cannot lock project access; no project changes were made")
        }
    }
}

pub(crate) fn acquire(root: &Path, cancelled: impl Fn() -> Result<()>) -> Result<ProjectAccess> {
    loop {
        cancelled()?;
        if let Some(held) = try_acquire(root)? {
            return Ok(held);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
