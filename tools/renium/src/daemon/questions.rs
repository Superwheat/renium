//! Tells whoever waits for a command in Studio that a window there waits for
//! an answer itself, which Studio's own work or anybody at it can open.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::studio::automation::plugins::{self, OpenQuestion};
use crate::studio::bridge::BridgeServer;
use crate::system::LockRecover;

/// Begins what Renium tells of a window by itself.
pub(crate) const MARK: &str = "[window] ";

/// Commands that end sooner are not looked at, and cost Studio nothing.
const FIRST: Duration = Duration::from_secs(1);
/// Studio and Renium close some windows by themselves, so one is told that is
/// still there after this long.
const STAYS: Duration = Duration::from_millis(300);
const LOOK: Duration = Duration::from_secs(1);
/// The next request of a command comes sooner than this.
const BETWEEN: Duration = Duration::from_secs(2);
const LOOK_LATER: Duration = Duration::from_secs(5);
/// Most commands go on behind an open window. An agent that was told of it, and
/// that can be told from others, hears of it again only from a command that
/// takes this long.
const KNOWN: Duration = Duration::from_secs(10);
/// Most places are open by then.
const OPENS_WITHIN: Duration = Duration::from_secs(10);
/// How long the text of an error waits to see what the window asks.
const FOR_A_TEXT: Duration = Duration::from_millis(1500);

struct Served {
    sink: super::NoticeSink,
    pid: u32,
    command: (u32, String),
    /// Whether its own answer tells what a window asks that can be read.
    reads: bool,
}

/// One that waits, which may send several requests in a row.
struct Command {
    since: Instant,
    seen: Instant,
    told: Option<String>,
}

#[derive(Default)]
struct Studio {
    looks: bool,
    next: Option<Instant>,
    asks: Option<OpenQuestion>,
    /// Whether it asked the same at the look before.
    stays: bool,
}

#[derive(Default)]
struct Watch {
    served: Vec<Served>,
    /// By their process and their words.
    commands: HashMap<(u32, String), Command>,
    studios: HashMap<u32, Studio>,
    /// What each agent was last told of a Studio.
    told: HashMap<(String, u32), String>,
}

static WATCH: (Mutex<Option<Watch>>, Condvar) = (Mutex::new(None), Condvar::new());

fn with<T>(work: impl FnOnce(&mut Watch) -> T) -> Option<T> {
    WATCH.0.lock_recover().as_mut().map(work)
}

/// Looks at the windows of the Studios that commands wait for.
pub(super) fn watch(bridge: Arc<BridgeServer>) {
    *WATCH.0.lock_recover() = Some(Watch::default());
    std::thread::spawn(move || {
        while bridge.alive.load(std::sync::atomic::Ordering::Relaxed) {
            let now = Instant::now();
            let (due, next) = with(|watch| watch.due(now)).unwrap_or_default();
            for pid in due {
                std::thread::spawn(move || look(pid));
            }
            let watch = WATCH.0.lock_recover();
            // One that came since then has not run for long enough yet.
            let wait = next.map_or(FIRST, |next| next.saturating_duration_since(now));
            drop(WATCH.1.wait_timeout(watch, wait.min(FIRST)));
        }
    });
}

/// Notes that the request of this thread waits for the Studio `pid`, and
/// whether it `reads` its window itself.
pub(crate) fn serves(pid: u32, reads: bool) {
    let sink = super::request_sink().filter(|sink| sink.caller.is_read);
    let Some(sink) = sink.filter(|_| crate::studio::headless::of(pid).is_none()) else {
        return;
    };
    with(|watch| watch.serves(sink, pid, reads, Instant::now()));
}

/// What the window of a Studio asked when a command that waits for it last
/// looked.
pub(crate) fn seen(pid: u32) -> Option<String> {
    with(|watch| {
        let studio = watch.studios.get(&pid)?;
        studio.asks.as_ref().filter(|_| studio.stays).map(told)
    })?
}

/// What the window of a Studio that answers nothing asks now.
pub(crate) fn asked(pid: u32) -> Option<String> {
    let (tell, hear) = mpsc::channel();
    std::thread::spawn(move || tell.send(plugins::open_question(pid)));
    let question = hear.recv_timeout(FOR_A_TEXT).ok()?.ok()??;
    Some(told(&question))
}

/// A question with the way to answer it.
fn told(question: &OpenQuestion) -> String {
    let answer = match question.answers.join(", ") {
        answers if answers.is_empty() => plugins::ONLY_A_PERSON.to_owned(),
        answers => format!(
            "Answers: {answers}. `rbx sp ANSWER` gives one; what is the user's to decide is for them to answer"
        ),
    };
    format!(
        "Studio waits for an answer in its window: {}. {answer}",
        question.text.trim_end_matches('.')
    )
}

/// Tells whoever waits for a Studio to open its place what its window asks. The
/// looks hold up neither of them.
pub(crate) struct AtStart {
    since: Instant,
    next: Instant,
    look: Option<mpsc::Receiver<Option<OpenQuestion>>>,
    asks: Option<OpenQuestion>,
    is_told: bool,
}

impl AtStart {
    pub(crate) fn new() -> Self {
        let since = Instant::now();
        Self {
            since,
            next: since + OPENS_WITHIN,
            look: None,
            asks: None,
            is_told: false,
        }
    }

    /// The same for the first Studio that a diagnosis found starting.
    pub(crate) fn tell_of(&mut self, diagnosis: &serde_json::Value) {
        if let Some(pid) = diagnosis["starting"][0]["pid"].as_u64() {
            self.tell(pid as u32);
        }
    }

    pub(crate) fn tell(&mut self, pid: u32) {
        let now = Instant::now();
        if let Some(asks) = self.look.as_ref().map(mpsc::Receiver::try_recv) {
            if asks == Err(mpsc::TryRecvError::Empty) {
                return;
            }
            let asks = asks.ok().flatten();
            self.look = None;
            self.next = now + if asks.is_some() { STAYS } else { LOOK };
            let stays = asks.is_some() && asks == self.asks;
            if let Some(question) = asks.as_ref().filter(|_| stays && !self.is_told) {
                self.is_told = true;
                let waited = self.since.elapsed().as_secs();
                super::tell(&format!(
                    "{MARK}Studio (pid {pid}) has not opened its place for {waited} s, and its window waits for an answer that somebody has to give there: {}",
                    question.text
                ));
            }
            self.asks = asks;
        }
        if !self.is_told && now >= self.next && crate::studio::headless::of(pid).is_none() {
            let (tell, hear) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tell.send(plugins::open_question(pid).unwrap_or_default());
            });
            self.look = Some(hear);
        }
    }
}

fn look(pid: u32) {
    let asks = plugins::open_question(pid);
    let now = Instant::now();
    let tell = with(|watch| match asks {
        Ok(asks) => watch.looked(pid, asks, now),
        // Studio is at work and may ask the same still.
        Err(_) => {
            let studio = watch.studios.entry(pid).or_default();
            (studio.looks, studio.next) = (false, Some(now + LOOK));
            Vec::new()
        }
    });
    for (sink, text) in tell.unwrap_or_default() {
        sink.send(|id| crate::automation::Response::notice(id, &text));
    }
    WATCH.1.notify_all();
}

impl Watch {
    fn serves(&mut self, sink: super::NoticeSink, pid: u32, reads: bool, now: Instant) {
        self.served.retain(|served| served.sink.is_open());
        let known = |served: &&mut Served| Arc::ptr_eq(&served.sink.open, &sink.open);
        if let Some(served) = self.served.iter_mut().find(known) {
            served.pid = pid;
            return;
        }
        let command = (sink.caller.process, sink.caller.command.clone());
        let begun = Command {
            since: now,
            seen: now,
            told: None,
        };
        let served = &self.served;
        self.commands.retain(|key, command| {
            now.duration_since(command.seen) < BETWEEN
                || served.iter().any(|served| served.command == *key)
        });
        self.commands.entry(command.clone()).or_insert(begun);
        self.served.push(Served {
            sink,
            pid,
            command,
            reads,
        });
    }

    fn since(&self, served: &Served) -> Instant {
        self.commands[&served.command].since
    }

    /// The Studios to look at now, and when the next look is due.
    fn due(&mut self, now: Instant) -> (Vec<u32>, Option<Instant>) {
        self.served.retain(|served| served.sink.is_open());
        let served = &self.served;
        for served in served {
            (self.commands.entry(served.command.clone())).and_modify(|command| command.seen = now);
        }
        self.studios
            .retain(|pid, studio| studio.looks || served.iter().any(|served| served.pid == *pid));
        let (mut due, mut soonest) = (Vec::new(), None::<Instant>);
        for served in &self.served {
            let studio = self.studios.entry(served.pid).or_default();
            if studio.looks {
                continue;
            }
            let first = self.commands[&served.command].since + FIRST;
            let next = studio.next.map_or(first, |next| next.max(first));
            if next <= now {
                studio.looks = true;
                due.push(served.pid);
            } else {
                soonest = Some(soonest.map_or(next, |soonest| soonest.min(next)));
            }
        }
        (due, soonest)
    }

    /// Takes in what a window asks, and returns whom to tell what.
    fn looked(
        &mut self,
        pid: u32,
        asks: Option<OpenQuestion>,
        now: Instant,
    ) -> Vec<(super::NoticeSink, String)> {
        let longest = self.served.iter().filter(|served| served.pid == pid);
        let longest = longest.map(|served| now.duration_since(self.since(served)));
        let longest = longest.max();
        let studio = self.studios.entry(pid).or_default();
        studio.stays = asks.is_some() && studio.asks == asks;
        studio.asks = asks;
        studio.looks = false;
        studio.next = Some(
            now + match &studio.asks {
                Some(_) if !studio.stays => STAYS,
                _ => (longest.unwrap_or_default() / 10).clamp(LOOK, LOOK_LATER),
            },
        );
        let Some(question) = &studio.asks else {
            self.told.retain(|(_, told), _| *told != pid);
            return Vec::new();
        };
        if !studio.stays {
            return Vec::new();
        }
        let text = format!("{MARK}{}", told(question));
        let mut tell = Vec::new();
        let hears = |served: &&Served| served.pid == pid && (question.is_drawn || !served.reads);
        for served in self.served.iter().filter(hears) {
            let agent = &served.sink.caller.agent;
            let known = !agent.is_empty() && self.told.get(&(agent.clone(), pid)) == Some(&text);
            let Some(command) = self.commands.get_mut(&served.command) else {
                continue;
            };
            let waited = now.duration_since(command.since);
            if waited < if known { KNOWN } else { FIRST } || command.told.as_ref() == Some(&text) {
                continue;
            }
            command.told = Some(text.clone());
            tell.push((served.sink.clone(), text.clone()));
        }
        for (sink, _) in &tell {
            self.told
                .insert((sink.caller.agent.clone(), pid), text.clone());
        }
        tell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_waits_hears_once_of_a_window_that_stays_open() {
        let start = Instant::now();
        let at = |tenths: u64| start + Duration::from_millis(tenths * 100);
        let process = std::cell::Cell::new(0);
        let sink = |agent: &str| {
            process.set(process.get() + 1);
            let caller = super::super::Caller {
                agent: agent.to_owned(),
                process: process.get(),
                is_read: true,
                ..Default::default()
            };
            super::super::fixture_sink(caller).0
        };
        let end = |sink: &super::super::NoticeSink| *sink.open.lock_recover() = false;
        let grant = || {
            Some(OpenQuestion {
                text: "Grant the sound?".to_owned(),
                answers: vec!["Grant".to_owned(), "Cancel".to_owned()],
                is_drawn: false,
            })
        };
        let mut watch = Watch::default();
        let told = |watch: &mut Watch, asks: Option<OpenQuestion>, tenths: u64| {
            let told = watch.looked(7, asks, at(tenths)).into_iter();
            told.map(|(sink, _)| sink.caller.agent).collect::<Vec<_>>()
        };

        let (push, behind) = (sink("a"), sink("b"));
        watch.serves(push.clone(), 7, false, start);
        assert_eq!(watch.due(at(9)), (vec![], Some(at(10))));
        assert_eq!(watch.due(at(10)).0, [7]);
        assert!(watch.due(at(11)).0.is_empty(), "it looks already");
        assert!(told(&mut watch, None, 11).is_empty());
        assert_eq!(watch.due(at(12)), (vec![], Some(at(21))));

        // One that closes by itself is told to nobody.
        assert!(told(&mut watch, grant(), 21).is_empty());
        assert_eq!(watch.due(at(22)).1, Some(at(24)));
        assert!(told(&mut watch, None, 24).is_empty());

        watch.serves(behind.clone(), 7, false, at(30));
        assert!(told(&mut watch, grant(), 34).is_empty());
        assert_eq!(told(&mut watch, grant(), 37), ["a"], "b waits for 0.7 s");
        assert_eq!(told(&mut watch, grant(), 47), ["b"]);
        assert!(told(&mut watch, grant(), 200).is_empty());

        // The next command of the same agent may go on behind that window.
        end(&push);
        end(&behind);
        let next = sink("a");
        watch.serves(next.clone(), 7, false, at(300));
        watch.serves(next.clone(), 7, false, at(310));
        assert_eq!(watch.served.len(), 1, "one request");
        assert!(told(&mut watch, grant(), 330).is_empty());
        assert_eq!(told(&mut watch, grant(), 400), ["a"]);

        let (one, other) = (sink(""), sink(""));
        watch.serves(one.clone(), 7, false, at(400));
        assert_eq!(told(&mut watch, grant(), 410), [""]);
        watch.serves(other.clone(), 7, false, at(410));
        assert_eq!(told(&mut watch, grant(), 420), [""], "somebody else");
        end(&one);
        end(&other);

        // A Play start sends short requests, one after the other.
        let mut start = [sink("c"), sink("c"), sink("c")];
        for (tenths, request) in (440..).step_by(6).zip(&mut start) {
            request.caller.process = 99;
            watch.serves(request.clone(), 7, false, at(tenths));
            let hears = told(&mut watch, grant(), tenths + 5);
            assert_eq!(hears.contains(&"c".to_owned()), tenths == 446, "{tenths}");
            end(request);
        }

        // A publish answers with what it can read itself.
        let publish = sink("d");
        watch.serves(publish.clone(), 7, true, at(460));
        assert!(!told(&mut watch, grant(), 475).contains(&"d".to_owned()));
        let drawn = || {
            grant().map(|asks| OpenQuestion {
                is_drawn: true,
                ..asks
            })
        };
        assert!(told(&mut watch, drawn(), 476).is_empty());
        assert!(told(&mut watch, drawn(), 479).contains(&"d".to_owned()));
        end(&publish);

        end(&next);
        assert_eq!(watch.due(at(490)), (vec![], None));
        assert!(watch.studios.is_empty());
    }

    #[test]
    fn a_question_comes_with_its_answers() {
        let mut question = OpenQuestion {
            text: "Import File (a file dialog)".to_owned(),
            answers: vec!["Cancel".to_owned()],
            is_drawn: false,
        };
        assert_eq!(
            super::told(&question),
            "Studio waits for an answer in its window: Import File (a file dialog). Answers: Cancel. `rbx sp ANSWER` gives one; what is the user's to decide is for them to answer"
        );
        question.answers.clear();
        assert!(super::told(&question).ends_with(plugins::ONLY_A_PERSON));
    }
}
