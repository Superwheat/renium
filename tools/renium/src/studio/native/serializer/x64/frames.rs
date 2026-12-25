//! Studio's render throttle: which function decides whether a frame is
//! skipped, and the counters it decides by.
use super::engine::only;
use super::flow::{Kind, Value, not_followed, trace, trace_given};
use super::image::PeImage;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct RenderThrottleLayout {
    pub(crate) push_rva: usize,
    pub(crate) pop_rva: usize,
    pub(crate) vtable_slot_rva: usize,
    pub(crate) should_skip_rva: usize,
    pub(crate) frame_counter_offset: u32,
    pub(crate) throttle_count_offset: u32,
    /// The count after which the next frame is the first of a new round.
    pub(crate) reset_counter_value: i32,
    pub(crate) image_stamp: [u32; 3],
}

const SCHEDULER: Value = Value::Argument(0);

pub(crate) fn render_throttle(image: &PeImage<'_>) -> Result<RenderThrottleLayout> {
    let logging = |action: &str| {
        let text =
            format!("[FLog::RenderSchedulerState] {action} throttle render state (count {{}})");
        only(
            &format!("render scheduler function that logs {action}"),
            image.users_of_all(&[&text]),
        )
    };
    let (push_rva, pop_rva) = (logging("Pushing")?, logging("Popping")?);
    let counts = |function: usize| -> Result<BTreeSet<i64>> {
        let trace = trace(image, function as u64, &not_followed)
            .context("The render scheduler cannot be followed")?;
        Ok(trace
            .locked()
            .filter_map(|address| match address.split() {
                (SCHEDULER, at) => Some(at),
                _ => None,
            })
            .collect())
    };
    let popped = counts(pop_rva)?;
    let counted = counts(push_rva)?
        .into_iter()
        .filter(|count| popped.contains(count))
        .collect::<Vec<_>>();
    let tables = |function| {
        image
            .pointers(&[function])
            .into_iter()
            .filter_map(|(_, slot)| image.table_of(slot))
            .collect::<BTreeSet<_>>()
    };
    let table = only(
        "render scheduler table",
        tables(push_rva).intersection(&tables(pop_rva)).copied(),
    )?;
    let candidates = image
        .methods(table)
        .into_iter()
        .enumerate()
        .filter(|(_, method)| ![push_rva, pop_rva].contains(method))
        .flat_map(|(slot, method)| {
            counted.iter().filter_map(move |throttle| {
                let (counter, reset) = skips_frames(image, method, *throttle)?;
                Some((table + slot * 8, method, counter, reset, *throttle))
            })
        });
    let (vtable_slot_rva, should_skip_rva, counter, reset, throttle_count) = only(
        "function that decides whether a frame is skipped",
        candidates,
    )?;
    Ok(RenderThrottleLayout {
        push_rva,
        pop_rva,
        vtable_slot_rva,
        should_skip_rva,
        frame_counter_offset: u32::try_from(counter)?,
        throttle_count_offset: u32::try_from(throttle_count)?,
        reset_counter_value: i32::try_from(reset)?,
        image_stamp: image.image_stamp,
    })
}

fn count_field(value: &Value) -> Option<i64> {
    matches!(value, Value::Load(_, 4)).then(|| value.field_of(&SCHEDULER))?
}

/// The counter this method counts frames with, and its last value, when it
/// skips all but the first frame of a round while the throttle is on.
fn skips_frames(image: &PeImage<'_>, method: usize, throttle: i64) -> Option<(i64, u64)> {
    const LONGEST_ROUND: u32 = 10;
    let plain = trace(image, method as u64, &not_followed)?;
    // Renium's stand-in forwards four plain arguments and nothing else.
    let foreign = |value: &Value| {
        value.comes_from(&|value| {
            matches!(value, Value::Argument(2..)) || matches!(value, Value::Opaque(0, 32..))
        })
    };
    let reads_more = plain.events.iter().any(|event| match &event.kind {
        Kind::Call { target, .. } => foreign(target),
        Kind::Write { address, value, .. } => foreign(address) || foreign(value),
        Kind::Decision { left, right, .. } => foreign(left) || foreign(right),
        Kind::Return(value) => foreign(value),
    });
    let counters = plain
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            Kind::Write {
                address, size: 4, ..
            } => match address.split() {
                (SCHEDULER, at) if at != throttle => Some(at),
                _ => None,
            },
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let counter = only("frame counter", counters).ok()?;
    if reads_more {
        return None;
    }
    // What it answers and counts to, with nothing else holding frames back.
    let frame = |count: u64, throttled: u64| {
        let trace = trace_given(image, method as u64, &not_followed, &|value| {
            count_field(value).map(|field| match field {
                field if field == counter => count,
                field if field == throttle => throttled,
                _ => 0,
            })
        })?;
        let mut answers = BTreeSet::new();
        let mut counted = BTreeSet::new();
        for event in &trace.events {
            match &event.kind {
                Kind::Return(answer) => {
                    answers.extend(answer.choices().map(Value::constant));
                }
                Kind::Write {
                    address,
                    size: 4,
                    value,
                    ..
                } if address.split() == (SCHEDULER, counter) => {
                    counted.insert(value.constant()?);
                }
                _ => {}
            }
        }
        let [counted] = counted.into_iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        answers
            .iter()
            .all(|answer| matches!(answer, Some(0 | 1)))
            .then_some((counted, answers))
    };
    let renders = |answers: &BTreeSet<Option<u64>>| answers.contains(&Some(0));
    let reset = (1..=LONGEST_ROUND)
        .map(|bits| (1 << bits) - 1)
        .find(|count| frame(*count, 1).is_some_and(|(counted, _)| counted == 0))?;
    let first = frame(reset, 1)?.1;
    let last = frame(reset - 1, 1)?;
    let free = frame(reset - 1, 0)?.1;
    (renders(&first) && last.0 == reset && !renders(&last.1) && renders(&free))
        .then_some((counter, reset))
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    type Skip = fn(&mut CodeAssembler, u64) -> Built;

    /// A scheduler that counts frames at 0x68 and its throttles at 0x74.
    fn scheduler(skip: Skip) -> (Sample, [u64; 4]) {
        let mut sample = Sample::new();
        let [log] = sample.others();
        let mut logging = |action: &str, step: i32| {
            let text = sample.text(&format!(
                "[FLog::RenderSchedulerState] {action} throttle render state (count {{}})"
            ));
            sample.function(|asm| {
                asm.mov(eax, step)?;
                asm.lock().xadd(dword_ptr(rcx + 0x74), eax)?;
                asm.lock().add(dword_ptr(rcx + 0x70), 1)?;
                asm.lea_at(rcx, text)?;
                asm.jmp(log)
            })
        };
        let (push, pop) = (logging("Pushing", 1), logging("Popping", -1));
        let skip = sample.function(|asm| skip(asm, log));
        let table = sample.table(".?AVScheduler@RBX@@", 0, &[], &[pop, push, log, skip]);
        (sample, [push, pop, skip, table + 24])
    }

    #[test]
    fn the_skip_decision_is_known_by_what_it_answers() {
        // (scheduler, now)
        let forms: [(&str, Skip); 2] = [
            (
                "counts with a mask and reads its counter again",
                |asm, ready| {
                    let [mut whole, mut free, mut skip] = [(); 3].map(|_| asm.create_label());
                    asm.push(rbx)?;
                    asm.sub(rsp, 0x20)?;
                    asm.mov(rbx, rcx)?;
                    asm.mov(eax, dword_ptr(rcx + 0x68))?;
                    asm.inc(eax)?;
                    asm.and(eax, 0x8000_0003u32)?;
                    asm.jge(whole)?;
                    asm.dec(eax)?;
                    asm.or(eax, -4)?;
                    asm.inc(eax)?;
                    asm.set_label(&mut whole)?;
                    asm.mov(dword_ptr(rcx + 0x68), eax)?;
                    asm.cmp(dword_ptr(rcx + 0x6c), 0)?;
                    asm.jg(skip)?;
                    asm.call(ready)?;
                    asm.test(al, al)?;
                    asm.jne(skip)?;
                    asm.cmp(dword_ptr(rbx + 0x74), 0)?;
                    asm.jle(free)?;
                    asm.cmp(dword_ptr(rbx + 0x68), 1)?;
                    asm.jge(skip)?;
                    asm.set_label(&mut free)?;
                    asm.xor(eax, eax)?;
                    asm.add(rsp, 0x20)?;
                    asm.pop(rbx)?;
                    asm.ret()?;
                    asm.set_label(&mut skip)?;
                    asm.mov(eax, 1)?;
                    asm.add(rsp, 0x20)?;
                    asm.pop(rbx)?;
                    asm.ret()
                },
            ),
            ("counts up and starts over", |asm, _| {
                let [mut kept, mut free] = [(); 2].map(|_| asm.create_label());
                asm.mov(eax, dword_ptr(rcx + 0x68))?;
                asm.add(eax, 1)?;
                asm.cmp(eax, 4)?;
                asm.jb(kept)?;
                asm.xor(eax, eax)?;
                asm.set_label(&mut kept)?;
                asm.mov(dword_ptr(rcx + 0x68), eax)?;
                asm.mov(edx, dword_ptr(rcx + 0x74))?;
                asm.test(edx, edx)?;
                asm.jle(free)?;
                asm.test(eax, eax)?;
                asm.je(free)?;
                asm.mov(al, 1)?;
                asm.ret()?;
                asm.set_label(&mut free)?;
                asm.xor(eax, eax)?;
                asm.ret()
            }),
        ];
        for (name, form) in forms {
            let (sample, [push, pop, skip, slot]) = scheduler(form);
            let layout = render_throttle(&sample.image()).expect(name);
            let expected = RenderThrottleLayout {
                push_rva: push as usize,
                pop_rva: pop as usize,
                vtable_slot_rva: slot as usize,
                should_skip_rva: skip as usize,
                frame_counter_offset: 0x68,
                throttle_count_offset: 0x74,
                reset_counter_value: 3,
                image_stamp: sample.image().image_stamp,
            };
            assert_eq!(layout, expected, "{name}");
        }
        let ignores_the_throttle: Skip = |asm, _| {
            asm.mov(eax, dword_ptr(rcx + 0x68))?;
            asm.inc(eax)?;
            asm.and(eax, 3)?;
            asm.mov(dword_ptr(rcx + 0x68), eax)?;
            asm.xor(eax, eax)?;
            asm.ret()
        };
        assert!(render_throttle(&scheduler(ignores_the_throttle).0.image()).is_err());
    }
}
