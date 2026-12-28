//! Where a test waits until Studio knows the settings of the account.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::super::probes::{SETTINGS_STEP, TASK_WAITS};
use super::image::{Image, one};
use super::panels::{Call, users};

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
    let calls = calls.into_iter().filter(|(by, ..)| does.contains(by));
    let calls = calls.map(|(_, at, wait)| (at, wait));
    let calls = calls.collect::<BTreeMap<_, _>>();
    let at = one(
        calls.keys().copied(),
        "wait of a test for the settings of the account",
    )?;
    Ok(Call {
        what: "settings",
        at,
        function: calls[&at],
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::*;
    use super::super::image::sample::Sample;
    use super::*;

    /// A Studio whose steps of a test are these: the name of each, and how many
    /// times what it does waits.
    fn studio(steps: &[(&str, usize)]) -> (Sample, Vec<u64>, u64) {
        let mut sample = Sample::new();
        let text = sample.text(TASK_WAITS);
        let wait = sample.function(|at| [&address(1, at, text)[..], &[RET]].concat());
        let mut bodies = Vec::new();
        for (name, waits) in steps {
            let body = sample.function(|at| {
                let calls = (0..*waits as u64).map(|index| call(at + index * 4, wait));
                calls.chain([RET]).collect()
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
        (sample, bodies, wait)
    }

    #[test]
    fn the_wait_is_the_one_of_the_step_with_that_name() {
        let (sample, bodies, wait) = studio(&[("LoadProjectFile", 1), (SETTINGS_STEP, 1)]);
        let found = settings_wait(&sample.image()).unwrap();
        assert_eq!((found.at, found.function), (bodies[1], wait));
        for steps in [
            &[("LoadProjectFile", 1)][..],
            &[(SETTINGS_STEP, 0)],
            &[(SETTINGS_STEP, 2)],
        ] {
            let (sample, ..) = studio(steps);
            assert!(settings_wait(&sample.image()).is_err(), "{steps:?}");
        }
    }
}
