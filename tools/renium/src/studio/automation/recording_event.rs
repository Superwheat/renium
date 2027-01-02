//! What a recording waits for before it begins, as `rs --when` asks.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};

use super::recording::{Stop, Timed, queue_depth};
use super::{fixed_wait_seconds, screen_condition, wait_condition_body};
use crate::automation::op;
use crate::studio::bridge::for_request;
use crate::studio::performance::now_ms;
use crate::system::LockRecover;

/// Seconds between two looks at the condition.
const INTERVAL: f64 = 0.05;
/// How many pictures are kept until the news of the event is here, at most half
/// of what there is room for.
const KEPT: usize = 24;
/// The news is never older than this.
const LATEST_MS: f64 = 5000.0;
/// How many pictures lie between two looks at most, beside their `INTERVAL`,
/// and how long that is where Studio draws only now and then.
const BETWEEN: usize = 2;
const LONGEST: Duration = Duration::from_millis(250);

pub(super) struct Event {
    condition: String,
    news: Mutex<Option<Result<Instant, String>>>,
    began: AtomicU64,
}

impl Event {
    pub(super) fn new(condition: String) -> Result<Arc<Self>> {
        if fixed_wait_seconds(&condition).is_none() && !screen_condition(&condition) {
            wait_condition_body(&condition)?;
        }
        Ok(Arc::new(Self {
            condition,
            news: Mutex::default(),
            began: AtomicU64::new(0),
        }))
    }

    /// Asks as `rbx wait` does, on the client `of` names.
    pub(super) fn watch(self: &Arc<Self>, root: PathBuf, of: Value, timeout: f64) {
        let mut wait = json!({
            "condition": self.condition,
            "timeout": timeout,
            "interval": INTERVAL,
            "noSettle": true,
            "result": "DateTime.now().UnixTimestampMillis",
        });
        for key in ["player", "client"] {
            wait[key] = of[key].clone();
        }
        let event = Arc::clone(self);
        thread::spawn(for_request(move || {
            let answer = crate::daemon::try_scoped_daemon_control_request(op::WAIT, &root, wait);
            let news = match answer {
                Ok(Some(answer)) if answer["ok"] != false => {
                    let ago = answer["result"].as_f64().map(|at| now_ms() as f64 - at);
                    let ago = ago.unwrap_or_default().clamp(0.0, LATEST_MS);
                    // It may have held since the look before.
                    let ago = Duration::from_secs_f64(ago / 1000.0 + INTERVAL);
                    Ok(Instant::now().checked_sub(ago).unwrap_or_else(Instant::now))
                }
                Ok(answer) => Err(answer
                    .and_then(|answer| Some(answer["error"].as_str()?.to_string()))
                    .unwrap_or_else(|| "Renium stopped waiting".into())),
                Err(error) => Err(format!("{error:#}")),
            };
            *event.news.lock_recover() = Some(news);
        }));
    }

    /// Takes pictures until it happens, and leaves those from that moment on.
    pub(super) fn come(
        &self,
        first: Timed,
        stop: &Stop,
        mut next: impl FnMut() -> Result<Option<Timed>>,
    ) -> Result<VecDeque<Timed>> {
        let most = (queue_depth(&first.0) / 2).clamp(1, KEPT);
        let mut kept = VecDeque::from([first]);
        let at = loop {
            if let Some(news) = self.news.lock_recover().take() {
                break news.map_err(|why| anyhow!("Nothing was recorded: {why}"))?;
            }
            ensure!(
                stop.get().is_none(),
                "Nothing was recorded: the recording ended before `{}` held",
                self.condition
            );
            if let Some(picture) = next()? {
                if kept.len() >= most {
                    kept.pop_front();
                }
                kept.push_back(picture);
            }
        };
        let later = |(_, shown): &Timed| *shown > at;
        let on_view = kept.iter().position(later).unwrap_or(kept.len());
        kept.drain(..on_view.saturating_sub(BETWEEN + 1));
        if let Some((_, shown)) = kept.front_mut() {
            *shown = at
                .checked_sub(LONGEST)
                .map_or(*shown, |least| least.max(*shown));
        }
        Ok(kept)
    }

    pub(super) fn begins(&self, unix_seconds: f64) {
        (self.began).store((unix_seconds * 1000.0) as u64, Ordering::Relaxed);
    }

    /// When the recording began, once it has.
    pub(super) fn began(&self) -> Option<u64> {
        Some(self.began.load(Ordering::Relaxed)).filter(|began| *began > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::automation::recording_picture::Picture;

    #[test]
    fn a_film_begins_right_before_it_happened() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let picture = |shade: u8| Picture::new((2, 2, vec![shade; 16]), false).unwrap();
        let event = Event::new("Round.State == \"Playing\"".into()).unwrap();
        assert!(event.began().is_none());
        let mut shown = 0;
        let stop = Stop::new();
        let film = event.come((picture(0), at(0)), &stop, || {
            shown += 1;
            if shown == 30 {
                *event.news.lock_recover() = Some(Ok(at(410)));
            }
            Ok(Some((picture(shown as u8), at(shown * 16))))
        });
        let film = film.unwrap();
        // The picture of 400 ms was on view, and two more come before it.
        assert!(film[0] == (picture(23), at(368)));
        assert!(film[3] == (picture(26), at(416)));
        assert_eq!(film.len(), 8);

        *event.news.lock_recover() = Some(Err("Timed out after 1s".into()));
        let failed = event.come((picture(0), at(0)), &stop, || Ok(None));
        let failed = failed.err().unwrap().to_string();
        assert_eq!(failed, "Nothing was recorded: Timed out after 1s");
        stop.set(start).unwrap();
        let ended = event.come((picture(0), at(0)), &stop, || Ok(None));
        assert!(ended.err().unwrap().to_string().contains("before `Round"));
        assert!(Event::new("1 +".into()).is_err());
    }

    #[test]
    fn it_waits_in_the_studio_of_the_film() {
        crate::daemon::TEST_DAEMON.set(Some(|_, _| match crate::studio::target::place_filter() {
            Some(place) => json!({ "ok": false, "error": place }),
            None => json!({ "ok": false, "error": "the project's own place" }),
        }));
        let root = PathBuf::from("project");
        let place = Some("Other.rbxl".to_string());
        let _film = crate::app::context::select_automation_for_thread(None, root.clone(), place);
        let event = Event::new("workspace.Name".into()).unwrap();
        event.watch(root, json!({}), 1.0);
        let picture = || {
            (
                Picture::new((2, 2, vec![0; 16]), false).unwrap(),
                Instant::now(),
            )
        };
        let asked = event.come(picture(), &Stop::new(), || Ok(None));
        let asked = asked.err().unwrap().to_string();
        assert_eq!(asked, "Nothing was recorded: Other.rbxl");
    }
}
