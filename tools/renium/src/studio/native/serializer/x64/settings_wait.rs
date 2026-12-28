//! Where a test asks whether Studio knows the settings of the account, and
//! where it goes on if so.
use super::super::probes::{SETTINGS_STEP, TASK_WAITS};
use super::engine::only;
use super::flow::instructions;
use super::image::PeImage;
use super::panels::Call;
use anyhow::Result;
use iced_x86::{FlowControl, Instruction, Mnemonic};

pub(crate) fn settings_wait(image: &PeImage<'_>) -> Result<Call> {
    const WHAT: &str = "wait of a test for the settings of the account";
    let step = only(
        "step of a test that waits for settings",
        image.users_of_all(&[SETTINGS_STEP]),
    )?;
    // What a step does is the first thing in a table that the step names.
    let tables = instructions(image, step as u64).into_iter().flatten();
    let tables = tables.filter(Instruction::is_ip_rel_memory_operand);
    let does = tables.filter_map(|i| image.pointer(i.ip_rel_memory_address() as usize));
    let does = does.flat_map(|does| image.callees(does).into_iter().chain([does]));
    let waits = image.users_of_all(&[TASK_WAITS]);
    let does = does.filter(|does| image.callees(*does).iter().any(|by| waits.contains(by)));
    // It asks an object whether it knows them and waits if not.
    let asks = does.flat_map(|does| {
        let code = instructions(image, does as u64).unwrap_or_default();
        let asks = code.iter().enumerate().filter_map(|(index, ask)| {
            (ask.flow_control() == FlowControl::IndirectCall).then_some(())?;
            let next = &code[index + 1..];
            let end = next
                .iter()
                .position(|i| i.flow_control() != FlowControl::Next)?;
            let yes = match next[end].mnemonic() {
                Mnemonic::Je => next[end].next_ip(),
                Mnemonic::Jne => next[end].near_branch_target(),
                _ => return None,
            };
            let tests = end > 0 && next[end - 1].mnemonic() == Mnemonic::Test;
            tests.then_some((yes as usize, next[end].ip() as usize))
        });
        asks.collect::<Vec<_>>()
    });
    let (function, at) = only(WHAT, asks)?;
    Ok(Call {
        what: "settings".into(),
        at,
        function,
    })
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    /// A Studio whose steps of a test are these: the name of each, how many
    /// times it asks an object, and whether it waits. Every other question
    /// leaves the way of a no to the code behind it.
    fn studio(steps: &[(&str, usize, bool)]) -> (Sample, Vec<u64>) {
        let mut sample = Sample::new();
        let text = sample.text(TASK_WAITS);
        let [other, _] = sample.others();
        let using = |sample: &mut Sample, text, table: u64| {
            sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.lea_at(rdx, text)?;
                asm.call(other)?;
                asm.lea_at(rax, table)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            })
        };
        let wait = using(&mut sample, text, text);
        let mut bodies = Vec::new();
        for (name, asks, waits) in steps {
            let body = sample.function(|asm| {
                let mut known = asm.create_label();
                asm.sub(rsp, 0x28)?;
                for index in 0..*asks {
                    let mut unknown = asm.create_label();
                    asm.call(qword_ptr(rax + 0x60))?;
                    asm.test(al, al)?;
                    if index % 2 == 0 {
                        asm.jne(known)?;
                    } else {
                        asm.je(unknown)?;
                        asm.jmp(known)?;
                    }
                    asm.set_label(&mut unknown)?;
                    asm.nop()?;
                }
                asm.call(if *waits { wait } else { other })?;
                asm.set_label(&mut known)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            });
            let calls = sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.call(body)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            });
            let table = sample.pointers(&[calls, other]);
            let name = sample.text(name);
            using(&mut sample, name, table);
            bodies.push(body);
        }
        (sample, bodies)
    }

    #[test]
    fn a_test_goes_on_where_the_step_with_that_name_knows_the_settings() {
        let (sample, bodies) = studio(&[("LoadProjectFile", 1, true), (SETTINGS_STEP, 1, true)]);
        let image = sample.image();
        let ask = settings_wait(&image).unwrap();
        let code = instructions(&image, bodies[1]).unwrap();
        let jump = code.iter().find(|i| i.ip() == ask.at as u64).unwrap();
        assert_eq!(jump.mnemonic(), Mnemonic::Jne);
        assert_eq!(jump.near_branch_target(), ask.function as u64);
        for steps in [
            &[("LoadProjectFile", 1, true)][..],
            &[(SETTINGS_STEP, 0, true)],
            &[(SETTINGS_STEP, 1, false)],
            &[(SETTINGS_STEP, 2, true)],
        ] {
            let (sample, _) = studio(steps);
            assert!(settings_wait(&sample.image()).is_err(), "{steps:?}");
        }
    }
}
