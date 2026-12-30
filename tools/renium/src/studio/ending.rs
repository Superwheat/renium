//! Why a Studio that Renium did not close has ended.

/// A Studio's process, held past its end: Windows forgets the exit code of a
/// process, and gives its number to another, once nobody holds it.
pub(crate) struct Process {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    pid: u32,
    #[cfg(target_os = "macos")]
    since: std::time::SystemTime,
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
        Self {
            pid,
            #[cfg(target_os = "macos")]
            since: std::time::SystemTime::now(),
        }
    }

    pub(crate) fn why(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        return crate::studio::native::serializer::exit_code(self.pid).map(told);
        #[cfg(target_os = "macos")]
        crash_report(
            &crate::system::files::home_directory()?.join("Library/Logs/DiagnosticReports"),
            self.pid,
            self.since,
        )
    }
}

/// What an exit code of Studio says.
#[cfg(any(not(target_os = "macos"), test))]
fn told(code: u32) -> String {
    let what = match code {
        0 => "it was closed in its window, or by a Renium of another project",
        // PowerShell's Stop-Process and the other programs on .NET end one with -1.
        1 | u32::MAX => {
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

/// What macOS wrote down after `since` of the crash of the process `pid`, whose
/// number an earlier Studio can have had: a line about the report, then the
/// report itself.
#[cfg(any(target_os = "macos", test))]
fn crash_report(
    folder: &std::path::Path,
    pid: u32,
    since: std::time::SystemTime,
) -> Option<String> {
    let reports = std::fs::read_dir(folder).ok()?.flatten();
    let mut reports = reports.filter(|entry| {
        let name = entry.file_name();
        let program = name.to_str().and_then(|name| name.split('-').next());
        let written = entry.metadata().and_then(|told| told.modified());
        program.is_some_and(crate::studio::is_studio_program)
            && written.is_ok_and(|written| written >= since)
    });
    reports.find_map(|entry| {
        let text = std::fs::read_to_string(entry.path()).ok()?;
        let report: serde_json::Value = serde_json::from_str(text.split_once('\n')?.1).ok()?;
        (report["pid"] == pid).then(|| {
            let kind = report["exception"]["type"].as_str();
            let kind = kind.map_or(String::new(), |kind| format!(" ({kind})"));
            let path = entry.path();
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
    assert!(told(u32::MAX).starts_with("Its exit code was 0xFFFFFFFF: another program ended it"));
    assert_eq!(told(7), "Its exit code was 7.");
}

#[test]
fn a_crash_report_of_an_earlier_studio_with_the_same_number_is_not_told() {
    use std::time::{Duration, SystemTime};
    let folder = crate::tests::support::temp_dir("crash-reports");
    let report =
        "{\"bug_type\":\"309\"}\n{\"pid\":94011,\"exception\":{\"type\":\"EXC_BREAKPOINT\"}}";
    let path = folder.join("ReniumEngine-2026-12-30-095346.ips");
    std::fs::write(&path, report).unwrap();
    std::fs::write(folder.join("sockets-2026-12-30-065706.ips"), report).unwrap();
    let before = SystemTime::now() - Duration::from_secs(60);
    assert_eq!(
        crash_report(&folder, 94011, before).unwrap(),
        format!(
            "It crashed (EXC_BREAKPOINT); macOS's report is {}.",
            path.display()
        )
    );
    assert_eq!(crash_report(&folder, 94012, before), None);
    let after = SystemTime::now() + Duration::from_secs(60);
    assert_eq!(crash_report(&folder, 94011, after), None);
    let _ = std::fs::remove_dir_all(folder);
}
