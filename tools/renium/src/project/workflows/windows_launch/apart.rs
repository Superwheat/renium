//! Starts a program so that it goes on when whatever runs Renium ends. An app
//! for agents holds all that a chat starts in one job, or ends the chat's
//! whole tree of processes. There Explorer starts it, as if the user had
//! opened it: Renium itself, or else a second Renium, which starts the program
//! and ends at once.
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPPARAMS, IDispatch,
};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_BYREF, VT_I4};
use windows::Win32::UI::Shell::{SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows};
use windows::core::{BSTR, GUID, PCWSTR, w};
use windows_sys::Win32::Foundation::{APPMODEL_ERROR_NO_PACKAGE, HANDLE, HWND};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsTokenRestricted, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
    TOKEN_QUERY, TOKEN_STATISTICS, TokenGroups, TokenStatistics,
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, SYNCHRONIZE};
use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows_sys::Win32::System::Console::{
    FreeConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Environment::{SetCurrentDirectoryW, SetEnvironmentStringsW};
use windows_sys::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, GetCurrentProcess,
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SW_HIDE, SW_SHOWNA};

use super::{append_argument, build_unicode_environment, visible_desktop_wide};
use crate::system::LockRecover;
use crate::system::files::OnDrop;

/// Stands behind the arguments of a Renium that another one had started, and
/// before a port and two words.
const MARK: &str = "start-for";
/// The arguments of a Renium that only starts a program.
#[cfg(not(test))]
const HELPER: &str = "";
#[cfg(test)]
const HELPER: &str = "--exact project::workflows::windows_launch::apart::tests::helper";
/// How long Explorer and the second Renium have to answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// Windows can look through a large program for long before it starts it.
const START: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
pub(super) struct Start {
    program: Vec<u16>,
    command_line: Vec<u16>,
    /// Where the arguments begin in it.
    arguments: usize,
    folder: Option<Vec<u16>>,
    environment: Vec<u16>,
    show: i32,
    flags: u32,
}

pub(super) struct Started {
    pub(super) pid: u32,
    pub(super) thread: u32,
    pub(super) process: OwnedHandle,
}

impl Start {
    pub(super) fn new(program: &Path, arguments: &[&OsStr], without: &[&str]) -> io::Result<Self> {
        let refused = |error| io::Error::new(io::ErrorKind::InvalidInput, error);
        let mut command_line = Vec::new();
        append_argument(&mut command_line, program.as_os_str()).map_err(refused)?;
        let before = command_line.len();
        for argument in arguments {
            command_line.push(b' ' as u16);
            append_argument(&mut command_line, argument).map_err(refused)?;
        }
        command_line.push(0);
        Ok(Self {
            program: wide(program),
            command_line,
            arguments: before,
            folder: std::env::current_dir().ok().map(|folder| wide(&folder)),
            environment: build_unicode_environment(std::env::vars_os(), without),
            show: SW_SHOWNA,
            flags: 0,
        })
    }

    pub(super) fn within(mut self, folder: Option<&Path>) -> Self {
        self.folder = folder.map(wide).or(self.folder);
        self
    }

    /// No console for Renium itself: for a hidden one Windows starts another
    /// program first, which takes longer than Renium and stays beside it.
    pub(super) fn hidden(mut self) -> Self {
        self.show = SW_HIDE;
        self.flags = match self.is_renium() {
            true => DETACHED_PROCESS,
            false => CREATE_NO_WINDOW,
        };
        self
    }

    pub(super) fn run(&self) -> io::Result<Started> {
        if !ends_with_chat() {
            let started = self.here()?;
            if !is_in_job(started.process.as_raw_handle()) {
                return Ok(started);
            }
            // SAFETY: the handle belongs to the process just made.
            unsafe { TerminateProcess(started.process.as_raw_handle(), 1) };
        }
        let far = if self.is_renium() {
            let far = Helper::below_explorer(&self.command_line[self.arguments..]);
            expect_now();
            far
        } else {
            match std::mem::replace(&mut *EXPECTED.lock_recover(), Expected::Nothing) {
                Expected::Now(helper) => Some(helper),
                _ => Helper::below_explorer(&[]),
            }
        };
        far.and_then(|far| far.run(self))
            .or_else(|| {
                let near = is_below_chat().then(Helper::below_this)?;
                near?.run(self)
            })
            .unwrap_or_else(|| self.here())
    }

    fn is_renium(&self) -> bool {
        let program = OsString::from_wide(&self.program[..self.program.len() - 1]);
        let own = crate::system::files::resolved_current_executable();
        own.is_ok_and(|own| std::fs::canonicalize(program).is_ok_and(|program| program == own))
    }

    /// Makes this process, which Explorer started, what `here` would have.
    fn take_on(&self) -> io::Result<()> {
        let mut environment = Vec::new();
        // The folder each drive was last in has a name that Windows refuses.
        let given = self.environment.split_inclusive(|unit| *unit == 0);
        for variable in given.filter(|variable| variable[0] != u16::from(b'=')) {
            environment.extend_from_slice(variable);
        }
        // SAFETY: each text ends with a zero, the list of them with two, and no
        // other thread runs yet.
        let is_done = unsafe {
            FreeConsole();
            for output in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                SetStdHandle(output, std::ptr::null_mut());
            }
            SetEnvironmentStringsW(environment.as_ptr()) != 0
                && (self.folder.as_ref())
                    .is_none_or(|folder| SetCurrentDirectoryW(folder.as_ptr()) != 0)
        };
        is_done.then_some(()).ok_or_else(io::Error::last_os_error)
    }

    fn here(&self) -> io::Result<Started> {
        // SAFETY: the handle always stands for this process.
        if !is_in_job(unsafe { GetCurrentProcess() }) {
            return self.with(0);
        }
        // Where the job lets nothing out Windows refuses the first.
        self.with(CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| self.with(0))
    }

    fn with(&self, flags: u32) -> io::Result<Started> {
        // CreateProcessW may change its command line.
        let mut command_line = self.command_line.clone();
        let mut desktop = visible_desktop_wide();
        let folder = self.folder.as_ref();
        // SAFETY: every text ends with a zero and outlives the call, and the
        // two handles are new and belong to the caller.
        unsafe {
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            // Without handles of its own the new process may keep the output of
            // the caller open: Wine copies that even where nothing is inherited.
            startup.dwFlags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
            startup.wShowWindow = self.show as u16;
            if let Some(desktop) = desktop.as_mut() {
                startup.lpDesktop = desktop.as_mut_ptr();
            }
            let mut process: PROCESS_INFORMATION = std::mem::zeroed();
            let is_started = CreateProcessW(
                self.program.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT | self.flags | flags,
                self.environment.as_ptr().cast(),
                folder.map_or(std::ptr::null(), |folder| folder.as_ptr()),
                &startup,
                &mut process,
            ) != 0;
            if !is_started {
                return Err(io::Error::last_os_error());
            }
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Ok(Started {
                pid: process.dwProcessId,
                thread: process.dwThreadId,
                process: OwnedHandle::from_raw_handle(process.hProcess),
            })
        }
    }

    fn over(&self, line: &TcpStream, word: &str) -> io::Result<Started> {
        let mut request = word.as_bytes().to_vec();
        serde_json::to_writer(&mut request, self)?;
        request.push(b'\n');
        line.set_read_timeout(Some(START))?;
        { line }.write_all(&request)?;
        let mut answer = String::new();
        BufReader::new(line).read_line(&mut answer)?;
        let (pid, thread) = serde_json::from_str::<Result<(u32, u32), i32>>(&answer)?
            .map_err(io::Error::from_raw_os_error)?;
        let rights = SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        // SAFETY: a handle that is not null is new and belongs to the caller.
        let process = unsafe {
            let process = OpenProcess(rights, 0, pid);
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(process)
        };
        Ok(Started {
            pid,
            thread,
            process,
        })
    }
}

/// A second Renium, which comes to `door`. Each of the two names its word
/// first, so that no other program gives or takes a start in their place.
struct Helper {
    door: TcpListener,
    its_word: String,
    own_word: String,
    asked: Option<mpsc::Receiver<windows::core::Result<()>>>,
}

/// A second Renium asked for ahead of the start of another program.
enum Expected {
    Nothing,
    /// Asked for once the background process is started, which goes first.
    Later,
    Now(Helper),
}

static EXPECTED: Mutex<Expected> = Mutex::new(Expected::Nothing);

/// Has the start of another program wait for nobody. What this gives back lets
/// go of the second Renium if none was started.
pub(super) fn expect() -> OnDrop<impl FnOnce()> {
    if ends_with_chat() {
        turn_to_explorer();
        *EXPECTED.lock_recover() = Expected::Later;
        if !crate::daemon::starts_before_studio() {
            expect_now();
        }
    }
    OnDrop::new(|| *EXPECTED.lock_recover() = Expected::Nothing)
}

fn expect_now() {
    let mut expected = EXPECTED.lock_recover();
    if matches!(*expected, Expected::Later)
        && let Some(helper) = Helper::below_explorer(&[])
    {
        *expected = Expected::Now(helper);
    }
}

/// The MCP server lives as long as its chat, a command does not.
fn is_below_chat() -> bool {
    std::env::var_os("RENIUM_VIA_MCP").is_some()
}

/// Whether what this process starts may end with the chat it runs in.
fn ends_with_chat() -> bool {
    // SAFETY: the handle always stands for this process.
    is_below_chat() || is_in_job(unsafe { GetCurrentProcess() }) && !lets_out()
}

impl Helper {
    /// Also the command line it comes with, behind its other `arguments`.
    fn new(arguments: &[u16]) -> Option<(Self, Vec<u16>)> {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        door.set_nonblocking(true).ok()?;
        let port = door.local_addr().ok()?.port().to_string();
        // Its first letter keeps a word from passing for an option.
        let word = || {
            Some(format!(
                "w{}",
                crate::automation::authorization::random_id().ok()?
            ))
        };
        let (its_word, own_word) = (word()?, word()?);
        let mut line = match arguments.strip_suffix(&[0]).unwrap_or(arguments) {
            [] => HELPER.encode_utf16().collect(),
            given => given.to_vec(),
        };
        line.extend(format!(" {MARK} {port} {its_word} {own_word}").encode_utf16());
        let helper = Self {
            door,
            its_word,
            own_word,
            asked: None,
        };
        Some((helper, line))
    }

    fn below_this() -> Option<Self> {
        let (helper, arguments) = Self::new(&[])?;
        let program = std::env::current_exe().ok()?;
        let mut start = Start::new(&program, &[], &[]).ok()?.hidden();
        start.command_line.pop();
        start.command_line.push(b' ' as u16);
        start.command_line.extend(arguments);
        start.command_line.push(0);
        start.here().ok()?;
        Some(helper)
    }

    /// A Renium with these `arguments`, or one that only starts a program.
    fn below_explorer(arguments: &[u16]) -> Option<Self> {
        if !is_run_unasked(&own_program().ok()?) {
            return None;
        }
        let (mut helper, arguments) = Self::new(arguments)?;
        helper.asked = Some(ask_explorer(arguments));
        Some(helper)
    }

    /// `None` when it never came, so nothing was started.
    fn run(mut self, start: &Start) -> Option<io::Result<Started>> {
        let asked = Instant::now();
        let error = loop {
            match self.door.accept() {
                Ok((line, _)) if self.is_known(&line) => {
                    return Some(start.over(&line, &self.own_word));
                }
                Ok(_) => {}
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
            match self.asked.as_ref().map(mpsc::Receiver::try_recv) {
                None | Some(Err(mpsc::TryRecvError::Empty)) => {}
                Some(Ok(Ok(()))) => self.asked = None,
                Some(Ok(Err(error))) => break error.to_string(),
                Some(Err(error)) => break error.to_string(),
            }
            if asked.elapsed() > PATIENCE {
                break "it did not come".to_owned();
            }
        };
        crate::app::output::log_global(
            4,
            format_args!("[renium] no other Renium was started: {error}"),
        );
        None
    }

    fn is_known(&self, mut line: &TcpStream) -> bool {
        let mut word = vec![0; self.its_word.len()];
        line.set_nonblocking(false).is_ok()
            && line.set_read_timeout(Some(PATIENCE)).is_ok()
            && line.read_exact(&mut word).is_ok()
            && word == self.its_word.as_bytes()
    }
}

/// The arguments of this process, and apart from them those for `asked`.
fn arguments_and_rest() -> (Vec<OsString>, Vec<OsString>) {
    let mut arguments: Vec<_> = std::env::args_os().collect();
    let rest = arguments.len().saturating_sub(4);
    let is_asked = arguments.get(rest).is_some_and(|word| word == MARK);
    let rest = arguments.split_off(if is_asked { rest } else { arguments.len() });
    (arguments, rest)
}

pub(crate) fn arguments() -> Vec<OsString> {
    arguments_and_rest().0
}

/// What another Renium had this one started for.
#[derive(PartialEq, Debug)]
pub(crate) enum Asked {
    Nothing,
    /// To start a program, which is done.
    ToStart,
    /// To go on in place of the other one, with its environment and folder.
    ToGoOn,
}

pub(crate) fn asked() -> Asked {
    let (arguments, rest) = arguments_and_rest();
    let [_, port, own_word, other_word] = &rest[..] else {
        return Asked::Nothing;
    };
    let only_helps = arguments[1..].iter().eq(HELPER.split_whitespace());
    let port = port.to_str().and_then(|port| port.parse().ok());
    // The other Renium may have found another way, and hears no more.
    let helped = port.is_some_and(|port| help(port, own_word, other_word, only_helps).is_ok());
    if only_helps || !helped {
        Asked::ToStart
    } else {
        Asked::ToGoOn
    }
}

fn help(port: u16, own_word: &OsStr, other_word: &OsStr, only_helps: bool) -> io::Result<()> {
    let line = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    (&line).write_all(own_word.as_encoded_bytes())?;
    let mut requests = BufReader::new(&line);
    let mut request = String::new();
    requests.read_line(&mut request)?;
    let start = (request.as_bytes())
        .strip_prefix(other_word.as_encoded_bytes())
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let start = serde_json::from_slice::<Start>(start)?;
    let tell = |numbers: Result<(u32, u32), i32>| {
        let mut answer = serde_json::to_vec(&numbers)?;
        answer.push(b'\n');
        (&line).write_all(&answer)
    };
    if !only_helps {
        start.take_on()?;
        // SAFETY: neither can fail.
        return tell(Ok(unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) }));
    }
    let started = start.here();
    let numbers = started.as_ref().map(|new| (new.pid, new.thread));
    tell(numbers.map_err(|error| error.raw_os_error().unwrap_or_default()))?;
    line.set_read_timeout(Some(START))?;
    // The number of the new process stays its own until the other one has it.
    requests.read_line(&mut request)?;
    drop(started);
    Ok(())
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The way to this program that Explorer knows too.
fn own_program() -> io::Result<PathBuf> {
    let program = std::env::current_exe()?;
    Ok(crate::system::files::strip_extended_prefix(program))
}

fn is_in_job(process: HANDLE) -> bool {
    let mut is_in = 0;
    // SAFETY: the handle is open, and the answer outlives the call.
    unsafe { IsProcessInJob(process, std::ptr::null_mut(), &mut is_in) != 0 && is_in != 0 }
}

/// Whether the job of this process lets out what it starts. One around that
/// job may still hold it.
fn lets_out() -> bool {
    let allowed = JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    // SAFETY: Windows writes no more than the size given.
    unsafe {
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            std::ptr::null_mut(),
        ) == 0
            || limits.BasicLimitInformation.LimitFlags & allowed != 0
    }
}

/// Explorer asks the user before it runs a program that came from the web or
/// lies on another computer. And what a packaged app starts sees a private copy
/// of the user's files, which nothing below Explorer does.
fn is_run_unasked(program: &Path) -> bool {
    const DRIVE_FIXED: u32 = 3;
    let mut drive: Vec<_> = program.as_os_str().encode_wide().take(3).collect();
    drive.push(0);
    let mut origin = program.as_os_str().to_owned();
    origin.push(":Zone.Identifier");
    // SAFETY: the text ends with a zero, and without room only a length is told.
    let is_plain = unsafe {
        GetDriveTypeW(drive.as_ptr()) == DRIVE_FIXED
            && GetCurrentPackageFullName(&mut 0, std::ptr::null_mut()) == APPMODEL_ERROR_NO_PACKAGE
    };
    is_plain && !Path::new(&origin).exists()
}

/// Has Explorer start this program, after a word with it that takes longer than
/// the start itself. Each order is answered with what became of it.
type Order = (Vec<u16>, mpsc::Sender<windows::core::Result<()>>);

static EXPLORER: Mutex<Option<mpsc::Sender<Order>>> = Mutex::new(None);

/// Turns to Explorer beside what a command does before it starts a program.
pub(super) fn turn_to_explorer() {
    if ends_with_chat() && own_program().is_ok_and(|own| is_run_unasked(&own)) {
        EXPLORER.lock_recover().get_or_insert_with(explorer);
    }
}

fn ask_explorer(arguments: Vec<u16>) -> mpsc::Receiver<windows::core::Result<()>> {
    let (sender, answer) = mpsc::channel();
    let mut asked = EXPLORER.lock_recover();
    let given = asked.get_or_insert_with(explorer).send((arguments, sender));
    // Nobody had asked for so long that Explorer may be another one by now.
    if let Err(mpsc::SendError(order)) = given {
        let _ = asked.insert(explorer()).send(order);
    }
    answer
}

fn explorer() -> mpsc::Sender<Order> {
    let (sender, orders) = mpsc::channel::<Order>();
    thread::spawn(move || {
        with_com(|| {
            let shell = desktop().and_then(|desktop| {
                let folder = member(&desktop, w!("Document"), DISPATCH_PROPERTYGET, &mut [])?;
                let folder = IDispatch::try_from(&folder)?;
                let shell = member(&folder, w!("Application"), DISPATCH_PROPERTYGET, &mut [])?;
                IDispatch::try_from(&shell)
            });
            while let Ok((arguments, answer)) = orders.recv_timeout(PATIENCE) {
                let _ = answer.send(shell.clone().and_then(|shell| open(&shell, &arguments)));
            }
            Ok(())
        })
    });
    sender
}

/// Has Explorer open this program, as browsers do after an update.
fn open(shell: &IDispatch, arguments: &[u16]) -> windows::core::Result<()> {
    let program: Vec<_> = own_program()?.as_os_str().encode_wide().collect();
    // The last one comes first.
    let mut given = [
        VARIANT::from(SW_HIDE),
        VARIANT::default(),
        VARIANT::default(),
        VARIANT::from(BSTR::from_wide(arguments)),
        VARIANT::from(BSTR::from_wide(&program)),
    ];
    member(shell, w!("ShellExecute"), DISPATCH_METHOD, &mut given).map(drop)
}

/// Asks `object` as scripts do. For any other interface of Explorer Windows
/// first loads what passes it on between processes.
fn member(
    object: &IDispatch,
    name: PCWSTR,
    kind: DISPATCH_FLAGS,
    given: &mut [VARIANT],
) -> windows::core::Result<VARIANT> {
    let any = GUID::zeroed();
    let (mut id, mut answer) = (0, VARIANT::default());
    let given = DISPPARAMS {
        rgvarg: given.as_mut_ptr(),
        cArgs: given.len() as u32,
        ..Default::default()
    };
    // SAFETY: COM is set up in this thread, and all that is given outlives the calls.
    unsafe {
        object.GetIDsOfNames(&any, &name, 1, 0, &mut id)?;
        object.Invoke(id, &any, 0, kind, &given, Some(&mut answer), None, None)?;
    }
    Ok(answer)
}

fn with_com<T>(ask: impl FnOnce() -> windows::core::Result<T>) -> windows::core::Result<T> {
    // SAFETY: what is made between the two calls is gone before the second.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let asked = ask();
        CoUninitialize();
        asked
    }
}

/// The desktop of this user. There is none before a new user has gone through
/// the pages Windows shows first.
fn desktop() -> windows::core::Result<IDispatch> {
    // SAFETY: COM is set up in this thread.
    let windows: IDispatch = unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)? };
    let mut window = 0;
    let mut told = VARIANT::default();
    // SAFETY: a new VARIANT holds nothing to let go of, and `window` outlives it.
    unsafe {
        let told = &mut told.Anonymous.Anonymous;
        told.vt = VARENUM(VT_BYREF.0 | VT_I4.0);
        told.Anonymous.plVal = &mut window;
    }
    // The last one comes first.
    let mut given = [
        VARIANT::from(SWFO_NEEDDISPATCH.0),
        told,
        VARIANT::from(SWC_DESKTOP.0),
        VARIANT::default(),
        VARIANT::from(0),
    ];
    let desktop = member(&windows, w!("FindWindowSW"), DISPATCH_METHOD, &mut given)?;
    if !has_own_rights(window as isize as HWND) {
        return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
    }
    IDispatch::try_from(&desktop)
}

/// Whether the owner of `window` may do just what this process may, so that a
/// start through it gives nobody more rights and takes none.
fn has_own_rights(window: HWND) -> bool {
    let mut pid = 0;
    // SAFETY: a handle that is not null is new and belongs to the caller.
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
        let owner = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if owner.is_null() {
            return false;
        }
        let owner = OwnedHandle::from_raw_handle(owner);
        let own = rights(GetCurrentProcess());
        own.is_some() && rights(owner.as_raw_handle()) == own
    }
}

#[derive(PartialEq)]
struct Rights {
    logon: (u32, i32),
    privileges: u32,
    /// Among them how far Windows trusts the process.
    groups: Vec<(Vec<u8>, u32)>,
}

/// `None` for a process that is shut into fewer rights than its groups have.
fn rights(process: HANDLE) -> Option<Rights> {
    // SAFETY: Windows writes no more than the size given, and each list it
    // tells is as long as it says and lies in the memory read.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let token = token.as_raw_handle();
        let read = |what| {
            let mut size = 0;
            GetTokenInformation(token, what, std::ptr::null_mut(), 0, &mut size);
            let mut told = vec![0u64; size.div_ceil(8) as usize];
            let room = told.as_mut_ptr().cast();
            (GetTokenInformation(token, what, room, size, &mut size) != 0).then_some(told)
        };
        let statistics = read(TokenStatistics)?;
        let statistics = &*statistics.as_ptr().cast::<TOKEN_STATISTICS>();
        let groups = read(TokenGroups)?;
        let groups = groups.as_ptr().cast::<TOKEN_GROUPS>();
        let first = (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
        let groups = std::slice::from_raw_parts(first, (*groups).GroupCount as usize)
            .iter()
            .map(|group| {
                let length = GetLengthSid(group.Sid) as usize;
                let name = std::slice::from_raw_parts(group.Sid.cast::<u8>(), length);
                (name.to_vec(), group.Attributes)
            })
            .collect();
        let logon = statistics.AuthenticationId;
        (IsTokenRestricted(token) == 0).then_some(Rights {
            logon: (logon.LowPart, logon.HighPart),
            privileges: statistics.PrivilegeCount,
            groups,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    #[test]
    fn helper() {
        super::asked();
    }

    #[test]
    fn nothing_starts_for_a_program_that_does_not_know_the_word() {
        use std::io::{Read, Write};
        let door = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = door.local_addr().unwrap().port();
        let helper =
            std::thread::spawn(move || super::help(port, "its".as_ref(), "own".as_ref(), true));
        let mut line = door.accept().unwrap().0;
        line.read_exact(&mut [0; 3]).unwrap();
        line.write_all(b"its{}\n").unwrap();
        let refused = helper.join().unwrap().unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    }

    /// Whether Windows names a desktop, whose Explorer then has to start programs.
    /// That of Wine fails when it is asked to.
    pub(in super::super) fn has_explorer() -> bool {
        !crate::tests::support::is_wine() && super::with_com(|| super::desktop().map(drop)).is_ok()
    }
}
