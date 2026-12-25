//! On Linux Studios take turns with their sign-in. It lasts 15 minutes, and a
//! Studio that logs in during the last of them renews it. Another one that has
//! read it just before is then refused, and that signs the user out of every
//! Studio. So while a login may renew it, they start one after the other.
use std::collections::HashSet;
use std::fs::File;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;

use super::{launch_ticket_dir, take_turn, vinegar};
use crate::automation::presence::WaitNote;
use crate::studio::automation::PollWait;
use crate::studio::diagnosis::is_logging_in;

const LASTS: i64 = 15 * 60;
const RENEWED_AT: i64 = 60;
/// Every Studio of a start has logged in within this time.
const START: i64 = 60;
const LOOK: Duration = Duration::from_millis(200);

/// A turn to start one Studio, held until that runs, or None once the sign-in
/// outlasts its start.
pub(crate) fn take(wait: PollWait<'_>) -> Result<Option<File>> {
    let mut turn = None;
    let mut note = WaitNote::new();
    while (seconds_left().iter()).any(|left| *left <= RENEWED_AT + START) {
        if turn.is_none() {
            turn = take_turn(&launch_ticket_dir()?, "sign-in.lock")?;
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

/// A turn to start a test, whose players all log in at once. Its server does so
/// before them, so the sign-in must not run out between the two.
pub(crate) fn take_for_test(wait: PollWait<'_>) -> Result<Option<File>> {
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

/// Starts more players of a running test: one after the other while a login may
/// renew the sign-in, else all at once.
pub(crate) fn start_players(
    count: u32,
    wait: PollWait<'_>,
    start: impl Fn(u32) -> Result<()>,
) -> Result<()> {
    const WINDOW: Duration = Duration::from_secs(10);
    let running = || vinegar::studios().into_iter().map(|(pid, _)| pid);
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
