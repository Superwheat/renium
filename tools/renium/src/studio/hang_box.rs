//! "user_Renium.rbxm is not responding": what Studio shows once Renium's plugin
//! has kept one script running for too long. The box is a program of its own.
//! It answers Studio with its exit code, goes when the work is done, and stays
//! for good when its Studio ends first.
use std::time::{Duration, Instant};

#[cfg(not(target_os = "linux"))]
use processes::{answer_yes, boxes, names_renium};

#[cfg(not(target_os = "linux"))]
use crate::studio::automation::test_processes::StudioProcess;

/// How long the plugin keeps Studio from showing the box: `LONG_RUN_SECONDS` of
/// `BridgeParallel`.
const LONG_RUN: Duration = Duration::from_secs(90);

/// Whether the box of the Studio `pid` is open. `stop` answers it with Yes,
/// which ends the script that runs and nothing else.
#[cfg(not(target_os = "linux"))]
pub(crate) fn stands(pid: u32, stop: bool) -> bool {
    let mut boxes = boxes(|process, _| process.parent == pid);
    boxes.retain(|one| names_renium(one.pid));
    if stop {
        boxes.iter().for_each(|one| answer_yes(one.pid));
    }
    !boxes.is_empty()
}

#[cfg(target_os = "linux")]
pub(crate) use crate::studio::native::serializer::hang_box_stands as stands;

/// What to say of the box of the Studio `pid` while it is open.
pub(crate) fn told(pid: u32) -> Option<&'static str> {
    stands(pid, false).then_some(
        "It shows \"user_Renium.rbxm is not responding\", as what Renium was asked for there has run for long without a break. The box goes by itself once that is done; Yes in it ends only that",
    )
}

/// Has Studio end a chunk that ran for longer than the `limit` it was given and
/// lets nothing else run: only the box can do that.
pub(crate) fn end_chunk(pid: u32, limit: Duration) {
    std::thread::spawn(move || {
        let until = Instant::now() + limit + LONG_RUN;
        while Instant::now() < until && !stands(pid, true) {
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(not(target_os = "linux"))]
fn is_left(process: &StudioProcess, all: &[StudioProcess]) -> bool {
    !all.iter()
        .any(|studio| studio.studio && studio.pid == process.parent)
}

/// Closes the boxes whose Studio has ended: every one that the Studio `ended`
/// showed, whatever plugin it names, and those of others about Renium.
#[cfg(not(target_os = "linux"))]
pub(crate) fn close_left(ended: u32) {
    for one in boxes(is_left) {
        if one.parent == ended || names_renium(one.pid) {
            let _ = crate::studio::input::terminate_studio_process(one.pid);
        }
    }
}

/// Closes the boxes that the Studio `pid` leaves behind. In Wine its helper does.
#[cfg(not(target_os = "linux"))]
pub(crate) fn close_after(pid: u32) {
    use crate::system::LockRecover;
    static WATCHED: std::sync::Mutex<std::collections::BTreeSet<u32>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    if !WATCHED.lock_recover().insert(pid) {
        return;
    }
    std::thread::spawn(move || {
        close_left(pid);
        while crate::daemon::is_process_alive(pid) {
            std::thread::sleep(Duration::from_secs(1));
        }
        close_left(pid);
        WATCHED.lock_recover().remove(&pid);
    });
}

#[cfg(not(target_os = "linux"))]
mod processes {
    #[cfg(target_os = "macos")]
    use crate::studio::automation::test_processes::process_command_line;
    use crate::studio::automation::test_processes::{StudioProcess, studio_process_table};
    #[cfg(windows)]
    use crate::studio::input::{process_executable_path, window_titles};
    #[cfg(target_os = "macos")]
    use crate::studio::native::serializer::process_executable_path;

    /// Whether a box is about Renium: its title names the plugin in every
    /// language. Wine does not tell what a program was started with.
    pub(super) fn names_renium(pid: u32) -> bool {
        #[cfg(windows)]
        let mut titles = window_titles(pid);
        #[cfg(target_os = "macos")]
        let mut titles = process_command_line(pid).into_iter();
        titles.any(|title| title.contains("user_Renium.rbxm"))
    }

    /// The boxes among the processes that `belongs` takes.
    pub(super) fn boxes(
        belongs: impl Fn(&StudioProcess, &[StudioProcess]) -> bool,
    ) -> Vec<StudioProcess> {
        let all = studio_process_table();
        let is_box = |process: &&StudioProcess| {
            !process.studio
                && belongs(process, &all)
                && process_executable_path(process.pid)
                    .is_ok_and(|program| program.file_stem() == Some("NativeDialog".as_ref()))
        };
        all.iter().filter(is_box).cloned().collect()
    }

    /// The box ends with what `MessageBoxW` returned.
    #[cfg(windows)]
    pub(super) fn answer_yes(pid: u32) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_TERMINATE, TerminateProcess,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::IDYES;
        // SAFETY: the calls take a handle this function opened, and no pointer.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !handle.is_null() {
                TerminateProcess(handle, IDYES as u32);
                CloseHandle(handle);
            }
        }
    }

    /// The box ends with the number of the button, and to Studio the number of
    /// a signal that ends it is the same.
    #[cfg(target_os = "macos")]
    pub(super) fn answer_yes(pid: u32) {
        const FIRST_BUTTON: libc::c_int = libc::SIGHUP;
        // SAFETY: a signal to a process touches no memory of this one.
        unsafe { libc::kill(pid.cast_signed(), FIRST_BUTTON) };
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "a_box_is_found_and_answered runs it as the box"]
    fn stands_open() {
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MB_YESNO, MessageBoxW};
            let title = std::env::args().next_back().unwrap() + "\0";
            let title = title.encode_utf16().collect::<Vec<_>>();
            // SAFETY: both texts end with a zero and outlive the call.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    title.as_ptr(),
                    title.as_ptr(),
                    MB_YESNO,
                )
            };
        }
        #[cfg(target_os = "macos")]
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn a_box_is_found_and_answered() {
        let folder = crate::system::files::create_unique_directory(&std::env::temp_dir(), "box");
        let folder = folder.unwrap();
        let program = folder
            .join("NativeDialog")
            .with_extension(std::env::consts::EXE_EXTENSION);
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let own = std::process::id();
        let open = |title: &str| {
            crate::system::tools::hidden_command(&program)
                .args(["studio::hang_box::tests::stands_open", "--exact"])
                .args(["--ignored", title])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut other = open("user_Other.rbxm is not responding");
        let mut own_box = open("user_Renium.rbxm is not responding");
        let started = Instant::now();
        while !stands(own, false) {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(boxes(is_left).len(), 2);
        assert!(own_box.try_wait().unwrap().is_none());
        end_chunk(own, Duration::ZERO);
        let answer = loop {
            if let Some(answer) = own_box.try_wait().unwrap() {
                break answer;
            }
            assert!(started.elapsed() < Duration::from_secs(40));
            std::thread::sleep(Duration::from_millis(50));
        };
        #[cfg(windows)]
        assert_eq!(answer.code(), Some(6));
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&answer),
            Some(1)
        );
        assert!(!stands(own, false));
        close_left(own + 1);
        assert!(other.try_wait().unwrap().is_none());
        close_left(own);
        other.wait().unwrap();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_the_box_of_a_studio_that_runs_stays() {
        let process = |pid, parent, studio| StudioProcess {
            pid,
            parent,
            studio,
            test_role: None,
        };
        let all = [
            process(1, 0, false),
            process(10, 1, true),
            process(11, 10, false),
            process(12, 1, false),
            process(13, 99, false),
        ];
        let left = all.iter().map(|process| is_left(process, &all));
        assert_eq!(left.collect::<Vec<_>>()[2..], [false, true, true]);
    }
}
