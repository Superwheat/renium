//! How Terrain is told that its voxels changed.
use super::engine::only;
use super::flow::{Kind, Value, not_followed, trace_given};
use super::image::PeImage;
use anyhow::{Context, Result};

#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(crate) struct ListenerTrace {
    /// Terrain's own table, and the one of the listener in it at `offset`.
    pub(crate) terrain: usize,
    pub(crate) offset: usize,
    pub(crate) table: usize,
    pub(crate) methods: Vec<usize>,
    /// The slot of the function that hears of a changed region.
    pub(crate) callback: usize,
}

pub(crate) fn listener(image: &PeImage<'_>) -> Result<ListenerTrace> {
    const TERRAIN: &str = ".?AVMegaClusterInstance@RBX@@";
    const LISTENER: &str = ".?AVGridListener@Voxel2@RBX@@";
    let tables = image.tables(TERRAIN, |kind| kind == TERRAIN);
    let part = |offset: usize| {
        only(
            &format!("Terrain table at {offset}"),
            tables
                .iter()
                .filter(|table| table.offset == offset)
                .map(|table| table.address),
        )
    };
    let terrain = part(0)?;
    let offset = only(
        "voxel listener in Terrain",
        image
            .bases(terrain)
            .context("Terrain's class hierarchy is unreadable")?
            .iter()
            .filter(|base| base.kind == LISTENER && !base.indirect)
            .map(|base| base.offset),
    )?;
    let table = part(offset)?;
    let methods = image.methods(table);
    let callback = only(
        "Terrain function that hears of a changed region",
        methods
            .iter()
            .enumerate()
            .filter(|(_, method)| hears_whole_changes(image, **method))
            .map(|(slot, _)| slot),
    )?;
    Ok(ListenerTrace {
        terrain,
        offset,
        table,
        methods,
        callback,
    })
}

/// Whether this method acts on a change at full detail, its second argument
/// zero, and does nothing about any other.
fn hears_whole_changes(image: &PeImage<'_>, method: usize) -> bool {
    const DETAIL: usize = 2;
    let acts = |detail| {
        let trace = trace_given(image, method as u64, &not_followed, &|value| {
            (*value == Value::Argument(DETAIL)).then_some(detail)
        })?;
        Some(trace.events.iter().any(|event| match &event.kind {
            Kind::Call { .. } => true,
            Kind::Write { address, .. } => !matches!(address, Value::Frame(_)),
            _ => false,
        }))
    };
    acts(0) == Some(true) && acts(1) == Some(false) && acts(2) == Some(false)
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    #[test]
    fn the_callback_is_the_one_that_only_acts_at_full_detail() {
        const TERRAIN: &str = ".?AVMegaClusterInstance@RBX@@";
        const LISTENER: &str = ".?AVGridListener@Voxel2@RBX@@";
        type Callback = fn(&mut CodeAssembler, u64) -> Built;
        // (listener, region, detail)
        let forms: [(&str, Callback); 3] = [
            ("hands the constant detail on", |asm, change| {
                let mut out = asm.create_label();
                asm.test(r8d, r8d)?;
                asm.jne(out)?;
                asm.sub(rcx, 0x90)?;
                asm.xor(r9d, r9d)?;
                asm.jmp(change)?;
                asm.set_label(&mut out)?;
                asm.ret()
            }),
            ("drops the detail nobody reads", |asm, change| {
                let mut whole = asm.create_label();
                asm.sub(rcx, 0x90)?;
                asm.cmp(r8d, 0)?;
                asm.je(whole)?;
                asm.ret()?;
                asm.set_label(&mut whole)?;
                asm.jmp(change)
            }),
            ("keeps the change in its own code", |asm, _| {
                let mut out = asm.create_label();
                asm.push(rbx)?;
                asm.mov(ebx, r8d)?;
                asm.cmp(ebx, 1)?;
                asm.jae(out)?;
                asm.mov(byte_ptr(rcx + 0x40), 1)?;
                asm.set_label(&mut out)?;
                asm.pop(rbx)?;
                asm.ret()
            }),
        ];
        for (name, form) in forms {
            for bases in [&[(LISTENER, 0x90)][..], &[]] {
                let mut sample = Sample::new();
                let nothing = sample.function(|asm| asm.ret());
                let always = sample.function(|asm| {
                    asm.mov(qword_ptr(rcx + 8), rdx)?;
                    asm.ret()
                });
                let callback = sample.function(|asm| form(asm, always));
                let whole = sample.table(TERRAIN, 0, bases, &[nothing]);
                let part = sample.table(TERRAIN, 0x90, bases, &[nothing, always, callback]);
                let found = listener(&sample.image());
                if bases.is_empty() {
                    assert!(found.is_err(), "{name}");
                    continue;
                }
                let found = found.expect(name);
                assert_eq!(
                    (found.terrain, found.offset, found.table, found.callback),
                    (whole as usize, 0x90, part as usize, 2),
                    "{name}"
                );
            }
        }
    }
}
