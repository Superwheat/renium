use crate::system::LockRecover;
use crate::system::files::OnDrop;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Cursor, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static CLI_PROJECT: Mutex<Option<PathBuf>> = Mutex::new(None);
static PERSISTENT_PLACE: Mutex<Option<String>> = Mutex::new(None);
static TURN: Mutex<Option<String>> = Mutex::new(None);
static STEP_STDIN: Mutex<Option<Vec<u8>>> = Mutex::new(None);
#[derive(Clone, Default)]
pub(crate) struct SelectedContext {
    /// Tells the work of one command from that of another.
    command: u64,
    named_root: Option<PathBuf>,
    project: Option<PathBuf>,
    runtime: Option<String>,
    place: Option<String>,
}

static SELECTED: Mutex<SelectedContext> = Mutex::new(SelectedContext {
    command: 0,
    named_root: None,
    project: None,
    runtime: None,
    place: None,
});
static AUTOMATION_STDIO: AtomicBool = AtomicBool::new(false);
static HEADLESS: Mutex<Option<bool>> = Mutex::new(None);
static COMMANDS: AtomicU64 = AtomicU64::new(0);

/// Counts the commands of this process, but for one that serves others and
/// lives on.
pub(crate) fn begin_command(serves: bool) {
    if serves {
        COMMANDS.store(0, Ordering::Relaxed);
    } else {
        COMMANDS.fetch_add(1, Ordering::Relaxed);
    }
}

/// The number of the command this process runs, or none in one that serves.
pub(crate) fn command() -> Option<u64> {
    Some(COMMANDS.load(Ordering::Relaxed)).filter(|command| *command > 0)
}

/// Whether the command this process runs was not told `text` yet.
pub(crate) fn first_told(text: &str) -> bool {
    static TOLD: Mutex<(Option<u64>, BTreeSet<String>)> = Mutex::new((None, BTreeSet::new()));
    let mut told = TOLD.lock_recover();
    if told.0 != command() {
        *told = (command(), BTreeSet::new());
    }
    told.1.insert(text.to_string())
}

thread_local! {
    static THREAD_SELECTED: RefCell<Option<SelectedContext>> = const { RefCell::new(None) };
    static RUNNING_COMMAND: RefCell<Option<RunningCommand>> = const { RefCell::new(None) };
}

struct RunningCommand {
    name: String,
    /// The history entry of the files it changed, by project.
    entries: BTreeMap<PathBuf, PathBuf>,
    /// The instances its stores got, lost or made another class after script
    /// files that other programs wrote.
    taken_in: BTreeSet<String>,
}

/// Until the guard drops, the history keeps the files this thread changes as
/// one entry of the command `name`.
#[must_use]
pub(crate) fn run_as(name: &str) -> OnDrop<impl FnOnce() + use<>> {
    let previous = RUNNING_COMMAND.replace(Some(RunningCommand {
        name: name.to_string(),
        entries: BTreeMap::new(),
        taken_in: BTreeSet::new(),
    }));
    OnDrop::new(|| {
        RUNNING_COMMAND.replace(previous);
    })
}

/// The command this thread runs; Live Sync works on threads that run none.
pub(crate) fn running_command() -> String {
    RUNNING_COMMAND.with_borrow(|running| {
        running
            .as_ref()
            .map_or_else(|| "lon".into(), |running| running.name.clone())
    })
}

/// The history entry this thread's command has in the project at `root`.
pub(crate) fn running_entry(root: &Path) -> Option<PathBuf> {
    RUNNING_COMMAND.with_borrow(|running| running.as_ref()?.entries.get(root).cloned())
}

pub(crate) fn set_running_entry(root: &Path, entry: Option<PathBuf>) {
    RUNNING_COMMAND.with_borrow_mut(|running| {
        let Some(running) = running else {
            return;
        };
        match entry {
            Some(entry) => running.entries.insert(root.to_path_buf(), entry),
            None => running.entries.remove(root),
        };
    });
}

pub(crate) fn taken_in() -> BTreeSet<String> {
    RUNNING_COMMAND.with_borrow(|running| {
        let taken_in = running.as_ref().map(|running| running.taken_in.clone());
        taken_in.unwrap_or_default()
    })
}

pub(crate) fn note_taken_in(ids: impl IntoIterator<Item = String>) {
    RUNNING_COMMAND.with_borrow_mut(|running| {
        if let Some(running) = running {
            running.taken_in.extend(ids);
        }
    });
}

/// The selection the calling thread works under: the one of the request it
/// works for, else the one of the command this process runs.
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
    select_as(Some(SelectedContext {
        named_root: Some(root),
        ..SelectedContext::default()
    }))
}

/// The selection only the calling thread has, until this drops.
#[must_use]
pub(crate) struct Selection(Option<SelectedContext>);

impl Drop for Selection {
    fn drop(&mut self) {
        THREAD_SELECTED.with(|selected| *selected.borrow_mut() = self.0.take());
    }
}

/// None on a thread that works for no selection of its own.
pub(crate) fn command_of_thread() -> Option<u64> {
    THREAD_SELECTED.with(|selected| selected.borrow().as_ref().map(|selected| selected.command))
}

pub(crate) fn thread_selection() -> Option<SelectedContext> {
    THREAD_SELECTED.with(|selected| selected.borrow().clone())
}

pub(crate) fn select_as(selected: Option<SelectedContext>) -> Selection {
    Selection(THREAD_SELECTED.with(|current| current.replace(selected)))
}

/// Selects for the calling thread: requests of several Studios run beside each
/// other. The threads that work for the request get it by
/// `studio::bridge::for_request`. Staging can nest a different project inside
/// the same operation; leaving it restores the caller's.
pub(crate) fn select_automation_for_thread(
    runtime: Option<String>,
    project: PathBuf,
    place: Option<String>,
) -> Selection {
    static SELECTIONS: AtomicU64 = AtomicU64::new(0);
    let new = || SELECTIONS.fetch_add(1, Ordering::Relaxed);
    select_as(Some(SelectedContext {
        command: command_of_thread().unwrap_or_else(new),
        named_root: named_root(),
        runtime,
        project: Some(project),
        place,
    }))
}

pub(crate) fn automation_runtime() -> Option<String> {
    selected(|selected| selected.runtime.clone())
}

/// The Studio the selection is for, or its project while none has that open.
pub(crate) fn selection_owner() -> Option<String> {
    selected(|selected| {
        let project = || {
            selected
                .project
                .as_ref()
                .map(|path| path.display().to_string())
        };
        selected.runtime.clone().or_else(project)
    })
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

/// Names the turn in Studio that this command belongs to.
pub(crate) fn set_turn(name: Option<String>) {
    *TURN.lock_recover() = name;
}

/// The name of the turn in Studio that this command belongs to: `--turn`, else
/// RENIUM_TURN, else none.
pub(crate) fn turn() -> String {
    let given = TURN.lock_recover().clone();
    given
        .or_else(|| std::env::var("RENIUM_TURN").ok())
        .unwrap_or_default()
}

/// Whether this command opens places without a window, where it is told.
pub(crate) fn set_headless(headless: Option<bool>) {
    *HEADLESS.lock_recover() = headless;
}

pub(crate) fn headless() -> Option<bool> {
    *HEADLESS.lock_recover()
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
    *TURN.lock_recover() = None;
    crate::project::copies::set_here(None);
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
        return read(&mut cursor);
    }
    let stdin = io::stdin();
    let mut lock = stdin.lock();
    if cfg!(windows) && !lock.is_terminal() {
        read(&mut Piped {
            source: Some(lock),
            text: Cursor::default(),
        })
    } else {
        read(&mut lock)
    }
}

/// What a Windows shell pipes in, as `sent_text` reads it.
struct Piped<R> {
    source: Option<R>,
    text: Cursor<Vec<u8>>,
}

impl<R: Read> Read for Piped<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.fill_buf()?;
        self.text.read(buffer)
    }
}

impl<R: Read> BufRead for Piped<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if let Some(mut source) = self.source.take() {
            let mut bytes = Vec::new();
            source.read_to_end(&mut bytes)?;
            self.text = Cursor::new(match String::from_utf8(bytes) {
                Ok(text) => sent_text(text, code_page_bytes).into_bytes(),
                Err(error) => error.into_bytes(),
            });
        }
        self.text.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.text.consume(amount);
    }
}

/// The text a program was to get through a pipe of Windows PowerShell, which
/// reads a UTF-8 file without a byte order mark in the code page of the
/// system, sends that on as UTF-8, by some encodings with a byte order mark,
/// and ends it with a CRLF of its own.
/// `code_page_bytes` gives a text in that code page, or None where it does
/// not fit.
fn sent_text(mut text: String, code_page_bytes: impl Fn(&str) -> Option<Vec<u8>>) -> String {
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    if !text.is_ascii()
        && let Some(read) = code_page_bytes(&text).and_then(|bytes| String::from_utf8(bytes).ok())
    {
        text = read;
    }
    if let Some(sent) = text.strip_suffix("\r\n")
        && (sent.ends_with('\n') || !sent.contains("\r\n"))
    {
        let ended = sent.ends_with('\n');
        text.truncate(sent.len());
        if !ended {
            text.push('\n');
        }
    }
    text
}

#[cfg(windows)]
fn code_page_bytes(text: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{
        CP_ACP, CP_UTF8, GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
    };
    let wide = text.encode_utf16().collect::<Vec<_>>();
    let mut bytes = vec![0; wide.len() * 2];
    let mut lost = 0;
    let written = unsafe {
        if GetACP() == CP_UTF8 {
            return None;
        }
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            i32::try_from(wide.len()).ok()?,
            bytes.as_mut_ptr(),
            i32::try_from(bytes.len()).ok()?,
            std::ptr::null(),
            &raw mut lost,
        )
    };
    bytes.truncate(
        usize::try_from(written)
            .ok()
            .filter(|written| *written > 0)?,
    );
    (lost == 0).then_some(bytes)
}

#[cfg(not(windows))]
fn code_page_bytes(_: &str) -> Option<Vec<u8>> {
    None
}

pub(crate) fn read_stdin_to_string() -> io::Result<String> {
    with_stdin_reader(|reader| read_given_text(reader))
}

/// The text given for a `-`; none at all is a pipe or a `stdin` left out.
pub(crate) fn read_given_text(stdin: &mut (impl Read + ?Sized)) -> io::Result<String> {
    let mut text = String::new();
    stdin.read_to_string(&mut text)?;
    if text.trim().is_empty() {
        return Err(io::Error::other(
            "stdin was empty. Pipe the text in, or in the MCP tool put it below the command, between <<'EOF' and EOF",
        ));
    }
    Ok(text)
}

#[cfg(windows)]
#[test]
fn text_has_the_bytes_that_the_code_page_gives_it_or_none() {
    use windows_sys::Win32::Globalization::{CP_UTF8, GetACP};
    let bytes = match unsafe { GetACP() } {
        1252 => Some(vec![0xc3, 0xb1]),
        CP_UTF8 => None,
        _ => return,
    };
    assert_eq!(code_page_bytes("\u{c3}\u{b1}"), bytes);
    assert_eq!(code_page_bytes("\u{4e2d}"), None);
}

#[test]
fn piped_text_arrives_as_the_file_holds_it() {
    let latin = |text: &str| {
        (text.chars())
            .map(|letter| u8::try_from(u32::from(letter)).ok())
            .collect()
    };
    for (sent, meant) in [
        ("a = \"\u{c3}\u{b1}\"\n\r\n", "a = \"\u{f1}\"\n"),
        ("\u{feff}a = \"\u{c3}\u{b1}\"\r\n", "a = \"\u{f1}\"\n"),
        ("a = \"\u{f1}\"\n", "a = \"\u{f1}\"\n"),
        ("a = \"\u{2192}\u{f1}\"\n", "a = \"\u{2192}\u{f1}\"\n"),
        ("a\nb\r\n", "a\nb\n"),
        ("a\r\nb\r\n", "a\r\nb\r\n"),
        ("a\r\nb\r\n\r\n", "a\r\nb\r\n"),
        ("", ""),
    ] {
        assert_eq!(sent_text(sent.to_string(), latin), meant, "{sent:?}");
    }
}
