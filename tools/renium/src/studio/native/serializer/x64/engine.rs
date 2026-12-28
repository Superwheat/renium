//! The engine functions a native snapshot runs, found by what they are handed
//! and what they hand on.
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};

use super::flow::{Kind, Trace, Value, instructions, not_followed, trace};
use super::image::PeImage;

#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct SerializerTrace {
    pub(crate) serializer: usize,
    pub(crate) context_builder: usize,
    pub(crate) context_destroy: usize,
    pub(crate) root_collector: usize,
    pub(crate) deallocator: usize,
}

const STREAM_WRITE: &str =
    "?write@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@PEBD_J@Z";
/// What the serializer is handed: a stream, an instance or null, the roots,
/// a context, flags, the collected roots, and options left null.
const ROOTS: usize = 2;
const CONTEXT: usize = 3;
const FLAGS: usize = 4;
const COLLECTED: usize = 5;
const CAPTURED: usize = 10;

pub(crate) fn only<T: Copy + Ord + std::fmt::Debug>(
    what: &str,
    found: impl IntoIterator<Item = T>,
) -> Result<T> {
    let found = found.into_iter().collect::<BTreeSet<_>>();
    let mut each = found.iter();
    match (each.next(), each.next()) {
        (Some(one), None) => Ok(*one),
        (None, _) => anyhow::bail!("Studio has no {what}"),
        _ => anyhow::bail!(
            "Studio has {} candidates for {what}: {found:X?}",
            found.len()
        ),
    }
}

pub(crate) fn serializer(image: &PeImage<'_>) -> Result<SerializerTrace> {
    let write = image.import(STREAM_WRITE)? as u64;
    let serializer = only(
        "binary writer for a stream",
        image
            .users_of_all(&["INST", "PROP", "PRNT", "END"])
            .into_iter()
            .filter(|function| {
                instructions(image, *function as u64).is_some_and(|code| {
                    code.iter()
                        .any(|i| i.is_ip_rel_memory_operand() && i.ip_rel_memory_address() == write)
                })
            }),
    )?;
    let mut queues = BTreeSet::new();
    for callback in image.users(&[serializer]) {
        if let Some(fields) = captured_arguments(image, callback, serializer) {
            queues.extend(
                callable_makers(image, callback)
                    .into_iter()
                    .map(|maker| (maker, fields.clone())),
            );
        }
    }
    let mut found = BTreeSet::new();
    for (maker, fields) in &queues {
        let wrappers = image.users(&[*maker]);
        let mut callers = wrappers.clone();
        if !wrappers.is_empty() {
            callers.extend(image.users(&wrappers));
        }
        found.par_extend(callers.into_par_iter().flat_map_iter(|caller| {
            let trace = trace(image, caller as u64, &|target, _, _| {
                target == *maker as u64 || wrappers.contains(&(target as usize))
            });
            trace
                .map(|trace| snapshots(&trace, *maker, fields, serializer))
                .unwrap_or_default()
        }));
    }
    let found = only("snapshot of a place", found)?;
    for function in [
        found.context_builder,
        found.context_destroy,
        found.root_collector,
        found.deallocator,
    ] {
        image.require_executable_rva(function)?;
    }
    Ok(found)
}

/// Where a queued call keeps what it hands to the serializer, in order.
fn captured_arguments(image: &PeImage<'_>, callback: usize, serializer: usize) -> Option<Vec<i64>> {
    let trace = trace(image, callback as u64, &not_followed)?;
    let call = trace
        .calls()
        .find(|call| *call.target == Value::Const(serializer as u64))?;
    let (captured, options) = call.arguments.split_at_checked(CAPTURED)?;
    let fields = captured
        .iter()
        .enumerate()
        .map(|(index, value)| match value {
            Value::Load(_, size) if *size == if index == FLAGS { 4 } else { 8 } => {
                value.field_of(&Value::Argument(0))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (options.first() == Some(&Value::Const(0))
        && fields.iter().collect::<BTreeSet<_>>().len() == CAPTURED)
        .then_some(fields)
}

/// The functions that put a callback's table into a callable object.
fn callable_makers(image: &PeImage<'_>, callback: usize) -> Vec<usize> {
    const SLOTS: usize = 8;
    image
        .pointers(&[callback])
        .into_iter()
        .flat_map(|(_, slot)| {
            (0..SLOTS)
                .map(|back| slot - back * 8)
                .take_while(|at| {
                    image
                        .pointer(*at)
                        .is_some_and(|method| image.is_executable(method))
                })
                .map(|table| image.users(&[table]))
                .find(|makers| !makers.is_empty())
                .unwrap_or_default()
        })
        .collect()
}

/// Every place this function collects roots, builds a context, serializes
/// with both and lets go of them again.
fn snapshots(
    trace: &Trace,
    maker: usize,
    fields: &[i64],
    serializer: usize,
) -> Vec<SerializerTrace> {
    let calls = trace
        .events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.kind {
            Kind::Call {
                target: Value::Const(target),
                arguments,
                ..
            } => Some((index, event.depth, *target as usize, arguments)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut found = Vec::new();
    for (index, depth, ..) in calls
        .iter()
        .filter(|(_, _, target, _)| *target == maker)
        .copied()
    {
        let stored = trace.events[index + 1..]
            .iter()
            .take_while(|event| event.depth > depth)
            .filter_map(|event| match &event.kind {
                Kind::Write { address, value, .. } => Some((address.split(), value)),
                _ => None,
            })
            .filter(|((object, _), _)| *object != Value::Frame(0))
            .collect::<HashMap<_, _>>();
        let handed = stored.keys().filter_map(|(object, at)| {
            fields
                .iter()
                .map(|field| {
                    stored
                        .get(&(object.clone(), at - fields[0] + field))
                        .copied()
                })
                .collect::<Option<Vec<_>>>()
        });
        for handed in handed {
            let (roots, context, collected) = (handed[ROOTS], handed[CONTEXT], handed[COLLECTED]);
            if !matches!((context, collected), (Value::Frame(_), Value::Frame(_))) {
                continue;
            }
            let single = |after: bool, takes: &dyn Fn(&[Value]) -> bool| {
                let targets = calls
                    .iter()
                    .filter(|(at, depth, _, arguments)| {
                        *depth == 0 && (*at > index) == after && takes(arguments)
                    })
                    .map(|(_, _, target, _)| *target);
                only("step of a snapshot", targets).ok()
            };
            let begin = collected.load(8);
            let steps = (|| {
                Some(SerializerTrace {
                    serializer,
                    root_collector: single(false, &|arguments| {
                        arguments[0] == *collected && arguments[1] == *roots
                    })?,
                    context_builder: single(false, &|arguments| arguments[0] == *context)?,
                    context_destroy: single(true, &|arguments| arguments[0] == *context)?,
                    deallocator: single(true, &|arguments| arguments[0].may_be(&begin))?,
                })
            })();
            found.extend(steps);
        }
    }
    found
}

/// How a DataModel takes a task.
#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(crate) struct TaskQueue {
    pub(crate) submit: usize,
    /// The field of a task context that holds the DataModel's manager.
    pub(crate) manager: usize,
    /// The table such a manager has.
    pub(crate) table: usize,
    pub(crate) consumer: usize,
    pub(crate) abi: ContinuationAbi,
}

pub(crate) const TASK_MANAGER: &str = ".?AVDataModelManager@RBX@@";

/// What a queue hands its callback over as.
#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
#[repr(u32)]
pub(crate) enum ContinuationAbi {
    Msvc = 1,
    Tagged = 2,
}

pub(crate) fn task_queue(image: &PeImage<'_>, submit: usize) -> Result<TaskQueue> {
    let (manager, slot) =
        submit_fields(image, submit).context("The task submitter hands its work to no consumer")?;
    let table = image.vtable(TASK_MANAGER)?;
    let consumer = image
        .pointer(table + slot)
        .filter(|consumer| image.is_executable(*consumer))
        .context("Studio's DataModel manager has no task consumer")?;
    Ok(TaskQueue {
        submit,
        manager,
        table,
        consumer,
        abi: continuation_abi(image, consumer)
            .context("The task consumer takes its callback over in an unknown way")?,
    })
}

/// The manager's field in the context, and its consumer's slot, when this
/// function holds on to the context's owner and hands its work on unchanged.
fn submit_fields(image: &PeImage<'_>, submit: usize) -> Option<(usize, usize)> {
    let trace = trace(image, submit as u64, &not_followed)?;
    let context = Value::Argument(0);
    let owned = trace.events.iter().any(|event| match &event.kind {
        Kind::Write {
            address,
            atomic: true,
            ..
        } => address.split().0.field_of(&context).is_some(),
        _ => false,
    });
    let consumers = trace
        .calls()
        .filter_map(|call| {
            let manager = &call.arguments[0];
            let field = manager.field_of(&context)?;
            let slot = call.target.field_of(&manager.load(8))?;
            (owned
                && call.arguments[1..3] == [Value::Argument(1), Value::Argument(2)]
                && (8..=512).contains(&field)
                && (0..512).contains(&slot)
                && field % 8 == 0
                && slot % 8 == 0)
                .then_some((field as usize, slot as usize))
        })
        .collect::<BTreeSet<_>>();
    only("task consumer", consumers).ok()
}

/// Which callable contract moves a task's callback into the consumer's frame
/// and leaves the source empty. The offsets are those of the contracts Renium
/// builds its own callables for, never of a Studio object.
fn continuation_abi(image: &PeImage<'_>, consumer: usize) -> Option<ContinuationAbi> {
    const TAG: i64 = 24;
    const IMPLEMENTATION: i64 = 56;
    let work = Value::Argument(1);
    let owned = |value: &Value| matches!(value, Value::Frame(_));
    let trace = trace(image, consumer as u64, &|_, arguments, depth| {
        depth == 0 && owned(&arguments[0]) && arguments[1] == work
    })?;
    let implementation = work.plus(IMPLEMENTATION).load(8);
    // The table a tagged callable names in the high bits of its last field.
    let tagged = |target: &Value, slot: i64| {
        let Some((Value::Masked(tag, _), at)) = target.source().map(Value::split) else {
            return false;
        };
        at == slot
            && tag
                .source()
                .is_some_and(|field| *field == work.plus(TAG) || owned(field))
    };
    let calls = |accept: &dyn Fn(&Value, &[Value]) -> bool| {
        trace
            .calls()
            .any(|call| accept(call.target, call.arguments))
    };
    let emptied = |field: i64| {
        trace.events.iter().any(|event| {
            matches!(&event.kind, Kind::Write { address, value: Value::Const(0), .. }
                if *address == work.plus(field))
        })
    };
    let virtual_call = |slot: i64| implementation.load(8).plus(slot).load(8);
    let msvc = calls(&|target, arguments| {
        *target == virtual_call(8) && arguments[0] == implementation && owned(&arguments[1])
    }) && calls(&|target, arguments| {
        *target == virtual_call(32) && arguments[0] == implementation
    }) && emptied(IMPLEMENTATION);
    let tagged = calls(&|target, arguments| {
        tagged(target, 16) && owned(&arguments[0]) && arguments[1] == work
    }) && calls(&|target, arguments| tagged(target, 24) && arguments[0] == work)
        && emptied(TAG);
    match (msvc, tagged) {
        (true, false) => Some(ContinuationAbi::Msvc),
        (false, true) => Some(ContinuationAbi::Tagged),
        _ => None,
    }
}

/// The function that hands work to a DataModel: when it answers false, its
/// callers say so with one of these messages.
pub(crate) fn submit_task(image: &PeImage<'_>) -> Result<usize> {
    const REFUSED: [&str; 2] = [
        "[DFLog::RealtimeMedia] Failed to submit {} task",
        "[FLog::AdService] AdService::onServiceProvider - failed to submit gameSettingsChanged task, DataModel is shutting down",
    ];
    let messages = REFUSED
        .iter()
        .flat_map(|message| image.text(message))
        .collect::<Vec<_>>();
    let candidates = image
        .users(&messages)
        .into_par_iter()
        .flat_map_iter(|caller| {
            let trace = trace(image, caller as u64, &not_followed);
            trace.map(|trace| judged_calls(&trace)).unwrap_or_default()
        })
        .collect::<BTreeSet<_>>();
    only(
        "DataModel task submitter",
        candidates
            .into_iter()
            .filter(|function| submit_fields(image, *function).is_some()),
    )
}

/// The functions whose answer this one acts on.
fn judged_calls(trace: &Trace) -> Vec<usize> {
    let judged = trace
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            Kind::Decision {
                left: Value::Result(call),
                ..
            } => Some(*call),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    trace
        .calls()
        .filter(|call| judged.contains(&call.at))
        .filter_map(|call| Some(call.target.constant()? as usize))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    type Part = fn(&mut CodeAssembler, u64) -> Built;

    /// A program that writes a place: how its callback hands on what it holds,
    /// how a queued call got that, and whether another function queues it.
    fn place_writer(callback: Part, keep: Part, wrapped: bool) -> (Sample, SerializerTrace) {
        let mut sample = Sample::new();
        let write = sample.import("MSVCP140.dll", STREAM_WRITE);
        let chunks = ["INST", "PROP", "PRNT", "END"].map(|chunk| sample.text(chunk));
        let serializer = sample.function(|asm| {
            for chunk in chunks {
                asm.lea_at(rdx, chunk)?;
                asm.call_at(write)?;
            }
            asm.ret()
        });
        let callback = sample.function(|asm| callback(asm, serializer));
        let [allocate, run, collect, build, destroy, free] = sample.others();
        let table = sample.pointers(&[run, callback, destroy]);
        let mut queue = sample.function(|asm| {
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x28)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rsi, rdx)?;
            asm.xor(edx, edx)?;
            asm.mov(ecx, 0x58)?;
            asm.call(allocate)?;
            asm.lea_at(rcx, table)?;
            asm.mov(qword_ptr(rax), rcx)?;
            keep(asm, 0)?;
            asm.mov(qword_ptr(rbx + 56), rax)?;
            asm.add(rsp, 0x28)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        if wrapped {
            let made = queue;
            queue = sample.function(|asm| {
                asm.sub(rsp, 0x68)?;
                asm.lea(rcx, ptr(rsp + 0x20))?;
                asm.call(made)?;
                asm.lea(rcx, ptr(rsp + 0x20))?;
                asm.call(run)?;
                asm.add(rsp, 0x68)?;
                asm.ret()
            });
        }
        sample.function(|asm| {
            let mut done = asm.create_label();
            let (captured, made, collected, context) = (0x40, 0xa0, 0x100, 0x120);
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x1c8)?;
            asm.mov(rbx, rdx)?;
            asm.mov(rsi, r8)?;
            asm.xorps(xmm0, xmm0)?;
            asm.movups(xmmword_ptr(rsp + collected), xmm0)?;
            asm.mov(rdx, rsi)?;
            asm.lea(rcx, ptr(rsp + collected))?;
            asm.call(collect)?;
            asm.lea(rcx, ptr(rsp + context))?;
            asm.call(build)?;
            asm.mov(qword_ptr(rsp + captured), rbx)?;
            asm.mov(qword_ptr(rsp + captured + 8), 0)?;
            asm.mov(qword_ptr(rsp + captured + 16), rsi)?;
            asm.lea(rax, ptr(rsp + context))?;
            asm.mov(qword_ptr(rsp + captured + 24), rax)?;
            asm.mov(dword_ptr(rsp + captured + 32), 4)?;
            asm.lea(rax, ptr(rsp + collected))?;
            asm.mov(qword_ptr(rsp + captured + 40), rax)?;
            for field in [48, 56, 64, 72] {
                asm.mov(qword_ptr(rsp + captured + field), 0)?;
            }
            asm.lea(rdx, ptr(rsp + captured))?;
            asm.lea(rcx, ptr(rsp + made))?;
            asm.call(queue)?;
            asm.lea(rcx, ptr(rsp + context))?;
            asm.call(destroy)?;
            asm.mov(rcx, qword_ptr(rsp + collected))?;
            asm.test(rcx, rcx)?;
            asm.je(done)?;
            asm.mov(edx, 0x10)?;
            asm.call(free)?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x1c8)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let expected = SerializerTrace {
            serializer: serializer as usize,
            context_builder: build as usize,
            context_destroy: destroy as usize,
            root_collector: collect as usize,
            deallocator: free as usize,
        };
        (sample, expected)
    }

    fn hands_on(asm: &mut CodeAssembler, serializer: u64, with_option: bool) -> Built {
        asm.sub(rsp, 0x68)?;
        asm.mov(rax, qword_ptr(rcx + 80))?;
        asm.mov(r9, qword_ptr(rcx + 32))?;
        asm.mov(r8, qword_ptr(rcx + 24))?;
        asm.mov(rdx, qword_ptr(rcx + 16))?;
        asm.mov(qword_ptr(rsp + 0x50), 0)?;
        if with_option {
            asm.mov(qword_ptr(rsp + 0x50), rax)?;
        }
        asm.mov(qword_ptr(rsp + 0x48), rax)?;
        for (field, stack) in [(72, 0x40), (64, 0x38), (56, 0x30), (48, 0x28)] {
            asm.mov(rax, qword_ptr(rcx + field))?;
            asm.mov(qword_ptr(rsp + stack), rax)?;
        }
        asm.mov(eax, dword_ptr(rcx + 40))?;
        asm.mov(rcx, qword_ptr(rcx + 8))?;
        asm.mov(dword_ptr(rsp + 0x20), eax)?;
        asm.call(serializer)?;
        asm.add(rsp, 0x68)?;
        asm.ret()
    }

    #[test]
    fn a_snapshot_is_known_by_what_it_hands_to_the_binary_writer() {
        let one_by_one: Part = |asm, serializer| hands_on(asm, serializer, false);
        let in_pairs: Part = |asm, serializer| {
            asm.mov(r11, rsp)?;
            asm.sub(rsp, 0x68)?;
            asm.mov(r10, rcx)?;
            asm.xor(eax, eax)?;
            asm.movups(xmm0, xmmword_ptr(r10 + 72))?;
            asm.movups(xmmword_ptr(r11 - 0x28), xmm0)?;
            asm.movups(xmm1, xmmword_ptr(r10 + 56))?;
            asm.movups(xmmword_ptr(r11 - 0x38), xmm1)?;
            asm.mov(qword_ptr(r11 - 0x18), rax)?;
            asm.mov(qword_ptr(r11 - 0x10), rax)?;
            asm.mov(rax, qword_ptr(r10 + 48))?;
            asm.mov(qword_ptr(r11 - 0x40), rax)?;
            asm.mov(eax, dword_ptr(r10 + 40))?;
            asm.mov(dword_ptr(rsp + 0x20), eax)?;
            asm.mov(r9, qword_ptr(r10 + 32))?;
            asm.mov(r8, qword_ptr(r10 + 24))?;
            asm.mov(rdx, qword_ptr(r10 + 16))?;
            asm.mov(rcx, qword_ptr(r10 + 8))?;
            asm.call(serializer)?;
            asm.add(rsp, 0x68)?;
            asm.ret()
        };
        let with_an_option: Part = |asm, serializer| hands_on(asm, serializer, true);
        let copied: Part = |asm, _| {
            for field in (0..80).step_by(8) {
                asm.mov(rcx, qword_ptr(rsi + field))?;
                asm.mov(qword_ptr(rax + 8 + field), rcx)?;
            }
            Ok(())
        };
        let moved: Part = |asm, _| {
            for field in (0..80).step_by(16) {
                asm.movups(xmm0, xmmword_ptr(rsi + field))?;
                asm.movups(xmmword_ptr(rax + 8 + field), xmm0)?;
            }
            Ok(())
        };
        for (callback, keep, wrapped) in [
            (one_by_one, copied, false),
            (in_pairs, moved, true),
            (in_pairs, copied, false),
        ] {
            let (sample, expected) = place_writer(callback, keep, wrapped);
            assert_eq!(serializer(&sample.image()).unwrap(), expected);
        }
        let (sample, _) = place_writer(with_an_option, copied, false);
        assert!(serializer(&sample.image()).is_err());
    }

    /// Hands a task to the manager in this field of the context, whose owner
    /// is held in the field after it.
    type Submit = fn(&mut CodeAssembler, i32) -> Built;
    /// Moves the callable in `rdx` into the one in `rcx`.
    type Take = fn(&mut CodeAssembler) -> Built;

    fn queued(submit: Submit, manager: i32, take: Take, inline: bool) -> (Sample, [u64; 3]) {
        let mut sample = Sample::new();
        let message = sample.text("[DFLog::RealtimeMedia] Failed to submit {} task");
        let submit = sample.function(|asm| submit(asm, manager));
        let [other, log] = sample.others();
        sample.function(|asm| {
            let mut submitted = asm.create_label();
            asm.sub(rsp, 0x28)?;
            asm.call(other)?;
            asm.test(eax, eax)?;
            asm.je(submitted)?;
            asm.call(submit)?;
            asm.test(al, al)?;
            asm.jne(submitted)?;
            asm.lea_at(rdx, message)?;
            asm.call(log)?;
            asm.set_label(&mut submitted)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        });
        let taking = sample.function(|asm| {
            take(asm)?;
            asm.ret()
        });
        let consumer = sample.function(|asm| {
            asm.sub(rsp, 0x68)?;
            asm.lea(rcx, ptr(rsp + 0x20))?;
            if inline {
                take(asm)?;
            } else {
                asm.call(taking)?;
            }
            asm.add(rsp, 0x68)?;
            asm.ret()
        });
        let methods = [[other; 8].as_slice(), &[consumer]].concat();
        let table = sample.table(TASK_MANAGER, 0, &[], &methods);
        (sample, [submit, table, consumer])
    }

    #[test]
    fn a_task_reaches_the_manager_through_whatever_fields_hold_it() {
        let saved: Submit = |asm, manager| {
            let mut free = asm.create_label();
            asm.mov(qword_ptr(rsp + 0x10), rbx)?;
            asm.mov(qword_ptr(rsp + 0x18), rsi)?;
            asm.push(rdi)?;
            asm.sub(rsp, 0x60)?;
            asm.mov(edi, r8d)?;
            asm.mov(rsi, rdx)?;
            asm.mov(rbx, rcx)?;
            asm.mov(r9, qword_ptr(rcx + manager + 0x10))?;
            asm.test(r9, r9)?;
            asm.je(free)?;
            asm.lock().inc(dword_ptr(r9 + 8))?;
            asm.set_label(&mut free)?;
            asm.mov(rcx, qword_ptr(rbx + manager))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.mov(r8d, edi)?;
            asm.mov(rdx, rsi)?;
            asm.call(qword_ptr(rax + 0x40))?;
            asm.mov(al, 1)?;
            asm.add(rsp, 0x60)?;
            asm.pop(rdi)?;
            asm.ret()
        };
        let forwarded: Submit = |asm, manager| {
            asm.mov(rax, qword_ptr(rcx + manager + 0x10))?;
            asm.mov(r9d, 1)?;
            asm.lock().xadd(dword_ptr(rax + 8), r9d)?;
            asm.mov(rcx, qword_ptr(rcx + manager))?;
            asm.mov(r10, qword_ptr(rcx))?;
            asm.jmp(qword_ptr(r10 + 0x40))
        };
        let unowned: Submit = |asm, manager| {
            asm.mov(rcx, qword_ptr(rcx + manager))?;
            asm.mov(r10, qword_ptr(rcx))?;
            asm.jmp(qword_ptr(r10 + 0x40))
        };
        let msvc: Take = |asm| {
            let mut empty = asm.create_label();
            asm.push(rsi)?;
            asm.push(rbx)?;
            asm.sub(rsp, 0x28)?;
            asm.mov(rsi, rcx)?;
            asm.mov(rbx, rdx)?;
            asm.mov(qword_ptr(rcx + 56), 0)?;
            asm.mov(rcx, qword_ptr(rdx + 56))?;
            asm.test(rcx, rcx)?;
            asm.je(empty)?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.mov(rdx, rsi)?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(qword_ptr(rsi + 56), rax)?;
            asm.mov(rcx, qword_ptr(rbx + 56))?;
            asm.test(rcx, rcx)?;
            asm.je(empty)?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.cmp(rcx, rbx)?;
            asm.setne(dl)?;
            asm.call(qword_ptr(rax + 0x20))?;
            asm.mov(qword_ptr(rbx + 56), 0)?;
            asm.set_label(&mut empty)?;
            asm.add(rsp, 0x28)?;
            asm.pop(rbx)?;
            asm.pop(rsi)
        };
        let tagged: Take = |asm| {
            let mut empty = asm.create_label();
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rbx, rdx)?;
            asm.mov(rax, qword_ptr(rdx + 24))?;
            asm.mov(qword_ptr(rcx + 24), rax)?;
            asm.test(rax, rax)?;
            asm.je(empty)?;
            asm.and(rax, -4)?;
            asm.call(qword_ptr(rax + 16))?;
            asm.mov(rax, qword_ptr(rbx + 24))?;
            asm.and(rax, -4)?;
            asm.mov(rcx, rbx)?;
            asm.call(qword_ptr(rax + 24))?;
            asm.mov(qword_ptr(rbx + 24), 0)?;
            asm.set_label(&mut empty)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)
        };
        let nothing: Take = |asm| asm.mov(qword_ptr(rcx + 56), 0);
        for (submit, manager, take, inline, abi) in [
            (saved, 0x20, msvc, true, ContinuationAbi::Msvc),
            (saved, 0x120, msvc, false, ContinuationAbi::Msvc),
            (forwarded, 0x30, tagged, true, ContinuationAbi::Tagged),
            (forwarded, 0x120, tagged, false, ContinuationAbi::Tagged),
        ] {
            let (sample, [submit, table, consumer]) = queued(submit, manager, take, inline);
            let image = sample.image();
            let found = submit_task(&image).unwrap();
            let expected = TaskQueue {
                submit: submit as usize,
                manager: manager as usize,
                table: table as usize,
                consumer: consumer as usize,
                abi,
            };
            assert_eq!(task_queue(&image, found).unwrap(), expected);
        }
        let (sample, _) = queued(unowned, 0x20, msvc, true);
        assert!(submit_task(&sample.image()).is_err());
        let (sample, [submit, ..]) = queued(saved, 0x20, nothing, true);
        assert!(task_queue(&sample.image(), submit as usize).is_err());
    }
}
