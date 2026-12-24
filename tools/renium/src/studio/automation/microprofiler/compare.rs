//! Whether B is faster than A, from frames measured in turns: A, B, A, B.
use super::study::Row;
use serde_json::{Map, Value, json};

/// The factor a mean of so many differences less one is certain to within at
/// 95%: Student's t.
const CERTAIN: [f64; 10] = [12.71, 4.3, 3.18, 2.78, 2.57, 2.45, 2.36, 2.31, 2.26, 2.23];

/// Turns to make of one capture of each: the noise within them is all the
/// noise that is known then.
const TURNS: usize = 8;

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

struct Difference {
    a: f64,
    b: f64,
    difference: f64,
    noise: f64,
}

fn difference(turns: &[(Vec<Row>, Vec<Row>)], value: impl Fn(&Row) -> f64) -> Difference {
    let typical = |rows: &[Row]| median(rows.iter().map(&value).collect());
    let pairs: Vec<_> = turns
        .iter()
        .map(|(a, b)| (typical(a), typical(b)))
        .collect();
    let count = pairs.len() as f64;
    let (a, b) = pairs
        .iter()
        .fold((0.0, 0.0), |sum, pair| (sum.0 + pair.0, sum.1 + pair.1));
    let difference = (b - a) / count;
    let spread = pairs
        .iter()
        .map(|(a, b)| (b - a - difference).powi(2))
        .sum::<f64>()
        / (count - 1.0).max(1.0);
    let certain = CERTAIN.get(pairs.len().max(2) - 2).copied().unwrap_or(2.1);
    Difference {
        a: a / count,
        b: b / count,
        difference,
        noise: certain * (spread / count).sqrt(),
    }
}

/// What the frames take less without a thing, by turns of all and without it:
/// the milliseconds it surely takes, and the words for it.
pub(super) fn cost(turns: &[(Vec<Row>, Vec<Row>)]) -> (f64, String) {
    let rounded = |ms: f64| (ms * 100.0).round() / 100.0;
    let [gpu, cpu] = [|row: &Row| row.gpu, Row::cpu].map(|value| {
        let by = difference(turns, value);
        let less = by.a - by.b;
        let text = format!("{} ±{} ms", rounded(less), rounded(by.noise));
        (less - by.noise, text)
    });
    (gpu.0.max(cpu.0), format!("GPU {}, CPU {}", gpu.1, cpu.1))
}

/// The middle of what these frames took the GPU and the CPU.
pub(super) fn middle<'a>(rows: impl Iterator<Item = &'a Row> + Clone) -> [f64; 2] {
    [|row: &Row| row.gpu, Row::cpu]
        .map(|value| super::study::rounded(median(rows.clone().map(value).collect())))
}

/// Answers for A and B by turns; frames of a turn are in order.
pub(super) fn answer(mut turns: Vec<(Vec<Row>, Vec<Row>)>) -> Value {
    let one = turns.len() == 1;
    if one {
        let (a, b) = turns.remove(0);
        let parts = |rows: Vec<Row>| {
            let size = rows.len().div_ceil(TURNS).max(1);
            rows.chunks(size).map(<[Row]>::to_vec).collect::<Vec<_>>()
        };
        turns = parts(a).into_iter().zip(parts(b)).collect();
    }
    let mut result = Map::new();
    let mut told = Vec::new();
    for (key, name, value) in [
        ("cpuMs", "CPU", Row::cpu as fn(&Row) -> f64),
        ("gpuMs", "GPU", |row| row.gpu),
        ("frameMs", "Frame", |row| row.ms),
    ] {
        let Difference {
            a,
            b,
            difference,
            noise,
        } = difference(&turns, value);
        let rounded = super::study::rounded;
        if key != "frameMs" && a.max(b) > 0.0 {
            told.push(if difference.abs() > noise {
                format!(
                    "{name}: B takes {} ms {} per frame, {} instead of {}",
                    rounded(difference.abs()),
                    if difference < 0.0 { "less" } else { "more" },
                    rounded(b),
                    rounded(a)
                )
            } else {
                format!(
                    "{name}: no difference that can be measured, less than {} ms",
                    rounded(noise.max(0.001))
                )
            });
        }
        result.insert(
            key.into(),
            json!({"a": rounded(a), "b": rounded(b), "difference": rounded(difference), "noise": rounded(noise)}),
        );
    }
    result.insert("answer".into(), json!(told.join(". ")));
    result.insert("turns".into(), json!(turns.len()));
    if one {
        result.insert(
            "note".into(),
            json!("One capture of each: a difference between two runs of the same build does not show. Give A B A B, four captures or more, measured in turns"),
        );
    }
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_is_told_only_when_the_turns_agree_on_it() {
        let turn = |cpu: f64| vec![Row::of(cpu, 4.0); 20];
        for (turns, answer) in [
            (
                [(5.0, 3.1), (5.2, 3.0), (5.1, 3.2)],
                "CPU: B takes 2 ms less per frame, 3.1 instead of 5.1",
            ),
            (
                [(5.0, 4.0), (4.0, 5.1), (5.1, 4.9)],
                "CPU: no difference that can be measured, less than",
            ),
        ] {
            let turns = turns.map(|(a, b)| (turn(a), turn(b))).to_vec();
            let told = answer_text(&super::answer(turns));
            assert!(told.starts_with(answer), "{told}");
            assert!(told.contains("GPU: no difference"), "{told}");
        }
        let single = super::answer(vec![(turn(5.0), turn(3.0))]);
        assert!(answer_text(&single).starts_with("CPU: B takes 2 ms less"));
        assert!(single["note"].is_string());
    }

    fn answer_text(answer: &Value) -> String {
        answer["answer"].as_str().unwrap().to_owned()
    }
}
