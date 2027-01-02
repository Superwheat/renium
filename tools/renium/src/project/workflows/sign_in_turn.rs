//! On Linux Studios take turns with their sign-in. It lasts 15 minutes, and a
//! Studio that logs in during the last of them renews it. Another one that has
//! read it just before is then refused, and that signs the user out of every
//! Studio. So while a login may renew it, they start one after the other.
use std::collections::HashSet;
use std::fs::File;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use memchr::memmem;

use super::{launch_dir, take_turn, vinegar};
use crate::automation::presence::WaitNote;
use crate::studio::automation::PollWait;
use crate::studio::automation::test_processes::test_role_from_command_line;
use crate::studio::bridge::BRIDGE_ROLE_PLAY_CLIENT;
use crate::studio::diagnosis::is_logging_in;
use crate::studio::headless;
use crate::studio::native::serializer::probes::{self, NativeOperation};

const LASTS: i64 = 15 * 60;
const RENEWED_AT: i64 = 60;
/// Every Studio of a start has logged in within this time.
const START: i64 = 60;
const LOOK: Duration = Duration::from_millis(200);

/// Whether a Studio that starts now may renew the sign-in.
fn is_due() -> bool {
    (seconds_left().iter()).any(|left| *left <= RENEWED_AT + START)
}

/// A turn to start one Studio, held until that runs, or None once the sign-in
/// outlasts its start.
pub(crate) fn take(wait: PollWait<'_>) -> Result<Option<File>> {
    let mut turn = None;
    let mut note = WaitNote::new();
    while is_due() {
        if turn.is_none() {
            turn = take_turn(&launch_dir()?, "sign-in.lock")?;
        }
        let mut studios = vinegar::studios().into_iter();
        if turn.is_some() && !studios.any(|(pid, _)| is_logging_in(pid)) {
            return Ok(turn);
        }
        note.tell(|| {
            "Waiting for another Studio to sign in: the sign-in is about to be renewed, and two that renew it at once would sign you out".to_owned()
        });
        wait(LOOK);
    }
    Ok(None)
}

/// Whether the Studios of a test that `edit` starts take these turns on their
/// own, in Renium's library: they do where `edit` reads its sign-in through it.
fn take_their_own(edit: u32) -> bool {
    match headless::of(edit) {
        Some(_) => has_test_turns(edit),
        None => probes::run(edit, "", NativeOperation::SignIn).is_ok(),
    }
}

/// Renium Studio has a library of its own for this.
fn has_test_turns(edit: u32) -> bool {
    let maps = std::fs::read_to_string(format!("/proc/{edit}/maps")).unwrap_or_default();
    let library = (maps.lines())
        .filter_map(|line| line.get(line.find('/')?..))
        .find(|file| file.to_ascii_lowercase().ends_with("/webview2loader.dll"));
    library
        .and_then(|library| std::fs::read(library).ok())
        .is_some_and(|library| memmem::find(&library, b"RENIUM_TEST_SIGN_IN_TURN").is_some())
}

/// A turn for `edit` to start a test, whose players all log in at once. Its
/// server does so before them, so the sign-in must not run out between the two.
pub(crate) fn take_for_test(edit: u32, wait: PollWait<'_>) -> Result<Option<File>> {
    if !is_due() || take_their_own(edit) {
        return Ok(None);
    }
    let mut note = WaitNote::new();
    while seconds_left()
        .iter()
        .any(|left| (RENEWED_AT + 1..=RENEWED_AT + START).contains(left))
    {
        note.tell(|| {
            "Waiting up to a minute until the server of the test can renew the sign-in: players who renew it together would sign you out".to_owned()
        });
        wait(LOOK);
    }
    take(wait)
}

/// Whether a Studio with this command line is a player that was asked for, and
/// no other one that opens meanwhile.
fn is_player(line: &str) -> bool {
    test_role_from_command_line(line) == Some(BRIDGE_ROLE_PLAY_CLIENT)
}

/// Starts more players of the test that `edit` runs: one after the other while
/// a login may renew the sign-in, else all at once.
pub(crate) fn start_players(
    edit: u32,
    count: u32,
    wait: PollWait<'_>,
    start: impl Fn(u32) -> Result<()>,
) -> Result<()> {
    const WINDOW: Duration = Duration::from_secs(10);
    let running = || {
        let studios = vinegar::studios().into_iter();
        studios.filter_map(|(pid, line)| is_player(&line).then_some(pid))
    };
    if !is_due() || take_their_own(edit) {
        return start(count);
    }
    let mut missing = count;
    while missing > 0 {
        let turn = take(wait)?;
        let before = running().collect::<HashSet<_>>();
        let now = if turn.is_some() { 1 } else { missing };
        start(now)?;
        missing -= now;
        let asked = Instant::now();
        while turn.is_some()
            && running().all(|pid| before.contains(&pid))
            && asked.elapsed() < WINDOW
        {
            wait(LOOK);
        }
    }
    Ok(())
}

/// How long the sign-in of each account that is stored still lasts.
fn seconds_left() -> Vec<i64> {
    let prefixes = [vinegar::prefix(), vinegar::renium_prefix()];
    let registries = (prefixes.into_iter().flatten())
        .filter_map(|prefix| std::fs::read(prefix.join("user.reg")).ok())
        .collect::<Vec<_>>();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs() as i64);
    renewals(&String::from_utf8_lossy(&registries.concat()))
        .into_iter()
        .map(|renewed| renewed + LASTS - now)
        .collect()
}

/// When each sign-in was renewed: Wine notes the time beside the name of a
/// stored value. The values themselves are encrypted and not looked at.
fn renewals(registry: &str) -> Vec<i64> {
    const TICKS_PER_SECOND: i64 = 10_000_000;
    const SECONDS_TO_1970: i64 = 11_644_473_600;
    registry
        .split("RobloxStudioAuthexpiresAtSecSinceEpoch")
        .skip(1)
        .filter_map(|key| key.lines().nth(1)?.strip_prefix("#time="))
        .filter_map(|time| i64::from_str_radix(time.trim(), 16).ok())
        .map(|ticks| ticks / TICKS_PER_SECOND - SECONDS_TO_1970)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, UNIX_EPOCH};

    use super::{LASTS, RENEWED_AT, START, is_player, start_players, take, take_for_test};

    #[test]
    fn only_a_player_of_a_test_is_one_that_was_asked_for() {
        for (arguments, expected) in [
            ("-task StartClient -instanceId StudioPlayer_2", true),
            ("-task StartServer -placeId 0", false),
            ("Z:\\home\\me\\Game.rbxl", false),
            ("", false),
        ] {
            let line = format!("RobloxStudioBeta.exe {arguments}");
            assert_eq!(is_player(&line), expected, "{line}");
        }
    }

    #[test]
    fn the_library_a_studio_has_loaded_says_that_it_takes_its_own_turns() {
        use std::os::fd::AsRawFd;
        let library =
            crate::tests::support::temp_dir("turns of its own").join("WebView2Loader.dll");
        let takes = |words: &str| {
            std::fs::write(&library, words).unwrap();
            let file = std::fs::File::open(&library).unwrap();
            let (read, private) = (libc::PROT_READ, libc::MAP_PRIVATE);
            // SAFETY: a new mapping of an open file, which nothing reads.
            unsafe {
                let at = libc::mmap(std::ptr::null_mut(), 1, read, private, file.as_raw_fd(), 0);
                assert_ne!(at, libc::MAP_FAILED);
                let takes = super::has_test_turns(std::process::id());
                libc::munmap(at, 1);
                takes
            }
        };
        assert!(!takes("Edge's own"));
        assert!(takes("one of RENIUM_TEST_SIGN_IN_TURN, 1"));
    }

    /// Stores a sign-in that was renewed so many seconds ago.
    fn renewed(seconds_ago: i64) {
        let prefix = super::vinegar::renium_prefix().unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        let time = (now - seconds_ago + 11_644_473_600) * 10_000_000;
        let stored = format!("[RobloxStudioAuthexpiresAtSecSinceEpoch7] 1\n#time={time:x}\n");
        std::fs::write(prefix.join("user.reg"), stored).unwrap();
    }

    #[test]
    fn studios_start_one_after_the_other_only_while_one_may_renew_the_sign_in() {
        let test = "project::workflows::sign_in_turn::tests::studios_start_one_after_the_other_only_while_one_may_renew_the_sign_in";
        if !crate::tests::support::runs_for_a_new_user(test) {
            return;
        }
        let (renews, looks) = (Cell::new(false), Cell::new(0));
        let started = RefCell::new(Vec::<(u32, Child)>::new());
        // While somebody waits the sign-in is renewed in the end. Stand-ins of
        // other tests may log in meanwhile, and waiting for them renews nothing.
        let wait = |_| {
            looks.set(looks.get() + 1);
            if renews.get() && looks.get() >= 5 {
                renewed(0);
                for (_, studio) in started.borrow_mut().iter_mut() {
                    let _ = studio.stdin.as_mut().unwrap().write_all(b"\n");
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let edit = std::process::id();
        renewed(0);
        assert!(take(&wait).unwrap().is_none());
        assert!(take_for_test(edit, &wait).unwrap().is_none());
        assert_eq!(looks.get(), 0, "nobody waits while the sign-in lasts");

        renewed(LASTS - 30);
        let turn = take(&wait).unwrap();
        assert!(turn.is_some());
        renews.set(true);
        looks.set(0);
        assert!(take(&wait).unwrap().is_none());
        assert!(looks.get() >= 5, "another one waits for the renewal");
        drop(turn);

        // The server of a test would be too early to renew it, and its players not.
        renewed(LASTS - RENEWED_AT - START / 2);
        looks.set(0);
        assert!(take_for_test(edit, &wait).unwrap().is_none());
        assert!(looks.get() >= 5, "a test waits until its server renews it");

        let start = |count: u32| {
            renews.set(true);
            looks.set(0);
            // A Studio has several threads, this one once it is told that the
            // sign-in was renewed. It ends with its input.
            let waits = "import sys, threading; sys.stdin.buffer.raw.readline(); threading.Thread(target=sys.stdin.buffer.raw.read).start()";
            let mut studio = Command::new("python3");
            studio.arg0("RobloxStudioBeta.exe");
            studio.args(["-c", waits, "-task", "StartClient"]);
            let studio = studio.stdin(Stdio::piped()).spawn()?;
            started.borrow_mut().push((count, studio));
            Ok(())
        };
        renews.set(false);
        renewed(LASTS - 30);
        start_players(edit, 3, &wait, start).unwrap();
        start_players(edit, 3, &wait, start).unwrap();
        let counts = started.take().into_iter().map(|(count, mut studio)| {
            drop(studio.stdin.take());
            studio.wait().unwrap();
            count
        });
        assert_eq!(counts.collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn a_renewal_is_read_from_the_time_wine_notes() {
        let key = |name: &str, time: &str| {
            format!(
                "[Software\\\\Wine\\\\Credential Manager\\\\Generic: https://www.roblox.com:RobloxStudioAuth{name}] 1798148876\n#time={time}\n\"Password\"=hex:00\n\n"
            )
        };
        let registry = [
            key("accessToken7", "1dd93f06fa4f416"),
            key("expiresAtSecSinceEpoch7", "1dd93f06fafb982"),
            key("oauth2RefreshToken7", "1dd93f06f9aa452"),
        ]
        .concat();
        assert_eq!(super::renewals(&registry), [1_798_148_876]);
        assert!(super::renewals(&key("userid", "1dd93f06f8f70a0")).is_empty());
    }
}
