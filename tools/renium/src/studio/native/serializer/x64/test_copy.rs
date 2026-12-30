//! Where Studio writes the place into its memory for an ordinary Play, which
//! then opens that copy.
use super::super::probes::{CHUNKS, LOADS_COPY};
use super::engine::only;
use super::flow::{Value, instructions, not_followed, trace};
use super::image::PeImage;
use super::panels::{Call, within};
use anyhow::Result;
use iced_x86::Instruction;

pub(crate) fn test_copy(image: &PeImage<'_>) -> Result<Call> {
    let loads = only(
        "function that gives an ordinary Play its place",
        image.users_of_all(&[LOADS_COPY]),
    )?;
    // What it has the Edit window do is the first thing in a table it names.
    let tables = instructions(image, loads as u64).into_iter().flatten();
    let tables = tables.filter(Instruction::is_ip_rel_memory_operand);
    let does = tables.filter_map(|i| image.pointer(i.ip_rel_memory_address() as usize));
    let does = does.flat_map(|does| image.callees(does).into_iter().chain([does]));
    let does = does.collect::<Vec<_>>();
    let writers = image.users(&image.users_of_all(&CHUNKS));
    let writes = writers.into_iter().flat_map(|writer| {
        let sites = within(image, writer, &does).into_iter();
        sites.map(move |at| (writer, at))
    });
    let (function, at) = only(
        "copy of the place for an ordinary Play",
        writes.filter(|(_, at)| into_what_it_keeps(image, *at).unwrap_or(false)),
    )?;
    Ok(Call {
        what: "copy".into(),
        at,
        function,
    })
}

/// Whether a call hands on first what the first argument of the function
/// around it leads to.
fn into_what_it_keeps(image: &PeImage<'_>, site: usize) -> Option<bool> {
    let trace = trace(image, image.function_of(site)? as u64, &not_followed)?;
    let call = trace.calls().find(|call| call.at == site as u64)?;
    let into = call.arguments.first()?;
    Some(into.field_of(&Value::Argument(0)).is_some())
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    /// A Studio that writes places with a function that knows so many of the
    /// parts of one, into what a call keeps or elsewhere, this many times.
    fn studio(chunks: usize, kept: bool, times: usize) -> (Sample, [u64; 2]) {
        let mut sample = Sample::new();
        let parts = CHUNKS.map(|chunk| sample.text(chunk));
        let [name, longer] =
            [LOADS_COPY, &format!("{LOADS_COPY}FromPlaceData")].map(|text| sample.text(text));
        let [other, _] = sample.others();
        let writer = sample.function(|asm| {
            asm.sub(rsp, 0x28)?;
            for part in &parts[..chunks] {
                asm.lea_at(rdx, *part)?;
                asm.call(other)?;
            }
            asm.add(rsp, 0x28)?;
            asm.ret()
        });
        let into_text = sample.function(|asm| {
            asm.sub(rsp, 0x28)?;
            asm.call(writer)?;
            asm.add(rsp, 0x28)?;
            asm.ret()
        });
        let mut writes = |times: usize| {
            sample.function(|asm| {
                asm.push(rdi)?;
                asm.sub(rsp, 0x20)?;
                asm.mov(rdi, rcx)?;
                for _ in 0..times {
                    if kept {
                        asm.mov(rcx, qword_ptr(rdi + 8))?;
                    } else {
                        asm.lea(rcx, qword_ptr(rsp + 0x10))?;
                    }
                    asm.call(into_text)?;
                }
                asm.add(rsp, 0x20)?;
                asm.pop(rdi)?;
                asm.ret()
            })
        };
        let [does, saves] = [writes(times), writes(1)];
        let jumps = sample.function(|asm| asm.jmp(does));
        for (text, does) in [(name, jumps), (longer, saves)] {
            let table = sample.pointers(&[does, other]);
            sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.lea_at(rax, table)?;
                asm.call(other)?;
                asm.lea_at(rdx, text)?;
                asm.call(other)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            });
        }
        (sample, [into_text, does])
    }

    #[test]
    fn the_copy_for_an_ordinary_play_is_written_into_what_its_call_keeps() {
        let (sample, [writer, does]) = studio(4, true, 1);
        let image = sample.image();
        let found = test_copy(&image).unwrap();
        assert_eq!(found.function as u64, writer);
        assert_eq!(image.function_of(found.at), Some(does as usize));
        for (chunks, kept, times) in [(3, true, 1), (4, false, 1), (4, true, 0), (4, true, 2)] {
            let (sample, _) = studio(chunks, kept, times);
            assert!(
                test_copy(&sample.image()).is_err(),
                "{chunks} {kept} {times}"
            );
        }
    }
}
