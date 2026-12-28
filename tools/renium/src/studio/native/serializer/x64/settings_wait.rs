//! Where a test waits until Studio knows the settings of the account.
use super::super::probes::{SETTINGS_STEP, TASK_WAITS};
use super::engine::only;
use super::flow::instructions;
use super::image::PeImage;
use super::panels::{Call, within};
use anyhow::Result;
use iced_x86::Instruction;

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
    let (function, at) = only(
        WHAT,
        does.flat_map(|does| {
            let called = image.callees(does).into_iter();
            called
                .filter(|called| waits.contains(called))
                .flat_map(|wait| {
                    within(image, wait, &[does])
                        .into_iter()
                        .map(move |at| (wait, at))
                })
                .collect::<Vec<_>>()
        }),
    )?;
    Ok(Call {
        what: "settings",
        at,
        function,
    })
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    /// A Studio whose steps of a test are these: the name of each, and how many
    /// times what it does waits.
    fn studio(steps: &[(&str, usize)]) -> (Sample, Vec<u64>, u64) {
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
        for (name, waits) in steps {
            let body = sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                for _ in 0..*waits {
                    asm.lea(rcx, qword_ptr(rsp + 0x20))?;
                    asm.call(wait)?;
                }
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
        (sample, bodies, wait)
    }

    #[test]
    fn the_wait_is_the_one_of_the_step_with_that_name() {
        let (sample, bodies, wait) = studio(&[("LoadProjectFile", 1), (SETTINGS_STEP, 1)]);
        let image = sample.image();
        let call = settings_wait(&image).unwrap();
        assert_eq!(call.function, wait as usize);
        assert_eq!(image.function_of(call.at), Some(bodies[1] as usize));
        for steps in [
            &[("LoadProjectFile", 1)][..],
            &[(SETTINGS_STEP, 0)],
            &[(SETTINGS_STEP, 2)],
        ] {
            let (sample, ..) = studio(steps);
            assert!(settings_wait(&sample.image()).is_err(), "{steps:?}");
        }
    }
}
