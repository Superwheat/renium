//! Batches that stopped, kept so that a later call can go on with them.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Map, Value};

use super::replay::Ran;
use crate::system::LockRecover;

const MAX_STOPPED: usize = 8;

#[derive(Clone)]
pub(super) struct Queued {
    pub(super) number: usize,
    pub(super) args: Vec<String>,
    pub(super) stdin: Option<String>,
    pub(super) cwd: PathBuf,
}

struct Stopped {
    token: String,
    options: Map<String, Value>,
    steps: Vec<Queued>,
    gaps: Vec<(usize, usize)>,
    ran: Vec<Ran>,
}

#[derive(Default)]
pub(super) struct StoppedBatches(Mutex<VecDeque<Stopped>>);

pub(super) fn named(numbers: impl Iterator<Item = usize>) -> String {
    let numbers = numbers.map(|n| n.to_string()).collect::<Vec<_>>();
    let label = if numbers.len() == 1 { "step" } else { "steps" };
    format!("{label} {}", numbers.join(", "))
}

impl StoppedBatches {
    pub(super) fn keep(
        &self,
        options: Map<String, Value>,
        steps: Vec<Queued>,
        gaps: Vec<(usize, usize)>,
        ran: Vec<Ran>,
        tokens: &mut Vec<String>,
    ) -> String {
        let token = crate::app::output::automation_token("batch");
        let kept_steps = named(steps.iter().map(|step| step.number));
        let note = if steps.is_empty() {
            format!(
                ". To keep the batch, send only the corrected {} as run, with \"resume\":\"{token}\" beside it",
                named(gaps.iter().map(|gap| gap.1)),
            )
        } else if gaps.is_empty() {
            format!(
                ". Once that is put right, \"resume\":\"{token}\" alone runs {kept_steps} as first written"
            )
        } else {
            format!(
                ". Send only the corrected {} as run, with \"resume\":\"{token}\" beside it: that also runs {kept_steps} as first written",
                named(gaps.iter().map(|gap| gap.1)),
            )
        };
        if !gaps.is_empty() {
            // Whoever goes on with an earlier call has not read of these.
            tokens.clear();
        }
        tokens.push(token.clone());
        let mut kept = self.0.lock_recover();
        if kept.len() == MAX_STOPPED {
            kept.pop_front();
        }
        kept.push_back(Stopped {
            token,
            options,
            steps,
            gaps,
            ran,
        });
        note
    }

    pub(super) fn options(&self, token: &str) -> Map<String, Value> {
        let kept = self.0.lock_recover();
        let batch = kept.iter().find(|batch| batch.token == token);
        batch.map(|batch| batch.options.clone()).unwrap_or_default()
    }

    /// The steps left to run, and those that ran before the batch stopped.
    pub(super) fn resume(
        &self,
        token: &str,
        mut given: Vec<Queued>,
    ) -> Result<(Vec<Queued>, Vec<Ran>), String> {
        let mut kept = self.0.lock_recover();
        let index = kept
            .iter()
            .position(|batch| batch.token == token)
            .ok_or("This batch can no longer be resumed. Send its remaining steps.")?;
        let Stopped { steps, gaps, .. } = &mut kept[index];
        // A skipped step that is sent again runs once.
        given.retain(|sent| {
            let same = |step: &Queued| step.args == sent.args && step.stdin == sent.stdin;
            !steps.iter().any(same)
        });
        if !given.is_empty() && given.len() != gaps.len() {
            let last = gaps.last().copied().unwrap_or_default();
            if gaps.first().is_some_and(|first| first.0 != last.0) {
                return Err(format!(
                    "Send one corrected step for each of {}, in that order",
                    named(gaps.iter().map(|gap| gap.1))
                ));
            }
            *gaps = vec![last; given.len()];
        }
        let Stopped {
            mut steps,
            gaps,
            ran,
            ..
        } = kept.remove(index).unwrap();
        for ((at, number), step) in gaps.into_iter().zip(given).rev() {
            steps.insert(at, Queued { number, ..step });
        }
        Ok((steps, ran))
    }
}

#[test]
fn corrected_steps_take_the_place_of_the_failed_ones() {
    let step = |number: usize, name: &str| Queued {
        number,
        args: vec![name.to_string()],
        stdin: None,
        cwd: PathBuf::new(),
    };
    let resumed = |gaps: &[(usize, usize)], given: &[&str]| {
        let batches = StoppedBatches::default();
        let kept = vec![step(1, "a"), step(3, "b")];
        let note = batches.keep(Map::new(), kept, gaps.to_vec(), Vec::new(), &mut Vec::new());
        let token = note.split('"').nth(3).unwrap();
        let given = given.iter().map(|name| step(1, name)).collect();
        let (steps, _) = batches.resume(token, given)?;
        assert!(batches.resume(token, Vec::new()).is_err());
        let shown = steps.iter().map(|s| format!("{}{}", s.args[0], s.number));
        Ok::<_, String>(shown.collect::<Vec<_>>().join(" "))
    };
    assert_eq!(resumed(&[(1, 2)], &["x"]).unwrap(), "a1 x2 b3");
    assert_eq!(resumed(&[(1, 2)], &["x", "y"]).unwrap(), "a1 x2 y2 b3");
    assert_eq!(resumed(&[(1, 2)], &[]).unwrap(), "a1 b3");
    assert_eq!(resumed(&[(1, 2)], &["x", "b"]).unwrap(), "a1 x2 b3");
    assert_eq!(
        resumed(&[(1, 2), (2, 4)], &["x", "y"]).unwrap(),
        "a1 x2 b3 y4"
    );
    assert_eq!(resumed(&[(0, 4), (0, 6)], &["x"]).unwrap(), "x6 a1 b3");
    assert_eq!(resumed(&[], &[]).unwrap(), "a1 b3");
    assert_eq!(resumed(&[], &["x"]).unwrap(), "x0 a1 b3");
    let error = resumed(&[(1, 2), (2, 4)], &["x"]).unwrap_err();
    assert!(error.contains("steps 2, 4"), "{error}");
}
