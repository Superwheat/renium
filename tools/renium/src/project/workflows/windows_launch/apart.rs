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
        // Where a job lets nothing out Windows refuses the first.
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
        let arguments = [u16::from(b' ')].into_iter().chain(arguments).chain([0]);
        start.command_line.splice(start.arguments.., arguments);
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
    let desktop = IDispatch::try_from(&desktop)?;
    let mut owner = 0;
    // SAFETY: the number is written where it points to.
    unsafe { GetWindowThreadProcessId(window as isize as HWND, &mut owner) };
    if !has_own_rights(owner) {
        return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
    }
    Ok(desktop)
}

/// Whether process `pid` may do just what this one may, so that a start
/// through it gives nobody more rights and takes none.
fn has_own_rights(pid: u32) -> bool {
    // SAFETY: a handle that is not null is new and belongs to the caller.
    unsafe {
        let owner = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if owner.is_null() {
            return false;
        }
        let owner = OwnedHandle::from_raw_handle(owner);
        let own = rights_of(GetCurrentProcess());
        own.is_some() && rights_of(owner.as_raw_handle()) == own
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
fn rights_of(process: HANDLE) -> Option<Rights> {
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
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::Security::{
        CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TokenElevation,
    };
    use windows_sys::Win32::System::Console::{GetConsoleCP, GetStdHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, CreateProcessAsUserW, GetStartupInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetShellWindow;

    use super::*;
    use crate::tests::support::{TEST_FOLDER_ENV, said_alone, tcp_pair, temp_dir};

    const ALL: &str = "project::workflows::windows_launch::apart::tests::";

    /// What a program finds out about its own start.
    #[derive(Serialize, Deserialize)]
    struct Told {
        pid: u32,
        arguments: Vec<OsString>,
        folder: PathBuf,
        parent: u32,
        flags: u32,
        show: u16,
        desktop: String,
        has_console: bool,
        is_in_job: bool,
    }

    fn place() -> PathBuf {
        std::env::var_os(TEST_FOLDER_ENV).unwrap().into()
    }

    #[test]
    fn teller() {
        assert_ne!(asked(), Asked::ToStart);
        if arguments().pop().unwrap() != "told" {
            return;
        }
        let running = crate::system::processes::running().unwrap();
        let own = running.iter().find(|one| one.pid == std::process::id());
        // SAFETY: Windows fills the whole structure, whose text ends with a
        // zero and stays as long as the process.
        let told = unsafe {
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            GetStartupInfoW(&mut startup);
            let desktop = PCWSTR(startup.lpDesktop);
            Told {
                pid: std::process::id(),
                arguments: arguments(),
                folder: std::env::current_dir().unwrap(),
                parent: own.unwrap().parent,
                flags: startup.dwFlags,
                show: startup.wShowWindow,
                desktop: if desktop.is_null() {
                    String::new()
                } else {
                    desktop.to_string().unwrap()
                },
                has_console: GetConsoleCP() != 0,
                is_in_job: is_in_job(GetCurrentProcess()),
            }
        };
        let told = serde_json::to_vec(&told).unwrap();
        crate::system::files::atomic_write_file(&place().join("told"), &told).unwrap();
    }

    fn teller_of(program: &Path) -> Start {
        let teller = format!("{ALL}teller");
        let arguments = ["--exact", &teller, "told"].map(OsStr::new);
        Start::new(program, &arguments, &[]).unwrap().hidden()
    }

    fn told_by(started: io::Result<Started>) -> Told {
        let started = started.unwrap();
        let file = place().join("told");
        let since = Instant::now();
        while !file.exists() {
            assert!(since.elapsed() < Duration::from_secs(20), "it never told");
            thread::sleep(Duration::from_millis(5));
        }
        let told: Told = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        fs::remove_file(file).unwrap();
        assert_eq!(told.pid, started.pid);
        told
    }

    /// This program, and a copy, which passes for any other.
    fn own_and_other() -> [PathBuf; 2] {
        let own = std::env::current_exe().unwrap();
        let other = place().join("other.exe");
        fs::copy(&own, &other).unwrap();
        [own, other]
    }

    #[test]
    fn helper() {
        assert_ne!(asked(), Asked::ToGoOn);
    }

    #[test]
    fn a_program_starts_with_its_words_in_its_folder_and_shows_no_window() {
        let test =
            format!("{ALL}a_program_starts_with_its_words_in_its_folder_and_shows_no_window");
        if said_alone(&test, &temp_dir("starts"), &[]).is_some() {
            return;
        }
        let folder = place().join("its folder");
        fs::create_dir(&folder).unwrap();
        let [own, other] = own_and_other();
        let mut start = teller_of(&own);
        assert_eq!(start.command_line.last(), Some(&0));
        start.show = SW_SHOWNA;
        assert_eq!(i32::from(told_by(start.here()).show), SW_SHOWNA);
        for (program, has_console) in [(own, false), (other, true)] {
            let told = told_by(teller_of(&program).within(Some(&folder)).here());
            assert_eq!(told.arguments[0], program);
            assert_eq!(told.arguments.len(), 4);
            assert_eq!(told.folder, folder);
            let flags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
            assert_eq!(told.flags & flags, flags);
            assert_eq!(i32::from(told.show), SW_HIDE);
            assert_eq!(told.has_console, has_console, "{program:?}");
            if let Some(desktop) = visible_desktop_wide() {
                let desktop = String::from_utf16(&desktop).unwrap();
                assert_eq!(told.desktop, desktop.trim_end_matches('\0'));
            }
        }
    }

    /// Puts this process for good into a new job with these limits.
    fn enter_job(limits: u32) {
        // SAFETY: the job is new, and stays open as long as this process.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut given: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            given.BasicLimitInformation.LimitFlags = limits;
            let size = size_of_val(&given) as u32;
            let given = (&raw const given).cast();
            let kind = JobObjectExtendedLimitInformation;
            assert_ne!(SetInformationJobObject(job, kind, given, size), 0);
            assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
        }
    }

    #[test]
    fn only_what_would_end_with_its_chat_is_started_apart() {
        let test = format!("{ALL}only_what_would_end_with_its_chat_is_started_apart");
        if said_alone(&test, &temp_dir("apart"), &[]).is_some() {
            return;
        }
        let [start, other] = own_and_other().map(|program| teller_of(&program));
        let this = std::process::id();
        // SAFETY: no other thread of this process reads its environment now.
        let in_chat = |is_in: bool| unsafe {
            match is_in {
                true => std::env::set_var("RENIUM_VIA_MCP", "1"),
                false => std::env::remove_var("RENIUM_VIA_MCP"),
            }
        };
        in_chat(true);
        assert!(ends_with_chat());
        assert_ne!(told_by(start.run()).parent, this);
        in_chat(false);
        // SAFETY: the handle always stands for this process.
        let is_held = is_in_job(unsafe { GetCurrentProcess() });
        assert!(!is_held || !crate::tests::support::is_wine());
        if !is_held {
            assert!(!ends_with_chat());
            assert_eq!(told_by(start.run()).parent, this);
        }
        enter_job(JOB_OBJECT_LIMIT_BREAKAWAY_OK);
        // Wine tells no process the limits of its own job.
        assert!(!ends_with_chat() || crate::tests::support::is_wine());
        assert_eq!(told_by(start.here()).is_in_job, is_held);
        enter_job(0);
        assert!(ends_with_chat());
        assert!(told_by(start.here()).is_in_job);
        if let Some(explorer) = explorer_here() {
            assert_eq!(told_by(start.run()).parent, explorer);
            let by = told_by(other.run()).parent;
            assert!(by != explorer && by != this);
            enter_job(JOB_OBJECT_LIMIT_BREAKAWAY_OK);
            assert!(!ends_with_chat());
            assert_eq!(told_by(start.run()).parent, explorer);
        }
    }

    #[test]
    fn a_second_renium_is_asked_for_after_the_background_process_and_used_once() {
        let test =
            format!("{ALL}a_second_renium_is_asked_for_after_the_background_process_and_used_once");
        if said_alone(&test, &temp_dir("second"), &[("RENIUM_VIA_MCP", "1")]).is_some() {
            return;
        }
        let [own, other] = own_and_other().map(|program| teller_of(&program));
        expect_now();
        assert!(matches!(*EXPECTED.lock_recover(), Expected::Nothing));
        *EXPECTED.lock_recover() = Expected::Later;
        told_by(own.run());
        let is_asked = match &*EXPECTED.lock_recover() {
            Expected::Now(helper) => helper.asked.is_some(),
            _ => false,
        };
        assert!(is_asked);
        told_by(other.run());
        assert!(matches!(*EXPECTED.lock_recover(), Expected::Nothing));
    }

    #[test]
    fn a_second_renium_that_explorer_refuses_is_told_in_the_log() {
        let test = format!("{ALL}a_second_renium_that_explorer_refuses_is_told_in_the_log");
        if let Some((_, said)) = said_alone(&test, &temp_dir("refused"), &[]) {
            assert!(said.contains("no other Renium was started: "), "{said}");
            return;
        }
        crate::app::output::log_everything();
        let mut helper = Helper::new(&[]).unwrap().0;
        helper.asked = Some(mpsc::channel().1);
        assert!(helper.run(&teller_of(Path::new("none.exe"))).is_none());
    }

    #[test]
    fn a_start_that_takes_windows_long_is_waited_for() {
        let (line, other) = tcp_pair();
        line.set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();
        let pid = std::process::id();
        // Windows opens no process for the second number.
        for (pid, runs) in [(pid, true), (0, false)] {
            let mut other = other.try_clone().unwrap();
            let helper = thread::spawn(move || {
                let mut request = String::new();
                BufReader::new(&other).read_line(&mut request).unwrap();
                thread::sleep(Duration::from_millis(100));
                writeln!(other, r#"{{"Ok":[{pid},1]}}"#).unwrap();
                request
            });
            let started = teller_of(Path::new("none.exe")).over(&line, "word");
            assert_eq!(started.ok().map(|new| new.pid), runs.then_some(pid));
            assert!(helper.join().unwrap().starts_with("word{"));
        }
    }

    #[test]
    fn nothing_starts_for_a_program_that_does_not_know_the_word() {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = door.local_addr().unwrap().port();
        let helper = thread::spawn(move || help(port, "its".as_ref(), "own".as_ref(), true));
        let mut line = door.accept().unwrap().0;
        line.read_exact(&mut [0; 3]).unwrap();
        line.write_all(b"its{}\n").unwrap();
        let refused = helper.join().unwrap().unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_second_renium_goes_on_itself_or_starts_a_program_and_ends() {
        let test = format!("{ALL}a_second_renium_goes_on_itself_or_starts_a_program_and_ends");
        if said_alone(&test, &temp_dir("second-ends"), &[]).is_some() {
            return;
        }
        let own = std::env::current_exe().unwrap();
        let start = teller_of(&own);
        let its_own = &start.command_line[start.arguments..];
        let second = |line: &[u16]| {
            let mut second = crate::system::tools::hidden_command(&own);
            let second = second.raw_arg(OsString::from_wide(line));
            second.stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        };
        for (arguments, goes_on) in [(its_own, true), (&[], false)] {
            let (helper, line) = Helper::new(arguments).unwrap();
            let mut second = second(&line).unwrap();
            let told = told_by(helper.run(&start).unwrap());
            assert_eq!(told.pid == second.id(), goes_on);
            assert_eq!(told.arguments.len(), 4);
            assert!(second.wait().unwrap().success(), "{goes_on}");
        }
        let (gone, line) = Helper::new(its_own).unwrap();
        drop(gone);
        // The teller fails where it has nothing to go on with.
        assert!(!second(&line).unwrap().wait().unwrap().success());
    }

    #[test]
    fn a_renium_that_goes_on_takes_the_folder_and_the_environment() {
        if std::env::var_os(TEST_FOLDER_ENV).is_none() {
            let test = format!("{ALL}a_renium_that_goes_on_takes_the_folder_and_the_environment");
            let place = temp_dir("goes-on");
            let mut alone = Command::new(std::env::current_exe().unwrap());
            alone
                .args(["--exact", &test])
                .env(TEST_FOLDER_ENV, &place)
                .creation_flags(CREATE_NO_WINDOW);
            assert!(alone.status().unwrap().success() && place.join("done").exists());
            return;
        }
        let (place, folder) = (place(), place().join("its folder"));
        fs::create_dir(&folder).unwrap();
        // SAFETY: the calls take nothing.
        let has_console = || unsafe { GetConsoleCP() != 0 };
        assert!(has_console());
        let mut start = teller_of(Path::new("none.exe")).within(Some(&folder));
        let given = [("=C:", "C:\\"), ("RENIUM_TEST_TAKEN", "yes")];
        start.environment = build_unicode_environment(given, &[]);
        start.take_on().unwrap();
        assert!(!has_console());
        for output in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: the call only reads.
            assert!(unsafe { GetStdHandle(output) }.is_null());
        }
        assert_eq!(std::env::current_dir().unwrap(), folder);
        assert_eq!(std::env::var("RENIUM_TEST_TAKEN").unwrap(), "yes");
        assert!(std::env::var_os(TEST_FOLDER_ENV).is_none());
        start.folder = Some(wide(&place.join("none")));
        assert!(start.take_on().is_err());
        fs::write(place.join("done"), "").unwrap();
    }

    #[test]
    fn a_second_renium_is_asked_for_ahead_only_below_a_chat() {
        let test = format!("{ALL}a_second_renium_is_asked_for_ahead_only_below_a_chat");
        if said_alone(&test, &temp_dir("ahead"), &[("RENIUM_VIA_MCP", "1")]).is_some() {
            return;
        }
        // SAFETY: no other thread of this process changes its environment.
        let set = |name, value: Option<&str>| unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        };
        let now = || match *EXPECTED.lock_recover() {
            Expected::Nothing => "nothing",
            Expected::Later => "later",
            Expected::Now(_) => "now",
        };
        set("RENIUM_DAEMON_FILE", None);
        for (daemon, expected) in [(None, "now"), (Some("none-of-this-name"), "later")] {
            set("RENIUM_DAEMON_NAME", daemon);
            let ahead = expect();
            assert_eq!(now(), expected);
            assert!(EXPLORER.lock_recover().take().is_some());
            drop(ahead);
            assert_eq!(now(), "nothing");
        }
        set("RENIUM_VIA_MCP", None);
        if !ends_with_chat() {
            let _ahead = expect();
            assert_eq!(now(), "nothing");
            turn_to_explorer();
            assert!(EXPLORER.lock_recover().is_none());
        }
    }

    #[test]
    fn only_who_says_its_word_is_taken_for_the_second_renium() {
        let helper = Helper::new(&[]).unwrap().0;
        let silent = Helper::new(&[]).unwrap().0;
        let is_known = |helper: &Helper, word: String| {
            let (line, mut other) = tcp_pair();
            line.set_nonblocking(true).unwrap();
            let says = thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                other.write_all(word.as_bytes()).unwrap();
                other
            });
            let is_known = helper.is_known(&line);
            drop(says.join().unwrap());
            is_known
        };
        assert!(is_known(&helper, helper.its_word.clone()));
        assert!(!is_known(&helper, helper.own_word.clone()));
        let silent = thread::spawn(move || is_known(&silent, String::new()));
        let door = helper.door.local_addr().unwrap();
        let word = vec![b'x'; helper.its_word.len()];
        let stranger = thread::spawn(move || {
            let mut line = TcpStream::connect(door).unwrap();
            line.write_all(&word).unwrap();
            let mut told = Vec::new();
            let _ = line.read_to_end(&mut told);
            told
        });
        assert!(helper.run(&teller_of(Path::new("none.exe"))).is_none());
        assert!(stranger.join().unwrap().is_empty());
        assert!(!silent.join().unwrap());
    }

    #[test]
    fn explorer_is_not_turned_to_where_it_would_ask_the_user() {
        if std::env::var_os(TEST_FOLDER_ENV).is_some() {
            assert!(Helper::below_explorer(&[]).is_none());
            turn_to_explorer();
            assert!(EXPLORER.lock_recover().is_none());
            return;
        }
        assert!(is_run_unasked(&own_program().unwrap()));
        assert!(!is_run_unasked(Path::new(r"\\server\share\renium.exe")));
        // Wine keeps no such note beside a file.
        if crate::tests::support::is_wine() {
            return;
        }
        let place = temp_dir("from-the-web");
        let program = place.join("loaded.exe");
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let note = format!("{}:Zone.Identifier", program.display());
        fs::write(note, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        assert!(!is_run_unasked(&program));
        let test = format!("{ALL}explorer_is_not_turned_to_where_it_would_ask_the_user");
        let ran = crate::system::tools::hidden_command(program)
            .args(["--exact", &test])
            .env(TEST_FOLDER_ENV, &place)
            .env("RENIUM_VIA_MCP", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(said.contains(" 1 passed;"), "{said}");
    }

    #[test]
    fn only_a_process_with_the_same_rights_starts_programs_for_this_one() {
        let mut same = crate::tests::support::sleeper();
        assert!(has_own_rights(same.id()));
        same.kill().unwrap();
        same.wait().unwrap();
        assert!(!has_own_rights(0));
        // Wine leaves every process its rights.
        if crate::tests::support::is_wine() {
            return;
        }
        // Everybody: a process shut into the rights of that group alone.
        let mut everybody = [1u8, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let shut = SID_AND_ATTRIBUTES {
            Sid: everybody.as_mut_ptr().cast(),
            Attributes: 0,
        };
        for (flags, shut) in [(DISABLE_MAX_PRIVILEGE, &[][..]), (0, &[shut])] {
            let program = Path::new(&std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("ping.exe");
            // SAFETY: every handle is new and open until the end, and every
            // text and list outlives the calls.
            unsafe {
                let (none, mut token, mut less) = (
                    std::ptr::null::<core::ffi::c_void>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                let rights = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY;
                assert_ne!(OpenProcessToken(GetCurrentProcess(), rights, &mut token), 0);
                let (count, list) = (shut.len() as u32, shut.as_ptr());
                let made = CreateRestrictedToken(
                    token,
                    flags,
                    0,
                    none.cast(),
                    0,
                    none.cast(),
                    count,
                    list,
                    &mut less,
                );
                assert_ne!(made, 0, "{}", io::Error::last_os_error());
                let mut startup: STARTUPINFOW = std::mem::zeroed();
                startup.cb = size_of::<STARTUPINFOW>() as u32;
                let mut process: PROCESS_INFORMATION = std::mem::zeroed();
                let started = CreateProcessAsUserW(
                    less,
                    wide(&program).as_ptr(),
                    std::ptr::null_mut(),
                    none.cast(),
                    none.cast(),
                    0,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    none,
                    none.cast(),
                    &startup,
                    &mut process,
                );
                assert_ne!(started, 0, "{}", io::Error::last_os_error());
                let has_same = has_own_rights(process.dwProcessId);
                let is_told = rights_of(process.hProcess).is_some();
                TerminateProcess(process.hProcess, 1);
                for handle in [token, less, process.hThread, process.hProcess] {
                    drop(OwnedHandle::from_raw_handle(handle));
                }
                assert!(!has_same);
                assert_eq!(is_told, shut.is_empty());
            }
        }
    }

    /// The Explorer of this desktop, where its rights are those of this process
    /// as far as Windows tells it in one word.
    fn explorer_here() -> Option<u32> {
        let is_raised = |pid| {
            // SAFETY: each handle that is not null is new, and the answer has the
            // size that is given.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if process.is_null() {
                    return None;
                }
                let process = OwnedHandle::from_raw_handle(process);
                let mut token = std::ptr::null_mut();
                if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) == 0 {
                    return None;
                }
                let token = OwnedHandle::from_raw_handle(token);
                let (mut raised, mut size) = (0u32, 4);
                let into = (&raw mut raised).cast();
                let token = token.as_raw_handle();
                let told = GetTokenInformation(token, TokenElevation, into, size, &mut size);
                (told != 0).then_some(raised != 0)
            }
        };
        let mut pid = 0;
        // SAFETY: the number is written where it points to.
        unsafe { GetWindowThreadProcessId(GetShellWindow(), &mut pid) };
        let is_like_this =
            is_raised(pid).is_some_and(|it| Some(it) == is_raised(std::process::id()));
        // The Explorer of GitHub's Windows for ARM tells of no desktop.
        let has_desktop =
            !cfg!(target_arch = "aarch64") || with_com(|| desktop().map(drop)).is_ok();
        (is_like_this && has_desktop && !crate::tests::support::is_wine()).then_some(pid)
    }

    /// Whether Explorer has to start programs here. That of Wine fails when it
    /// is asked to.
    pub(in super::super) fn has_explorer() -> bool {
        explorer_here().is_some()
    }
}
