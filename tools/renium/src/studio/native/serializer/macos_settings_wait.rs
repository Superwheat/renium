//! Where a test asks whether Studio knows the settings of the account, and
//! where it goes on if so.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::super::arm64_flow::{Source, conditional_target};
use super::super::probes::{SETTINGS_STEP, TASK_WAITS};
use super::image::{Image, one};
use super::panels::{Call, users};

/// Of every instruction after which another than the next one may run.
const LEADS_ELSEWHERE: u32 = 0x1c00_0000;

pub(super) fn settings_wait(image: &Image) -> Result<Call> {
    let [steps, waits] = users(
        image,
        [SETTINGS_STEP, TASK_WAITS].map(|text| image.strings(text)),
    );
    let step = one(steps, "step of a test that waits for settings")?;
    let calls = image.callers(&waits);
    // What a step does is the first thing in a table that the step names.
    let tables = image.pointers_to(&calls.iter().map(|(does, ..)| *does).collect());
    let named = image.references(&tables.iter().map(|(table, _)| *table).collect());
    let named = named
        .into_iter()
        .filter(|(at, _)| image.containing(*at) == Some(step));
    let named = named.map(|(_, table)| table).collect::<BTreeSet<_>>();
    let does = tables.iter().filter(|(table, _)| named.contains(table));
    let does = does.map(|(_, does)| *does).collect::<BTreeSet<_>>();
    // It asks an object whether it knows them and waits if not.
    let asks = does.iter().flat_map(|does| {
        let code = Source::function(image, *does).unwrap_or_default();
        let words = code.as_chunks::<4>().0.iter();
        let words = words
            .map(|word| u32::from_le_bytes(*word))
            .collect::<Vec<_>>();
        let asks = words.iter().enumerate().filter_map(|(index, ask)| {
            (ask & 0xffff_fc1f == 0xd63f_0000).then_some(())?;
            let mut next = words.iter().skip(index + 1);
            let next = index + 1 + next.position(|word| word & LEADS_ELSEWHERE == 0x1400_0000)?;
            let (jump, at) = (words[next], does + next as u64 * 4);
            (jump & 0x7c00_0000 == 0x3400_0000).then_some(())?;
            let yes = match jump & 1 << 24 {
                0 => at + 4,
                _ => conditional_target(jump, at)?,
            };
            Some((at, yes))
        });
        asks.collect::<Vec<_>>()
    });
    let asks = asks.collect::<BTreeMap<_, _>>();
    let at = one(
        asks.keys().copied(),
        "wait of a test for the settings of the account",
    )?;
    Ok(Call {
        what: "settings".into(),
        at,
        function: asks[&at],
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::*;
    use super::super::image::sample::Sample;
    use super::*;

    /// A Studio whose steps of a test are these: the name of each, what it does
    /// before it waits, and whether it does.
    fn studio(steps: &[(&str, &[u32], bool)]) -> (Sample, Vec<u64>) {
        let mut sample = Sample::new();
        let text = sample.text(TASK_WAITS);
        let wait = sample.function(|at| [&address(1, at, text)[..], &[RET]].concat());
        let mut bodies = Vec::new();
        for (name, asks, waits) in steps {
            let body = sample.function(|at| {
                let calls = waits.then(|| call(at + asks.len() as u64 * 4, wait));
                asks.iter().copied().chain(calls).chain([RET]).collect()
            });
            let table = sample.constants(&[body, wait]);
            let name = sample.text(name);
            sample.function(|at| {
                [
                    &address(1, at, name)[..],
                    &address(8, at + 8, table),
                    &[RET],
                ]
                .concat()
            });
            bodies.push(body);
        }
        (sample, bodies)
    }

    #[test]
    fn a_test_goes_on_where_the_step_with_that_name_knows_the_settings() {
        let leaves = &[call_register(8), skip_nonzero(0, 1)][..];
        let stays = &[call_register(8), mov(8, 0), skip_zero(8, 1)][..];
        for (asks, at) in [(leaves, 4), (stays, 8)] {
            let (sample, bodies) =
                studio(&[("LoadProjectFile", asks, true), (SETTINGS_STEP, asks, true)]);
            let found = settings_wait(&sample.image()).unwrap();
            assert_eq!((found.at, found.function), (bodies[1] + at, bodies[1] + 12));
        }
        for steps in [
            &[("LoadProjectFile", stays, true)][..],
            &[(SETTINGS_STEP, &[], true)],
            &[(SETTINGS_STEP, stays, false)],
            &[(SETTINGS_STEP, &[stays, stays].concat(), true)],
        ] {
            let (sample, _) = studio(steps);
            assert!(settings_wait(&sample.image()).is_err(), "{steps:?}");
        }
    }
}
