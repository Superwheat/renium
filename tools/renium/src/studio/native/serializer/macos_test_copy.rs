//! Where Studio writes the place into its memory for an ordinary Play, which
//! then opens that copy.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::super::arm64_flow::{Flow, Root};
use super::super::probes::{CHUNKS, LOADS_COPY};
use super::image::{Image, one};
use super::panels::{Call, users};

pub(super) fn test_copy(image: &Image) -> Result<Call> {
    let [first, second, third, last] = CHUNKS.map(|chunk| image.strings(chunk));
    let [loads, writers @ ..] = users(
        image,
        [image.strings(LOADS_COPY), first, second, third, last],
    );
    let loads = one(loads, "function that gives an ordinary Play its place")?;
    let writers = writers.into_iter().reduce(|all, some| &all & &some);
    let writers = image.callers(&writers.unwrap_or_default()).into_iter();
    let writers = writers.map(|(writer, ..)| writer).collect();
    let calls = image.callers(&writers);
    // What it has the Edit window do is in a table it names.
    let tables = image.pointers_to(&calls.iter().map(|(does, ..)| *does).collect());
    let named = image.references(&tables.iter().map(|(table, _)| *table).collect());
    let named = (named.into_iter())
        .filter(|(at, _)| image.containing(*at) == Some(loads))
        .map(|(_, table)| table)
        .collect::<BTreeSet<_>>();
    let does = tables.iter().filter(|(table, _)| named.contains(table));
    let does = does.map(|(_, does)| *does).collect::<BTreeSet<_>>();
    let writes = calls
        .iter()
        .filter(|(by, at, _)| does.contains(by) && into_what_it_keeps(image, *by, *at));
    let writes = writes
        .map(|(_, at, writer)| (*at, *writer))
        .collect::<BTreeMap<_, _>>();
    let at = one(
        writes.keys().copied(),
        "copy of the place for an ordinary Play",
    )?;
    Ok(Call {
        what: "copy".into(),
        at,
        function: writes[&at],
    })
}

/// Whether a call hands on first what the first argument of the function
/// around it leads to.
fn into_what_it_keeps(image: &Image, function: u64, site: u64) -> bool {
    let mut keeps = false;
    Flow::new(image).run(function, &[], &mut |flow, call, _| {
        if call.site == site {
            let into = call.arguments[0].and_then(|value| flow.source_of(value));
            keeps |= into.is_some_and(|(at, _)| at.root == Root::Argument(0));
        }
        false
    });
    keeps
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::*;
    use super::super::image::sample::Sample;
    use super::*;

    /// A Studio that writes places with a function that knows so many of the
    /// parts of one, into what a call keeps or elsewhere, this many times.
    fn studio(chunks: usize, kept: bool, times: usize) -> (Sample, [u64; 2]) {
        let mut sample = Sample::new();
        let parts = CHUNKS.map(|chunk| sample.text(chunk));
        let [name, longer] =
            [LOADS_COPY, &format!("{LOADS_COPY}FromPlaceData")].map(|text| sample.text(text));
        let other = sample.function(|_| vec![RET]);
        let writer = sample.function(|at| {
            let parts = (at..).step_by(8).zip(&parts[..chunks]);
            let code = parts.flat_map(|(at, part)| address(1, at, *part));
            code.chain([RET]).collect()
        });
        let into_text = sample.function(|at| vec![call(at, writer), RET]);
        let mut writes = |times: usize| {
            sample.function(|at| {
                let mut code = vec![sub(SP, SP, 0x20), mov(19, 0)];
                for _ in 0..times {
                    code.push(if kept { load(0, 19, 8) } else { add(0, SP, 8) });
                    code.push(call(at + code.len() as u64 * 4, into_text));
                }
                code.extend([add(SP, SP, 0x20), RET]);
                code
            })
        };
        let [does, saves] = [writes(times), writes(1)];
        for (text, does) in [(name, does), (longer, saves)] {
            let table = sample.constants(&[does, other]);
            sample.function(|at| {
                [
                    &address(8, at, table)[..],
                    &address(1, at + 8, text),
                    &[RET],
                ]
                .concat()
            });
        }
        (sample, [into_text, does])
    }

    #[test]
    fn the_copy_for_an_ordinary_play_is_written_into_what_its_call_keeps() {
        let (sample, [writer, does]) = studio(4, true, 1);
        let image = sample.image();
        let found = test_copy(&image).unwrap();
        assert_eq!(found.function, writer);
        assert_eq!(image.containing(found.at), Some(does));
        for (chunks, kept, times) in [(3, true, 1), (4, false, 1), (4, true, 0), (4, true, 2)] {
            let (sample, _) = studio(chunks, kept, times);
            assert!(
                test_copy(&sample.image()).is_err(),
                "{chunks} {kept} {times}"
            );
        }
    }
}
