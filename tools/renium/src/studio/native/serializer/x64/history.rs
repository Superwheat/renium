//! How ChangeHistoryService records and restores a place, found through its
//! reflected methods, its table, and what they do with its fields.
use super::engine::only;
use super::flow::{Kind, Trace, Value, not_followed, trace, trace_given};
use super::image::PeImage;
use super::reflection::registration;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

const SERVICE: Value = Value::Argument(0);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HistoryTrace {
    pub(crate) table: usize,
    pub(crate) methods: Vec<usize>,
    /// The slot of the callback that records an added instance.
    pub(crate) insertion: usize,
    /// The record that callback adds to, and the one it prefers when there is one.
    pub(crate) record: usize,
    pub(crate) pending: usize,
    /// The flag that is set while the service replays a change.
    pub(crate) playback: usize,
    pub(crate) finish: usize,
    /// The function that answers with the class of scripts.
    pub(crate) script_class: usize,
}

pub(crate) fn history(image: &PeImage<'_>) -> Result<HistoryTrace> {
    let table = image.vtable(".?AVChangeHistoryService@RBX@@")?;
    let methods = image.methods(table);
    let finish = registration(image, "ChangeHistoryService", "FinishRecording")?.function(image)?;
    let replaying = standing_down(image, finish)
        .context("ChangeHistoryService.FinishRecording cannot be followed")?;
    let script_class = class_object(image, "LuaSourceContainer")?;
    let users = image.users(&[script_class]);
    let found = methods
        .iter()
        .enumerate()
        .filter(|(_, method)| users.contains(method))
        .flat_map(|(slot, method)| {
            standing_down(image, *method)
                .unwrap_or_default()
                .into_iter()
                .filter(|flag| replaying.contains(flag))
                .filter_map(move |flag| {
                    let (record, pending) = records(image, *method, flag, script_class)?;
                    Some((slot, record, pending, flag))
                })
        });
    let (insertion, record, pending, playback) =
        only("history callback that records an added script", found)?;
    Ok(HistoryTrace {
        table,
        methods,
        insertion,
        record,
        pending,
        playback,
        finish,
        script_class,
    })
}

fn field(value: &Value, size: usize) -> Option<usize> {
    matches!(value, Value::Load(_, read) if *read == size)
        .then(|| value.field_of(&SERVICE))?
        .and_then(|at| usize::try_from(at).ok())
        .filter(|at| (8..0x1000).contains(at))
}

/// The flags of a service that keep this method from doing anything with it.
fn standing_down(image: &PeImage<'_>, method: usize) -> Option<BTreeSet<usize>> {
    let plain = trace(image, method as u64, &not_followed)?;
    let tested = plain
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            Kind::Decision { left, right, .. } => Some([left, right]),
            _ => None,
        })
        .flatten()
        .filter_map(|value| field(value, 1))
        .collect::<BTreeSet<_>>();
    let acts = |flag, value| {
        let trace = given(image, method, &[(flag, 1, value)])?;
        Some(
            trace
                .calls()
                .any(|call| call.arguments[0].mentions(&SERVICE)),
        )
    };
    Some(
        tested
            .into_iter()
            .filter(|flag| acts(*flag, 1) == Some(false) && acts(*flag, 0) == Some(true))
            .collect(),
    )
}

/// What a method does when these fields of the service, as (offset, size), hold
/// these numbers.
fn given(image: &PeImage<'_>, method: usize, fields: &[(usize, usize, u64)]) -> Option<Trace> {
    trace_given(image, method as u64, &not_followed, &|value| {
        fields
            .iter()
            .find(|(at, size, _)| field(value, *size) == Some(*at))
            .map(|(_, _, value)| *value)
    })
}

/// The two records of the service this method chooses from, the preferred one
/// last, when it compares what it is told about with the script class.
fn records(
    image: &PeImage<'_>,
    method: usize,
    playback: usize,
    script: usize,
) -> Option<(usize, usize)> {
    const RECORD: u64 = 1 << 62;
    const PENDING: u64 = 1 << 63;
    let free = given(image, method, &[(playback, 1, 0)])?;
    let classes = free
        .calls()
        .filter(|call| *call.target == Value::Const(script as u64))
        .map(|call| Value::Result(call.at))
        .collect::<Vec<_>>();
    let compares = free.events.iter().any(|event| match &event.kind {
        Kind::Decision { left, right, .. } => classes
            .iter()
            .any(|class| left.mentions(class) || right.mentions(class)),
        _ => false,
    });
    if !compares {
        return None;
    }
    let chosen = free
        .calls()
        .flat_map(|call| call.arguments[0].choices())
        .filter_map(|value| field(value, 8))
        .collect::<BTreeSet<_>>();
    let receives = |record: usize, pending: usize, value: u64| {
        let fields = [(playback, 1, 0), (record, 8, RECORD), (pending, 8, value)];
        let received = given(image, method, &fields)?
            .calls()
            .flat_map(|call| call.arguments[0].choices())
            .filter_map(Value::constant)
            .filter(|value| [RECORD, PENDING].contains(value))
            .collect::<BTreeSet<_>>();
        Some(received)
    };
    let pairs = chosen
        .iter()
        .flat_map(|record| chosen.iter().map(move |pending| (*record, *pending)))
        .filter(|(record, pending)| {
            record != pending
                && receives(*record, *pending, PENDING) == Some([PENDING].into())
                && receives(*record, *pending, 0) == Some([RECORD].into())
        });
    only("pair of history records", pairs).ok()
}

/// The function that answers with the class object of this name.
pub(crate) fn class_object(image: &PeImage<'_>, name: &str) -> Result<usize> {
    const DESCRIPTION: usize = 8;
    let texts = image.text(name);
    let mut described = texts.clone();
    for (_, slot) in image.pointers(&texts) {
        described.extend((0..DESCRIPTION).map(|back| slot - back * 8));
    }
    let names = texts
        .iter()
        .map(|text| Value::Const(*text as u64))
        .collect::<Vec<_>>();
    let answers = |function: &usize| {
        let follow = |_: u64, arguments: &[Value], depth: usize| {
            depth < 3
                && arguments[0]
                    .constant()
                    .is_some_and(|at| image.holds(at as usize) && !image.is_executable(at as usize))
        };
        let Some(trace) = trace(image, *function as u64, &follow) else {
            return false;
        };
        let answered = trace.events.iter().filter_map(|event| match &event.kind {
            Kind::Return(value) if event.depth == 0 => Some(value),
            _ => None,
        });
        answered.flat_map(Value::choices).any(|object| {
            let named = trace.calls().any(|call| {
                call.arguments[0] == *object
                    && call.arguments[1..]
                        .iter()
                        .any(|value| names.contains(value))
            });
            let class = trace.events.iter().any(|event| {
                matches!(&event.kind, Kind::Write { address, value: Value::Const(table), .. }
                    if address == object
                        && image.type_of_table(*table as usize)
                            == Some(".?AVClassDescriptor@Reflection@RBX@@"))
            });
            object.constant().is_some() && named && class
        })
    };
    only(
        &format!("class object of {name}"),
        image.users(&described).into_iter().filter(answers),
    )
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
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const SERVICE_TYPE: &str = ".?AVChangeHistoryService@RBX@@";
    const CLASS: &str = ".?AVClassDescriptor@Reflection@RBX@@";
    const PLAYBACK: i32 = 0x168;
    const RECORD: i32 = 0xf0;
    const PENDING: i32 = 0xf8;

    /// Answers with the class of scripts, or adds a script to a record.
    type Method = fn(&mut CodeAssembler, u64, u64) -> Built;

    /// The function that answers with the class of scripts: which makes it when
    /// first asked, or gets its name from a description of it.
    fn script_class(sample: &mut Sample, described: bool) -> u64 {
        let [other] = sample.others();
        let table = sample.table(CLASS, 0, &[], &[other]);
        let [object, made] = [0x100, 8].map(|size| sample.data(size));
        let name = sample.text("LuaSourceContainer");
        let description = sample.pointers(&[other, name]);
        let construct = sample.function(|asm| {
            asm.lea_at(rax, table)?;
            asm.mov(qword_ptr(rcx), rax)?;
            asm.mov(qword_ptr(rcx + 0x18), rdx)?;
            asm.mov(rax, rcx)?;
            asm.ret()
        });
        if described {
            let describe = sample.function(|asm| {
                asm.mov(rdx, qword_ptr(rdx + 8))?;
                asm.jmp(construct)
            });
            return sample.function(|asm| {
                asm.lea_at(rdx, description)?;
                asm.lea_at(rcx, object)?;
                asm.jmp(describe)
            });
        }
        sample.function(|asm| {
            let mut ready = asm.create_label();
            asm.sub(rsp, 0x28)?;
            asm.load_at(rax, made)?;
            asm.test(rax, rax)?;
            asm.jne(ready)?;
            asm.lea_at(rdx, name)?;
            asm.lea_at(rcx, object)?;
            asm.call(construct)?;
            asm.set_label(&mut ready)?;
            asm.lea_at(rax, object)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        })
    }

    fn service(record: Method, described: bool) -> (Sample, [u64; 4]) {
        let mut sample = Sample::new();
        let class = script_class(&mut sample, described);
        let [add, other] = sample.others();
        let insertion = sample.function(|asm| record(asm, class, add));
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
        let table = sample.table(SERVICE_TYPE, 0, &[], &[other, finish, insertion]);
        let kind = ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXXZ$0A@@Reflection@RBX@@";
        sample.member("FinishRecording", kind, &[other], finish);
        (sample, [table, insertion, finish, class])
    }

    #[test]
    fn the_history_callback_is_the_one_that_records_scripts_outside_playback() {
        let branches: Method = |asm, class, add| {
            let [mut chosen, mut done] = [(); 2].map(|()| asm.create_label());
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x28)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rsi, rdx)?;
            asm.cmp(byte_ptr(rcx + PLAYBACK), 0)?;
            asm.jne(done)?;
            asm.call(class)?;
            asm.cmp(qword_ptr(rsi + 0x18), rax)?;
            asm.jne(done)?;
            asm.mov(rcx, qword_ptr(rbx + PENDING))?;
            asm.test(rcx, rcx)?;
            asm.jne(chosen)?;
            asm.mov(rcx, qword_ptr(rbx + RECORD))?;
            asm.set_label(&mut chosen)?;
            asm.mov(rdx, rsi)?;
            asm.call(add)?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x28)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let moves: Method = |asm, class, add| {
            let mut other = asm.create_label();
            asm.movzx(eax, byte_ptr(rcx + PLAYBACK))?;
            asm.test(al, al)?;
            asm.jne(other)?;
            asm.mov(qword_ptr(rsp + 8), rcx)?;
            asm.push(rdi)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rdi, rdx)?;
            asm.call(class)?;
            asm.mov(rdx, qword_ptr(rdi + 0x18))?;
            asm.mov(r8, qword_ptr(rsp + 0x30))?;
            asm.mov(rcx, qword_ptr(r8 + PENDING))?;
            asm.test(rcx, rcx)?;
            asm.cmove(rcx, qword_ptr(r8 + RECORD))?;
            asm.add(rsp, 0x20)?;
            asm.cmp(rax, rdx)?;
            asm.mov(rdx, rdi)?;
            asm.pop(rdi)?;
            asm.jne(other)?;
            asm.jmp(add)?;
            asm.set_label(&mut other)?;
            asm.ret()
        };
        let during_playback: Method = |asm, class, add| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rbx, rcx)?;
            asm.call(class)?;
            asm.mov(rcx, qword_ptr(rbx + PENDING))?;
            asm.mov(rdx, rax)?;
            asm.call(add)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        for (record, described) in [(branches, false), (branches, true), (moves, true)] {
            let (sample, [table, insertion, finish, class]) = service(record, described);
            let found = history(&sample.image()).unwrap();
            assert_eq!(found.methods[2], insertion as usize);
            let expected = HistoryTrace {
                table: table as usize,
                methods: found.methods.clone(),
                insertion: 2,
                record: RECORD as usize,
                pending: PENDING as usize,
                playback: PLAYBACK as usize,
                finish: finish as usize,
                script_class: class as usize,
            };
            assert_eq!(found, expected);
        }
        assert!(history(&service(during_playback, false).0.image()).is_err());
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
