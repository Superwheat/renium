//! The functions that build instances from a place's bytes, found by how a
//! stream, a target and a flag travel from the DataModel's loader down to the
//! reader that creates each instance.
use super::engine::only;
use super::flow::{Kind, Trace, Value, not_followed, trace, trace_given};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::cell::Cell;
use std::collections::BTreeMap;

#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct FactoryTrace {
    pub(crate) lookup: usize,
    /// Where the instance's creator returns to.
    pub(crate) origin: usize,
    pub(crate) intern_name: usize,
    pub(crate) instance_reader: usize,
    /// How much of a creation context the reader looks at.
    pub(crate) context_bytes: usize,
}

#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct LoaderTrace {
    pub(crate) loader: usize,
    pub(crate) reader: usize,
    pub(crate) instance_offset: usize,
    pub(crate) factory: FactoryTrace,
}

pub(crate) fn loader(image: &PeImage<'_>) -> Result<LoaderTrace> {
    let instance_readers = image.users_of_all(&["Unrecognized class %s"]);
    let readers = image.callers(&instance_readers);
    let loaders = image.callers(
        &readers
            .iter()
            .map(|(_, reader)| *reader)
            .collect::<Vec<_>>(),
    );
    let loaders = loaders
        .into_iter()
        .filter(|(reader, loader)| forwards_to_reader(image, *loader, *reader))
        .map(|(reader, loader)| (loader, reader))
        .collect::<BTreeMap<_, _>>();
    let (loader, reader, instance_offset) = only(
        "loader of a DataModel's place",
        image
            .callers(&loaders.keys().copied().collect::<Vec<_>>())
            .into_iter()
            .filter_map(|(loader, adapter)| {
                Some((
                    loader,
                    loaders[&loader],
                    loaded_part(image, adapter, loader)?,
                ))
            }),
    )?;
    let model = image.vtable(".?AVDataModel@RBX@@")?;
    anyhow::ensure!(
        image
            .bases(model)
            .context("The DataModel's class hierarchy is unreadable")?
            .iter()
            .any(|base| base.kind == ".?AVInstance@RBX@@"
                && !base.indirect
                && base.offset == instance_offset),
        "Studio loads a place into offset 0x{instance_offset:X}, which is not the DataModel's instance"
    );
    let factory = only(
        "creator of an instance that is read",
        readers
            .iter()
            .filter(|(_, caller)| *caller == reader)
            .filter_map(|(instance_reader, _)| factory(image, *instance_reader)),
    )?;
    Ok(LoaderTrace {
        loader,
        reader,
        instance_offset,
        factory,
    })
}

/// Where in the DataModel the target is that this function hands to `loader`
/// with its own context and stream, a flag its boolean leaves out, and null.
fn loaded_part(image: &PeImage<'_>, adapter: usize, loader: usize) -> Option<usize> {
    const BOOLEAN: usize = 3;
    const EXTRA: usize = 5;
    const EXTRA_FLAGS: u64 = 0x100;
    const FLAG: u64 = 4;
    let handed = |boolean: u64| {
        let trace = trace_given(image, adapter as u64, &not_followed, &|value| match value {
            Value::Argument(BOOLEAN) => Some(boolean),
            Value::Argument(EXTRA) => Some(EXTRA_FLAGS),
            _ => None,
        })?;
        let calls = trace
            .calls()
            .filter(|call| *call.target == Value::Const(loader as u64))
            .collect::<Vec<_>>();
        let [call] = calls[..] else {
            return None;
        };
        let [context, stream, target, flags, output, ..] = call.arguments else {
            return None;
        };
        let forwarded = *context == Value::Argument(0)
            && *stream == Value::Argument(1)
            && *output == Value::Const(0);
        // A null DataModel stays null.
        let parts = target
            .choices()
            .filter(|value| **value != Value::Const(0))
            .map(|value| value.split())
            .collect::<Vec<_>>();
        match parts[..] {
            [(Value::Argument(2), offset)] if forwarded => {
                Some((usize::try_from(offset).ok()?, flags.constant()?))
            }
            _ => None,
        }
    };
    let ((offset, without), (same, with)) = (handed(1)?, handed(0)?);
    (offset == same && [0, EXTRA_FLAGS].contains(&without) && with == without | FLAG)
        .then_some(offset)
}

/// Whether this function hands its context, stream, target and flags to
/// `reader`, with empty limits, and looks at whether the result is an error.
fn forwards_to_reader(image: &PeImage<'_>, loader: usize, reader: usize) -> bool {
    const FAILED: i64 = 40;
    let zero = Value::Const(0);
    let Some(trace) = trace(image, loader as u64, &not_followed) else {
        return false;
    };
    trace.calls().any(|call| {
        let (Value::Const(target), [result @ Value::Frame(_), passed @ ..]) =
            (call.target, call.arguments)
        else {
            return false;
        };
        let empty = |limits: &Value| {
            matches!(limits, Value::Frame(_))
                && limits != result
                && [0, 8]
                    .iter()
                    .all(|at| trace.stored(call.index, &limits.plus(*at)) == Some(&zero))
        };
        let failed = result.plus(FAILED).load(1);
        *target == reader as u64
            && passed.len() >= 11
            && passed[..3] == [0, 1, 2].map(Value::Argument)
            && [3, 4, 7, 8].iter().all(|at| passed[*at] == zero)
            && passed[5] == Value::Argument(3)
            && passed[6] == Value::Argument(4)
            && empty(&passed[9])
            && passed[10] == Value::Argument(5)
            && trace.events[call.index..].iter().any(|event| {
                matches!(&event.kind, Kind::Decision { left, right, .. }
                    if *left == failed && (*right == zero || right == left))
            })
    })
}

/// The result this value may be, the function that returned it, and what that
/// was handed first.
fn returned_by<'a>(trace: &'a Trace, value: &'a Value) -> Option<(&'a Value, usize, &'a Value)> {
    value.choices().find_map(|value| {
        let call = trace
            .calls()
            .find(|call| *value == Value::Result(call.at))?;
        Some((value, call.target.constant()? as usize, &call.arguments[0]))
    })
}

/// How this function creates the instance it reads: it interns the class
/// name, looks its creator up, and calls that with a place for the result, its
/// own context and true.
fn factory(image: &PeImage<'_>, instance_reader: usize) -> Option<FactoryTrace> {
    const CONTEXT: Value = Value::Argument(1);
    const LARGEST_CONTEXT: i64 = 512;
    // Renium hands over a context of zeroes, so every field the reader looks at
    // has to be a pointer it leaves alone when it is null.
    let null = |address: &Value| address.constant().is_some_and(|at| at < 0x1000);
    let used = Cell::new(8i64);
    let sound = Cell::new(true);
    let known = |value: &Value| {
        let Value::Load(address, size) = value else {
            return None;
        };
        match address.split() {
            (CONTEXT, at) => {
                sound.set(
                    sound.get() && *size == 8 && at % 8 == 0 && (0..LARGEST_CONTEXT).contains(&at),
                );
                used.set(used.get().max(at + 8));
                Some(0)
            }
            _ => {
                sound.set(sound.get() && !null(address));
                None
            }
        }
    };
    let trace = trace_given(image, instance_reader as u64, &not_followed, &known)?;
    let created = trace.calls().filter_map(|call| {
        let [creator, Value::Frame(_), context, flag, ..] = call.arguments else {
            return None;
        };
        let (creator, lookup, name) = returned_by(&trace, creator)?;
        let (_, intern_name, text) = returned_by(&trace, name)?;
        (call.target.may_be(&creator.load(8).load(8))
            && *context == CONTEXT
            && *flag == Value::Const(1)
            && matches!(text, Value::Frame(_)))
        .then_some((lookup, intern_name, image.after(call.at as usize)?))
    });
    let (lookup, intern_name, origin) = only("creator call", created).ok()?;
    let writes = trace.events.iter().any(|event| {
        matches!(&event.kind, Kind::Write { address, .. }
            if null(address) || address.split().0 == CONTEXT)
    });
    (sound.get() && !writes).then_some(FactoryTrace {
        lookup,
        origin,
        intern_name,
        instance_reader,
        context_bytes: used.get() as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const INSTANCE: usize = 0x1a8;

    type Adapt = fn(&mut CodeAssembler, u64) -> Built;
    type Load = fn(&mut CodeAssembler, u64) -> Built;
    /// Reads a name, interns it, looks its creator up and says when it is unknown.
    type Read = fn(&mut CodeAssembler, [u64; 5]) -> Built;

    fn place_loader(adapt: Adapt, load: Load, read: Read) -> (Sample, [u64; 5]) {
        let mut sample = Sample::new();
        let unknown = sample.text("Unrecognized class %s");
        let [name, intern, lookup, log] = sample.others();
        let instances = sample.function(|asm| read(asm, [name, intern, lookup, log, unknown]));
        let reader = sample.function(|asm| {
            asm.sub(rsp, 0x28)?;
            asm.call(instances)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        });
        let loader = sample.function(|asm| load(asm, reader));
        sample.function(|asm| {
            asm.xor(r9d, r9d)?;
            asm.jmp(loader)
        });
        sample.function(|asm| adapt(asm, loader));
        let bases = [(".?AVInstance@RBX@@", INSTANCE)];
        sample.table(".?AVDataModel@RBX@@", 0, &bases, &[log]);
        (sample, [loader, reader, instances, lookup, intern])
    }

    #[test]
    fn a_place_is_followed_from_the_model_to_the_creator_of_each_instance() {
        let chosen: Adapt = |asm, loader| {
            asm.sub(rsp, 0x38)?;
            asm.xor(eax, eax)?;
            asm.lea(r10, ptr(r8 + INSTANCE as i32))?;
            asm.test(r8, r8)?;
            asm.cmove(r10, rax)?;
            asm.mov(eax, dword_ptr(rsp + 0x68))?;
            asm.mov(r11d, eax)?;
            asm.or(r11d, 4)?;
            asm.test(r9b, r9b)?;
            asm.cmove(eax, r11d)?;
            asm.mov(qword_ptr(rsp + 0x20), 0)?;
            asm.mov(r8, r10)?;
            asm.mov(r9d, eax)?;
            asm.call(loader)?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let computed: Adapt = |asm, loader| {
            let mut null = asm.create_label();
            asm.sub(rsp, 0x38)?;
            asm.movzx(r10d, r9b)?;
            asm.xor(r10d, 1)?;
            asm.shl(r10d, 2)?;
            asm.mov(r9d, r10d)?;
            asm.xor(eax, eax)?;
            asm.mov(qword_ptr(rsp + 0x20), rax)?;
            asm.test(r8, r8)?;
            asm.je(null)?;
            asm.lea(rax, ptr(r8 + INSTANCE as i32))?;
            asm.set_label(&mut null)?;
            asm.mov(r8, rax)?;
            asm.call(loader)?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let whole_model: Adapt = |asm, loader| {
            asm.sub(rsp, 0x38)?;
            asm.movzx(r9d, r9b)?;
            asm.xor(r9d, 1)?;
            asm.shl(r9d, 2)?;
            asm.mov(qword_ptr(rsp + 0x20), 0)?;
            asm.call(loader)?;
            asm.add(rsp, 0x38)?;
            asm.ret()
        };
        let one_by_one: Load = |asm, reader| {
            let mut loaded = asm.create_label();
            asm.sub(rsp, 0xc8)?;
            asm.mov(rax, qword_ptr(rsp + 0xf8))?;
            asm.mov(qword_ptr(rsp + 0x58), rax)?;
            asm.xor(eax, eax)?;
            asm.lea(r10, ptr(rsp + 0x60))?;
            for zero in [0x20, 0x28, 0x40, 0x48, 0x60, 0x68] {
                asm.mov(qword_ptr(rsp + zero), rax)?;
            }
            asm.mov(qword_ptr(rsp + 0x50), r10)?;
            asm.mov(r10, qword_ptr(rsp + 0xf0))?;
            asm.mov(qword_ptr(rsp + 0x38), r10)?;
            asm.mov(dword_ptr(rsp + 0x30), r9d)?;
            asm.mov(r9, r8)?;
            asm.mov(r8, rdx)?;
            asm.mov(rdx, rcx)?;
            asm.lea(rcx, ptr(rsp + 0x70))?;
            asm.call(reader)?;
            asm.cmp(byte_ptr(rsp + 0x98), 0)?;
            asm.je(loaded)?;
            asm.xor(eax, eax)?;
            asm.set_label(&mut loaded)?;
            asm.add(rsp, 0xc8)?;
            asm.ret()
        };
        let in_pairs: Load = |asm, reader| {
            let mut loaded = asm.create_label();
            asm.mov(r11, rsp)?;
            asm.sub(rsp, 0xc8)?;
            asm.xorps(xmm0, xmm0)?;
            for zeroes in [0x20, 0x40, 0x60] {
                asm.movups(xmmword_ptr(rsp + zeroes), xmm0)?;
            }
            asm.lea(rax, ptr(r11 - 0x68))?;
            asm.mov(qword_ptr(rsp + 0x50), rax)?;
            asm.mov(rax, qword_ptr(r11 + 0x30))?;
            asm.mov(qword_ptr(rsp + 0x58), rax)?;
            asm.mov(rax, qword_ptr(r11 + 0x28))?;
            asm.mov(qword_ptr(rsp + 0x38), rax)?;
            asm.mov(dword_ptr(rsp + 0x30), r9d)?;
            asm.mov(r9, r8)?;
            asm.mov(r8, rdx)?;
            asm.mov(rdx, rcx)?;
            asm.lea(rcx, ptr(r11 - 0x58))?;
            asm.call(reader)?;
            asm.movzx(eax, byte_ptr(rsp + 0x98))?;
            asm.test(al, al)?;
            asm.jne(loaded)?;
            asm.nop()?;
            asm.set_label(&mut loaded)?;
            asm.add(rsp, 0xc8)?;
            asm.ret()
        };
        let saved: Read = |asm, [name, intern, lookup, log, unknown]| {
            let [mut unnamed, mut done] = [(); 2].map(|()| asm.create_label());
            asm.push(rbx)?;
            asm.sub(rsp, 0x50)?;
            asm.mov(rbx, rdx)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(name)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(intern)?;
            asm.mov(rcx, rax)?;
            asm.call(lookup)?;
            asm.test(rax, rax)?;
            asm.je(unnamed)?;
            asm.mov(r9d, 1)?;
            asm.mov(r8, rbx)?;
            asm.lea(rdx, ptr(rsp + 0x28))?;
            asm.mov(rcx, rax)?;
            asm.mov(rax, qword_ptr(rax))?;
            asm.call(qword_ptr(rax))?;
            asm.mov(rcx, qword_ptr(rbx + 0x20))?;
            asm.test(rcx, rcx)?;
            asm.je(done)?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 8))?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x50)?;
            asm.pop(rbx)?;
            asm.ret()?;
            asm.set_label(&mut unnamed)?;
            asm.lea_at(rcx, unknown)?;
            asm.call(log)?;
            asm.jmp(done)
        };
        let spilled: Read = |asm, [name, intern, lookup, log, unknown]| {
            let [mut known, mut done] = [(); 2].map(|()| asm.create_label());
            asm.mov(qword_ptr(rsp + 0x10), rdx)?;
            asm.sub(rsp, 0x58)?;
            asm.mov(rax, qword_ptr(rdx + 0x20))?;
            asm.mov(qword_ptr(rsp + 0x48), rax)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(name)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(intern)?;
            asm.mov(rcx, rax)?;
            asm.call(lookup)?;
            asm.test(rax, rax)?;
            asm.jne(known)?;
            asm.lea_at(rcx, unknown)?;
            asm.call(log)?;
            asm.xor(eax, eax)?;
            asm.set_label(&mut known)?;
            asm.test(rax, rax)?;
            asm.je(done)?;
            asm.mov(r10, qword_ptr(rax))?;
            asm.mov(r8, qword_ptr(rsp + 0x68))?;
            asm.lea(rdx, ptr(rsp + 0x28))?;
            asm.mov(rcx, rax)?;
            asm.mov(r9b, 1)?;
            asm.call(qword_ptr(r10))?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x58)?;
            asm.ret()
        };
        let follows_null: Read = |asm, [name, intern, lookup, _, unknown]| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x50)?;
            asm.mov(rbx, rdx)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(name)?;
            asm.lea(rcx, ptr(rsp + 0x30))?;
            asm.call(intern)?;
            asm.mov(rcx, rax)?;
            asm.call(lookup)?;
            asm.mov(r9d, 1)?;
            asm.mov(r8, rbx)?;
            asm.lea(rdx, ptr(rsp + 0x28))?;
            asm.mov(rcx, rax)?;
            asm.mov(rax, qword_ptr(rax))?;
            asm.call(qword_ptr(rax))?;
            asm.mov(rcx, qword_ptr(rbx + 0x20))?;
            asm.mov(rcx, qword_ptr(rcx + 8))?;
            asm.lea_at(rax, unknown)?;
            asm.add(rsp, 0x50)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        for (adapt, load, read) in [
            (chosen, one_by_one, saved),
            (computed, in_pairs, spilled),
            (chosen, in_pairs, saved),
        ] {
            let (sample, functions) = place_loader(adapt, load, read);
            let functions = functions.map(|function| function as usize);
            let [expected, reader, instance_reader, lookup, intern_name] = functions;
            let found = loader(&sample.image()).unwrap();
            let origin = found.factory.origin;
            assert_eq!(sample.image().function_of(origin), Some(instance_reader));
            assert_eq!(
                found,
                LoaderTrace {
                    loader: expected,
                    reader,
                    instance_offset: INSTANCE,
                    factory: FactoryTrace {
                        lookup,
                        origin,
                        intern_name,
                        instance_reader,
                        context_bytes: 0x28,
                    },
                }
            );
        }
        for (adapt, read) in [(whole_model, saved), (chosen, follows_null)] {
            assert!(loader(&place_loader(adapt, one_by_one, read).0.image()).is_err());
        }
    }
}
