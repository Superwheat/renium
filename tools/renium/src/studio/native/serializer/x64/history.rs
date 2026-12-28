//! How ChangeHistoryService records and restores a place, found through its
//! reflected methods, its table, and what they do with its fields.
use super::super::history_rule::{Asks, Hears, HistoryRule};
use super::engine::only;
use super::flow::{Call, Kind, Trace, Value, not_followed, trace, trace_given};
use super::image::PeImage;
use super::reflection::registration;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

const SERVICE: Value = Value::Argument(0);
const SERVICE_TYPE: &str = ".?AVChangeHistoryService@RBX@@";

#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(crate) struct HistoryTrace {
    pub(crate) rule: HistoryRule,
    pub(crate) finish: usize,
}

pub(crate) fn history(image: &PeImage<'_>) -> Result<HistoryTrace> {
    let finish = registration(image, "ChangeHistoryService", "FinishRecording")?.function(image)?;
    let replaying = standing_down(image, finish)
        .context("ChangeHistoryService.FinishRecording cannot be followed")?;
    let tables = image
        .tables(SERVICE_TYPE, |kind| kind == SERVICE_TYPE)
        .into_iter()
        .map(|table| {
            let methods = image.methods(table.address).into_iter();
            let methods = methods.map(|method| method as u64).collect();
            (table.offset as u64, table.address as u64, methods)
        });
    let rule = HistoryRule::of(tables, |offset, method| {
        let flags = standing_down(image, method as usize)?;
        let playback = flags
            .into_iter()
            .find(|flag| replaying.contains(&(flag + offset as usize)))?;
        hears(image, method as usize, playback)
    })?;
    Ok(HistoryTrace { rule, finish })
}

/// How a method that asks whose a change is takes it in, outside playback.
fn hears(image: &PeImage<'_>, method: usize, playback: usize) -> Option<Hears> {
    let quiet = (own(playback, 1), 0);
    let trace = given(image, method, std::slice::from_ref(&quiet))?;
    let asked = trace.events.iter().filter_map(|event| {
        let Kind::Decision {
            left: Value::Load(place, 4),
            right: Value::Const(number),
            test: false,
        } = &event.kind
        else {
            return None;
        };
        let call = trace
            .calls()
            .find(|call| **place == Value::Result(call.at))?;
        let asks = Asks {
            author: call.target.constant()?,
            teammate: u32::try_from(*number).ok()?,
        };
        Some((call.at, asks))
    });
    let asked = asked.collect::<Vec<_>>();
    let rules = asked.iter().map(|(_, asks)| *asks);
    let asks = only("comparison with a teammate", rules).ok()?;
    let by = |author: u32, held: (Value, u64)| {
        let answers = (asked.iter()).map(|(at, _)| (Value::Result(*at).load(4), author.into()));
        let known = answers.chain([quiet.clone(), held]).collect::<Vec<_>>();
        given(image, method, &known)
    };
    // A node of a list has two links before what it holds.
    let first = |step: &Value| {
        let (node, held) = step.source()?.split();
        let (list, _) = node.source()?.split();
        (held == 0x10).then(|| field(&list, 8))?
    };
    let teammate = by(asks.teammate, quiet.clone())?;
    let steps = teammate
        .calls()
        .filter_map(|call| first(&call.arguments[0]));
    const STEP: u64 = 0x1000;
    let recording = tested(&trace, 8).into_iter().filter(|at| {
        by(!asks.teammate, (own(*at, 8), STEP)).is_some_and(|trace| {
            (trace.calls()).any(|call| call.arguments[0] == Value::Const(STEP))
        })
    });
    let handed_on = |call: Call<'_>| call.arguments[1..].contains(&Value::Argument(2));
    Some(Hears {
        asks,
        steps: steps.map(|at| at as u64).collect(),
        recording: recording.map(|at| at as u64).collect(),
        value: trace.calls().skip(1).any(handed_on),
    })
}

/// What the service holds this far in.
fn own(at: usize, size: usize) -> Value {
    SERVICE.plus(at as i64).load(size)
}

fn field(value: &Value, size: usize) -> Option<usize> {
    matches!(value, Value::Load(_, read) if *read == size)
        .then(|| value.field_of(&SERVICE))?
        .and_then(|at| usize::try_from(at).ok())
        .filter(|at| (8..0x1000).contains(at))
}

/// The fields of the service that decide what happens in a trace.
fn tested(trace: &Trace, size: usize) -> BTreeSet<usize> {
    (trace.events.iter())
        .filter_map(|event| match &event.kind {
            Kind::Decision { left, right, .. } => Some([left, right]),
            _ => None,
        })
        .flatten()
        .filter_map(|value| field(value, size))
        .collect()
}

/// The flags of a service that keep this method from doing anything with it.
fn standing_down(image: &PeImage<'_>, method: usize) -> Option<BTreeSet<usize>> {
    let plain = trace(image, method as u64, &not_followed)?;
    let acts = |flag, value| {
        let trace = given(image, method, &[(own(flag, 1), value)])?;
        Some(
            trace
                .calls()
                .any(|call| call.arguments[0].mentions(&SERVICE)),
        )
    };
    Some(
        tested(&plain, 1)
            .into_iter()
            .filter(|flag| acts(*flag, 1) == Some(false) && acts(*flag, 0) == Some(true))
            .collect(),
    )
}

/// What a method does when these places hold these numbers.
fn given(image: &PeImage<'_>, method: usize, known: &[(Value, u64)]) -> Option<Trace> {
    trace_given(image, method as u64, &not_followed, &|value| {
        (known.iter()).find_map(|(place, number)| (place == value).then_some(*number))
    })
}

/// Every call through which an undo changes the selection.
pub(crate) fn undo_selection(image: &PeImage<'_>) -> Result<Vec<usize>> {
    const DEPTH: usize = 3;
    const SELECTION_SET: &str = ".?AV?$BoundFuncDesc@VSelection@RBX@@$$A6AXV?$shared_ptr@$$CBV?$vector@V?$shared_ptr@VInstance@RBX@@@std@@";
    const UNDO: &str = ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXXZ$0A@";
    let bound = |class: &str, name: &str, kind: &str| {
        let member = registration(image, class, name)?;
        anyhow::ensure!(
            member.kind.starts_with(kind),
            "Studio {class}.{name} has another signature: {}",
            member.kind
        );
        member.function(image)
    };
    let selection_set = bound("Selection", "Set", SELECTION_SET)?;
    let undo = bound("ChangeHistoryService", "Undo", UNDO)?;
    let mut selecting = BTreeMap::<usize, Vec<usize>>::new();
    for (_, site) in image.references(&[selection_set]) {
        if let Some(function) = image.function_of(site) {
            selecting.entry(function).or_default().push(site);
        }
    }
    let mut reached = BTreeSet::from([undo]);
    let mut added = vec![undo];
    for _ in 0..DEPTH {
        added = added
            .iter()
            .filter(|function| !selecting.contains_key(function))
            .flat_map(|function| image.callees(*function))
            .filter(|function| reached.insert(*function))
            .collect();
    }
    let restore = only(
        "undo that selects what it restores",
        selecting
            .keys()
            .copied()
            .filter(|function| reached.contains(function)),
    )?;
    Ok(selecting.remove(&restore).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const PLAYBACK: i32 = 0x168;
    /// Where the service holds the table of its second base.
    const SECOND: i32 = 0xc8;
    const STEPS: i32 = 0x140;
    /// Where it holds the step of what comes next and that of an open recording.
    const NEXT: i32 = 0xf0;
    const RECORDING: i32 = 0xf8;

    /// What a callback goes by: the flag for playback, the function that says
    /// whose a change is, the number of a teammate, what adds to a step, and
    /// whether it is told what changed.
    #[derive(Clone, Copy)]
    struct Told(i32, u64, i32, u64, bool);
    type Callback = fn(&mut CodeAssembler, Told) -> Built;

    fn branches(asm: &mut CodeAssembler, Told(flag, author, mate, add, value): Told) -> Built {
        let [mut asked, mut own, mut done] = [(); 3].map(|()| asm.create_label());
        asm.push(rbx)?;
        asm.push(rsi)?;
        asm.push(rdi)?;
        asm.sub(rsp, 0x20)?;
        asm.mov(rbx, rcx)?;
        asm.mov(rsi, r8)?;
        asm.cmp(byte_ptr(rcx + flag), 0)?;
        asm.jne(done)?;
        asm.call(author)?;
        asm.cmp(dword_ptr(rax), mate)?;
        asm.jne(asked)?;
        asm.call(add)?;
        asm.set_label(&mut asked)?;
        asm.mov(rdi, qword_ptr(rbx + NEXT))?;
        asm.mov(rax, qword_ptr(rbx + RECORDING))?;
        asm.test(rax, rax)?;
        asm.cmovne(rdi, rax)?;
        asm.call(author)?;
        asm.cmp(dword_ptr(rax), mate)?;
        asm.jne(own)?;
        asm.mov(rax, qword_ptr(rbx + STEPS))?;
        asm.mov(rax, qword_ptr(rax + if value { 8 } else { 0 }))?;
        asm.mov(rdi, qword_ptr(rax + 0x10))?;
        asm.set_label(&mut own)?;
        asm.mov(rdx, if value { rsi } else { rbx })?;
        asm.mov(rcx, rdi)?;
        asm.call(add)?;
        asm.set_label(&mut done)?;
        asm.add(rsp, 0x20)?;
        asm.pop(rdi)?;
        asm.pop(rsi)?;
        asm.pop(rbx)?;
        asm.ret()
    }

    fn moves(asm: &mut CodeAssembler, Told(flag, author, mate, add, value): Told) -> Built {
        let [mut replaying, mut next] = [(); 2].map(|()| asm.create_label());
        asm.movzx(eax, byte_ptr(rcx + flag))?;
        asm.test(al, al)?;
        asm.jne(replaying)?;
        asm.push(rdi)?;
        asm.push(rbx)?;
        asm.sub(rsp, 0x28)?;
        asm.mov(rdi, rcx)?;
        asm.mov(rbx, r8)?;
        asm.call(author)?;
        asm.mov(ecx, dword_ptr(rax))?;
        asm.mov(rdx, if value { rbx } else { rdi })?;
        asm.mov(rax, qword_ptr(rdi + RECORDING))?;
        asm.cmp(rax, 0)?;
        asm.jne(next)?;
        asm.mov(rax, qword_ptr(rdi + NEXT))?;
        asm.set_label(&mut next)?;
        asm.mov(r9, qword_ptr(rdi + STEPS))?;
        asm.mov(r9, qword_ptr(r9))?;
        asm.cmp(ecx, mate)?;
        asm.mov(rcx, qword_ptr(r9 + 0x10))?;
        asm.cmovne(rcx, rax)?;
        asm.add(rsp, 0x28)?;
        asm.pop(rbx)?;
        asm.pop(rdi)?;
        asm.jmp(add)?;
        asm.set_label(&mut replaying)?;
        asm.ret()
    }

    fn during_playback(asm: &mut CodeAssembler, Told(_, author, mate, add, value): Told) -> Built {
        branches(asm, Told(0x170, author, mate, add, value))
    }

    fn of_no_value(asm: &mut CodeAssembler, Told(flag, author, mate, add, _): Told) -> Built {
        branches(asm, Told(flag, author, mate, add, false))
    }

    #[test]
    fn a_history_hears_of_a_teammates_changes_through_the_callbacks_that_ask() {
        for (callback, mates, works) in [
            (branches as Callback, [9; 4], true),
            (moves, [3; 4], true),
            (branches, [9, 9, 9, 3], false),
            (during_playback, [9; 4], false),
            (of_no_value, [9; 4], false),
        ] {
            let mut sample = Sample::new();
            let [author, add, other] = sample.others();
            let finish = sample.function(|asm| {
                let mut replaying = asm.create_label();
                asm.sub(rsp, 0x28)?;
                asm.cmp(byte_ptr(rcx + PLAYBACK), 0)?;
                asm.jne(replaying)?;
                asm.call(other)?;
                asm.set_label(&mut replaying)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            });
            let told = [0, 0, 0, SECOND];
            let told: [u64; 4] = std::array::from_fn(|index| {
                let told = Told(
                    PLAYBACK - told[index],
                    author,
                    mates[index],
                    add,
                    index == 1,
                );
                sample.function(|asm| callback(asm, told))
            });
            let first = [other, finish, told[0], other, told[1], told[2]];
            let second = [other, told[3]];
            let tables = [
                sample.table(SERVICE_TYPE, 0, &[], &first),
                sample.table(SERVICE_TYPE, SECOND as usize, &[], &second),
            ];
            let kind =
                ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXXZ$0A@@Reflection@RBX@@";
            sample.member("FinishRecording", kind, &[other], finish);
            let found = history(&sample.image());
            if !works {
                assert!(found.is_err());
                continue;
            }
            let found = found.unwrap();
            assert_eq!(found.finish, finish as usize);
            assert_eq!(
                found.rule.asks,
                Asks {
                    author,
                    teammate: mates[0] as u32
                }
            );
            let listeners = (found.rule.listeners.iter())
                .map(|listener| (listener.offset, listener.table, listener.told.clone()));
            let expected = [
                (0, tables[0], vec![4, 2, 5]),
                (SECOND as u64, tables[1], vec![1]),
            ];
            assert_eq!(listeners.collect::<Vec<_>>(), expected);
            assert_eq!(found.rule.listeners[0].methods, first);
            let mut binding = [0; 80];
            found.rule.bind(0x1234, &mut binding).unwrap();
            assert_eq!(binding[40..44], (mates[0] as u32).to_le_bytes());
            assert_eq!(binding[48..56], 0x1234u64.to_le_bytes());
            assert_eq!(binding[56..64], [0, 0, 6, 4, 2, 5, 0, 0]);
            assert_eq!(binding[64..72], [SECOND as u8, 0, 2, 1, 0, 0, 0, 0]);
            let offsets = [STEPS, RECORDING].map(|at| (at as u16).to_le_bytes());
            assert_eq!(binding[72..76], *offsets.as_flattened());
        }
    }

    #[test]
    fn an_undo_selects_through_the_function_it_reaches() {
        let selection_set = "V?$shared_ptr@$$CBV?$vector@V?$shared_ptr@VInstance@RBX@@@std@@";
        for reached in [true, false] {
            let mut sample = Sample::new();
            let [set, other] = sample.others();
            let mut selecting = || {
                sample.function(|asm| {
                    let mut empty = asm.create_label();
                    asm.sub(rsp, 0x28)?;
                    asm.test(rdx, rdx)?;
                    asm.je(empty)?;
                    asm.call(set)?;
                    asm.set_label(&mut empty)?;
                    asm.xor(edx, edx)?;
                    asm.call(set)?;
                    asm.add(rsp, 0x28)?;
                    asm.ret()
                })
            };
            let [_, restore] = [selecting(), selecting()];
            let step = sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.call(other)?;
                asm.add(rsp, 0x28)?;
                asm.jmp(if reached { restore } else { other })
            });
            let undo = sample.function(|asm| asm.jmp(step));
            for (class, name, signature, function) in [
                ("Selection", "Set", format!("$$A6AX{selection_set}"), set),
                (
                    "ChangeHistoryService",
                    "Undo",
                    "$$A6AXXZ$0A@".to_owned(),
                    undo,
                ),
            ] {
                sample.table(&format!(".?AV{class}@RBX@@"), 0, &[], &[other]);
                let kind =
                    format!(".?AV?$BoundFuncDesc@V{class}@RBX@@{signature}@Reflection@RBX@@");
                sample.member(name, &kind, &[other], function);
            }
            let image = sample.image();
            let found = undo_selection(&image);
            if !reached {
                assert!(found.is_err());
                continue;
            }
            let found = found.unwrap();
            assert_eq!(found.len(), 2);
            assert!(
                found
                    .iter()
                    .all(|site| image.function_of(*site) == Some(restore as usize))
            );
        }
    }
}
