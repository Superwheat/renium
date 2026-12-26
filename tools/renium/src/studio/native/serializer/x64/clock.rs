//! The clock of Studio that moves in steps of a timer, and the switch without
//! which it reads the exact one.
use super::engine::only;
use super::flow::{Kind, Value, not_followed, trace};
use super::image::PeImage;
use anyhow::Result;

/// Only the clock asks how fine the timer can be.
const TIMER: [&str; 2] = ["timeGetDevCaps", "timeSetEvent"];

/// The number that is above zero while the clock goes by the timer. Nothing
/// where Studio has no such clock.
pub(crate) fn coarse_switch(image: &PeImage<'_>) -> Result<Option<usize>> {
    let imports = image.imports()?;
    let slots = TIMER.map(|name| imports.iter().find(|import| import.name == name));
    let [Some(asks), Some(starts)] = slots else {
        return Ok(None);
    };
    let starts = image.users_of_slot(starts.slot);
    let clocks = image
        .users_of_slot(asks.slot)
        .into_iter()
        .filter(|function| starts.contains(function))
        .filter_map(|function| {
            let trace = trace(image, function as u64, &not_followed)?;
            let (left, right) = trace.events.iter().find_map(|event| match &event.kind {
                Kind::Decision { left, right, .. } => Some((left, right)),
                _ => None,
            })?;
            match left {
                Value::Load(at, 4) if *right == Value::Const(0) || left == right => {
                    Some(at.constant()? as usize)
                }
                _ => None,
            }
        });
    let switch = only("switch of Studio's coarse clock", clocks)?;
    anyhow::ensure!(
        image.is_writable(switch),
        "The switch of Studio's coarse clock is not a variable"
    );
    Ok(Some(switch))
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;
    use iced_x86::{Code, Instruction, MemoryOperand, Register};

    #[test]
    fn the_switch_is_what_the_clock_looks_at_first() {
        for reversed in [false, true] {
            let mut sample = Sample::new();
            let [asks, starts, other] =
                [TIMER[0], TIMER[1], "timeGetTime"].map(|name| sample.import("WINMM.dll", name));
            let (switch, state) = (sample.data(4), sample.data(4));
            let mut clock = |slots: [u64; 2]| {
                sample.function(|a| {
                    let number = |at: u64| MemoryOperand::with_base_displ(Register::RIP, at as i64);
                    let is_zero = |at| Instruction::with2(Code::Cmp_rm32_imm8, number(at), 0);
                    let (mut exact, mut known) = (a.create_label(), a.create_label());
                    a.sub(rsp, 0x28)?;
                    if reversed {
                        let read =
                            Instruction::with2(Code::Mov_r32_rm32, Register::EAX, number(switch));
                        a.add_instruction(read?)?;
                        a.test(eax, eax)?;
                    } else {
                        a.add_instruction(is_zero(switch)?)?;
                    }
                    a.jle(exact)?;
                    a.add_instruction(is_zero(state)?)?;
                    a.jne(known)?;
                    a.call_at(slots[0])?;
                    a.call_at(slots[1])?;
                    a.set_label(&mut known)?;
                    a.nop()?;
                    a.set_label(&mut exact)?;
                    a.add(rsp, 0x28)?;
                    a.ret()
                })
            };
            clock([other, starts]);
            clock([asks, starts]);
            let found = coarse_switch(&sample.image()).unwrap();
            assert_eq!(found, Some(switch as usize), "reversed: {reversed}");
        }
        let mut sample = Sample::new();
        sample.import("WINMM.dll", "timeGetTime");
        assert_eq!(coarse_switch(&sample.image()).unwrap(), None);
    }
}
