//! Which variant is better, from frames measured in turns: A, B, B, A.
use super::study::{Pair, Round, Row, Study, drawn, known, over, quantile, rounded};
use serde_json::{Map, Value, json};

/// The factor a mean of so many differences less one is certain to within:
/// Student's t, the last one for all that are more.
type Certain = [f64; 11];
/// At 95%.
const CERTAIN: Certain = [
    12.71, 4.3, 3.18, 2.78, 2.57, 2.45, 2.36, 2.31, 2.26, 2.23, 2.1,
];
/// At 99%, where so much is compared that one of twenty would often be wrong.
pub(super) const OF_MANY: Certain = [
    63.66, 9.92, 5.84, 4.6, 4.03, 3.71, 3.5, 3.36, 3.25, 3.17, 2.85,
];

/// Turns to make of one capture of each: the noise within them is all the
/// noise that is known then.
const TURNS: usize = 8;

pub(super) struct Difference {
    a: f64,
    b: f64,
    difference: f64,
    noise: f64,
}

impl Difference {
    /// Between two values, with the noise that they show turn by turn. One turn
    /// shows none.
    fn new((a, b): (f64, f64), turns: &[(f64, f64)], certain: &Certain) -> Self {
        let count = turns.len() as f64;
        let typical = turns.iter().map(|(a, b)| b - a).sum::<f64>() / count;
        let spread = turns
            .iter()
            .map(|(a, b)| (b - a - typical).powi(2))
            .sum::<f64>()
            / (count - 1.0);
        let certain = certain[(turns.len().max(2) - 2).min(certain.len() - 1)];
        let difference = b - a;
        // One bad turn can hold all the slow frames of a variant.
        let beyond = difference.abs() - typical * difference.signum();
        Self {
            a,
            b,
            difference,
            noise: certain * (spread / count).sqrt() + beyond.max(0.0),
        }
    }

    /// Between the means of two values that are known turn by turn, when there is
    /// more than one turn.
    pub fn of(turns: &[(f64, f64)], certain: &Certain) -> Option<Self> {
        let count = turns.len() as f64;
        let sum = (turns.iter()).fold((0.0, 0.0), |sum, turn| (sum.0 + turn.0, sum.1 + turn.1));
        (turns.len() > 1).then(|| Self::new((sum.0 / count, sum.1 / count), turns, certain))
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

    /// `-2 (3.1 instead of 5.1)`, when it is more than noise.
    pub fn changed(&self) -> Option<String> {
        let [by, b, a] = [self.difference, self.b, self.a].map(rounded);
        self.sure().then(|| format!("{by:+} ({b} instead of {a})"))
    }

    /// `3.1 ms (-2 ±0.3)`, or that it is the same as far as can be measured.
    fn beside(&self, unit: &str) -> String {
        let [by, b, noise] = [self.difference, self.b, self.noise].map(rounded);
        match self.sure() {
            true => format!("{b}{unit} ({by:+} ±{noise})"),
            false => format!("{b}{unit} (same ±{noise})"),
        }
    }

    /// `152 FPS with B instead of 148: +4, noise ±9, no difference shown`.
    fn fps(&self) -> String {
        let [by, a, b, noise] = [self.difference, self.a, self.b, self.noise].map(rounded);
        let shown = if self.sure() {
            ""
        } else {
            ", no difference shown"
        };
        format!("{b} FPS with B instead of {a}: {by:+}, noise ±{noise}{shown}")
    }

    fn json(&self) -> Value {
        json!({"a": rounded(self.a), "b": rounded(self.b), "difference": rounded(self.difference), "noise": rounded(self.noise)})
    }
}

/// The frames of both variants, whole and by turns.
struct Frames {
    all: Pair,
    turns: Vec<Pair>,
    certain: Certain,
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
        (turns.len() > 1).then(|| Difference::new(all, &turns, &self.certain))
    }

    /// The frames a second, over all the time of each turn.
    fn rate(&self) -> Option<Difference> {
        let rate = |times: Vec<f64>| times.len() as f64 * 1000.0 / times.iter().sum::<f64>();
        self.difference(|row| Some(row.ms), rate)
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

/// The frames of all turns together.
fn whole(turns: &[Pair]) -> Pair {
    turns.iter().fold(Pair::default(), |mut all, (a, b)| {
        all.0.extend_from_slice(a);
        all.1.extend_from_slice(b);
        all
    })
}

/// What each variant takes beside the first, in a line each, and who takes less.
pub(super) fn lines(names: &[&str], rounds: &[Round], budget: f64) -> (String, Vec<String>) {
    let first = names[0];
    let mut told = [
        (format!("Less than {first}"), Vec::new()),
        (format!("More than {first}"), Vec::new()),
        ("Less of one, more of another".to_owned(), Vec::new()),
        ("No difference that can be measured".to_owned(), Vec::new()),
    ];
    let mut lines = Vec::new();
    for (variant, name) in names.iter().enumerate() {
        let turns = rounds
            .iter()
            .map(|round| (round[0].clone(), round[variant].clone()));
        let turns = Vec::from_iter(turns);
        let frames = Frames {
            all: whole(&turns),
            turns,
            certain: OF_MANY,
        };
        let of = |value: Time, share| frames.difference(value, |times| quantile(times, share));
        let over = frames.difference(Row::work, |work| over(&work, budget));
        let values = [
            ("CPU ".to_owned(), " ms", of(|row| Some(row.cpu()), 0.5)),
            ("GPU ".to_owned(), " ms", of(|row| row.gpu, 0.5)),
            ("p95 ".to_owned(), " ms", of(Row::work, 0.95)),
            (format!("over {budget} ms "), "%", over),
        ];
        let rate = frames.rate().map(|by| (String::new(), " FPS", by));
        let known = values
            .into_iter()
            .filter_map(|(what, unit, by)| Some((what, unit, by?)));
        let known = Vec::from_iter(known.filter(|(.., by)| by.a > 0.0 || by.b > 0.0));
        let parts = rate
            .iter()
            .chain(&known)
            .map(|(what, unit, by)| match variant {
                0 => format!("{what}{}{unit}", rounded(by.a)),
                _ => format!("{what}{}", by.beside(unit)),
            });
        let parts = Vec::from_iter(parts).join(", ");
        lines.push(format!("{name}: {parts}{}", drawn(frames.all.1.iter())));
        let any = |way: fn(&Difference) -> bool| known.iter().any(|(.., by)| way(by));
        let way = match (any(Difference::less), any(Difference::more)) {
            (true, false) => 0,
            (false, true) => 1,
            (true, true) => 2,
            (false, false) => 3,
        };
        if variant > 0 {
            told[way].1.push(*name);
        }
    }
    let told = told.iter().filter(|(_, names)| !names.is_empty());
    let told = told.map(|(what, names)| format!("{what}: {}", names.join(", ")));
    (Vec::from_iter(told).join(". "), lines)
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
    let frames = Frames {
        all,
        turns,
        certain: CERTAIN,
    };
    let mut result = Map::new();
    let mut told = vec![frames.verdict(budget, &mut result)];
    let is_capped = told[0].starts_with("No verdict on the frame rate");
    if let Some(rate) = frames.rate().filter(|_| !is_capped) {
        told.push(rate.fps());
        result.insert("fps".into(), rate.json());
    }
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
    let shown = [("A", &frames.all.0), ("B", &frames.all.1)]
        .map(|(name, rows)| format!("{name}{}", drawn(rows.iter())));
    if shown.iter().any(|shown| shown.len() > 1) {
        result.insert("drawn".into(), json!(shown.join("; ")));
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
            let difference = Difference::new((sum.0 / count, sum.1 / count), &turns, &CERTAIN);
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
    fn a_difference_that_only_one_turn_makes_is_noise() {
        let turns = [(67.1, 71.7), (12.7, 11.1), (11.4, 8.8), (12.7, 9.8)];
        let together = Difference::new((44.0, 22.0), &turns, &OF_MANY);
        assert!(!together.sure(), "{}", together.beside(" ms"));
        let turns = [(67.1, 46.0), (44.7, 22.1), (43.4, 21.8), (44.7, 22.8)];
        assert!(Difference::new((45.0, 23.0), &turns, &OF_MANY).less());
    }

    #[test]
    fn a_frame_rate_says_whether_its_difference_is_noise() {
        let pair = |a: f64, b: f64| [a, b].map(|ms| vec![Row::of(ms, None); 20]).into();
        for (turns, told) in [
            (
                vec![pair(20.0, 25.0), pair(25.0, 20.0), pair(20.0, 20.0)],
                "46.15 FPS with B instead of 46.15: +0, noise ±24.83, no difference shown",
            ),
            (
                vec![pair(25.0, 20.0), pair(25.0, 20.0), pair(25.0, 20.0)],
                "50 FPS with B instead of 40: +10, noise ±0",
            ),
        ] {
            let result = answer(turns.clone(), 16.7);
            let said = result["answer"].as_str().unwrap();
            assert!(said.contains(told), "{said}");
            let rounds = Vec::from_iter(turns.into_iter().map(|(a, b)| vec![a, b]));
            let (_, lines) = lines(&["old", "new"], &rounds, 16.7);
            assert!(
                lines[1].starts_with(if told.starts_with("50") {
                    "new: 50 FPS (+10 ±0)"
                } else {
                    "new: 46.15 FPS (same"
                }),
                "{lines:?}"
            );
        }
    }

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
