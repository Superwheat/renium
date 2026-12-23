use crate::system::LockRecover;
use std::cell::RefCell;
use std::io::{self, BufRead, Cursor, IsTerminal};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static CLI_PROJECT: Mutex<Option<PathBuf>> = Mutex::new(None);
static PERSISTENT_PLACE: Mutex<Option<String>> = Mutex::new(None);
static STEP_STDIN: Mutex<Option<Vec<u8>>> = Mutex::new(None);
#[derive(Default)]
struct SelectedContext {
    named_root: Option<PathBuf>,
    project: Option<PathBuf>,
    runtime: Option<String>,
    place: Option<String>,
}

static SELECTED: Mutex<SelectedContext> = Mutex::new(SelectedContext {
    named_root: None,
    project: None,
    runtime: None,
    place: None,
});
static AUTOMATION_STDIO: AtomicBool = AtomicBool::new(false);

thread_local! {
    static THREAD_SELECTED: RefCell<Option<SelectedContext>> = const { RefCell::new(None) };
}

/// The selection the calling thread works under: the one a request bound to
/// this thread, else the process-wide one.
fn selected<T>(read: impl Fn(&SelectedContext) -> T) -> T {
    THREAD_SELECTED
        .with(|selected| selected.borrow().as_ref().map(&read))
        .unwrap_or_else(|| read(&SELECTED.lock_recover()))
}

pub(crate) fn set_cli_project(project: Option<PathBuf>) {
    *CLI_PROJECT.lock_recover() = project;
}

pub(crate) fn project_override() -> Option<PathBuf> {
    selected(|selected| selected.project.clone()).or_else(|| CLI_PROJECT.lock_recover().clone())
}

/// The folder `-r DIR` names as the project of this command: a project above
/// it is never looked for.
pub(crate) fn set_named_root(root: Option<PathBuf>) {
    SELECTED.lock_recover().named_root = root;
}

pub(crate) fn named_root() -> Option<PathBuf> {
    selected(|selected| selected.named_root.clone())
}

#[cfg(test)]
pub(crate) fn name_root_for_thread(root: PathBuf) -> Selection {
    Selection(Restore::Thread(THREAD_SELECTED.with(|selected| {
        selected.borrow_mut().replace(SelectedContext {
            named_root: Some(root),
            ..SelectedContext::default()
        })
    })))
}

enum Restore {
    Process(SelectedContext),
    Thread(Option<SelectedContext>),
}

#[must_use]
pub(crate) struct Selection(Restore);

impl Drop for Selection {
    fn drop(&mut self) {
        match &mut self.0 {
            Restore::Process(previous) => *SELECTED.lock_recover() = std::mem::take(previous),
            Restore::Thread(previous) => {
                THREAD_SELECTED.with(|selected| *selected.borrow_mut() = previous.take());
            }
        }
    }
}

// Callers hold the bridge request gate. Staging can nest a different project
// inside the same operation; leaving it must restore the caller, not clear it.
pub(crate) fn select_automation(
    runtime: Option<String>,
    project: PathBuf,
    place: Option<String>,
) -> Selection {
    // A test with a thread-local mock Studio also stages nested requests on
    // that thread. Its temporary project must never select a peer for another test.
    #[cfg(test)]
    if THREAD_SELECTED.with(|selected| selected.borrow().is_some()) {
        return select_automation_for_thread(runtime, project, place);
    }
    let named_root = named_root();
    Selection(Restore::Process(std::mem::replace(
        &mut *SELECTED.lock_recover(),
        SelectedContext {
            named_root,
            runtime,
            project: Some(project),
            place,
        },
    )))
}

/// A selection that only the calling thread sees, for a request that runs
/// beside requests of other Studios: it leaves the process-wide selection,
/// and the threads that read it, untouched.
pub(crate) fn select_automation_for_thread(
    runtime: Option<String>,
    project: PathBuf,
    place: Option<String>,
) -> Selection {
    let named_root = named_root();
    Selection(Restore::Thread(THREAD_SELECTED.with(|selected| {
        selected.borrow_mut().replace(SelectedContext {
            named_root,
            runtime,
            project: Some(project),
            place,
        })
    })))
}

pub(crate) fn automation_runtime() -> Option<String> {
    selected(|selected| selected.runtime.clone())
}

pub(crate) fn set_place_selector(value: Option<String>) {
    SELECTED.lock_recover().place = value.filter(|text| !text.trim().is_empty());
}

pub(crate) fn place_selector() -> Option<String> {
    selected(|selected| selected.place.clone())
}

/// Records the place pin every command run in this environment carries:
/// RENIUM_PLACE, else the stored `place` setting, whatever `--place` says.
pub(crate) fn set_persistent_place_selector(value: Option<String>) {
    *PERSISTENT_PLACE.lock_recover() = value.filter(|text| !text.trim().is_empty());
}

pub(crate) fn persistent_place_selector() -> Option<String> {
    PERSISTENT_PLACE.lock_recover().clone()
}

pub(crate) fn set_automation_stdio(enabled: bool) {
    AUTOMATION_STDIO.store(enabled, Ordering::Relaxed);
}

pub(crate) fn automation_stdio() -> bool {
    AUTOMATION_STDIO.load(Ordering::Relaxed)
}

pub(crate) fn reset_for_step() {
    *CLI_PROJECT.lock_recover() = None;
    *PERSISTENT_PLACE.lock_recover() = None;
    *SELECTED.lock_recover() = SelectedContext::default();
    AUTOMATION_STDIO.store(false, Ordering::Relaxed);
}

#[must_use]
pub(crate) struct StepStdinGuard;

impl Drop for StepStdinGuard {
    fn drop(&mut self) {
        *STEP_STDIN.lock_recover() = None;
    }
}

pub(crate) fn with_step_stdin(input: Vec<u8>) -> StepStdinGuard {
    *STEP_STDIN.lock_recover() = Some(input);
    StepStdinGuard
}

pub(crate) fn stdin_is_terminal() -> bool {
    if STEP_STDIN.lock_recover().is_some() {
        return false;
    }
    io::stdin().is_terminal()
}

pub(crate) fn with_stdin_reader<T>(read: impl FnOnce(&mut dyn BufRead) -> T) -> T {
    let buffered = STEP_STDIN.lock_recover().clone();
    if let Some(bytes) = buffered {
        let mut cursor = Cursor::new(bytes);
        read(&mut cursor)
    } else {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        read(&mut lock)
    }
}

pub(crate) fn read_stdin_to_string() -> io::Result<String> {
    let mut text = String::new();
    with_stdin_reader(|reader| reader.read_to_string(&mut text))?;
    Ok(text)
}
