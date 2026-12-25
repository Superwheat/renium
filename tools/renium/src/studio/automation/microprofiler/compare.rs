//! Whether B is better than A, from frames measured in turns: A, B, A, B.
use super::study::{Pair, Row, Study, known, over, quantile, rounded};
use serde_json::{Map, Value, json};

/// The factor a mean of so many differences less one is certain to within at
/// 95%: Student's t.
const CERTAIN: [f64; 10] = [12.71, 4.3, 3.18, 2.78, 2.57, 2.45, 2.36, 2.31, 2.26, 2.23];

/// Turns to make of one capture of each: the noise within them is all the
/// noise that is known then.
const TURNS: usize = 8;

struct Difference {
    a: f64,
    b: f64,
    difference: f64,
    noise: f64,
}

impl Difference {
    /// Between two values, with the noise that they show turn by turn. One turn
    /// shows none.
    fn new((a, b): (f64, f64), turns: &[(f64, f64)]) -> Self {
        let count = turns.len() as f64;
        let typical = turns.iter().map(|(a, b)| b - a).sum::<f64>() / count;
        let spread = turns
            .iter()
            .map(|(a, b)| (b - a - typical).powi(2))
            .sum::<f64>()
            / (count - 1.0);
        let certain = CERTAIN.get(turns.len().max(2) - 2).copied().unwrap_or(2.1);
        Self {
            a,
            b,
            difference: b - a,
            noise: certain * (spread / count).sqrt(),
        }
    }

    fn less(&self) -> bool {
        -self.difference > self.noise
    }

    fn more(&self) -> bool {
        self.difference > self.noise
    }

    fn sure(&self) -> bool {
        self.less() || self.more()
    }

    /// `2 ms less per frame, 3.1 instead of 5.1`, when it is more than noise.
    fn told(&self, unit: &str, of: &str) -> Option<String> {
        let way = if self.less() { "less" } else { "more" };
        let [by, b, a] = [self.difference.abs(), self.b, self.a].map(rounded);
        (self.sure()).then(|| format!("{by} {unit} {way}{of}, {b} instead of {a}"))
    }

    fn json(&self) -> Value {
        json!({"a": rounded(self.a), "b": rounded(self.b), "difference": rounded(self.difference), "noise": rounded(self.noise)})
    }
}

/// The frames of both variants, whole and by turns.
struct Frames {
    all: Pair,
    turns: Vec<Pair>,
}

impl Frames {
    /// What `say` makes of a value of the frames, unless it is unknown.
    fn difference(
        &self,
        value: impl Fn(&Row) -> Option<f64>,
        say: impl Fn(Vec<f64>) -> f64,
    ) -> Option<Difference> {
        let both = |(a, b): &Pair| Some((say(known(a, &value)?), say(known(b, &value)?)));
        let turns: Vec<_> = self.turns.iter().filter_map(both).collect();
        let all = both(&self.all)?;
        (turns.len() > 1).then(|| Difference::new(all, &turns))
    }

    /// Who has the shorter slow frames and fewer over the budget.
    fn verdict(&self, budget: f64, result: &mut Map<String, Value>) -> String {
        let needed = self.difference(Row::work, |work| quantile(work, 0.95));
        let share = self.difference(Row::work, |work| over(&work, budget));
        let (Some(needed), Some(share)) = (needed, share) else {
            return "No verdict: the frames waited and the time of the GPU is missing, so what they needed is unknown".into();
        };
        result.insert("neededMsP95".into(), needed.json());
        result.insert("percentOverBudget".into(), share.json());
        let length = |rows: &[Row]| quantile(rows.iter().map(|row| row.ms).collect(), 0.5);
        let (a, b) = (length(&self.all.0), length(&self.all.1));
        if needed.a < a * 0.9 && needed.b < b * 0.9 && !share.sure() {
            return format!(
                "No verdict on the frame rate: a frame cap or the display set it, {} ms with A and {} with B. What the frames needed can be compared",
                rounded(a),
                rounded(b)
            );
        }
        let who = match (needed.less() || share.less(), needed.more() || share.more()) {
            (true, false) => "B wins",
            (false, true) => "A wins",
            _ => "Neither wins",
        };
        format!(
            "{who}: frames need {} ms in p95 with B instead of {}, and {}% of them more than {budget} ms instead of {}%",
            rounded(needed.b),
            rounded(needed.a),
            rounded(share.b),
            rounded(share.a)
        )
    }
}

type Time = fn(&Row) -> Option<f64>;
const TIMES: [(&str, Time); 2] = [("GPU", |row| row.gpu), ("CPU", |row| Some(row.cpu()))];

/// The frames of all turns together.
fn whole(turns: &[Pair]) -> Pair {
    turns.iter().fold(Pair::default(), |mut all, (a, b)| {
        all.0.extend_from_slice(a);
        all.1.extend_from_slice(b);
        all
    })
}

/// What the frames take less without a thing, by turns of all and without it:
/// the milliseconds it surely takes, and the words for it.
pub(super) fn cost(turns: Vec<Pair>) -> (f64, String) {
    let rounded = |ms: f64| (ms * 100.0).round() / 100.0;
    let all = whole(&turns);
    let frames = Frames { all, turns };
    let [gpu, cpu] =
        TIMES.map(
            |(name, value)| match frames.difference(value, |times| quantile(times, 0.5)) {
                Some(by) => {
                    let less = -by.difference;
                    let told = format!("{name} {} ±{} ms", rounded(less), rounded(by.noise));
                    (less - by.noise, told)
                }
                None => (f64::MIN, format!("{name} not timed")),
            },
        );
    (gpu.0.max(cpu.0), format!("{}, {}", gpu.1, cpu.1))
}

/// The middle of what these frames took the GPU and the CPU.
pub(super) fn middle(rows: &[Row]) -> String {
    let [gpu, cpu] = TIMES.map(|(name, value)| match known(rows, value) {
        Some(times) => format!("{name} {} ms", rounded(quantile(times, 0.5))),
        None => format!("{name} not timed"),
    });
    format!("{gpu}, {cpu}")
}

/// Answers for A and B by turns; frames of a turn are in order.
pub(super) fn answer(mut turns: Vec<Pair>, budget: f64) -> Value {
    let all = whole(&turns);
    let one = turns.len() == 1;
    if one {
        let (a, b) = turns.remove(0);
        let parts = |rows: Vec<Row>| {
            let size = rows.len().div_ceil(TURNS).max(1);
            rows.chunks(size).map(<[Row]>::to_vec).collect::<Vec<_>>()
        };
        turns = parts(a).into_iter().zip(parts(b)).collect();
    }
    let count = turns.len();
    let frames = Frames { all, turns };
    let mut result = Map::new();
    let mut told = vec![frames.verdict(budget, &mut result)];
    for (key, name, value) in [
        ("cpuMs", "CPU", (|row| Some(row.cpu())) as fn(&Row) -> _),
        ("gpuMs", "GPU", |row| row.gpu),
        ("frameMs", "Frame", |row| Some(row.ms)),
    ] {
        let typical = frames.difference(value, |times| quantile(times, 0.5));
        let slow = frames.difference(value, |times| quantile(times, 0.95));
        let (Some(typical), Some(slow)) = (typical, slow) else {
            told.push(format!("{name}: its time is missing in these captures"));
            continue;
        };
        if frames
            .all
            .0
            .iter()
            .chain(&frames.all.1)
            .all(|row| value(row) == Some(0.0))
        {
            continue;
        }
        let parts = [typical.told("ms", " per frame"), slow.told("ms", " in p95")];
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        if key != "frameMs" {
            told.push(match parts.is_empty() {
                true => format!(
                    "{name}: no difference that can be measured, less than {} ms",
                    rounded(typical.noise.max(0.001))
                ),
                false => format!("{name}: B takes {}", parts.join(", and ")),
            });
        }
        let mut shown = typical.json();
        shown["p95"] = slow.json();
        result.insert(key.into(), shown);
    }
    result.insert("answer".into(), json!(told.join(". ")));
    result.insert("turns".into(), json!(count));
    if one {
        result.insert(
            "note".into(),
            json!("One capture of each: a difference between two runs of the same build does not show. Give A B A B, four captures or more, measured in turns"),
        );
    }
    result.into()
}

/// Adds the memory of captures taken in turns: where it settled and its peak.
pub(super) fn add_memory(result: &mut Value, pairs: &[[Study; 2]]) {
    let mut told = Vec::from_iter(result["answer"].as_str().map(str::to_owned));
    for (key, path) in [("cpu", "memory/total"), ("gpu", "memorygpu/total")] {
        let turns: Option<Vec<_>> = pairs
            .iter()
            .map(|[a, b]| Some((a.memory(path)?, b.memory(path)?)))
            .collect();
        let Some(turns) = turns else { continue };
        for (at, name) in ["settled", "peak"].into_iter().enumerate() {
            let turns: Vec<_> = turns.iter().map(|(a, b)| (a[at], b[at])).collect();
            let sum = turns
                .iter()
                .fold((0.0, 0.0), |sum, turn| (sum.0 + turn.0, sum.1 + turn.1));
            let count = turns.len() as f64;
            let difference = Difference::new((sum.0 / count, sum.1 / count), &turns);
            if at == 0 && difference.difference.abs() >= 1.0 {
                let more = difference.told("MB", "");
                told.extend(
                    more.map(|more| format!("{} memory: B settles at {more}", key.to_uppercase())),
                );
            }
            result["memoryMb"][key][name] = difference.json();
        }
    }
    result["answer"] = json!(told.join(". "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verdict_needs_slow_frames_that_differ_more_than_the_turns() {
        let steady = |cpu: f64, gpu| vec![Row::of(cpu, gpu); 20];
        // The median of these is short, and every tenth takes 40 ms.
        let spiky = |cpu: f64| {
            let length = |frame| if frame % 10 == 0 { 40.0 } else { cpu };
            (0..20)
                .map(|frame| Row::of(length(frame), Some(4.0)))
                .collect::<Vec<_>>()
        };
        let pair = |a: f64, b: f64| (steady(a, Some(4.0)), steady(b, Some(4.0)));
        for (turns, told) in [
            (
                [pair(5.0, 3.1), pair(5.2, 3.0), pair(5.1, 3.2)],
                &[
                    "No verdict on the frame rate: a frame cap or the display set it, 16 ms",
                    "CPU: B takes 2 ms less per frame, 3.1 instead of 5.1",
                    "GPU: no difference",
                ][..],
            ),
            (
                [pair(5.0, 4.0), pair(4.0, 5.1), pair(5.1, 4.9)],
                &[
                    "No verdict",
                    "CPU: no difference that can be measured, less than",
                ],
            ),
            (
                [40.0, 41.0, 40.5].map(|a| pair(a, 9.0)),
                &[
                    "B wins: frames need 9 ms in p95 with B instead of 41, and 0% of them more than 16.7 ms instead of 100%",
                ],
            ),
            (
                [5.0, 5.2, 5.1].map(|a| (steady(a, Some(4.0)), spiky(3.0))),
                &[
                    "A wins: frames need 40 ms in p95 with B instead of 5.2, and 10% of them more than 16.7 ms instead of 0%",
                    "CPU: B takes 2.1 ms less per frame, 3 instead of 5.1, and 34.8 ms more in p95",
                ],
            ),
            (
                [5.0, 5.2, 5.1].map(|a| (steady(a, None), steady(3.0, None))),
                &[
                    "No verdict: the frames waited and the time of the GPU is missing",
                    "GPU: its time is missing",
                ],
            ),
        ] {
            let answer = answer(turns.to_vec(), 16.7);
            let answer = answer["answer"].as_str().unwrap();
            assert!(answer.starts_with(told[0]), "{answer}");
            assert!(told.iter().all(|told| answer.contains(told)), "{answer}");
        }
        let single = answer(vec![pair(50.0, 30.0)], 16.7);
        assert!(single["answer"].as_str().unwrap().starts_with("B wins"));
        assert!(single["note"].is_string());
    }
}
