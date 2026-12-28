//! Engine signals: how a listener is added to the DataModel's own signal and
//! taken off again, and how an ObjectValue tells its listeners.
use anyhow::{Context, Result};
use std::collections::BTreeSet;

use super::engine::only;
use super::flow::{Kind, Trace, Value, not_followed, trace};
use super::image::PeImage;
use super::reflection::registration;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct ObservationTrace {
    pub(crate) signal_offset: usize,
    pub(crate) ensure: usize,
    pub(crate) allocate: usize,
    pub(crate) append: usize,
    pub(crate) append_abi: AppendAbi,
    pub(crate) disconnect: usize,
    pub(crate) assign: usize,
    pub(crate) functions: Vec<usize>,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
#[repr(u32)]
pub(crate) enum AppendAbi {
    Node = 0,
    Connection = 1,
}

/// The listener Renium builds itself: a counted node of this size with its
/// weak count, invoker, next node, tagged payload and signal at these fields.
const NODE_SIZE: u64 = 0x48;
const WEAK: i64 = 4;
const INVOKER: i64 = 8;
const NEXT: i64 = 0x10;
const PAYLOAD: i64 = 0x18;
const SIGNAL: i64 = 0x20;
const CALLBACK: i64 = 0x28;

const SET_ENABLED: &str = ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AX_N@Z$0A@";
pub(crate) const RELAY: &str =
    ".?AV?$EventDesc@VObjectValue@RBX@@$$A6AXV?$shared_ptr@VInstance@RBX@@@std@@@Z";

fn traced(image: &PeImage<'_>, function: usize) -> Result<Trace> {
    trace(image, function as u64, &not_followed)
        .with_context(|| format!("Studio's function at 0x{function:X} cannot be followed"))
}

/// A node made and handed to a signal of the object `model` points to.
struct Added {
    index: usize,
    model: Value,
    offset: i64,
    node: Value,
    output: Option<Value>,
    append: usize,
}

fn additions(image: &PeImage<'_>, trace: &Trace) -> Vec<Added> {
    trace
        .calls()
        .filter_map(|call| {
            let append = call.target.constant()? as usize;
            let (model, offset) = call.arguments[0].source()?.split();
            let (node, output) = match (&call.arguments[1], &call.arguments[2]) {
                (output @ Value::Frame(_), node @ Value::Result(_)) => (node, Some(output)),
                (node @ Value::Result(_), _) => (node, None),
                _ => return None,
            };
            let stored = |field| trace.stored(call.index, &node.plus(field));
            let invoker = stored(INVOKER)?.constant()? as usize;
            ((0x100..0x2000).contains(&offset)
                && image.is_executable(invoker)
                && stored(WEAK) == Some(&Value::Const(1))
                && stored(NEXT) == Some(&Value::Const(0))
                && stored(PAYLOAD) == Some(&Value::Const(0))
                && stored(SIGNAL) == Some(&call.arguments[0]))
            .then(|| Added {
                index: call.index,
                model,
                offset,
                node: node.clone(),
                output: output.cloned(),
                append,
            })
        })
        .collect()
}

/// ChangeHistoryService listens to its DataModel while it is enabled: one of
/// the functions behind SetEnabled adds that listener and another removes it.
pub(crate) fn observation(image: &PeImage<'_>) -> Result<ObservationTrace> {
    let member = registration(image, "ChangeHistoryService", "SetEnabled")?;
    anyhow::ensure!(
        member.kind.starts_with(SET_ENABLED),
        "Studio SetEnabled signature changed: {}",
        member.kind
    );
    let set_enabled = member.function(image)?;
    let service = Value::Argument(0);
    let switched = traced(image, set_enabled)?
        .calls()
        .filter(|call| call.arguments[0] == service)
        .filter_map(|call| call.target.constant())
        .map(|target| target as usize)
        .filter(|target| image.is_executable(*target))
        .collect::<BTreeSet<_>>();
    let mut found = Vec::new();
    for &attach in &switched {
        let attached = traced(image, attach)?;
        for added in additions(image, &attached) {
            found.push((
                attach,
                contract(image, &attached, &added, &switched, attach)?,
            ));
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "Studio's history adds {} listeners to its DataModel",
        found.len()
    );
    let (attach, mut trace) = found.remove(0);
    trace.functions.extend([set_enabled, attach]);
    Ok(trace)
}

fn contract(
    image: &PeImage<'_>,
    attached: &Trace,
    added: &Added,
    switched: &BTreeSet<usize>,
    attach: usize,
) -> Result<ObservationTrace> {
    let named = |target: &Value| target.constant().map(|target| target as usize);
    let signal = added.model.plus(added.offset);
    let ensure = attached
        .calls()
        .filter(|call| call.index < added.index && call.arguments[0] == signal)
        .filter_map(|call| named(call.target))
        .next_back()
        .context("Studio does not prepare the signal it adds to")?;
    let allocate = attached
        .calls()
        .find(|call| Value::Result(call.at) == added.node)
        .filter(|call| call.arguments[0] == Value::Const(NODE_SIZE))
        .and_then(|call| named(call.target))
        .context("Studio's signal node has another size")?;
    let invoker = attached
        .stored(added.index, &added.node.plus(INVOKER))
        .and_then(named)
        .context("Studio's signal node has no invoker")?;
    let append_abi = match added.output {
        Some(_) => AppendAbi::Connection,
        None => AppendAbi::Node,
    };
    if append_abi == AppendAbi::Connection {
        anyhow::ensure!(
            returns_connection(&traced(image, added.append)?),
            "Signal append connection ownership changed"
        );
    }
    anyhow::ensure!(
        hands_over_shared_instance(&traced(image, invoker)?),
        "Signal callback ownership ABI changed"
    );
    // The connection goes into a field of the service, after the one there is
    // disconnected; disabling the service disconnects that field too.
    let holds_node = |index: usize, value: &Value| match &added.output {
        Some(output) => value == output,
        // Where no node could be made, the connection stays empty.
        None => {
            let kept = attached.events[added.index..index]
                .iter()
                .filter_map(|event| match &event.kind {
                    Kind::Write {
                        address,
                        value: kept,
                        ..
                    } if address == value => Some(kept),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            matches!(value, Value::Frame(_))
                && kept.contains(&added.node)
                && kept
                    .iter()
                    .all(|kept| [&added.node, &Value::Const(0)].contains(kept))
        }
    };
    let field =
        |value: &Value| matches!(value.split(), (Value::Argument(0), 1..)).then(|| value.clone());
    let mut kept = BTreeSet::new();
    for call in attached.calls().filter(|call| call.index > added.index) {
        if let (Some(assign), Some(connection)) = (named(call.target), field(&call.arguments[0]))
            && holds_node(call.index, &call.arguments[1])
            && image.is_executable(assign)
            && takes_over(&traced(image, assign)?)
        {
            kept.insert((assign, connection));
        }
    }
    anyhow::ensure!(
        kept.len() == 1,
        "Studio keeps the listener's connection in {} ways",
        kept.len()
    );
    let (assign, connection) = kept.into_iter().next().unwrap();
    let replaced = attached
        .calls()
        .filter(|call| call.index > added.index && call.arguments[0] == connection)
        .filter_map(|call| named(call.target))
        .collect::<BTreeSet<_>>();
    let mut disconnects = BTreeSet::new();
    for &detach in switched.iter().filter(|function| **function != attach) {
        disconnects.extend(
            traced(image, detach)?
                .calls()
                .filter(|call| call.arguments[0] == connection)
                .filter_map(|call| named(call.target))
                .filter(|target| replaced.contains(target))
                .map(|disconnect| (disconnect, detach)),
        );
    }
    let (disconnect, detach) = only("way to disconnect a listener", disconnects)?;
    Ok(ObservationTrace {
        signal_offset: added.offset as usize,
        ensure,
        allocate,
        append: added.append,
        append_abi,
        disconnect,
        assign,
        functions: vec![
            detach,
            ensure,
            allocate,
            added.append,
            disconnect,
            assign,
            invoker,
        ],
    })
}

/// The overload that returns a connection owns the weak reference the other
/// one leaves to its caller: whatever way it stores the node in its output,
/// it takes one with it.
fn returns_connection(trace: &Trace) -> bool {
    let (signal, output, node) = (Value::Argument(0), Value::Argument(1), Value::Argument(2));
    let steps = trace
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            Kind::Write { address, value, .. } if *address == output => Some(Some(*value == node)),
            Kind::Write {
                address,
                size: 4,
                atomic: true,
                ..
            } if *address == node.plus(WEAK) => Some(None),
            _ => None,
        })
        .collect::<Vec<_>>();
    !steps.is_empty()
        && steps
            .chunks(2)
            .all(|pair| matches!(pair, [Some(true), None] | [None, Some(true)]))
        && trace.locked().any(|address| *address == node)
        && trace.events.iter().any(|event| {
            matches!(&event.kind, Kind::Write { address, value, .. }
                if *address == signal.plus(8) && *value == node)
        })
        && trace.events.iter().all(|event| match &event.kind {
            Kind::Return(value) => *value == output,
            _ => true,
        })
}

/// Whether the invoker calls the node's callback with a shared Instance it
/// owns and lets go of the one it was handed.
fn hands_over_shared_instance(trace: &Trace) -> bool {
    let (node, handed) = (Value::Argument(0), Value::Argument(1));
    let shared = [handed.load(8), handed.plus(8).load(8)];
    trace.calls().any(|call| {
        let pair = &call.arguments[1];
        *call.target == node.plus(CALLBACK).load(8)
            && matches!(pair, Value::Frame(_))
            && [0, 8]
                .iter()
                .zip(&shared)
                .all(|(at, value)| trace.stored(call.index, &pair.plus(*at)) == Some(value))
    }) && trace.locked().any(|address| *address == shared[1].plus(8))
}

/// Whether the function stores what its second argument points at in its first.
fn takes_over(trace: &Trace) -> bool {
    trace.events.iter().any(|event| {
        matches!(&event.kind, Kind::Write { address, size: 8, value, .. }
            if *address == Value::Argument(0) && *value == Value::Argument(1).load(8))
    })
}

#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct RelayTrace {
    pub(crate) vtable: usize,
    pub(crate) slot: usize,
    pub(crate) invoker: usize,
    pub(crate) member_field: usize,
    pub(crate) fire: usize,
}

/// The method of ObjectValue.Changed's descriptor that fires the signal in the
/// instance's field the descriptor names, with a shared Instance by address.
pub(crate) fn relay(image: &PeImage<'_>) -> Result<RelayTrace> {
    let member = registration(image, "ObjectValue", "Changed")?;
    anyhow::ensure!(
        member.kind.starts_with(RELAY),
        "ObjectValue.Changed has another signature: {}",
        member.kind
    );
    let vtable = member.table;
    let fires = image
        .methods(vtable)
        .into_iter()
        .enumerate()
        .filter_map(|(slot, invoker)| {
            let trace = trace(image, invoker as u64, &not_followed)?;
            let fires = trace
                .calls()
                .filter_map(|call| {
                    let (member_field, fire) =
                        fired(&trace, call.index, call.arguments).zip(call.target.constant())?;
                    Some(RelayTrace {
                        vtable,
                        slot,
                        invoker,
                        member_field,
                        fire: fire as usize,
                    })
                })
                .collect::<Vec<_>>();
            Some(fires)
        })
        .flatten();
    only("ObjectValue.Changed relay", fires)
}

/// The descriptor's field with the signal's offset in the instance, when this
/// call hands that signal a shared Instance.
fn fired(trace: &Trace, index: usize, arguments: &[Value]) -> Option<usize> {
    let Value::Sum(left, right) = &arguments[0] else {
        return None;
    };
    let (descriptor, instance) = (Value::Argument(0), Value::Argument(1));
    let offset = match (**left == instance, **right == instance) {
        (true, false) => right,
        (false, true) => left,
        _ => return None,
    };
    let field = match &**offset {
        Value::Load(_, 4) => offset.field_of(&descriptor)?,
        _ => return None,
    };
    let pair = &arguments[1];
    let stored = |at| trace.stored(index, &pair.plus(at));
    let (value, owner) = (stored(0)?, stored(8)?);
    (matches!(pair, Value::Frame(_))
        && (0x20..0x400).contains(&field)
        && field % 4 == 0
        && value.choices().all(
            |value| matches!(value, Value::Load(from, 8) if owner.may_be(&from.plus(8).load(8))),
        ))
    .then_some(field as usize)
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const MODEL_SIGNAL: i32 = 0x758;
    const CONNECTION: i32 = 0x58;

    /// Adds the node in `rdi` to the signal in `rcx`, and leaves the address of
    /// the connection in `rsi`.
    type Append = fn(&mut CodeAssembler, u64) -> Built;
    type Function = fn(&mut CodeAssembler) -> Built;
    /// Hands the value in `r8` to the function that fires a signal.
    type Fire = fn(&mut CodeAssembler, u64) -> Built;

    fn listening(append: Function, added: Append, invoker: Function) -> (Sample, [usize; 6]) {
        let mut sample = Sample::new();
        let [ensure, allocate, disconnect, callback] = sample.others();
        let append = sample.function(append);
        let invoker = sample.function(invoker);
        let assign = sample.function(|asm| {
            asm.mov(rax, qword_ptr(rdx))?;
            asm.mov(qword_ptr(rdx), 0)?;
            asm.mov(qword_ptr(rcx), rax)?;
            asm.mov(rax, rcx)?;
            asm.ret()
        });
        let attach = sample.function(|asm| {
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.push(rdi)?;
            asm.sub(rsp, 0x40)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rsi, qword_ptr(rcx + 0x40))?;
            asm.lea(rcx, ptr(rsi + MODEL_SIGNAL))?;
            asm.call(ensure)?;
            asm.mov(ecx, NODE_SIZE as i32)?;
            asm.call(allocate)?;
            asm.mov(rdi, rax)?;
            asm.mov(dword_ptr(rdi), 1)?;
            asm.mov(dword_ptr(rdi + 4), 1)?;
            asm.lea_at(rax, invoker)?;
            asm.mov(qword_ptr(rdi + 8), rax)?;
            asm.xorps(xmm0, xmm0)?;
            asm.movups(xmmword_ptr(rdi + 0x10), xmm0)?;
            asm.mov(rcx, qword_ptr(rsi + MODEL_SIGNAL))?;
            asm.mov(qword_ptr(rdi + 0x20), rcx)?;
            asm.lea_at(rax, callback)?;
            asm.mov(qword_ptr(rdi + 0x28), rax)?;
            asm.mov(qword_ptr(rdi + 0x30), rbx)?;
            added(asm, append)?;
            asm.lea(rcx, ptr(rbx + CONNECTION))?;
            asm.call(disconnect)?;
            asm.mov(rdx, rsi)?;
            asm.lea(rcx, ptr(rbx + CONNECTION))?;
            asm.call(assign)?;
            asm.add(rsp, 0x40)?;
            asm.pop(rdi)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let detach = sample.function(|asm| {
            asm.add(rcx, CONNECTION)?;
            asm.jmp(disconnect)
        });
        let set_enabled = sample.function(|asm| {
            let mut off = asm.create_label();
            asm.test(dl, dl)?;
            asm.je(off)?;
            asm.jmp(attach)?;
            asm.set_label(&mut off)?;
            asm.jmp(detach)
        });
        sample.table(".?AVChangeHistoryService@RBX@@", 0, &[], &[callback]);
        let kind = format!("{SET_ENABLED}@Reflection@RBX@@");
        sample.member("SetEnabled", &kind, &[callback], set_enabled);
        let functions = [ensure, allocate, append, disconnect, assign, set_enabled];
        (sample, functions.map(|function| function as usize))
    }

    #[test]
    fn a_listener_is_added_as_the_history_service_does() {
        // (signal, node) or (signal, connection, node)
        let node_only: Function = |asm| {
            asm.mov(rax, qword_ptr(rcx + 8))?;
            asm.mov(qword_ptr(rdx + 0x10), rax)?;
            asm.lock().inc(dword_ptr(rdx))?;
            asm.mov(qword_ptr(rcx + 8), rdx)?;
            asm.ret()
        };
        let connecting: Function = |asm| {
            asm.mov(rax, qword_ptr(rcx + 8))?;
            asm.mov(qword_ptr(r8 + 0x10), rax)?;
            asm.lock().inc(dword_ptr(r8))?;
            asm.mov(qword_ptr(rcx + 8), r8)?;
            asm.mov(rax, rdx)?;
            asm.mov(r9d, 1)?;
            asm.lock().xadd(dword_ptr(r8 + 4), r9d)?;
            asm.mov(qword_ptr(rdx), r8)?;
            asm.ret()
        };
        let borrowing: Function = |asm| {
            asm.lock().inc(dword_ptr(r8))?;
            asm.mov(qword_ptr(rcx + 8), r8)?;
            asm.mov(qword_ptr(rdx), r8)?;
            asm.mov(rax, rdx)?;
            asm.ret()
        };
        let kept: Append = |asm, append| {
            let [mut unmade, mut kept] = [(); 2].map(|()| asm.create_label());
            asm.test(rdi, rdi)?;
            asm.je(unmade)?;
            asm.mov(rdx, rdi)?;
            asm.call(append)?;
            asm.mov(qword_ptr(rsp + 0x30), rdi)?;
            asm.lock().inc(dword_ptr(rdi + 4))?;
            asm.jmp(kept)?;
            asm.set_label(&mut unmade)?;
            asm.xor(edx, edx)?;
            asm.call(append)?;
            asm.mov(qword_ptr(rsp + 0x30), 0)?;
            asm.set_label(&mut kept)?;
            asm.lea(rsi, ptr(rsp + 0x30))
        };
        let answered: Append = |asm, append| {
            asm.mov(r8, rdi)?;
            asm.lea(rdx, ptr(rsp + 0x30))?;
            asm.mov(rsi, rdx)?;
            asm.call(append)
        };
        let shares: Function = |asm| {
            let [mut free, mut done] = [(); 2].map(|()| asm.create_label());
            asm.push(rbx)?;
            asm.sub(rsp, 0x30)?;
            asm.mov(rax, qword_ptr(rdx))?;
            asm.mov(rbx, qword_ptr(rdx + 8))?;
            asm.mov(qword_ptr(rsp + 0x20), rax)?;
            asm.mov(qword_ptr(rsp + 0x28), rbx)?;
            asm.test(rbx, rbx)?;
            asm.je(free)?;
            asm.lock().inc(dword_ptr(rbx + 8))?;
            asm.set_label(&mut free)?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.mov(rax, qword_ptr(rcx + 0x28))?;
            asm.mov(rcx, qword_ptr(rcx + 0x30))?;
            asm.call(rax)?;
            asm.test(rbx, rbx)?;
            asm.je(done)?;
            asm.or(eax, -1)?;
            asm.lock().xadd(dword_ptr(rbx + 8), eax)?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x30)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let moves_on: Function = |asm| {
            asm.sub(rsp, 0x38)?;
            asm.movups(xmm0, xmmword_ptr(rdx))?;
            asm.movaps(xmmword_ptr(rsp + 0x20), xmm0)?;
            asm.mov(rax, qword_ptr(rdx + 8))?;
            asm.lock().inc(dword_ptr(rax + 8))?;
            asm.mov(r8, rcx)?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.mov(rcx, qword_ptr(r8 + 0x30))?;
            asm.call(qword_ptr(r8 + 0x28))?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let passes_through: Function = |asm| {
            asm.mov(rax, qword_ptr(rcx + 0x28))?;
            asm.mov(rcx, qword_ptr(rcx + 0x30))?;
            asm.jmp(rax)
        };
        for (append, added, invoker, abi) in [
            (node_only, kept, shares, AppendAbi::Node),
            (connecting, answered, moves_on, AppendAbi::Connection),
        ] {
            let (sample, functions) = listening(append, added, invoker);
            let [ensure, allocate, append, disconnect, assign, set_enabled] = functions;
            let found = observation(&sample.image()).unwrap();
            assert_eq!(found.signal_offset, MODEL_SIGNAL as usize);
            assert_eq!(found.append_abi, abi);
            assert_eq!(
                [
                    found.ensure,
                    found.allocate,
                    found.append,
                    found.disconnect,
                    found.assign
                ],
                [ensure, allocate, append, disconnect, assign]
            );
            assert!(found.functions.contains(&set_enabled));
        }
        for (append, added, invoker) in [
            (borrowing, answered, shares),
            (node_only, kept, passes_through),
        ] {
            let (sample, _) = listening(append, added, invoker);
            assert!(observation(&sample.image()).is_err());
        }
    }

    #[test]
    fn a_value_tells_its_listeners_through_the_signal_its_descriptor_names() {
        let summed: Fire = |asm, fire| {
            asm.sub(rsp, 0x38)?;
            asm.movsxd(rax, dword_ptr(rcx + 0x90))?;
            asm.add(rax, rdx)?;
            asm.mov(r9, qword_ptr(r8))?;
            asm.mov(qword_ptr(rsp + 0x20), r9)?;
            asm.mov(r9, qword_ptr(r8 + 8))?;
            asm.mov(qword_ptr(rsp + 0x28), r9)?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.mov(rcx, rax)?;
            asm.call(fire)?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let addressed: Fire = |asm, fire| {
            asm.sub(rsp, 0x38)?;
            asm.movups(xmm0, xmmword_ptr(r8))?;
            asm.mov(eax, dword_ptr(rcx + 0x90))?;
            asm.movaps(xmmword_ptr(rsp + 0x20), xmm0)?;
            asm.lea(rcx, ptr(rax + rdx))?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.call(fire)?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let borrowed: Fire = |asm, fire| {
            asm.movsxd(rax, dword_ptr(rcx + 0x90))?;
            asm.lea(rcx, ptr(rax + rdx))?;
            asm.mov(rdx, r8)?;
            asm.jmp(fire)
        };
        for (invoke, found) in [(summed, true), (addressed, true), (borrowed, false)] {
            let mut sample = Sample::new();
            let [fire, other] = sample.others();
            let invoker = sample.function(|asm| invoke(asm, fire));
            let bases = [(".?AVInstance@RBX@@", 0)];
            sample.table(".?AVObjectValue@RBX@@", 0, &bases, &[other]);
            sample.member("Changed", RELAY, &[other, other, invoker], other);
            let relay = relay(&sample.image());
            if !found {
                assert!(relay.is_err());
                continue;
            }
            let relay = relay.unwrap();
            assert_eq!(
                (relay.slot, relay.invoker, relay.member_field, relay.fire),
                (2, invoker as usize, 0x90, fire as usize)
            );
        }
    }
}
