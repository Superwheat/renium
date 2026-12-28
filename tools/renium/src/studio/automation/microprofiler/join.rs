//! What a player who joins waits for, from a recording that the Edit window
//! began before it started Play: the client and the server run in it.
use super::gprx::{Capture, Segment, ThreadFrame, Timer, Walk};
use super::study::rounded;
use ahash::HashMap;
use anyhow::Result;
use serde_json::{Value, json};

/// A frame that long is seen as a stop.
const FROZEN_SECONDS: f64 = 0.1;
/// A script that waited less did not keep a player.
const WAITED_SECONDS: f64 = 0.1;
const LISTED: usize = 10;
/// A recording that lacks more than that says so.
const UNSEEN_SECONDS: f64 = 0.3;
const MISSING: &str = "What Studio does not do is not in these times: opening the Roblox app, finding a server, downloading the place and the first connection. Assets that this computer has stored already load faster than a new player's";
const SCRIPT: &str = "Script_";
/// The job that lets a script go on once the call it waits in has its answer.
const RESUMES: &str = "WaitingHybridScriptsJob";

/// A script that went on after a call kept it waiting: how long while frames
/// went on, and how long in frozen ones.
struct Wait {
    script: String,
    call: String,
    waited: f64,
    frozen: f64,
    until: f64,
}

#[derive(Default)]
pub(super) struct Join {
    waits: Vec<Wait>,
    /// The scripts that went on after a call nobody recorded, and when.
    unknown: Vec<(String, f64)>,
    frozen: Vec<Frozen>,
    /// When a frame not recorded whole began, and how long it took.
    partial: Vec<(f64, f64)>,
    /// The seconds each script worked.
    work: HashMap<String, f64>,
    asked: HashMap<String, Vec<(String, f64)>>,
    start: Option<u64>,
    /// When the recording ends.
    until: f64,
    walk: Walk,
}

/// A long frame: when it began, how long it took and the script that worked
/// the most in it.
struct Frozen {
    begin: f64,
    length: f64,
    worked: Option<(String, f64)>,
}

/// Whether a script stops in this call until there is an answer.
fn waits(member: &str) -> bool {
    member.ends_with("Async")
        || matches!(
            member,
            "InvokeServer" | "InvokeClient" | "Invoke" | "WaitForChild" | "Wait"
        )
}

/// What one uninterrupted run of a script did.
struct Run {
    script: String,
    resumed: bool,
    begin: f64,
    end: f64,
    last: Option<(String, String)>,
}

fn runs(segment: &Segment, thread: &ThreadFrame, at: impl Fn(i64) -> f64) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    // For each scope the run it is in, and whether it is in the job that resumes.
    let mut places: Vec<(Option<usize>, bool)> = Vec::with_capacity(thread.spans.len());
    for span in &thread.spans {
        let (mut run, mut resumed) = span
            .parent
            .map_or((None, false), |parent| places[parent as usize]);
        if let Some(Timer { name, group, .. }) = segment.timers.get(&span.timer) {
            resumed |= name == RESUMES;
            if let Some(script) = name.strip_prefix(SCRIPT)
                && run.is_none()
            {
                run = Some(runs.len());
                runs.push(Run {
                    script: script.to_owned(),
                    resumed,
                    begin: at(span.begin),
                    end: at(span.end),
                    last: None,
                });
            }
            if let Some(run) = run
                && group == "LuaBridge"
                && name == "$namecall"
            {
                let mut labels = span.labels.iter().filter_map(|label| segment.label(*label));
                if let (Some(member), Some(class)) = (labels.next(), labels.next()) {
                    runs[run].last = Some((member.to_owned(), class.to_owned()));
                }
            }
        }
        places.push((run, resumed));
    }
    runs
}

impl Join {
    pub fn of(bytes: &[u8], mut earlier: u64) -> Result<Self> {
        let mut join = Self::default();
        let capture = Capture::open(bytes)?;
        for index in 0..capture.segments.len() {
            let mut segment = capture.segment(index)?;
            segment.leave_out(&mut earlier);
            join.segment(&segment);
        }
        Ok(join)
    }

    fn segment(&mut self, segment: &Segment) {
        let seconds = |ticks| ticks as f64 * segment.cpu_ms / 1000.0;
        for frame in &segment.frames {
            let start = *self.start.get_or_insert(frame.begin);
            let begin = seconds((frame.begin - start) as i64);
            let length = seconds((frame.end - frame.begin) as i64);
            self.until = begin + length;
            let threads = self.walk.frame(segment, frame);
            if self.walk.kept < 1.0 {
                self.partial.push((begin, length));
            }
            let mut ran: Vec<_> = threads
                .iter()
                .filter(|thread| !thread.gpu)
                .flat_map(|thread| runs(segment, thread, |ticks| begin + seconds(ticks)))
                .collect();
            ran.sort_by(|a, b| a.begin.total_cmp(&b.begin));
            if length >= FROZEN_SECONDS {
                let mut work: HashMap<&str, f64> = HashMap::default();
                for run in &ran {
                    *work.entry(&run.script).or_default() += run.end - run.begin;
                }
                self.frozen.push(Frozen {
                    begin,
                    length,
                    worked: work
                        .into_iter()
                        .max_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(script, seconds)| (script.to_owned(), seconds)),
                });
            }
            for run in ran {
                self.add(run);
            }
        }
    }

    fn add(&mut self, run: Run) {
        *self.work.entry(run.script.clone()).or_default() += run.end - run.begin;
        let asked = self.asked.entry(run.script.clone()).or_default();
        if run.resumed {
            // One script can wait in several calls at once; the first made is
            // most often the first answered.
            if asked.is_empty() {
                self.unknown.push((run.script.clone(), run.begin));
            } else {
                let (call, since) = asked.remove(0);
                let frozen: f64 = (self.frozen.iter())
                    .map(|frame| run.begin.min(frame.begin + frame.length) - since.max(frame.begin))
                    .filter(|shared| *shared > 0.0)
                    .sum();
                let waited = run.begin - since - frozen;
                if waited >= WAITED_SECONDS {
                    self.waits.push(Wait {
                        script: run.script,
                        call,
                        waited,
                        frozen,
                        until: run.begin,
                    });
                }
            }
        }
        if let Some((member, class)) = run.last
            && waits(&member)
        {
            let call = format!("{class}.{member}");
            asked.retain(|(other, _)| *other != call);
            asked.push((call, run.end));
        }
    }

    /// The scripts that waited or worked.
    pub fn scripts(&self) -> Vec<String> {
        self.work.keys().cloned().collect()
    }

    /// Tells the join up to `ready`, in seconds after the recording began. Only
    /// the scripts that `paths` names are the game's.
    pub fn answer(mut self, measured: &Value, ready: Option<f64>, paths: &Value) -> Value {
        let path = |script: &String| paths[script].as_str().unwrap_or_default().to_owned();
        self.work.retain(|script, _| paths[script].is_string());
        let mut work: Vec<_> = self.work.iter().collect();
        work.sort_by(|a, b| b.1.total_cmp(a.1));
        let work: Vec<_> = work
            .iter()
            .take(LISTED / 2)
            .map(|(name, seconds)| format!("{}: {} ms", path(name), rounded(*seconds * 1000.0)))
            .collect();
        let joined = &measured["joined"];
        let moment = |mark: &str| {
            let after = joined[mark].as_f64()? - measured["startedAt"].as_f64()?;
            Some(after / 1000.0)
        };
        let attached = match joined["loadedBefore"] == true {
            true => "launch: the place copied, server and client made, game.Loaded reached",
            false => "launch: the place copied, server and client made",
        };
        let mut marks: Vec<_> = [
            (moment("attached"), attached),
            (
                moment("loaded"),
                "game.Loaded: every instance of the place is there",
            ),
            (moment("character"), "the character"),
            (ready, "ready: what this start waited for"),
        ]
        .into_iter()
        .filter_map(|(at, name)| Some((at?, name)))
        .collect();
        marks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let end = ready.or(marks.last().map(|mark| mark.0)).unwrap_or(0.0);
        let mut from = 0.0;
        let phases: Vec<_> = marks
            .iter()
            .map(|(at, name)| {
                let line = format!("{} s, until {}: {name}", rounded(at - from), rounded(*at));
                from = *at;
                line
            })
            .collect();
        self.frozen.retain(|frame| frame.begin < end);
        self.frozen.sort_by(|a, b| b.length.total_cmp(&a.length));
        let frozen: Vec<_> = self
            .frozen
            .iter()
            .take(LISTED / 2)
            .map(|frame| {
                let worked = (frame.worked.iter())
                    .filter(|(script, seconds)| {
                        paths[script].is_string() && *seconds >= frame.length / 10.0
                    })
                    .map(|(script, seconds)| {
                        format!(", {} s of it in {}", rounded(*seconds), path(script))
                    });
                format!(
                    "{} s from {}{}",
                    rounded(frame.length),
                    rounded(frame.begin),
                    worked.collect::<String>()
                )
            })
            .collect();
        self.waits
            .retain(|wait| wait.until <= end && paths[&wait.script].is_string());
        self.waits.sort_by(|a, b| b.waited.total_cmp(&a.waited));
        self.waits.truncate(LISTED);
        self.waits.sort_by(|a, b| a.until.total_cmp(&b.until));
        let mut waited: Vec<_> = self
            .waits
            .iter()
            .map(|wait| {
                let frozen = match wait.frozen >= FROZEN_SECONDS {
                    true => format!(" and {} s in frozen frames", rounded(wait.frozen)),
                    false => String::new(),
                };
                format!(
                    "{}: {} s in {}{frozen}, until {}",
                    path(&wait.script),
                    rounded(wait.waited),
                    wait.call,
                    rounded(wait.until)
                )
            })
            .collect();
        let unknown = (self.unknown.iter())
            .filter(|(script, until)| *until <= end && paths[script].is_string())
            .count();
        if unknown > 0 {
            waited.push(format!(
                "scripts that went on after a call that was not recorded: {unknown}"
            ));
        }
        let mut answer = json!({
            "seconds": rounded(end),
            "phases": phases,
            "waits": waited,
            "scripts": work,
            "frozen": frozen,
            "missing": MISSING,
        });
        self.partial.retain(|(begin, _)| *begin < end);
        let partial: f64 = self.partial.iter().map(|(_, length)| length).sum();
        let mut unseen = Vec::new();
        if partial >= WAITED_SECONDS {
            unseen.push(format!(
                "frames that did more than Studio's recorder keeps, {} of {} s in all",
                self.partial.len(),
                rounded(partial)
            ));
        }
        if self.until < end - UNSEEN_SECONDS {
            unseen.push(format!(
                "all after {} s, when Studio's recorder was full",
                rounded(self.until)
            ));
        }
        if !unseen.is_empty() {
            answer["unseen"] = json!(format!(
                "{}: what scripts did and waited for in that time is not in waits and scripts",
                unseen.join(", and ")
            ));
        }
        if let Some(at) = moment("assets") {
            answer["assets"] = json!(format!(
                "requested until {}, up to {} at once",
                rounded(at),
                joined["mostAssets"]
            ));
        }
        if let Some(at) = moment("instances") {
            answer["instances"] = json!(format!("new ones until {}", rounded(at)));
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::super::gprx::{Did, sample};
    use super::*;

    #[test]
    fn a_join_tells_its_phases_and_what_scripts_waited_in() {
        use Did::{Enter, Leave, Says};
        const TIMERS: [(&str, &str); 4] = [
            ("Script", "Script_Client"),
            ("LuaBridge", "$namecall"),
            ("Jobs", "WaitingHybridScriptsJob"),
            ("Script", "Script_Chat"),
        ];
        let asks = |member, class| {
            let call = vec![Enter(10, 1), Says(member), Says(class), Leave(20, 1)];
            [vec![Enter(5, 0)], call, vec![Leave(30, 0)]]
                .into_iter()
                .flatten()
                .collect()
        };
        let goes_on = |script| {
            vec![
                Enter(5, 2),
                Enter(6, script),
                Leave(16, script),
                Leave(17, 2),
            ]
        };
        // A second has 100 000 ticks: the first call waits for 0.68 s, 0.5 s of
        // it in a frozen frame; what the third resumption waited in was not
        // recorded.
        let mut frozen: Vec<Did> = asks("InvokeServer", "RemoteFunction");
        frozen.extend([Enter(100, 0), Leave(30_100, 0)]);
        let mut frames: Vec<(u64, Vec<Vec<Did>>)> = vec![
            (50_000, vec![frozen]),
            (9_000, vec![asks("Connect", "RBXScriptSignal")]),
            (9_000, vec![vec![]]),
            (1_000, vec![goes_on(0)]),
            (1_000, vec![goes_on(3)]),
            (1_000, vec![goes_on(0)]),
        ];
        frames.extend((0..6).map(|_| (9_000, vec![vec![]])));
        let mut join = Join::default();
        join.segment(&sample(&TIMERS, &["RBX Main"], &frames));
        let measured = json!({"startedAt": 5000, "joined": {"attached": 5400, "loadedBefore": true, "character": 5900, "assets": 6200, "mostAssets": 7}});
        let paths = json!({"Client": "StarterPlayer.StarterPlayerScripts.Client"});
        let told = join.answer(&measured, Some(1.5), &paths);
        assert_eq!(told["seconds"], 1.5);
        let phases = told["phases"].as_array().unwrap();
        assert!(
            phases[0]
                .as_str()
                .unwrap()
                .starts_with("0.4 s, until 0.4: launch")
        );
        assert_eq!(phases[1], "0.5 s, until 0.9: the character");
        assert!(
            phases[2]
                .as_str()
                .unwrap()
                .starts_with("0.6 s, until 1.5: ready")
        );
        assert_eq!(
            told["waits"],
            json!([
                "StarterPlayer.StarterPlayerScripts.Client: 0.18 s in RemoteFunction.InvokeServer and 0.5 s in frozen frames, until 0.68",
                "scripts that went on after a call that was not recorded: 1"
            ])
        );
        assert_eq!(
            told["frozen"],
            json!(["0.5 s from 0, 0.3 s of it in StarterPlayer.StarterPlayerScripts.Client"])
        );
        assert_eq!(told["assets"], "requested until 1.2, up to 7 at once");
        assert!(
            told["missing"]
                .as_str()
                .unwrap()
                .contains("first connection")
        );
        assert_eq!(told["unseen"], Value::Null);
        let mut short = Join::default();
        let mut segment = sample(&TIMERS, &["RBX Main"], &frames);
        segment.frames[0].whole = false;
        short.segment(&segment);
        let told = short.answer(&measured, Some(9.0), &paths);
        let unseen = told["unseen"].as_str().unwrap();
        assert!(
            unseen.starts_with("frames that did more than Studio's recorder keeps, 1 of 0.5 s")
        );
        assert!(unseen.contains("all after 1.25 s"), "{unseen}");
    }
}
