//! The programs that keep a file open, where Windows refuses to replace it.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};

/// The name and process of each program that has the file at `path` open,
/// other than this one; none where Windows does not tell.
pub(crate) fn holders(path: &Path) -> Vec<String> {
    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut key = [0_u16; CCH_RM_SESSION_KEY as usize + 1];
    let mut session = 0;
    // SAFETY: each pointer is to a local value that outlives its call, and
    // `count` is the length of `found`.
    let found = unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            return Vec::new();
        }
        let mut found: [RM_PROCESS_INFO; 8] = std::mem::zeroed();
        let (mut needed, mut count, mut reasons) = (0, found.len() as u32, 0);
        let files = [file.as_ptr()];
        let none = std::ptr::null();
        let told = RmRegisterResources(session, 1, files.as_ptr(), 0, none, 0, std::ptr::null())
            == 0
            && RmGetList(
                session,
                &mut needed,
                &mut count,
                found.as_mut_ptr(),
                &mut reasons,
            ) == 0;
        RmEndSession(session);
        let count = if told { count as usize } else { 0 };
        found.into_iter().take(count).collect::<Vec<_>>()
    };
    let others = found.iter().filter(|program| {
        let id = program.Process.dwProcessId;
        id != std::process::id()
    });
    let named = others.map(|program| {
        let name = program.strAppName;
        let end = name.iter().position(|unit| *unit == 0);
        let name = String::from_utf16_lossy(&name[..end.unwrap_or(name.len())]);
        format!("{name} (process {})", program.Process.dwProcessId)
    });
    named.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a real Windows tells it, and to no more than 64 sessions at once.
    #[test]
    fn each_other_program_that_has_a_file_open_is_named() {
        let folder = crate::tests::support::temp_dir("holders");
        let path = folder.join("held.txt");
        std::fs::write(&path, "held").unwrap();
        let _held = std::fs::File::open(&path).unwrap();
        assert!(holders(&path).is_empty());
        assert!(holders(&folder).is_empty());
        if crate::tests::support::is_wine() {
            return;
        }
        let mut other = crate::system::tools::hidden_command("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdin(std::fs::File::open(&path).unwrap())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let asked = std::time::Instant::now();
        let named = Vec::from_iter((0..70).map(|_| holders(&path)));
        println!("{:?} {:?}", asked.elapsed(), named[0]);
        other.kill().unwrap();
        other.wait().unwrap();
        let end = format!(" (process {})", other.id());
        for named in named {
            assert!(named.len() == 1 && named[0].ends_with(&end), "{named:?}");
        }
    }
}
