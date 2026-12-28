//! Where Studio loads its own panels into a data model: the task that does so,
//! the choice between the panels, and the end of what keeps them.
use super::engine::only;
use super::flags;
use super::flow::{Call as Traced, Kind, Value, not_followed, trace};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::borrow::Cow;
use std::collections::BTreeSet;

const LOADER: &str = ".?AVDataModelPluginLoader@@";
const OWN_LOADERS: [&str; 2] = [
    ".?AVAssetDataModelPluginLoader@Studio@RBX@@",
    ".?AVStandaloneDataModelPluginLoader@Studio@RBX@@",
];
const TASK: &str = "AssetDataModelPluginLoader/LoadInitialPlugins";
const LOADING: &str = "[FLog::PluginLoadingEnhanced] Loading initial plugins for datamodel {}";
const ALLOWED: &str = "StudioPlayModeAllowedBuiltins";
/// How many values the task keeps, the loader first.
const KEPT: i64 = 4;

/// A call and the function it calls.
#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(crate) struct Call {
    pub(crate) what: Cow<'static, str>,
    pub(crate) at: usize,
    pub(crate) function: usize,
}

pub(crate) fn calls(image: &PeImage<'_>) -> Result<Vec<Call>> {
    let load = only(
        "function that loads a data model's panels",
        image.users_of_all(&[LOADING]),
    )?;
    let loads = sites(image, load);
    anyhow::ensure!(
        loads.len() >= OWN_LOADERS.len(),
        "Studio loads the panels of only {} kinds of data models",
        loads.len()
    );
    let (batch, allows) = batch(image, load)?;
    let end = end(image)?;
    let [make, track] = task(image)?;
    let mut calls = vec![make, track];
    let mut add = |what, function, sites: Vec<usize>| {
        calls.extend(sites.into_iter().map(|at| Call {
            what: Cow::Borrowed(what),
            at,
            function,
        }));
    };
    add("load", load, loads);
    add("batch", batch, sites(image, batch));
    add("allows", allows, within(image, allows, &[batch]));
    let ended = OWN_LOADERS
        .iter()
        .map(|kind| first_method(image, kind))
        .collect::<Result<Vec<_>>>()?;
    for loader in &ended {
        only("end of a kind of loader", within(image, end, &[*loader]))?;
    }
    add("end", end, within(image, end, &ended));
    Ok(calls)
}

/// Where code calls a function.
pub(super) fn sites(image: &PeImage<'_>, function: usize) -> Vec<usize> {
    const CALL: u8 = 0xe8;
    let calls = |site: &usize| {
        image
            .rva_to_offset(*site)
            .is_ok_and(|at| image.bytes[at] == CALL)
    };
    let sites = image
        .references(&[function])
        .into_iter()
        .map(|(_, site)| site);
    sites.filter(calls).collect()
}

pub(super) fn within(image: &PeImage<'_>, function: usize, callers: &[usize]) -> Vec<usize> {
    let mut sites = sites(image, function);
    sites.retain(|site| {
        image
            .function_of(*site)
            .is_some_and(|function| callers.contains(&function))
    });
    sites
}

/// The function that loads panels of a data model, for `load` and for those that
/// Studio adds later, and the one that tells it which of them may run there: it
/// looks into the list a flag holds.
fn batch(image: &PeImage<'_>, load: usize) -> Result<(usize, usize)> {
    let readers = image.users(&[flags::listed(image, ALLOWED)?]);
    let mut choosers = image.users(&readers);
    choosers.extend(readers);
    only(
        "choice between the panels of a test",
        image.callees(load).into_iter().flat_map(|loads| {
            let called = image.callees(loads);
            let chosen = choosers.iter().filter(move |by| called.contains(by));
            chosen.map(move |by| (loads, *by)).collect::<Vec<_>>()
        }),
    )
}

fn first_method(image: &PeImage<'_>, kind: &str) -> Result<usize> {
    image
        .pointer(image.vtable(kind)?)
        .with_context(|| format!("{kind} has no methods"))
}

/// The destructor all loaders share.
fn end(image: &PeImage<'_>) -> Result<usize> {
    let users = image.users(&[image.vtable(LOADER)?]);
    let called = image.callees(first_method(image, LOADER)?);
    only(
        "end of a loader of panels",
        called.into_iter().filter(|called| users.contains(called)),
    )
}

/// How many bytes a function copies from the start of what its fourth argument
/// leads to, itself or by what it hands that to.
fn takes(image: &PeImage<'_>, function: u64) -> Option<i64> {
    let (mut copied, mut seen) = (BTreeSet::new(), BTreeSet::new());
    let mut pending = vec![(function, 3, 0)];
    while let Some(part @ (function, argument, from)) = pending.pop() {
        if !seen.insert(part) {
            continue;
        }
        let place = |value: &Value| {
            let (object, at) = value.split();
            (object == Value::Argument(argument)).then_some(from + at)
        };
        let trace = trace(image, function, &not_followed);
        for event in trace.iter().flat_map(|trace| &trace.events) {
            match &event.kind {
                Kind::Write { size, value, .. } => {
                    let read = value.source().and_then(place);
                    copied.extend(read.map(|at| (at, *size as i64)));
                }
                Kind::Call {
                    target: Value::Const(target),
                    arguments,
                    ..
                } => {
                    let handed = arguments.iter().take(4).enumerate();
                    let handed =
                        handed.filter_map(|(to, value)| Some((*target, to, place(value)?)));
                    pending.extend(handed);
                }
                _ => {}
            }
        }
    }
    let copied = copied
        .into_iter()
        .try_fold(0, |end, (at, size)| (at <= end).then(|| end.max(at + size)));
    copied.filter(|end| *end > 0)
}

/// How the loader of a game's panels makes the task that loads them, and has
/// it end with itself.
fn task(image: &PeImage<'_>) -> Result<[Call; 2]> {
    const LOADER: Value = Value::Argument(0);
    let constructor = only(
        "start of the task that loads a game's panels",
        image.users_of_all(&[TASK]),
    )?;
    let trace = trace(image, constructor as u64, &not_followed)
        .context("Studio's loader of a game's panels cannot be followed")?;
    let calls = trace.calls().collect::<Vec<_>>();
    let made = |call: &Traced<'_>| match call.arguments {
        [
            queue,
            Value::Frame(task),
            Value::Frame(_),
            values @ Value::Frame(_),
            ..,
        ] if queue.split().0 == LOADER
            && trace.stored(call.index, values) == Some(&LOADER)
            && takes(image, call.target.constant()?) == Some(KEPT * 8) =>
        {
            Some(*task)
        }
        _ => None,
    };
    let call = |what, call: &Traced<'_>| {
        Some(Call {
            what: Cow::Borrowed(what),
            at: usize::try_from(call.at).ok()?,
            function: usize::try_from(call.target.constant()?).ok()?,
        })
    };
    let found = calls.iter().enumerate().filter_map(|(index, make)| {
        let task = Value::Frame(made(make)?);
        let track = calls[index + 1..].iter().find(|call| {
            call.arguments[0] == LOADER && call.arguments[1].comes_from(&|value| *value == task)
        })?;
        Some([call("make", make)?, call("track", track)?])
    });
    let mut found = found.collect::<Vec<_>>();
    let places = found.iter().map(|[make, _]| make.at);
    let found_at = only(
        "task of a loader of panels",
        places.collect::<BTreeSet<_>>(),
    )?;
    found.retain(|[make, _]| make.at == found_at);
    found.pop().context("Studio's task was lost")
}

#[cfg(test)]
mod tests {
    use super::super::flow::instructions;
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    /// A Studio whose task takes so many of the values that lie in a row, and is
    /// tracked by its loader or not, and the functions that its calls lead to,
    /// with those they are in.
    fn studio(kept: i32, tracks: bool, ends: usize) -> (Sample, [(&'static str, u64, u64); 8]) {
        let mut sample = Sample::new();
        let [task, loading, allowed] = [TASK, LOADING, ALLOWED].map(|text| sample.text(text));
        let [track, take, delete] = sample.others();
        let keep = sample.function(|asm| {
            for value in 0..kept {
                asm.mov(rax, qword_ptr(rdx + value * 8))?;
                asm.mov(qword_ptr(rcx + value * 8), rax)?;
            }
            asm.ret()
        });
        let make = sample.function(|asm| {
            asm.sub(rsp, 0x28)?;
            asm.mov(rcx, rdx)?;
            asm.mov(rdx, r9)?;
            asm.call(keep)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        });
        let calling = |sample: &mut Sample, functions: &[u64]| {
            sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                for function in functions {
                    asm.call(*function)?;
                }
                asm.add(rsp, 0x28)?;
                asm.ret()
            })
        };
        let list = sample.data(0x20);
        sample.pointers(&[allowed, 0, list, 0]);
        let reader = sample.function(|asm| {
            asm.lea_at(rax, list)?;
            asm.ret()
        });
        let allows = calling(&mut sample, &[reader]);
        let batch = calling(&mut sample, &[take, allows]);
        calling(&mut sample, &[allows]);
        let load = sample.function(|asm| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rbx, rcx)?;
            asm.lea_at(rcx, loading)?;
            asm.call(take)?;
            asm.mov(rcx, rbx)?;
            asm.call(batch)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let [game, window] = [(); 2].map(|()| calling(&mut sample, &[take, load]));
        let added = calling(&mut sample, &[take, batch, delete]);
        let table = sample.table(LOADER, 0, &[], &[0]);
        let end = sample.function(|asm| {
            asm.lea_at(rax, table)?;
            asm.mov(qword_ptr(rcx), rax)?;
            asm.ret()
        });
        let own = calling(&mut sample, &[end, delete]);
        sample.pointer_at(table, own);
        let ended = calling(&mut sample, &vec![end; ends]);
        for kind in OWN_LOADERS {
            sample.table(kind, 0, &[(LOADER, 0)], &[ended]);
        }
        let constructor = sample.function(|asm| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x90)?;
            asm.mov(rbx, rcx)?;
            asm.lea_at(rdx, task)?;
            asm.lea(rcx, qword_ptr(rsp + 0x60))?;
            asm.call(take)?;
            asm.mov(qword_ptr(rsp + 0x30), rbx)?;
            for value in 1..5 {
                asm.mov(qword_ptr(rsp + 0x30 + value * 8), rax)?;
            }
            asm.lea(r9, qword_ptr(rsp + 0x30))?;
            asm.lea(r8, qword_ptr(rsp + 0x60))?;
            asm.lea(rdx, qword_ptr(rsp + 0x58))?;
            asm.lea(rcx, qword_ptr(rbx + 0x30))?;
            asm.call(make)?;
            if tracks {
                asm.mov(rdx, qword_ptr(rsp + 0x58))?;
                asm.mov(rcx, rbx)?;
                asm.call(track)?;
            }
            asm.add(rsp, 0x90)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let calls = [
            ("make", constructor, make),
            ("track", constructor, track),
            ("load", game, load),
            ("load", window, load),
            ("batch", load, batch),
            ("batch", added, batch),
            ("allows", batch, allows),
            ("end", ended, end),
        ];
        (sample, calls)
    }

    #[test]
    fn the_calls_around_the_panels_are_found_by_what_they_do() {
        let (sample, expected) = studio(4, true, 1);
        let image = sample.image();
        let expected = expected.iter().map(|(what, within, function)| {
            let code = instructions(&image, *within).unwrap();
            let call = code.iter().find(|i| i.near_branch_target() == *function);
            Call {
                what: Cow::Borrowed(what),
                at: call.unwrap().ip() as usize,
                function: *function as usize,
            }
        });
        assert_eq!(calls(&image).unwrap(), expected.collect::<Vec<_>>());
        for (kept, tracks, ends) in [(3, true, 1), (5, true, 1), (4, false, 1), (4, true, 0)] {
            let (sample, _) = studio(kept, tracks, ends);
            assert!(calls(&sample.image()).is_err(), "{kept} {tracks} {ends}");
        }
    }
}
