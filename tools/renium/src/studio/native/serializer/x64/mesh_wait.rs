//! Where Studio waits for a mesh until it is loaded, and the function that does
//! a data model's tasks one by one. A mesh that a game made comes with such a
//! task, so a wait for it inside another one never ends.
use super::super::probes::{DOES_TASKS, FETCHES_CONTENT};
use super::engine::only;
use super::flow::{Code, Kind, Value, instructions, not_followed, trace};
use super::image::PeImage;
use super::panels::{Call, sites};
use anyhow::Result;

/// Which arguments of the fetch are the content, its priority, which is a
/// fraction and so in no general register, and the place for how it went.
const CONTENT: usize = 2;
const PRIORITY: usize = 3;
const STATUS: usize = 6;
const FAILED: u64 = 2;
/// Where a content's address keeps how long it can be, and how long one can be
/// that is kept in place.
const ROOM: i64 = 32;
const OWN_ROOM: u64 = 16;

/// The call that looks for a mesh again and again, and from where to where the
/// function goes that does the tasks.
pub(crate) fn mesh_wait(image: &PeImage<'_>) -> Result<(Call, (usize, usize))> {
    let function = only(
        "function that fetches content",
        image.users_of_all(&[FETCHES_CONTENT]),
    )?;
    let waits = sites(image, function)
        .into_iter()
        .filter(|site| waits(image, *site as u64).unwrap_or(false));
    let at = only("wait for a mesh", waits)?;
    let tasks = only(
        "function that does a data model's tasks",
        image.users_of_all(&[DOES_TASKS]),
    )?;
    let fetch = Call {
        what: "fetch".into(),
        at,
        function,
    };
    Ok((fetch, (tasks, end(image, tasks))))
}

/// Whether the function around this fetch comes back to it and knows when it
/// failed.
fn waits(image: &PeImage<'_>, site: u64) -> Option<bool> {
    let function = image.function_of(site as usize)? as u64;
    let again = instructions(image, function)?.iter().any(|i| {
        i.ip() > site
            && i.is_jcc_short_or_near()
            && (function..site).contains(&i.near_branch_target())
    });
    let trace = trace(image, function, &not_followed)?;
    let fetch = trace.calls().find(|call| call.at == site)?;
    let status = fetch.arguments.get(STATUS)?;
    let compares = |place: &Value, number| {
        trace.events.iter().any(|event| {
            matches!(&event.kind, Kind::Decision { left, right, .. }
                if left.source() == Some(place) && *right == Value::Const(number))
        })
    };
    Some(
        again
            && matches!(status, Value::Frame(_))
            && matches!(fetch.arguments[PRIORITY], Value::Opaque(..))
            && compares(status, FAILED)
            && compares(&fetch.arguments[CONTENT].plus(ROOM), OWN_ROOM),
    )
}

/// Where the parts of a function end that follow one another.
fn end(image: &PeImage<'_>, function: usize) -> usize {
    let mut end = function as u64;
    while let Some(part) = image
        .range(end)
        .filter(|part| part.function == function as u64)
    {
        end = part.end;
    }
    end as usize
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    /// A Studio that looks for content once and in a loop. The loop goes on or
    /// not, knows this number as a failure and keeps the room of an address
    /// here.
    fn studio(goes_on: bool, failed: i32, room: i32) -> (Sample, [u64; 3]) {
        let mut sample = Sample::new();
        let [fetches, runs] = [FETCHES_CONTENT, DOES_TASKS].map(|text| sample.text(text));
        let [other, free] = sample.others();
        let mut using = |text| {
            sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.lea_at(rcx, text)?;
                asm.call(other)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            })
        };
        let [fetch, tasks] = [using(fetches), using(runs)];
        let mut looks = |goes_on: bool| {
            sample.function(|asm| {
                let [mut again, mut there, mut kept, mut done] =
                    [(); 4].map(|()| asm.create_label());
                asm.push(rbx)?;
                asm.sub(rsp, 0xc0)?;
                asm.mov(rbx, rcx)?;
                asm.lea(rdx, qword_ptr(rsp + 0x90))?;
                asm.call(other)?;
                asm.mov(dword_ptr(rsp + 0x60), 0)?;
                asm.set_label(&mut again)?;
                asm.call(other)?;
                asm.mov(qword_ptr(rsp + 0x38), rax)?;
                asm.lea(rax, qword_ptr(rsp + 0x60))?;
                asm.mov(qword_ptr(rsp + 0x30), rax)?;
                asm.mov(byte_ptr(rsp + 0x28), 1)?;
                asm.mov(qword_ptr(rsp + 0x20), rbx)?;
                asm.xorps(xmm3, xmm3)?;
                asm.lea(r8, qword_ptr(rsp + 0x90))?;
                asm.lea(rdx, qword_ptr(rsp + 0x70))?;
                asm.mov(rcx, rbx)?;
                asm.call(fetch)?;
                asm.mov(esi, dword_ptr(rsp + 0x60))?;
                asm.cmp(esi, failed)?;
                asm.jne(there)?;
                asm.mov(qword_ptr(rbx), 0)?;
                asm.set_label(&mut there)?;
                asm.test(esi, esi)?;
                if goes_on {
                    asm.je(again)?;
                } else {
                    asm.je(kept)?;
                }
                asm.set_label(&mut kept)?;
                asm.cmp(qword_ptr(rsp + 0x90 + room), 16)?;
                asm.jb(done)?;
                asm.call(free)?;
                asm.set_label(&mut done)?;
                asm.add(rsp, 0xc0)?;
                asm.pop(rbx)?;
                asm.ret()
            })
        };
        looks(false);
        let waits = looks(goes_on);
        (sample, [waits, fetch, tasks])
    }

    #[test]
    fn the_wait_is_the_fetch_that_studio_repeats() {
        let (sample, [waits, fetch, tasks]) = studio(true, 2, 32);
        let image = sample.image();
        let (call, (start, end)) = mesh_wait(&image).unwrap();
        assert_eq!(call.function, fetch as usize);
        assert_eq!(image.function_of(call.at), Some(waits as usize));
        assert_eq!(start, tasks as usize);
        assert_eq!(image.bytes[end - 1], 0xc3);
        for (goes_on, failed, room) in [(false, 2, 32), (true, 3, 32), (true, 2, 24)] {
            let (sample, _) = studio(goes_on, failed, room);
            assert!(
                mesh_wait(&sample.image()).is_err(),
                "{goes_on} {failed} {room}"
            );
        }
    }
}
