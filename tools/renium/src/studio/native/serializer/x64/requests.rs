//! How DataModel.HttpPostAsync sends its request and reads the answer, found
//! by where its three texts go and what becomes of the response.
use super::engine::only;
use super::flow::{Call, Code, Kind, Trace, Value, not_followed, trace};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::collections::BTreeSet;

#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(crate) struct PostTrace {
    pub(crate) constructor: usize,
    pub(crate) send: usize,
    pub(crate) destructor: usize,
    /// The slots of a response that answer with its size and its bytes, and
    /// the slot of an error that says what it is.
    pub(crate) size: usize,
    pub(crate) data: usize,
    pub(crate) what: usize,
}

pub(crate) fn post(image: &PeImage<'_>, member: usize) -> Result<PostTrace> {
    let posts = takers(image, member)
        .into_iter()
        .filter_map(|(function, texts)| {
            let trace = trace(image, function as u64, &not_followed)?;
            let sent = sent(&trace, &texts);
            (!sent.is_empty()).then(|| (sent, answers(image, &trace)))
        })
        .collect::<Vec<_>>();
    let sent = posts.iter().flat_map(|(sent, _)| sent).copied();
    let (constructor, send, destructor) = only("request with the body", sent)?;
    let answers = posts.iter().flat_map(|(_, answers)| answers).copied();
    let (size, data, what) = only("reader of the answer", answers)?;
    for function in [constructor, send, destructor] {
        image.require_executable_rva(function)?;
    }
    Ok(PostTrace {
        constructor,
        send,
        destructor,
        size,
        data,
        what,
    })
}

/// The member, which takes the address, the body and its type after the
/// DataModel, and the functions it hands all three on to, each with the
/// arguments they come in.
fn takers(image: &PeImage<'_>, member: usize) -> Vec<(usize, [Value; 3])> {
    let texts = [1, 2, 3].map(Value::Argument);
    let mut takers = vec![(member, texts.clone())];
    if let Some(trace) = trace(image, member as u64, &not_followed) {
        takers.extend(trace.calls().filter_map(|call| {
            let handed = |text: &Value| {
                let is_text = |argument: &Value| {
                    argument == text || trace.stored(call.index, argument) == Some(&text.load(8))
                };
                call.arguments.iter().position(is_text).map(Value::Argument)
            };
            let [address, body, kind] = texts.each_ref().map(handed);
            let function = call.target.constant()? as usize;
            Some((function, [address?, body?, kind?]))
        }));
    }
    takers
}

/// How the byte string lies in memory that this function hands to the callable
/// it is given and then empties: where its size, its room and its text are, and
/// how much room it has in itself, as Renium's part in Studio writes that down.
pub(crate) fn answer(code: &dyn Code, function: u64) -> Option<u32> {
    const CALLABLE: Value = Value::Argument(0);
    const TEXT: Value = Value::Argument(1);
    const OPERATIONS: i64 = 24;
    const TAGS: u64 = 7;
    let empties = |_, arguments: &[Value], _| arguments.first() == Some(&TEXT);
    let trace = trace(code, function, &empties)?;
    let operations = CALLABLE.plus(OPERATIONS).load(8).masked(!TAGS);
    let runs = trace.calls().find(|call| {
        call.target.source() == Some(&operations) && call.arguments.get(1) == Some(&TEXT)
    })?;
    let left = trace.events[runs.index..].iter().filter_map(|event| {
        let Kind::Write {
            address,
            size,
            value: Value::Const(value),
            ..
        } = &event.kind
        else {
            return None;
        };
        let (object, at) = address.split();
        (object == TEXT).then_some((*size, *value, at))
    });
    let left = left
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let [(1, 0, text), (8, 0, size), (8, room, capacity)] = left[..] else {
        return None;
    };
    let places = [size, capacity, text, i64::try_from(room).ok()?];
    let fits = places.iter().all(|place| (0..64).contains(place));
    let [size, capacity, text, room] = places.map(|place| place as u32);
    fits.then_some(2 | size << 2 | capacity << 8 | text << 14 | room << 20)
}

/// The functions that make a request with the address, send it with the body
/// and its type, and destroy it. Whether to compress the body depends on its
/// length, and the callback takes the answer.
fn sent(trace: &Trace, [address, body, kind]: &[Value; 3]) -> Vec<(usize, usize, usize)> {
    let (no, yes) = (Value::Const(0), Value::Const(1));
    let measured = trace.events.iter().any(|event| {
        matches!(&event.kind, Kind::Decision { left: length @ Value::Load(_, 8), .. }
            if length.field_of(body).is_some_and(|at| at > 0))
    });
    if !measured {
        return Vec::new();
    }
    let target = |call: &Call<'_>| call.target.constant().map(|target| target as usize);
    let sends = trace.calls().filter_map(|send| {
        let [
            request @ Value::Frame(_),
            first,
            second,
            _,
            Value::Frame(_),
            off,
            on,
            ..,
        ] = send.arguments
        else {
            return None;
        };
        let of_request = |call: &Call<'_>| call.arguments[0] == *request;
        let made = trace
            .calls()
            .take_while(|call| call.index < send.index)
            .find(|call| {
                of_request(call) && call.arguments[1] == *address && call.arguments[3] == no
            })?;
        let gone = trace
            .calls()
            .find(|call| call.index > send.index && of_request(call))?;
        ([first, second, off, on] == [body, kind, &no, &yes]).then_some((
            target(&made)?,
            target(&send)?,
            target(&gone)?,
        ))
    });
    sends.collect()
}

/// What the callbacks a function makes read of the answer.
fn answers(image: &PeImage<'_>, trace: &Trace) -> Vec<(usize, usize, usize)> {
    trace
        .values()
        .filter_map(Value::constant)
        .filter(|at| image.is_executable(*at as usize))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|callback| reads_answer(image, callback))
        .collect()
}

/// The slots a callback (response, error, ..) reads the texts through that it
/// answers with: the response's size and bytes, and what the error is. It may
/// hand the response on to who makes the text of it.
fn reads_answer(image: &PeImage<'_>, callback: u64) -> Option<(usize, usize, usize)> {
    let handed =
        |_, arguments: &[Value], depth| depth == 0 && arguments.contains(&Value::Argument(0));
    let trace = trace(image, callback, &handed)?;
    let answered = |value: &Value, object: &Value| {
        value.choices().find_map(|value| {
            let call = trace
                .calls()
                .find(|call| *value == Value::Result(call.at))?;
            let slot = call.target.field_of(&object.load(8))?;
            (call.arguments[0] == *object).then_some(usize::try_from(slot).ok()?)
        })
    };
    let (response, error) = (Value::Argument(0).load(8), Value::Argument(1));
    let texts = || {
        trace.calls().filter_map(|call| match call.arguments {
            [Value::Frame(_), text, size, ..] => Some((text, size)),
            _ => None,
        })
    };
    let bytes = texts()
        .filter_map(|(text, size)| Some((answered(size, &response)?, answered(text, &response)?)));
    let (size, data) = only("text of a response", bytes).ok()?;
    let said = texts().filter_map(|(text, _)| answered(text, &error));
    Some((size, data, only("text of an error", said).ok()?))
}

/// The table of the error a refused request ends in, its destructor, and where
/// it keeps the response: the destructor lets go of nothing else it shares.
pub(crate) fn status_error(image: &PeImage<'_>) -> Result<(usize, usize, usize)> {
    const COUNTS: usize = 8;
    let table = image.vtable(".?AVhttp_status_error@RBX@@")?;
    let destroy = image
        .pointer(table)
        .context("The error has no destructor")?;
    let object = Value::Argument(0);
    let trace = trace(image, destroy as u64, &|_, arguments, depth| {
        depth < 3 && arguments[0].mentions(&object)
    })
    .context("The error's destructor cannot be followed")?;
    let shared = trace
        .locked()
        .filter_map(|count| usize::try_from(count.split().0.field_of(&object)?).ok())
        .filter_map(|counts| counts.checked_sub(COUNTS));
    Ok((table, destroy, only("response an error keeps", shared)?))
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    type Send = fn(&mut CodeAssembler, [u64; 4]) -> Built;
    type Read = fn(&mut CodeAssembler, u64) -> Built;

    #[test]
    fn an_answer_is_what_the_callable_is_handed_and_what_is_emptied_then() {
        // (callable, text): where the callable's own part starts, whether the
        // text is emptied right there, and what it is left with.
        let layout = |operations: i32, inline: bool, room: i32, size: bool| {
            let mut sample = Sample::new();
            let empty = move |asm: &mut CodeAssembler| {
                if size {
                    asm.mov(qword_ptr(rbx + 0x10), 0)?;
                }
                asm.mov(qword_ptr(rbx + 0x18), room)?;
                asm.mov(byte_ptr(rbx), 0)
            };
            let empties = sample.function(|asm| {
                asm.push(rbx)?;
                asm.mov(rbx, rcx)?;
                empty(asm)?;
                asm.pop(rbx)?;
                asm.ret()
            });
            let runs = sample.function(|asm| {
                let mut none = asm.create_label();
                asm.push(rbx)?;
                asm.sub(rsp, 0x20)?;
                asm.mov(rbx, rdx)?;
                asm.mov(rax, qword_ptr(rcx + 0x18))?;
                asm.test(rax, -8)?;
                asm.je(none)?;
                asm.and(rax, -8)?;
                asm.call(qword_ptr(rax + operations))?;
                if inline {
                    empty(asm)?;
                } else {
                    asm.mov(rcx, rbx)?;
                    asm.call(empties)?;
                }
                asm.set_label(&mut none)?;
                asm.add(rsp, 0x20)?;
                asm.pop(rbx)?;
                asm.ret()
            });
            answer(&sample.image(), runs)
        };
        // The size at 16, the room at 24, the text at 0 and room for 15.
        let expected = Some(2 | 16 << 2 | 24 << 8 | 15 << 20);
        assert_eq!(layout(0, false, 15, true), expected);
        assert_eq!(layout(0, true, 15, true), expected);
        assert_ne!(layout(0, true, 31, true), expected);
        assert_eq!(layout(0, true, 15, false), None);
        assert_eq!(layout(8, true, 15, true), None);
    }

    #[test]
    fn a_request_is_followed_from_its_texts_to_its_answer() {
        // (context, address, body, type): the constructor, sender and
        // destructor of a request, and what reads the answer.
        let from_stack: Send = |asm, [make, send, destroy, read]| {
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.sub(rsp, 0x198)?;
            asm.mov(rbx, r8)?;
            asm.mov(rsi, r9)?;
            asm.xor(r9d, r9d)?;
            asm.xor(r8d, r8d)?;
            asm.lea(rcx, ptr(rsp + 0x80))?;
            asm.call(make)?;
            asm.lea_at(rax, read)?;
            asm.mov(qword_ptr(rsp + 0x58), rax)?;
            asm.cmp(qword_ptr(rbx + 0x10), 0x100)?;
            asm.seta(r9b)?;
            asm.mov(byte_ptr(rsp + 0x30), 1)?;
            asm.mov(byte_ptr(rsp + 0x28), 0)?;
            asm.lea(rax, ptr(rsp + 0x40))?;
            asm.mov(qword_ptr(rsp + 0x20), rax)?;
            asm.mov(r8, rsi)?;
            asm.mov(rdx, rbx)?;
            asm.lea(rcx, ptr(rsp + 0x80))?;
            asm.call(send)?;
            asm.lea(rcx, ptr(rsp + 0x80))?;
            asm.call(destroy)?;
            asm.add(rsp, 0x198)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let from_frame: Send = |asm, [make, send, destroy, read]| {
            let mut short = asm.create_label();
            asm.push(rbp)?;
            asm.push(rsi)?;
            asm.push(rdi)?;
            asm.mov(rbp, rsp)?;
            asm.sub(rsp, 0x150)?;
            asm.mov(rsi, r8)?;
            asm.mov(rdi, r9)?;
            asm.lea(rcx, ptr(rbp - 0xc0))?;
            asm.mov(r8d, 2)?;
            asm.mov(r9d, 0)?;
            asm.call(make)?;
            asm.lea_at(rax, read)?;
            asm.mov(qword_ptr(rbp - 0x108), rax)?;
            asm.mov(rax, qword_ptr(rsi + 0x10))?;
            asm.xor(r9d, r9d)?;
            asm.cmp(rax, 0x400)?;
            asm.jbe(short)?;
            asm.mov(r9d, 1)?;
            asm.set_label(&mut short)?;
            asm.mov(eax, 1)?;
            asm.mov(dword_ptr(rsp + 0x30), eax)?;
            asm.dec(eax)?;
            asm.mov(dword_ptr(rsp + 0x28), eax)?;
            asm.lea(rax, ptr(rbp - 0x120))?;
            asm.mov(qword_ptr(rsp + 0x20), rax)?;
            asm.lea(rcx, ptr(rbp - 0xc0))?;
            asm.mov(rdx, rsi)?;
            asm.mov(r8, rdi)?;
            asm.call(send)?;
            asm.lea(rcx, ptr(rbp - 0xc0))?;
            asm.call(destroy)?;
            asm.mov(rsp, rbp)?;
            asm.pop(rdi)?;
            asm.pop(rsi)?;
            asm.pop(rbp)?;
            asm.ret()
        };
        // (response, error)
        let reads: Read = |asm, text| {
            let [mut failed, mut done] = [(); 2].map(|()| asm.create_label());
            asm.push(rbx)?;
            asm.push(rdi)?;
            asm.sub(rsp, 0x48)?;
            asm.mov(rbx, rcx)?;
            asm.test(rcx, rcx)?;
            asm.je(failed)?;
            asm.mov(rcx, qword_ptr(rcx))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(rdi, rax)?;
            asm.mov(rcx, qword_ptr(rbx))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 0x10))?;
            asm.mov(r8, rdi)?;
            asm.mov(rdx, rax)?;
            asm.lea(rcx, ptr(rsp + 0x20))?;
            asm.call(text)?;
            asm.jmp(done)?;
            asm.set_label(&mut failed)?;
            asm.mov(rax, qword_ptr(rdx))?;
            asm.mov(rcx, rdx)?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(rdx, rax)?;
            asm.lea(rcx, ptr(rsp + 0x20))?;
            asm.call(text)?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x48)?;
            asm.pop(rdi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        // (text, response)
        let makes_text: Read = |asm, text| {
            asm.push(rbx)?;
            asm.push(rsi)?;
            asm.push(rdi)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rsi, rcx)?;
            asm.mov(rbx, rdx)?;
            asm.mov(rcx, qword_ptr(rdx))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(rdi, rax)?;
            asm.mov(rcx, qword_ptr(rbx))?;
            asm.mov(rax, qword_ptr(rcx))?;
            asm.call(qword_ptr(rax + 0x10))?;
            asm.mov(r8, rdi)?;
            asm.mov(rdx, rax)?;
            asm.mov(rcx, rsi)?;
            asm.call(text)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rdi)?;
            asm.pop(rsi)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let has_it_read = |asm: &mut CodeAssembler, text: u64, makes_text: u64| {
            let [mut failed, mut done] = [(); 2].map(|()| asm.create_label());
            asm.sub(rsp, 0x48)?;
            asm.test(rcx, rcx)?;
            asm.je(failed)?;
            asm.mov(rdx, rcx)?;
            asm.lea(rcx, ptr(rsp + 0x20))?;
            asm.call(makes_text)?;
            asm.jmp(done)?;
            asm.set_label(&mut failed)?;
            asm.mov(rax, qword_ptr(rdx))?;
            asm.mov(rcx, rdx)?;
            asm.call(qword_ptr(rax + 8))?;
            asm.mov(rdx, rax)?;
            asm.lea(rcx, ptr(rsp + 0x20))?;
            asm.call(text)?;
            asm.set_label(&mut done)?;
            asm.add(rsp, 0x48)?;
            asm.ret()
        };
        let handed_on: Read = |asm, sending| {
            asm.sub(rsp, 0x28)?;
            asm.call(sending)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        };
        let moved: Read = |asm, sending| {
            asm.sub(rsp, 0x88)?;
            for (text, at) in [(rdx, 0x60), (r8, 0x40), (r9, 0x20)] {
                asm.movups(xmm0, xmmword_ptr(text))?;
                asm.movups(xmmword_ptr(rsp + at), xmm0)?;
                asm.movups(xmm1, xmmword_ptr(text + 0x10))?;
                asm.movups(xmmword_ptr(rsp + at + 0x10), xmm1)?;
                asm.lea(text, ptr(rsp + at))?;
            }
            asm.call(sending)?;
            asm.add(rsp, 0x88)?;
            asm.ret()
        };
        let swapped: Read = |asm, sending| {
            asm.xchg(r8, r9)?;
            asm.jmp(sending)
        };
        for (sends, apart, handed, found) in [
            (from_stack, false, None, true),
            (from_stack, true, None, true),
            (from_stack, false, Some(moved), true),
            (from_frame, false, Some(handed_on), true),
            (from_stack, false, Some(swapped), false),
        ] {
            let mut sample = Sample::new();
            let [make, send, destroy, text] = sample.others();
            let makes_text = sample.function(|asm| makes_text(asm, text));
            let read = sample.function(|asm| match apart {
                true => has_it_read(asm, text, makes_text),
                false => reads(asm, text),
            });
            let mut member = sample.function(|asm| sends(asm, [make, send, destroy, read]));
            if let Some(handed) = handed {
                let sending = member;
                member = sample.function(|asm| handed(asm, sending));
            }
            let post = post(&sample.image(), member as usize);
            let expected = PostTrace {
                constructor: make as usize,
                send: send as usize,
                destructor: destroy as usize,
                size: 8,
                data: 0x10,
                what: 8,
            };
            assert_eq!(post.ok(), found.then_some(expected));
        }
    }

    #[test]
    fn an_error_keeps_its_response_where_its_destructor_lets_go_of_it() {
        let released: Read = |asm, release| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.mov(rbx, rcx)?;
            asm.mov(rcx, qword_ptr(rcx + 0x20))?;
            asm.call(release)?;
            asm.mov(rax, rbx)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)?;
            asm.ret()
        };
        let counted_down: Read = |asm, destroy| {
            let mut kept = asm.create_label();
            asm.sub(rsp, 0x28)?;
            asm.mov(rdx, qword_ptr(rcx + 0x20))?;
            asm.test(rdx, rdx)?;
            asm.je(kept)?;
            asm.lock().dec(dword_ptr(rdx + 8))?;
            asm.jne(kept)?;
            asm.mov(rcx, rdx)?;
            asm.call(destroy)?;
            asm.set_label(&mut kept)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        };
        for destroys in [released, counted_down] {
            let mut sample = Sample::new();
            let release = sample.function(|asm| {
                let mut kept = asm.create_label();
                asm.test(rcx, rcx)?;
                asm.je(kept)?;
                asm.mov(eax, -1)?;
                asm.lock().xadd(dword_ptr(rcx + 8), eax)?;
                asm.set_label(&mut kept)?;
                asm.ret()
            });
            let inner = sample.function(|asm| destroys(asm, release));
            let deleting = sample.function(|asm| asm.jmp(inner));
            let table = sample.table(".?AVhttp_status_error@RBX@@", 0, &[], &[deleting]);
            let expected = (table as usize, deleting as usize, 0x18);
            assert_eq!(status_error(&sample.image()).unwrap(), expected);
        }
    }
}
