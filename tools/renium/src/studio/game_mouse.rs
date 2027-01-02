//! In a test that Renium starts, the game gets the user's mouse only once they
//! click into it. A Play the user starts has it as ever.
use std::any::Any;
use std::time::Duration;

use anyhow::Result;

#[cfg(windows)]
use crate::project::workflows::windows_launch::hold_mouse;
#[cfg(not(windows))]
use crate::studio::native::serializer::hold_mouse;
use crate::studio::native::serializer::{ensure_history_suppression, target_name};

const LOOK: Duration = Duration::from_millis(250);
/// The test's own connection holds it well before that.
const HANDOVER: Duration = Duration::from_secs(1);

/// Keeps the mouse from the game of a Studio while it lives.
pub(crate) struct Held {
    /// Whether Studio has answered.
    pub(crate) told: bool,
    pub(crate) _by: Box<dyn Any + Send>,
}

/// Keeps it as well, and nobody waits for Studio's answer.
pub(crate) type Start = std::thread::JoinHandle<Option<Held>>;

/// From the start of a test in Studio `pid` on, which has the place `name` open.
pub(crate) fn start(pid: u32, name: String) -> Option<Start> {
    let has_window = super::headless::of(pid).is_none();
    has_window.then(|| {
        std::thread::spawn(move || {
            let held = said(pid, hold_mouse(pid, true));
            // The plugin asks there, when the test ends, whether somebody plays.
            ensure_history_suppression(pid, || target_name(pid, &name));
            held
        })
    })
}

/// Lets the connection of a test that runs now take over.
pub(crate) fn hand_over(held: Option<Start>) {
    if let Some(held) = held {
        std::thread::spawn(move || {
            let _held = held.join();
            std::thread::sleep(HANDOVER);
        });
    }
}

/// For as long as the test in the window of `pid` stands.
pub(crate) fn watch(pid: u32, stands: impl Fn() -> bool + Send + 'static) {
    if super::headless::of(pid).is_none() {
        std::thread::spawn(move || keep(|| said(pid, hold_mouse(pid, false)), stands, LOOK));
    }
}

/// A window that is busy does not answer, so it is told again.
fn keep(hold: impl Fn() -> Option<Held>, stands: impl Fn() -> bool, look: Duration) {
    let mut held = hold();
    while held.is_some() && stands() {
        std::thread::sleep(look);
        if held.as_ref().is_some_and(|held| !held.told) {
            held = hold();
        }
    }
}

fn said(pid: u32, held: Result<Held>) -> Option<Held> {
    held.inspect_err(|error| {
        crate::app::output::log_global(
            1,
            format_args!("[renium] The game in Studio {pid} can take the mouse: {error:#}"),
        );
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn a_game_has_the_mouse_only_of_somebody_who_clicked_into_it() {
        let told = crate::tests::support::native_test("renium-game-mouse-test")
            .output()
            .expect("the native test runs");
        assert!(told.status.success(), "{told:?}");
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn a_test_is_watched_for_as_long_as_it_stands() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Arc, mpsc};

        // Its windows are none of another test.
        if !crate::tests::support::runs_in_its_own_process(
            "studio::game_mouse::tests::a_test_is_watched_for_as_long_as_it_stands",
        ) {
            return;
        }
        let pid = std::process::id();
        #[cfg(target_os = "linux")]
        let helper = crate::studio::native::serializer::stand_in(
            pid,
            &crate::tests::support::temp_dir("mouse"),
            Vec::new(),
            |_, _, _| true.into(),
        );
        let (watches, ended) = mpsc::channel::<()>();
        let looks = Arc::<AtomicU32>::default();
        let count = Arc::clone(&looks);
        watch(pid, move || {
            let _ = &watches;
            count.fetch_add(1, Ordering::Relaxed) < 2
        });
        let ended = ended.recv_timeout(Duration::from_secs(20));
        assert_eq!(ended, Err(mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(looks.load(Ordering::Relaxed), 3);
        #[cfg(target_os = "linux")]
        {
            let end = ("the end", "");
            let nothing = serde_json::Value::Null;
            let post = crate::studio::native::serializer::studio_post;
            assert!(post(pid, "", end, b"", &nothing).is_err());
            let (asked, _) = helper.join().unwrap();
            let asked = asked.iter().map(|(name, what, _)| format!("{name} {what}"));
            assert_eq!(asked.collect::<Vec<_>>(), ["mouse [0,false]", "drop 0"]);
        }
    }

    #[test]
    fn a_test_keeps_the_mouse_away_until_it_ends_also_in_a_window_that_was_busy() {
        struct Said(std::sync::mpsc::Sender<&'static str>);
        impl Drop for Said {
            fn drop(&mut self) {
                let _ = self.0.send("let go");
            }
        }
        let (say, said) = std::sync::mpsc::channel();
        let steps = RefCell::new(Vec::new());
        let asked = RefCell::new(0);
        let looks = RefCell::new(0);
        keep(
            || {
                *asked.borrow_mut() += 1;
                let told = *asked.borrow() == 3;
                let _by = Box::new(Said(say.clone()));
                Some(Held { told, _by })
            },
            || {
                steps.borrow_mut().extend(said.try_iter());
                steps.borrow_mut().push("stands");
                *looks.borrow_mut() += 1;
                *looks.borrow() < 6
            },
            Duration::ZERO,
        );
        steps.borrow_mut().extend(said.try_iter());
        assert_eq!(*asked.borrow(), 3);
        assert_eq!(
            steps.take(),
            [
                "stands", "let go", "stands", "let go", "stands", "stands", "stands", "stands",
                "let go"
            ]
        );
    }
}
