//! Why a Studio that Renium did not close has ended.

/// A Studio's process, held past its end: Windows forgets the exit code of a
/// process, and gives its number to another, once nobody holds it.
pub(crate) struct Process {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    pid: u32,
}

// SAFETY: a process handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for Process {}

#[cfg(windows)]
impl Process {
    pub(crate) fn of(pid: u32) -> Self {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        // SAFETY: the call takes no pointer, and `drop` closes the handle.
        let handle = unsafe { OpenProcess(rights, 0, pid) };
        Self { handle }
    }

    /// The code it ended with.
    pub(crate) fn code(&self) -> Option<u32> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        let mut code = 0;
        // SAFETY: a null handle fails both calls, and only `code` is written.
        let known = unsafe {
            WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0
                && GetExitCodeProcess(self.handle, &mut code) != 0
        };
        known.then_some(code)
    }

    pub(crate) fn why(&self) -> Option<String> {
        self.code().map(told)
    }
}

#[cfg(windows)]
impl Drop for Process {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `of` opened it, and nothing else closes it.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

#[cfg(not(windows))]
impl Process {
    pub(crate) fn of(pid: u32) -> Self {
        Self { pid }
    }

    pub(crate) fn why(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        return crate::studio::native::serializer::exit_code(self.pid).map(told);
        #[cfg(target_os = "macos")]
        crash_report(
            &crate::system::files::home_directory()?.join("Library/Logs/DiagnosticReports"),
            self.pid,
        )
    }
}

/// What an exit code of Studio says.
#[cfg(any(not(target_os = "macos"), test))]
fn told(code: u32) -> String {
    let what = match code {
        0 => "it was closed in its window, or by a Renium of another project",
        1 => {
            "another program ended it, such as Task Manager, `taskkill` or an agent's program that ends a chat with all it has started"
        }
        0xC000_0017 | 0xC000_012D => "Windows had no memory left for it",
        0xC000_00FD => "it crashed, as calls went too deep",
        0xC000_0000.. => "it crashed",
        _ => return format!("Its exit code was {code}."),
    };
    match code {
        0xFFFF.. => format!("Its exit code was 0x{code:08X}: {what}."),
        _ => format!("Its exit code was {code}: {what}."),
    }
}

/// What macOS wrote down of the crash of the process `pid`: a line about the
/// report, then the report itself.
#[cfg(target_os = "macos")]
fn crash_report(folder: &std::path::Path, pid: u32) -> Option<String> {
    let reports = std::fs::read_dir(folder).ok()?.flatten();
    let reports = reports.map(|entry| entry.path()).filter(|path| {
        let name = path.file_name().and_then(|name| name.to_str());
        name.is_some_and(|name| name.starts_with("RobloxStudio") && name.ends_with(".ips"))
    });
    reports.into_iter().find_map(|path| {
        let text = std::fs::read_to_string(&path).ok()?;
        let report: serde_json::Value = serde_json::from_str(text.split_once('\n')?.1).ok()?;
        (report["pid"] == pid).then(|| {
            let kind = report["exception"]["type"].as_str();
            let kind = kind.map_or(String::new(), |kind| format!(" ({kind})"));
            format!("It crashed{kind}; macOS's report is {}.", path.display())
        })
    })
}

#[cfg(windows)]
#[test]
fn an_exit_code_stays_known_after_the_end() {
    let mut command = crate::system::tools::hidden_command("cmd");
    let mut one = command.args(["/c", "exit 7"]).spawn().unwrap();
    let held = Process::of(one.id());
    one.wait().unwrap();
    drop(one);
    assert_eq!(held.why().unwrap(), "Its exit code was 7.");
    assert_eq!(Process::of(std::process::id()).code(), None);
}

#[test]
fn an_exit_code_tells_a_crash_from_an_end_by_another_program() {
    assert_eq!(
        told(1),
        "Its exit code was 1: another program ended it, such as Task Manager, `taskkill` or an agent's program that ends a chat with all it has started."
    );
    assert_eq!(
        told(0xC000_0005),
        "Its exit code was 0xC0000005: it crashed."
    );
    assert_eq!(told(7), "Its exit code was 7.");
}
