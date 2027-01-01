//! In a test that Renium starts, the game gets the user's mouse only once they
//! click into it. A Play the user starts has it as ever.
use std::any::Any;
use std::time::Duration;

use anyhow::Result;

#[cfg(windows)]
use crate::project::workflows::windows_launch::hold_mouse;
#[cfg(not(windows))]
use crate::studio::native::serializer::hold_mouse;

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

/// From the start of a test in Studio `pid` on.
pub(crate) fn start(pid: u32) -> Option<Start> {
    let has_window = super::headless::of(pid).is_none();
    has_window.then(|| std::thread::spawn(move || said(pid, hold_mouse(pid, true))))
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
