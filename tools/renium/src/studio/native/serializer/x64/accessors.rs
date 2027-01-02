//! What a reflection descriptor's methods do with a property or function: the
//! object they hand the work on to, and what they hand it.
use super::engine::only;
use super::flow::{Call, Kind, Trace, Value, not_followed, trace};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::collections::BTreeSet;

const HOLDER: Value = Value::Argument(0);
const FIRST: Value = Value::Argument(1);
const SECOND: Value = Value::Argument(2);

/// A call of a function in the table of an object that a field points to.
struct Bound<'a> {
    field: usize,
    slot: usize,
    call: Call<'a>,
}

fn offset(at: i64) -> Option<usize> {
    usize::try_from(at).ok().filter(|at| at % 8 == 0)
}

fn bound(trace: &Trace) -> Vec<Bound<'_>> {
    trace
        .calls()
        .filter_map(|call| {
            let receiver = &call.arguments[0];
            Some(Bound {
                field: offset(receiver.field_of(&HOLDER)?).filter(|field| *field != 0)?,
                slot: offset(call.target.field_of(&receiver.load(8))?)?,
                call,
            })
        })
        .collect()
}

/// How far into the object at `base` an address points, null aside.
fn part(value: &Value, base: &Value) -> Option<i64> {
    let mut parts = value
        .choices()
        .filter(|value| **value != Value::Const(0))
        .map(Value::split);
    let (object, at) = parts.next()?;
    (object == *base && parts.all(|part| part == (object.clone(), at))).then_some(at)
}

fn framed(value: &Value) -> bool {
    matches!(value, Value::Frame(_))
}

fn returned(trace: &Trace) -> Vec<&Value> {
    trace
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            Kind::Return(value) => Some(value),
            _ => None,
        })
        .collect()
}

/// Whether every way back gives the caller its own storage: as it is, or as a
/// function answered that it was handed to.
fn answers_in(trace: &Trace, output: &Value) -> bool {
    let filled = |value: &Value| {
        trace
            .calls()
            .any(|call| *value == Value::Result(call.at) && call.arguments[..2].contains(output))
    };
    let answers = returned(trace);
    let ends_in_call = trace.events.iter().any(|event| {
        matches!(&event.kind, Kind::Call { arguments, tail: true, .. }
            if arguments[..2].contains(output))
    });
    (ends_in_call || !answers.is_empty())
        && answers
            .into_iter()
            .all(|value| value == output || filled(value))
}

fn traced<'a>(
    image: &'a PeImage<'_>,
    table: usize,
) -> impl Iterator<Item = (usize, usize, Trace)> + 'a {
    image
        .methods(table)
        .into_iter()
        .enumerate()
        .filter_map(|(slot, method)| {
            Some((
                slot * 8,
                method,
                trace(image, method as u64, &not_followed)?,
            ))
        })
}

/// How a property is read and set as text.
#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct TextCodec {
    /// Where the descriptor keeps the object that knows the property.
    pub(crate) binding: usize,
    pub(crate) getter: (usize, usize),
    pub(crate) setter: (usize, usize),
    /// The slot in that object's table the getter uses.
    pub(crate) bound_getter: usize,
    pub(crate) settable: bool,
}

/// A descriptor whose property has a text form says so with one method; the
/// next two, declared with it, read the property as text and set it from text.
pub(crate) fn text_codec(image: &PeImage<'_>, table: usize) -> Result<TextCodec> {
    let methods = image.methods(table);
    let followed = |method: usize| trace(image, method as u64, &not_followed);
    let found = methods.windows(3).enumerate().filter_map(|(slot, three)| {
        let has_text = followed(three[0])?;
        let says_yes = has_text
            .events
            .iter()
            .all(|event| matches!(event.kind, Kind::Return(Value::Const(1))));
        if !says_yes || has_text.events.is_empty() {
            return None;
        }
        let getter = followed(three[1])?;
        let (binding, bound_getter) = only("read property", property_reads(&getter)).ok()?;
        answers_in(&getter, &FIRST).then_some(())?;
        let settable = followed(three[2]).is_some_and(|setter| {
            only("written property", property_writes(&setter))
                .is_ok_and(|(field, _)| field == binding)
        });
        Some(TextCodec {
            binding,
            getter: ((slot + 1) * 8, three[1]),
            setter: ((slot + 2) * 8, three[2]),
            bound_getter,
            settable,
        })
    });
    only("text form of this property", found)
}

/// The bound calls of a method (descriptor, output, instance) that read the
/// instance, as (field, slot).
fn property_reads(getter: &Trace) -> Vec<(usize, usize)> {
    bound(getter)
        .iter()
        .filter(|read| {
            let to = &read.call.arguments[1];
            part(to, &SECOND).is_some()
                || (framed(to) || *to == FIRST) && part(&read.call.arguments[2], &SECOND).is_some()
        })
        .map(|read| (read.field, read.slot))
        .collect()
}

/// The bound calls of a method (descriptor, instance, text) that hand the
/// instance a value that was made from the text.
fn property_writes(setter: &Trace) -> Vec<(usize, usize)> {
    // A short string holds its characters itself, a long one points at them.
    let text = |value: &Value| {
        value
            .choices()
            .all(|value| *value == SECOND || *value == SECOND.load(8))
    };
    let parsed = |before: usize| {
        setter
            .calls()
            .filter(|call| call.index < before && call.target.constant().is_some())
            .any(|call| {
                let [first, second, third, ..] = call.arguments else {
                    return false;
                };
                text(first) && framed(second)
                    || first.field_of(&HOLDER).is_some() && text(second) && framed(third)
            })
    };
    bound(setter)
        .iter()
        .filter(|write| {
            part(&write.call.arguments[1], &FIRST).is_some()
                && framed(&write.call.arguments[2])
                && parsed(write.call.index)
        })
        .map(|write| (write.field, write.slot))
        .collect()
}

/// How a descriptor copies its property from one instance to another: the
/// field of the bound object, and its slots that read and write.
pub(crate) fn property_copy(image: &PeImage<'_>, table: usize) -> Result<(usize, usize, usize)> {
    let instance = |value: &Value| part(value, &FIRST).is_some() || part(value, &SECOND).is_some();
    let copies = traced(image, table).filter_map(|(_, _, method)| {
        let calls = bound(&method);
        let [read, write] = &calls[..] else {
            return None;
        };
        (read.field == write.field
            && framed(&read.call.arguments[1])
            && instance(&read.call.arguments[2])
            && instance(&write.call.arguments[1])
            && read.call.arguments[1] == write.call.arguments[2])
            .then_some((read.field, read.slot, write.slot))
    });
    only("method that copies this property", copies)
}

/// The method (binding, output, instance) of a bound object that has a member
/// function of the instance fill the output: slot, method and the field with
/// that function.
pub(crate) fn output_reader(image: &PeImage<'_>, table: usize) -> Result<(usize, usize, usize)> {
    let readers = traced(image, table).filter_map(|(slot, method, trace)| {
        let members = trace.calls().filter_map(|call| {
            let field = offset(call.target.field_of(&HOLDER)?).filter(|field| *field != 0)?;
            (part(&call.arguments[0], &SECOND).is_some() && call.arguments[1] == FIRST)
                .then_some(field)
        });
        let member = only("member function", members).ok()?;
        answers_in(&trace, &FIRST).then_some((slot, method, member))
    });
    only("method that reads into an output", readers)
}

/// The member function a method (binding, instance, ..) of a bound object
/// hands the instance to, as the field with that function and the part of the
/// instance, when it does nothing else.
fn forwards_instance(trace: &Trace) -> Option<(usize, usize, Call<'_>)> {
    let mut calls = trace.calls();
    let (call, None) = (calls.next()?, calls.next()) else {
        return None;
    };
    let field = offset(call.target.field_of(&HOLDER)?).filter(|field| *field != 0)?;
    let adjustment = usize::try_from(part(&call.arguments[0], &FIRST)?).ok()?;
    Some((field, adjustment, call))
}

/// The fields of a bound object with a member function that may read a number.
pub(crate) fn member_functions(image: &PeImage<'_>, table: usize) -> BTreeSet<(usize, usize)> {
    traced(image, table)
        .filter_map(|(_, _, method)| {
            forwards_instance(&method).map(|(field, adjustment, _)| (field, adjustment))
        })
        .collect()
}

/// The field with the member function that sets a number this many bytes wide.
pub(crate) fn number_setter(
    image: &PeImage<'_>,
    table: usize,
    width: usize,
) -> Result<(usize, usize)> {
    let setters = traced(image, table).filter_map(|(_, _, method)| {
        let (field, adjustment, call) = forwards_instance(&method)?;
        (call.arguments[1] == SECOND.load(width)).then_some((field, adjustment))
    });
    only("number setter", setters)
}

/// The field of the object, and its width, that this function answers with.
pub(crate) fn number_field(image: &PeImage<'_>, getter: usize) -> Option<(usize, usize)> {
    let trace = trace(image, getter as u64, &not_followed)?;
    let answers = trace.events.iter().map(|event| match &event.kind {
        Kind::Return(value @ Value::Load(_, width @ (1 | 4 | 8))) => {
            Some((usize::try_from(value.field_of(&HOLDER)?).ok()?, *width))
        }
        _ => None,
    });
    only("number", answers.collect::<Option<BTreeSet<_>>>()?).ok()
}

/// How a descriptor of a method that takes a number and answers with a string
/// calls it for Luau: the invoking method and the field with the function.
pub(crate) fn string_invoker(image: &PeImage<'_>, table: usize) -> Result<(usize, usize)> {
    let invokers = traced(image, table).filter_map(|(_, method, trace)| {
        let fields = trace.calls().filter_map(|call| {
            let field = offset(call.target.field_of(&HOLDER)?).filter(|field| *field != 0)?;
            let output = &call.arguments[1];
            let answered = trace.calls().any(|later| {
                later.index > call.index
                    && later.arguments[0] == SECOND
                    && later.arguments[1] == *output
            });
            (framed(output) && call.arguments[0] == member_receiver(field) && answered)
                .then_some(field)
        });
        Some((method, only("member function", fields).ok()?))
    });
    only("method that calls this function for Luau", invokers)
}

/// The instance as a member function pointer at `field` wants it: MSVC keeps
/// a 32-bit adjustment after the function.
fn member_receiver(field: usize) -> Value {
    FIRST.add(&HOLDER.plus(field as i64 + 8).load(4))
}

/// The slot of the method that calls a function without arguments or result.
pub(crate) fn plain_invoker(image: &PeImage<'_>, table: usize) -> Result<(usize, usize)> {
    let luau = |value: &Value| value.mentions(&SECOND) || value.mentions(&Value::Argument(3));
    let invokers = traced(image, table).filter_map(|(slot, method, trace)| {
        let mut calls = trace.calls();
        let (call, None) = (calls.next()?, calls.next()) else {
            return None;
        };
        offset(call.target.field_of(&HOLDER)?).filter(|field| *field != 0)?;
        let uses_luau = trace.events.iter().any(|event| match &event.kind {
            Kind::Call { arguments, .. } => arguments[..2].iter().any(luau),
            Kind::Write { address, value, .. } => luau(address) || luau(value),
            Kind::Decision { left, right, .. } => luau(left) || luau(right),
            Kind::Return(value) => luau(value),
        });
        (!uses_luau && call.arguments[0].mentions(&FIRST)).then_some((slot, method))
    });
    only("method that calls this function", invokers)
}

/// The only function this one calls, when it calls that directly.
pub(crate) fn single_callee(image: &PeImage<'_>, function: usize) -> Result<usize> {
    let trace =
        trace(image, function as u64, &not_followed).context("The function cannot be followed")?;
    let targets = trace
        .calls()
        .map(|call| call.target.constant().map(|target| target as usize))
        .collect::<Option<BTreeSet<_>>>()
        .context("The function calls through a pointer")?;
    only("called function", targets)
}

/// Every pointer in an object that its methods use, with the bits they keep.
pub(crate) fn pointer_fields(image: &PeImage<'_>, table: usize) -> BTreeSet<(usize, usize)> {
    let found = RefCell::new(BTreeSet::new());
    let field = |value: &Value| {
        matches!(value, Value::Load(_, 8))
            .then(|| value.field_of(&HOLDER))?
            .and_then(offset)
            .filter(|field| (8..=65520).contains(field))
    };
    for (_, _, trace) in traced(image, table) {
        for value in trace.values() {
            value.comes_from(&|value| {
                let used = match value {
                    Value::Masked(inner, mask) => field(inner).map(|at| (at, *mask as usize)),
                    value => field(value).map(|at| (at, usize::MAX)),
                };
                found.borrow_mut().extend(used);
                false
            });
        }
    }
    found.into_inner()
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    type Method = fn(&mut CodeAssembler, u64) -> Built;

    const NOTHING: Method = |asm, _| asm.ret();
    const YES: Method = |asm, _| {
        asm.mov(al, 1)?;
        asm.ret()
    };

    /// A table with these methods; each may call one other function.
    fn table(sample: &mut Sample, methods: &[Method]) -> usize {
        let other = sample.function(|asm| {
            asm.mov(rax, qword_ptr(rcx))?;
            asm.ret()
        });
        let methods = methods
            .iter()
            .map(|method| sample.function(|asm| method(asm, other)))
            .collect::<Vec<_>>();
        sample.table(".?AV?$Descriptor@VThing@RBX@@@@", 0, &[], &methods) as usize
    }

    #[test]
    fn a_function_without_arguments_is_called_on_any_part_of_the_instance() {
        let forms: [(&str, Method); 4] = [
            ("the instance itself", |asm, _| {
                asm.mov(rax, qword_ptr(rcx + 0xb0))?;
                asm.mov(rcx, rdx)?;
                asm.jmp(rax)
            }),
            ("a part at an adjustment", |asm, _| {
                asm.sub(rsp, 0x28)?;
                asm.movsxd(r9, dword_ptr(rcx + 0xb8))?;
                asm.mov(rax, qword_ptr(rcx + 0xb0))?;
                asm.lea(rcx, ptr(rdx + r9))?;
                asm.call(rax)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            }),
            ("a virtual base", |asm, _| {
                asm.sub(rsp, 0x28)?;
                asm.movups(xmm1, xmmword_ptr(rcx + 0xb0))?;
                asm.movsxd(r10, dword_ptr(rcx + 0xbc))?;
                asm.movsxd(r11, dword_ptr(rcx + 0xb8))?;
                asm.mov(rax, qword_ptr(rdx + 0xc0))?;
                asm.movsxd(r9, dword_ptr(r10 + rax))?;
                asm.add(r9, rdx)?;
                asm.lea(rcx, ptr(r9 + r11 + 0xc0))?;
                asm.movq(rax, xmm1)?;
                asm.call(rax)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            }),
            ("a pointer read last", |asm, _| {
                asm.push(rbx)?;
                asm.sub(rsp, 0x20)?;
                asm.mov(rbx, rcx)?;
                asm.mov(rcx, rdx)?;
                asm.call(qword_ptr(rbx + 0xb0))?;
                asm.add(rsp, 0x20)?;
                asm.pop(rbx)?;
                asm.ret()
            }),
        ];
        // Another method hands Luau's state on, so it is not the one.
        let for_luau: Method = |asm, _| {
            asm.mov(rax, qword_ptr(rcx + 0xb0))?;
            asm.mov(rcx, rdx)?;
            asm.mov(rdx, r8)?;
            asm.jmp(rax)
        };
        for (name, form) in forms {
            let mut sample = Sample::new();
            let table = table(&mut sample, &[NOTHING, for_luau, form]);
            let image = sample.image();
            let (slot, method) = plain_invoker(&image, table).expect(name);
            assert_eq!((slot, method), (16, image.methods(table)[2]), "{name}");
        }
    }

    #[test]
    fn a_text_form_is_the_getter_and_setter_behind_the_method_that_says_yes() {
        // (descriptor, output, instance)
        let getters: [(&str, Method); 2] = [
            ("answers with what the bound object filled", |asm, _| {
                asm.mov(rcx, qword_ptr(rcx + 0xb8))?;
                asm.mov(rax, qword_ptr(rcx))?;
                asm.jmp(qword_ptr(rax + 0x18))
            }),
            ("turns the value into text", |asm, other| {
                asm.push(rbx)?;
                asm.sub(rsp, 0x40)?;
                asm.mov(rbx, rdx)?;
                asm.mov(rcx, qword_ptr(rcx + 0xb8))?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.mov(rax, qword_ptr(rcx))?;
                asm.call(qword_ptr(rax + 0x18))?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.mov(rcx, rbx)?;
                asm.call(other)?;
                asm.mov(rax, rbx)?;
                asm.add(rsp, 0x40)?;
                asm.pop(rbx)?;
                asm.ret()
            }),
        ];
        // (descriptor, instance, text)
        let setter: Method = |asm, other| {
            let mut out = asm.create_label();
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x48)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rsi, rdx)?;
            asm.mov(rcx, r8)?;
            asm.cmp(qword_ptr(r8 + 0x18), 0xf)?;
            asm.cmova(rcx, qword_ptr(r8))?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.call(other)?;
            asm.test(al, al)?;
            asm.je(out)?;
            asm.mov(rcx, qword_ptr(rbx + 0xb8))?;
            asm.mov(rdx, rsi)?;
            asm.lea(r8, ptr(rsp + 0x20))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 0x20))?;
            asm.set_label(&mut out)?;
            asm.add(rsp, 0x48)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        for (name, getter) in getters {
            for (setter, settable) in [(setter, true), (NOTHING, false)] {
                let mut sample = Sample::new();
                let table = table(&mut sample, &[YES, NOTHING, YES, getter, setter, YES]);
                let image = sample.image();
                let methods = image.methods(table);
                let expected = TextCodec {
                    binding: 0xb8,
                    getter: (24, methods[3]),
                    setter: (32, methods[4]),
                    bound_getter: 0x18,
                    settable,
                };
                assert_eq!(text_codec(&image, table).expect(name), expected, "{name}");
            }
        }
    }

    #[test]
    fn what_a_bound_object_does_is_seen_from_the_instance() {
        let mut sample = Sample::new();
        // (descriptor, from, to): reads one instance and writes the other.
        let copy: Method = |asm, _| {
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x48)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rsi, r8)?;
            asm.mov(r8, rdx)?;
            asm.mov(rcx, qword_ptr(rcx + 0xb0))?;
            asm.lea(rdx, ptr(rsp + 0x20))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(rcx, qword_ptr(rbx + 0xb0))?;
            asm.lea(r8, ptr(rsp + 0x20))?;
            asm.mov(rdx, rsi)?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 0x10))?;
            asm.add(rsp, 0x48)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let descriptor = table(&mut sample, &[NOTHING, copy]);
        // (binding, output, instance): a member function fills the output.
        let reader: Method = |asm, _| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rax, qword_ptr(rcx + 0x10))?;
            asm.mov(rcx, r8)?;
            asm.mov(rbx, rdx)?;
            asm.call(rax)?;
            asm.mov(rax, rbx)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        // (binding, instance, number)
        let setter: Method = |asm, _| {
            asm.mov(rax, qword_ptr(rcx + 0x20))?;
            asm.lea(rcx, ptr(rdx + 0x40))?;
            asm.mov(edx, dword_ptr(r8))?;
            asm.jmp(rax)
        };
        let binding = table(&mut sample, &[reader, NOTHING, setter]);
        let number = sample.function(|asm| {
            asm.mov(eax, dword_ptr(rcx + 0x7c))?;
            asm.ret()
        });
        // (descriptor, instance, Luau): what the function made goes to Luau.
        let invokers: [Method; 2] = [
            |asm, other| {
                asm.push(rbx)?;
                asm.sub(rsp, 0x50)?;
                asm.mov(rbx, r8)?;
                asm.movsxd(r9, dword_ptr(rcx + 0xb8))?;
                asm.mov(rax, qword_ptr(rcx + 0xb0))?;
                asm.lea(rcx, ptr(rdx + r9))?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.call(rax)?;
                asm.mov(rcx, rbx)?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.call(other)?;
                asm.add(rsp, 0x50)?;
                asm.pop(rbx)?;
                asm.ret()
            },
            |asm, other| {
                asm.push(rbx)?;
                asm.sub(rsp, 0x50)?;
                asm.mov(rbx, r8)?;
                asm.movups(xmm1, xmmword_ptr(rcx + 0xb0))?;
                asm.movdqa(xmm0, xmm1)?;
                asm.psrldq(xmm0, 8)?;
                asm.movd(eax, xmm0)?;
                asm.movsxd(rcx, eax)?;
                asm.add(rcx, rdx)?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.movq(rax, xmm1)?;
                asm.call(rax)?;
                asm.lea(rdx, ptr(rsp + 0x20))?;
                asm.mov(rcx, rbx)?;
                asm.call(other)?;
                asm.add(rsp, 0x50)?;
                asm.pop(rbx)?;
                asm.ret()
            },
        ];
        let described = invokers.map(|invoker| table(&mut sample, &[NOTHING, invoker]));
        let image = sample.image();
        assert_eq!(property_copy(&image, descriptor).unwrap(), (0xb0, 8, 0x10));
        let first = image.methods(binding)[0];
        assert_eq!(output_reader(&image, binding).unwrap(), (0, first, 0x10));
        assert_eq!(number_setter(&image, binding, 4).unwrap(), (0x20, 0x40));
        assert!(number_setter(&image, binding, 8).is_err());
        assert_eq!(
            member_functions(&image, binding),
            BTreeSet::from([(0x20, 0x40)])
        );
        assert_eq!(number_field(&image, number as usize), Some((0x7c, 4)));
        for described in described {
            let invoker = image.methods(described)[1];
            assert_eq!(string_invoker(&image, described).unwrap(), (invoker, 0xb0));
        }
    }
}
