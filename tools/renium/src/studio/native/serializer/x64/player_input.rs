//! Where Studio tells a game that its player has a keyboard or a mouse now.
use super::super::probes::{PLATFORM, PLAYS_WITH};
use super::engine::only;
use super::image::PeImage;
use super::panels::Call;
use super::reflection::registration;
use anyhow::Result;
use iced_x86::{FlowControl, MemorySize, Mnemonic, OpKind};

const CLASS: &str = "UserInputService";

/// The calls that tell so, and for either device where the service keeps
/// whether there is one, beside the function that names the player's platform.
pub(crate) fn player_input(image: &PeImage<'_>) -> Result<(Vec<Call>, Vec<Call>)> {
    let platform = registration(image, CLASS, PLATFORM)?.function(image)?;
    let (mut calls, mut flags) = (Vec::new(), Vec::new());
    for (what, flag, property) in PLAYS_WITH {
        let told = told(image, registration(image, CLASS, property)?.descriptor);
        flags.push(Call {
            what: flag.into(),
            at: only(property, told.iter().map(|(kept, ..)| *kept))?,
            function: platform,
        });
        calls.extend(told.into_iter().map(|(_, at, function)| Call {
            what: what.into(),
            at,
            function,
        }));
    }
    only(
        "function that tells a game what changed",
        calls.iter().map(|call| call.function),
    )?;
    Ok((calls, flags))
}

/// Where code notes a new value and hands this property on: the field it
/// notes it in, the call or the jump in place of one, and what that leads to.
fn told(image: &PeImage<'_>, property: usize) -> Vec<(usize, usize, usize)> {
    let named = image.uses(&image.variables(property));
    let named = named.into_iter().chain(image.references(&[property]));
    let told = |(_, site): (usize, usize)| {
        let code = image.listing(site)?;
        let at = code.iter().position(|i| i.ip() == site as u64)?;
        let notes = code[..at].iter().rev().take(2).find(|i| {
            i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Memory
                && i.memory_size() == MemorySize::UInt8
        })?;
        let tells = (code[at..].iter()).find(|i| i.flow_control() != FlowControl::Next)?;
        matches!(
            tells.flow_control(),
            FlowControl::Call | FlowControl::UnconditionalBranch
        )
        .then_some((
            notes.memory_displacement64() as usize,
            tells.ip() as usize,
            tells.near_branch_target() as usize,
        ))
    };
    named.into_iter().filter_map(told).collect()
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::Code;
    use iced_x86::code_asm::*;

    /// A Studio that keeps the keyboard and the mouse in these fields, tells
    /// of them where it is asked to and by itself, and the functions that do
    /// so, with the one they tell it to and the one of the platform.
    fn studio(fields: [usize; 2], alike: bool) -> (Sample, Vec<u64>, [u64; 2]) {
        let mut sample = Sample::new();
        let [platform, tell, other] = sample.others();
        sample.table(".?AVUserInputService@RBX@@", 0, &[], &[other]);
        let kind = |of: &str| format!(".?AV?${of}@VUserInputService@RBX@@_N@Reflection@RBX@@");
        sample.member(PLATFORM, &kind("BoundFuncDesc"), &[other], platform);
        let mut sites = Vec::new();
        for ((_, _, property), field) in PLAYS_WITH.into_iter().zip(fields) {
            sample.member(property, &kind("PropDescriptor"), &[other], other);
            let known = registration(&sample.image(), CLASS, property).unwrap();
            let slot = sample.data(8);
            sample.pointer_at(slot, known.descriptor as u64);
            sites.push(sample.leaf(|asm| {
                let mut same = asm.create_label();
                asm.cmp(byte_ptr(rcx + field), dl)?;
                asm.je(same)?;
                asm.mov(byte_ptr(rcx + field), dl)?;
                asm.at(Code::Mov_r64_rm64, rdx, slot)?;
                asm.jmp(tell)?;
                asm.set_label(&mut same)?;
                asm.ret()
            }));
            sites.push(sample.function(|asm| {
                asm.push(rdi)?;
                asm.sub(rsp, 0x20)?;
                // As behind a jump table.
                asm.jmp(rcx)?;
                asm.mov(byte_ptr(rdi + fields[0]), 1)?;
                asm.mov(byte_ptr(rdi + field), 1)?;
                asm.mov(rcx, rdi)?;
                asm.at(Code::Mov_r64_rm64, rdx, slot)?;
                asm.call(if alike { tell } else { other })?;
                asm.add(rsp, 0x20)?;
                asm.pop(rdi)?;
                asm.ret()
            }));
            // Tells of it for another reason, with nothing noted.
            sample.function(|asm| {
                asm.sub(rsp, 0x28)?;
                asm.call(other)?;
                asm.at(Code::Mov_r64_rm64, rdx, slot)?;
                asm.mov(rcx, rax)?;
                asm.add(rsp, 0x28)?;
                asm.jmp(tell)
            });
        }
        (sample, sites, [tell, platform])
    }

    #[test]
    fn a_game_is_told_of_a_keyboard_and_a_mouse_where_studio_notes_them() {
        let (sample, sites, [tell, platform]) = studio([0xf7, 0xf9], true);
        let image = sample.image();
        let (calls, flags) = player_input(&image).unwrap();
        let mut found = (calls.iter())
            .map(|call| (&*call.what, image.around(call.at).unwrap() as u64))
            .collect::<Vec<_>>();
        found.sort_unstable();
        let expected = [
            ("keyboard", sites[0]),
            ("keyboard", sites[1]),
            ("mouse", sites[2]),
            ("mouse", sites[3]),
        ];
        assert_eq!(found, expected);
        assert!(calls.iter().all(|call| call.function as u64 == tell));
        let flags = flags
            .iter()
            .map(|flag| (&*flag.what, flag.at, flag.function as u64));
        let expected = [
            ("has-keyboard", 0xf7, platform),
            ("has-mouse", 0xf9, platform),
        ];
        assert_eq!(flags.collect::<Vec<_>>(), expected);
        let (sample, ..) = studio([0xf7, 0xf9], false);
        assert!(player_input(&sample.image()).is_err());
    }
}
