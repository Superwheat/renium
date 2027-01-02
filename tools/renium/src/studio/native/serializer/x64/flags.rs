//! Studio's own flags: where the engine keeps the value of the one with a
//! name. It registers both together, by a call or in a table.
use super::engine::only;
use super::flow::{Value, not_followed, trace};
use super::image::PeImage;
use anyhow::Result;

pub(crate) fn storage(image: &PeImage<'_>, name: &str) -> Result<usize> {
    let texts = image.text(name);
    let is_name = |value: &Value| {
        value
            .constant()
            .is_some_and(|at| texts.contains(&(at as usize)))
    };
    let users = image
        .users(&texts)
        .into_iter()
        .filter_map(|function| trace(image, function as u64, &not_followed))
        .collect::<Vec<_>>();
    let called = users
        .iter()
        .flat_map(|trace| trace.calls())
        .filter(|call| call.arguments.iter().any(is_name))
        .flat_map(|call| call.arguments.iter().filter_map(Value::constant))
        .map(|at| at as usize)
        .filter(|at| image.is_writable(*at));
    // The flag itself holds its name behind its value, from the start or once
    // its initializer ran.
    let named = |flag: &usize| {
        let label = flag + 8;
        image
            .pointer(label)
            .is_some_and(|text| texts.contains(&text))
            || users
                .iter()
                .flat_map(|trace| &trace.memory)
                .any(|(address, _, value)| *address == Value::Const(label as u64) && is_name(value))
    };
    only(
        &format!("value of the flag {name}"),
        called.chain(rows(image, &texts)).filter(named),
    )
}

/// The value of a flag that is registered in a table, whatever its type.
pub(crate) fn listed(image: &PeImage<'_>, name: &str) -> Result<usize> {
    only(
        &format!("row of the flag {name}"),
        rows(image, &image.text(name)),
    )
}

/// The next writable address in each row that begins with one of these names.
fn rows(image: &PeImage<'_>, names: &[usize]) -> impl Iterator<Item = usize> {
    const ROW: usize = 4;
    image.pointers(names).into_iter().filter_map(|(_, slot)| {
        (1..ROW)
            .filter_map(|next| image.pointer(slot + next * 8))
            .find(|at| image.is_writable(*at))
    })
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    const NAME: &str = "RemoveSomeDialog";

    #[test]
    fn a_flag_is_registered_by_a_call_or_in_a_table() {
        let mut sample = Sample::new();
        let name = sample.text(NAME);
        let flag = sample.data(0x20);
        sample.function(|asm| {
            asm.sub(rsp, 0x18)?;
            asm.lea_at(rax, name)?;
            asm.mov(qword_ptr(rsp + 8), 16)?;
            asm.mov(qword_ptr(rsp), rax)?;
            asm.movups(xmm0, xmmword_ptr(rsp))?;
            asm.lea_at(rdx, flag)?;
            asm.movups(xmmword_ptr(rdx + 8), xmm0)?;
            asm.add(rsp, 0x18)?;
            asm.ret()
        });
        assert!(storage(&sample.image(), NAME).is_err());
        let [register] = sample.others();
        sample.leaf(|asm| asm.ret());
        sample.leaf(|asm| {
            asm.mov(r8d, 1)?;
            asm.lea_at(rdx, flag)?;
            asm.lea_at(rcx, name)?;
            asm.jmp(register)
        });
        assert_eq!(storage(&sample.image(), NAME).unwrap(), flag as usize);

        let mut sample = Sample::new();
        let [name, other] = [NAME, "RemoveOtherDialog"].map(|text| sample.text(text));
        let [flag, next] = [name, other].map(|text| {
            let flag = sample.data(0x20);
            sample.pointer_at(flag + 8, text);
            flag
        });
        assert!(storage(&sample.image(), NAME).is_err());
        sample.pointers(&[other, 0, next, 0, name, 0, flag, 0]);
        assert_eq!(storage(&sample.image(), NAME).unwrap(), flag as usize);
    }

    #[test]
    fn the_limit_of_pictures_a_second_is_found_by_its_name() {
        let name = crate::studio::film::FRAME_LIMIT;
        let mut sample = Sample::new();
        let [text, longer] = [name, "TaskSchedulerTargetFpsOther"].map(|text| sample.text(text));
        let [limit, other] = [0x10, 0x10].map(|size| sample.data(size));
        sample.pointers(&[longer, 27, other, 2]);
        assert!(listed(&sample.image(), name).is_err());
        sample.pointers(&[text, name.len() as u64, limit, 2]);
        assert_eq!(listed(&sample.image(), name).unwrap(), limit as usize);
    }
}
