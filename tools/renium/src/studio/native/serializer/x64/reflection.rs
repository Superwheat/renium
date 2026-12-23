//! Reflected members, found by the static initializer that registers them:
//! it hands the member's name and its descriptor to a constructor and leaves
//! the descriptor with the table of its class and signature.
use super::flow::{Trace, Value, trace};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::collections::HashSet;

pub(crate) struct Registration {
    /// The descriptor object, in the image's writable data.
    pub(crate) descriptor: usize,
    /// The runtime type of the descriptor, and its table.
    pub(crate) kind: String,
    pub(crate) table: usize,
    /// Everything the initializer left in memory.
    pub(crate) memory: Vec<(Value, usize, Value)>,
}

impl Registration {
    /// The only function the descriptor holds, which is the member itself.
    pub(crate) fn function(&self, image: &PeImage<'_>) -> Result<usize> {
        let descriptor = Value::Const(self.descriptor as u64);
        let functions = self
            .memory
            .iter()
            .filter_map(|(address, _, value)| {
                let (Value::Const(_), at) = address.split() else {
                    return None;
                };
                let field = at.checked_sub(descriptor.split().1)?;
                (0..DESCRIPTOR_SIZE).contains(&field).then_some(())?;
                value
                    .constant()
                    .map(|value| value as usize)
                    .filter(|value| image.is_executable(*value))
            })
            .collect::<HashSet<_>>();
        anyhow::ensure!(
            functions.len() == 1,
            "The descriptor {} holds {} functions",
            self.kind,
            functions.len()
        );
        Ok(functions.into_iter().next().unwrap())
    }
}

const DESCRIPTOR_SIZE: i64 = 0x200;

/// The class and its bases, by their C++ names.
fn lineage(image: &PeImage<'_>, class: &str) -> Result<Vec<String>> {
    let kind = format!(".?AV{class}@RBX@@");
    let table = image.vtable(&kind)?;
    Ok(image
        .bases(table)
        .context("Studio class hierarchy is unreadable")?
        .into_iter()
        .filter_map(|base| Some(base.kind.strip_prefix(".?A")?.get(1..)?.to_owned()))
        .collect())
}

pub(crate) fn registration(image: &PeImage<'_>, class: &str, name: &str) -> Result<Registration> {
    let owners = lineage(image, class)?;
    let strings = image.text(name);
    let names = strings
        .iter()
        .map(|rva| Value::Const(*rva as u64))
        .collect::<HashSet<_>>();
    let mut found: Vec<(usize, Registration)> = Vec::new();
    for initializer in image.users(&strings) {
        let Some(trace) = run_initializer(image, initializer) else {
            continue;
        };
        for call in trace.calls() {
            let Some(descriptor) = call.arguments[0].constant().map(|at| at as usize) else {
                continue;
            };
            if !call.arguments[1..]
                .iter()
                .any(|value| names.contains(value))
                || found
                    .iter()
                    .any(|(_, known)| known.descriptor == descriptor)
            {
                continue;
            }
            let Some((kind, table)) = trace
                .memory
                .iter()
                .find(|(address, ..)| *address == call.arguments[0])
                .and_then(|(_, _, table)| {
                    let table = table.constant()? as usize;
                    Some((image.type_of_table(table)?, table))
                })
            else {
                continue;
            };
            let rank = descriptor_owner(kind)
                .and_then(|owner| owners.iter().position(|base| base == owner));
            if let Some(rank) = rank {
                let member = Registration {
                    descriptor,
                    kind: kind.to_owned(),
                    table,
                    memory: trace.memory.clone(),
                };
                found.push((rank, member));
            }
        }
    }
    // A class's own member hides one of the same name that it inherits.
    let nearest = found.iter().map(|(rank, _)| *rank).min();
    found.retain(|(rank, _)| Some(*rank) == nearest);
    anyhow::ensure!(
        found.len() == 1,
        "Studio registers {class}.{name} {} times",
        found.len()
    );
    Ok(found.remove(0).1)
}

/// The class argument of a descriptor template, `Selection@RBX@@` in
/// `.?AV?$BoundFuncDesc@VSelection@RBX@@...`.
fn descriptor_owner(kind: &str) -> Option<&str> {
    let (_, arguments) = kind.strip_prefix(".?AV?$")?.split_once("Desc")?;
    let (_, owner) = arguments.split_once('@')?;
    let end = owner.find("@@")? + 2;
    owner[..end].strip_prefix('V')
}

fn run_initializer(image: &PeImage<'_>, initializer: usize) -> Option<Trace> {
    const LONGEST: usize = 0x2000;
    let (start, end) = image
        .function_bounds(image.rva_to_offset(initializer).ok()?)
        .ok()?;
    if end - start > LONGEST {
        return None;
    }
    trace(image, initializer as u64, &|_, arguments, depth| {
        // The constructor writes the descriptor it is handed.
        depth < 2
            && arguments[0]
                .constant()
                .is_some_and(|at| image.holds(at as usize) && !image.is_executable(at as usize))
            && arguments[1..]
                .iter()
                .any(|value| value.constant().is_some_and(|at| image.holds(at as usize)))
    })
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const CHANGED: &str = ".?AV?$EventDesc@VObjectValue@RBX@@$$A6AXXZ@Reflection@RBX@@";
    const INHERITED: &str = ".?AV?$EventDesc@VInstance@RBX@@$$A6AXXZ@Reflection@RBX@@";
    const FOREIGN: &str = ".?AV?$EventDesc@VIntValue@RBX@@$$A6AXXZ@Reflection@RBX@@";

    /// A member whose own table and function its initializer writes itself,
    /// after the constructor of what all members share.
    fn finished_outside(sample: &mut Sample, name: &str, kind: &str, function: u64) {
        let [other, keep] = sample.others();
        let shared = sample.table(".?AVDescriptor@Reflection@RBX@@", 0, &[], &[other]);
        let table = sample.table(kind, 0, &[], &[other]);
        let name = sample.text(name);
        let descriptor = sample.data(0x80);
        let construct = sample.function(|asm| {
            asm.push(rdi)?;
            asm.mov(rdi, rcx)?;
            asm.lea_at(rax, shared)?;
            asm.mov(qword_ptr(rdi), rax)?;
            asm.mov(qword_ptr(rdi + 0x10), rdx)?;
            asm.mov(rax, rdi)?;
            asm.pop(rdi)?;
            asm.ret()
        });
        sample.function(|asm| {
            asm.sub(rsp, 0x28)?;
            asm.lea_at(rcx, descriptor)?;
            asm.lea_at(rdx, name)?;
            asm.call(construct)?;
            asm.lea_at(rcx, table)?;
            asm.store_at(descriptor, rcx)?;
            asm.lea_at(rcx, function)?;
            asm.store_at(descriptor + 0x38, rcx)?;
            asm.lea_at(rcx, descriptor)?;
            asm.add(rsp, 0x28)?;
            asm.jmp(keep)
        });
    }

    #[test]
    fn a_member_is_the_one_its_nearest_class_registers() {
        let sample = || {
            let mut sample = Sample::new();
            let [method, inherited, foreign] = sample.others();
            let bases = [(".?AVInstance@RBX@@", 0)];
            sample.table(".?AVObjectValue@RBX@@", 0, &bases, &[foreign]);
            sample.member("Changed", INHERITED, &[foreign], inherited);
            finished_outside(&mut sample, "Changed", FOREIGN, foreign);
            (sample, method, inherited)
        };
        let found = |sample: &Sample| {
            let image = sample.image();
            let member = registration(&image, "ObjectValue", "Changed")?;
            Ok::<_, anyhow::Error>((member.kind.clone(), member.function(&image)? as u64))
        };
        let (from_base, _, inherited) = sample();
        assert_eq!(
            found(&from_base).unwrap(),
            (INHERITED.to_owned(), inherited)
        );

        let (mut in_constructor, method, _) = sample();
        in_constructor.member("Changed", CHANGED, &[method], method);
        let (mut outside, same, _) = sample();
        finished_outside(&mut outside, "Changed", CHANGED, same);
        assert_eq!(method, same);
        for sample in [&in_constructor, &outside] {
            assert_eq!(found(sample).unwrap(), (CHANGED.to_owned(), method));
        }
        in_constructor.member("Changed", CHANGED, &[method], method);
        assert!(found(&in_constructor).is_err());
    }
}
