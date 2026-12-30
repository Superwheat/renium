//! Starts a program so that it goes on when whatever runs Renium ends. An app
//! for agents holds all that a chat starts in one job, or ends the chat's
//! whole tree of processes. There a second Renium starts the program and ends
//! at once, and where the job lets nothing out Explorer starts that Renium,
//! as if the user had opened it.
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface};
use windows_sys::Win32::Foundation::{APPMODEL_ERROR_NO_PACKAGE, HANDLE, HWND};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsTokenRestricted, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
    TOKEN_QUERY, TOKEN_STATISTICS, TokenGroups, TokenStatistics,
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, SYNCHRONIZE};
use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows_sys::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetCurrentProcess, OpenProcess, OpenProcessToken,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESHOWWINDOW,
    STARTF_USESTDHANDLES, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SW_HIDE};

use super::{append_argument, build_unicode_environment, visible_desktop_wide};

/// What the second Renium is told before the port and the two words.
#[cfg(not(test))]
const HELPER: &[&str] = &["start-for"];
#[cfg(test)]
const HELPER: &[&str] = &[
    "--exact",
    "project::workflows::windows_launch::apart::tests::helper",
    "--",
    "start-for",
];
/// How long Explorer and the second Renium have to answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// Windows can look through a large program for long before it starts it.
const START: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
pub(super) struct Start {
    program: Vec<u16>,
    command_line: Vec<u16>,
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
    pub(super) fn new(
        program: &Path,
        arguments: &[&OsStr],
        show: i32,
        flags: u32,
        without: &[&str],
    ) -> io::Result<Self> {
        let refused = |error| io::Error::new(io::ErrorKind::InvalidInput, error);
        let mut command_line = Vec::new();
        append_argument(&mut command_line, program.as_os_str()).map_err(refused)?;
        for argument in arguments {
            command_line.push(b' ' as u16);
            append_argument(&mut command_line, argument).map_err(refused)?;
        }
        command_line.push(0);
        Ok(Self {
            program: wide(program),
            command_line,
            folder: std::env::current_dir().ok().map(|folder| wide(&folder)),
            environment: build_unicode_environment(std::env::vars_os(), without),
            show,
            flags,
        })
    }

    pub(super) fn within(mut self, folder: Option<&Path>) -> Self {
        self.folder = folder.map(wide).or(self.folder);
        self
    }

    pub(super) fn run(&self) -> io::Result<Started> {
        // The MCP server lives as long as its chat, a command does not.
        let is_below_chat = std::env::var_os("RENIUM_VIA_MCP").is_some();
        // SAFETY: the handle always stands for this process.
        let is_held = is_in_job(unsafe { GetCurrentProcess() });
        if !is_below_chat && !is_held {
            return self.here();
        }
        let near = (!is_held || lets_out()).then(Helper::below_this).flatten();
        let started = match near {
            Some((_, true)) => None,
            _ => Helper::below_explorer().and_then(|far| far.run(self)),
        };
        started
            .or_else(|| {
                let near = is_below_chat.then(|| near.or_else(Helper::below_this))?;
                near?.0.run(self)
            })
            .unwrap_or_else(|| self.here())
    }

    fn here(&self) -> io::Result<Started> {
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
    arguments: Vec<String>,
    refusal: Option<mpsc::Receiver<windows::core::Error>>,
}

impl Helper {
    fn new() -> Option<Self> {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        door.set_nonblocking(true).ok()?;
        let port = door.local_addr().ok()?.port().to_string();
        let its_word = crate::automation::authorization::random_id().ok()?;
        let own_word = crate::automation::authorization::random_id().ok()?;
        let mut arguments: Vec<_> = HELPER.iter().map(|&word| word.to_owned()).collect();
        arguments.extend([port, its_word.clone(), own_word.clone()]);
        Some(Self {
            door,
            its_word,
            own_word,
            arguments,
            refusal: None,
        })
    }

    /// Also tells whether no job holds it.
    fn below_this() -> Option<(Self, bool)> {
        let helper = Self::new()?;
        let program = std::env::current_exe().ok()?;
        let arguments: Vec<_> = helper.arguments.iter().map(OsStr::new).collect();
        let start = Start::new(&program, &arguments, SW_HIDE, CREATE_NO_WINDOW, &[]).ok()?;
        let started = start.here().ok()?;
        let is_free = !is_in_job(started.process.as_raw_handle());
        Some((helper, is_free))
    }

    fn below_explorer() -> Option<Self> {
        let program = std::env::current_exe().ok()?;
        if !is_run_unasked(&program) {
            return None;
        }
        let mut helper = Self::new()?;
        let arguments = helper.arguments.join(" ");
        let (sender, refusal) = mpsc::channel();
        thread::spawn(move || {
            with_com(|| ask_desktop(&program, &arguments)).map_err(|e| sender.send(e))
        });
        helper.refusal = Some(refusal);
        Some(helper)
    }

    /// `None` when it never came, so nothing was started.
    fn run(self, start: &Start) -> Option<io::Result<Started>> {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            match self.door.accept() {
                Ok((line, _)) if self.is_known(&line) => {
                    return Some(start.over(&line, &self.own_word));
                }
                Ok(_) => {}
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
            let refusal = self.refusal.as_ref();
            if let Some(error) = refusal.and_then(|refusal| refusal.try_recv().ok()) {
                crate::app::output::log_global(
                    4,
                    format_args!("[renium] Explorer did not start Renium: {error}"),
                );
                break;
            }
        }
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

/// Starts a program for another Renium if this one was started for that.
pub(crate) fn asked() -> Option<anyhow::Result<()>> {
    let mut arguments = std::env::args_os().skip(1);
    let is_asked = (HELPER.iter()).all(|word| arguments.next().is_some_and(|own| own == *word));
    is_asked.then(|| {
        let port = arguments
            .next()
            .and_then(|port| port.to_str()?.parse().ok());
        let words = arguments.next().zip(arguments.next());
        if let (Some(port), Some((own, other))) = (port, words) {
            // The other Renium may have found another way, and hears no more.
            let _ = help(port, &own, &other);
        }
        Ok(())
    })
}

fn help(port: u16, own_word: &OsStr, other_word: &OsStr) -> io::Result<()> {
    let line = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    line.set_read_timeout(Some(START))?;
    (&line).write_all(own_word.as_encoded_bytes())?;
    let mut requests = BufReader::new(&line);
    let mut request = String::new();
    requests.read_line(&mut request)?;
    let start = (request.as_bytes())
        .strip_prefix(other_word.as_encoded_bytes())
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let started = serde_json::from_slice::<Start>(start)?.here();
    let answer = started
        .as_ref()
        .map(|started| (started.pid, started.thread))
        .map_err(|error| error.raw_os_error().unwrap_or_default());
    let mut answer = serde_json::to_vec(&answer)?;
    answer.push(b'\n');
    (&line).write_all(&answer)?;
    // The number of the new process stays its own until the other one has it.
    requests.read_line(&mut request)?;
    drop(started);
    Ok(())
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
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

fn with_com<T>(ask: impl FnOnce() -> windows::core::Result<T>) -> windows::core::Result<T> {
    // SAFETY: what is made between the two calls is gone before the second.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let asked = ask();
        CoUninitialize();
        asked
    }
}

/// The desktop of this user. There is none before a new user has gone through
/// the pages Windows shows first.
fn desktop() -> windows::core::Result<IServiceProvider> {
    // SAFETY: COM is set up in this thread.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut window = 0;
        let desktop = windows.FindWindowSW(
            &VARIANT::from(0),
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut window,
            SWFO_NEEDDISPATCH,
        )?;
        if !has_own_rights(window as isize as HWND) {
            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
        }
        desktop.cast()
    }
}

/// Lets the desktop itself open `program`, as browsers do after an update.
fn ask_desktop(program: &Path, arguments: &str) -> windows::core::Result<()> {
    // SAFETY: COM is set up in this thread.
    unsafe {
        let browser: IShellBrowser = desktop()?.QueryService(&SID_STopLevelBrowser)?;
        let view = browser.QueryActiveShellView()?;
        // Explorer gives this object out under no other name.
        let view: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
        let view: IShellFolderViewDual = view.cast()?;
        let shell: IShellDispatch2 = view.Application()?.cast()?;
        let nothing = VARIANT::default();
        shell.ShellExecute(
            &BSTR::from_wide(&program.as_os_str().encode_wide().collect::<Vec<_>>()),
            &VARIANT::from(arguments),
            &nothing,
            &nothing,
            &VARIANT::from(SW_HIDE),
        )
    }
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
        let helper = std::thread::spawn(move || super::help(port, "its".as_ref(), "own".as_ref()));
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
