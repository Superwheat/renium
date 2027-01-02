//! A Studio executable as it lies in its file: strings, runtime types,
//! functions, and what refers to them.
use anyhow::{Context, Result, bail};
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction};
use memchr::memmem;
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use super::flow::{Code, Range, instructions};

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
pub(crate) struct PeSection {
    pub(crate) name: [u8; 8],
    pub(crate) virtual_size: usize,
    pub(crate) virtual_address: usize,
    pub(crate) raw_size: usize,
    pub(crate) raw_offset: usize,
    pub(crate) characteristics: u32,
}

const EXECUTABLE: u32 = 0x2000_0000;
/// Where a type descriptor keeps its mangled name.
const TYPE_NAME: usize = 16;
const WRITABLE: u32 = 0x8000_0000;

pub(crate) struct PeImage<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) image_base: usize,
    pub(crate) sections: Vec<PeSection>,
    pub(crate) image_stamp: [u32; 3],
    pub(crate) index: Arc<Index>,
}

/// Where a program names its own addresses, each kind found in one pass as it
/// is first asked for: sorted pairs of an address and the place that names it.
#[derive(Default)]
pub(crate) struct Index {
    references: OnceLock<Vec<(u32, u32)>>,
    pointers: OnceLock<Vec<(u32, u32)>>,
    /// Where the tables of a runtime type are described, by the type.
    locators: OnceLock<HashMap<u32, Vec<Locator>>>,
}

fn naming(pairs: &[(u32, u32)], targets: &[usize]) -> Vec<(usize, usize)> {
    let mut found = targets
        .iter()
        .flat_map(|target| {
            let from = pairs.partition_point(|(named, _)| (*named as usize) < *target);
            pairs[from..]
                .iter()
                .take_while(|(named, _)| *named as usize == *target)
        })
        .map(|(target, at)| (*target as usize, *at as usize))
        .collect::<Vec<_>>();
    found.sort_unstable();
    found.dedup();
    found
}

/// A function table and the part of its object that points at it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Table<'a> {
    pub(crate) kind: &'a str,
    pub(crate) offset: usize,
    pub(crate) address: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Base<'a> {
    pub(crate) kind: &'a str,
    pub(crate) offset: usize,
    /// Reached through a table of virtual bases, not at `offset`.
    pub(crate) indirect: bool,
}

#[derive(Clone, Copy)]
struct Locator {
    at: usize,
    offset: usize,
    kind: usize,
    hierarchy: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Import<'a> {
    pub(crate) library: &'a str,
    pub(crate) name: &'a str,
    pub(crate) slot: usize,
}

/// Where a function begins and ends, and its unwind information.
type UnwindEntry = (usize, usize, usize);
/// Where the space between two unwind entries begins and ends.
type Gap = (usize, usize);

impl<'a> PeImage<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() < 0x40 {
            bail!("Studio executable is too small");
        }
        let pe_offset = read_u32(bytes, 0x3c)? as usize;
        if read_u32(bytes, pe_offset)? != 0x4550 {
            bail!("Studio executable is not PE");
        }
        let section_count = read_u16(bytes, pe_offset + 6)? as usize;
        let optional_size = read_u16(bytes, pe_offset + 20)? as usize;
        let optional_offset = pe_offset + 24;
        if optional_size < 68 {
            bail!("Studio executable optional header is truncated");
        }
        if read_u16(bytes, optional_offset)? != 0x20b {
            bail!("Studio executable is not PE32+");
        }
        let image_base = read_u64(bytes, optional_offset + 24)? as usize;
        let section_offset = optional_offset + optional_size;
        slice(
            bytes,
            section_offset,
            section_count
                .checked_mul(40)
                .context("Studio section table overflowed")?,
        )?;
        let mut sections = Vec::with_capacity(section_count);
        for index in 0..section_count {
            let offset = section_offset + index * 40;
            let mut name = [0; 8];
            name.copy_from_slice(slice(bytes, offset, 8)?);
            sections.push(PeSection {
                name,
                virtual_size: read_u32(bytes, offset + 8)? as usize,
                virtual_address: read_u32(bytes, offset + 12)? as usize,
                raw_size: read_u32(bytes, offset + 16)? as usize,
                raw_offset: read_u32(bytes, offset + 20)? as usize,
                characteristics: read_u32(bytes, offset + 36)?,
            });
        }
        for section in &sections {
            slice(bytes, section.raw_offset, section.raw_size)?;
        }
        Ok(Self {
            bytes,
            image_base,
            sections,
            image_stamp: [
                read_u32(bytes, pe_offset + 8)?,
                read_u32(bytes, optional_offset + 56)?,
                read_u32(bytes, optional_offset + 64)?,
            ],
            index: Arc::default(),
        })
    }

    pub(crate) fn section(&self, name: &[u8]) -> Result<PeSection> {
        self.sections
            .iter()
            .copied()
            .find(|section| {
                let end = section
                    .name
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(section.name.len());
                &section.name[..end] == name
            })
            .with_context(|| {
                format!(
                    "Studio executable is missing {}",
                    String::from_utf8_lossy(name)
                )
            })
    }

    fn section_bytes(&self, name: &[u8]) -> Result<(PeSection, &'a [u8])> {
        let section = self.section(name)?;
        Ok((
            section,
            slice(self.bytes, section.raw_offset, section.raw_size)?,
        ))
    }

    pub(crate) fn offset_to_rva(&self, offset: usize) -> Result<usize> {
        for section in &self.sections {
            if offset >= section.raw_offset && offset < section.raw_offset + section.raw_size {
                return Ok(section.virtual_address + offset - section.raw_offset);
            }
        }
        bail!("Studio file offset 0x{offset:X} is not mapped")
    }

    pub(crate) fn rva_to_offset(&self, rva: usize) -> Result<usize> {
        for section in &self.sections {
            if rva >= section.virtual_address && rva < section.virtual_address + section.raw_size {
                return Ok(section.raw_offset + rva - section.virtual_address);
            }
        }
        bail!("Studio RVA 0x{rva:X} is not mapped")
    }

    pub(crate) fn holds(&self, rva: usize) -> bool {
        self.sections.iter().any(|section| {
            (section.virtual_address..section.virtual_address + section.virtual_size).contains(&rva)
        })
    }

    pub(crate) fn is_executable(&self, rva: usize) -> bool {
        self.lies_in(rva, EXECUTABLE)
    }

    pub(crate) fn is_writable(&self, rva: usize) -> bool {
        self.lies_in(rva, WRITABLE)
    }

    fn lies_in(&self, rva: usize, kind: u32) -> bool {
        self.sections.iter().any(|section| {
            // What is writable may lie behind what the file holds.
            let size = match kind {
                WRITABLE => section.virtual_size,
                _ => section.raw_size,
            };
            section.characteristics & kind != 0
                && rva
                    .checked_sub(section.virtual_address)
                    .is_some_and(|offset| offset < size)
        })
    }

    pub(crate) fn require_executable_rva(&self, rva: usize) -> Result<()> {
        anyhow::ensure!(
            self.is_executable(rva),
            "Studio function target 0x{rva:X} is outside executable code"
        );
        Ok(())
    }

    pub(crate) fn function_end(&self, offset: usize) -> Result<usize> {
        self.function_bounds(offset).map(|(_, end)| end)
    }

    pub(crate) fn function_bounds(&self, offset: usize) -> Result<(usize, usize)> {
        let (begin, end, _) = self
            .unwind_entry(self.offset_to_rva(offset)?)?
            .ok()
            .context("Studio call site has no x64 unwind function boundary")?;
        Ok((self.rva_to_offset(begin)?, self.rva_to_offset(end - 1)? + 1))
    }

    /// The unwind entry around an address, or the space between two around it.
    fn unwind_entry(&self, rva: usize) -> Result<Result<UnwindEntry, Gap>> {
        let table = self.section(b".pdata")?;
        let (mut low, mut high) = (0, table.raw_size / 12);
        let (mut before, mut following) = (0, usize::MAX);
        while low < high {
            let middle = low + (high - low) / 2;
            let entry = table.raw_offset + middle * 12;
            let begin = read_u32(self.bytes, entry)? as usize;
            let end = read_u32(self.bytes, entry + 4)? as usize;
            // Zeroes fill the table up to its section's size.
            if begin == 0 || rva < begin {
                if begin != 0 {
                    following = begin;
                }
                high = middle;
            } else if rva >= end {
                before = end;
                low = middle + 1;
            } else {
                return Ok(Ok((begin, end, read_u32(self.bytes, entry + 8)? as usize)));
            }
        }
        Ok(Err((before, following)))
    }

    /// The entry of the function an address belongs to. A function split into
    /// fragments has unwind entries that name the one they continue.
    pub(crate) fn function_of(&self, rva: usize) -> Option<usize> {
        const CHAINED: u8 = 4;
        let (mut begin, _, mut unwind) = self.unwind_entry(rva).ok()?.ok()?;
        for _ in 0..8 {
            let at = self.rva_to_offset(unwind).ok()?;
            let header = slice(self.bytes, at, 4).ok()?;
            if header[0] >> 3 & CHAINED == 0 {
                return Some(begin);
            }
            let parent = at + 4 + 2 * ((usize::from(header[2]) + 1) & !1);
            begin = read_u32(self.bytes, parent).ok()? as usize;
            unwind = read_u32(self.bytes, parent + 8).ok()? as usize;
        }
        None
    }

    /// The function an address belongs to that has no unwind entry: between two
    /// entries lie only such functions, one after another, and their padding.
    fn leaf_of(&self, rva: usize) -> Option<usize> {
        const PADDING: u8 = 0xcc;
        let (before, _) = self.unwind_entry(rva).ok()?.err()?;
        let mut at = before.max(self.section(b".text").ok()?.virtual_address);
        loop {
            let from = self.rva_to_offset(at).ok()?;
            at += self.bytes[from..]
                .iter()
                .position(|byte| *byte != PADDING)?;
            let end = instructions(self, at as u64)?.last()?.next_ip() as usize;
            if rva < end {
                return (at <= rva).then_some(at);
            }
            at = end;
        }
    }

    /// The function around an address, whether it has an unwind entry or not.
    pub(crate) fn around(&self, rva: usize) -> Option<usize> {
        self.function_of(rva).or_else(|| self.leaf_of(rva))
    }

    /// The code around an address as it lies there, also what only a jump
    /// table leads to.
    pub(crate) fn listing(&self, rva: usize) -> Option<Vec<Instruction>> {
        let (begin, end) = match self.unwind_entry(rva).ok()? {
            Ok((begin, end, _)) => (begin as u64, end as u64),
            Err(_) => {
                let leaf = self.leaf_of(rva)? as u64;
                (leaf, instructions(self, leaf)?.last()?.next_ip())
            }
        };
        let bytes = self.bytes(begin, end)?;
        let code = Decoder::with_ip(64, bytes, begin, DecoderOptions::NONE);
        Some(code.into_iter().collect())
    }

    pub(crate) fn string(&self, rva: usize) -> Result<&'a str> {
        let start = self.rva_to_offset(rva)?;
        let bytes = &self.bytes[start..];
        let len =
            memchr::memchr(0, &bytes[..bytes.len().min(4096)]).context("Unterminated PE name")?;
        std::str::from_utf8(&bytes[..len]).context("PE name is not UTF-8")
    }

    /// Every place this exact text, ended by a zero byte, begins at.
    pub(crate) fn text(&self, text: &str) -> Vec<usize> {
        let wanted = [text.as_bytes(), b"\0"].concat();
        let find = |name: &&[u8]| {
            let (section, bytes) = self.section_bytes(name).ok()?;
            let places = memmem::find_iter(bytes, &wanted)
                .filter(|at| *at == 0 || !bytes[at - 1].is_ascii_graphic())
                .map(|at| section.virtual_address + at);
            Some(places.collect::<Vec<_>>())
        };
        [&b".rdata"[..], b".data"]
            .iter()
            .filter_map(find)
            .flatten()
            .collect()
    }

    /// Where code takes the address of, calls or jumps to one of `targets`,
    /// as (target, site) pairs.
    pub(crate) fn references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let index = self.index.references.get_or_init(|| self.find_references());
        naming(index, targets)
    }

    fn find_references(&self) -> Vec<(u32, u32)> {
        const CHUNK: usize = 1 << 20;
        let Ok((section, code)) = self.section_bytes(b".text") else {
            return Vec::new();
        };
        let mut found = (0..code.len().div_ceil(CHUNK))
            .into_par_iter()
            .flat_map_iter(|chunk| {
                let start = chunk * CHUNK;
                let end = (start + CHUNK).min(code.len());
                memchr::memchr3_iter(0x8d, 0xe8, 0xe9, &code[start..end]).filter_map(move |at| {
                    let at = start + at;
                    let (site, displacement) = if code[at] == 0x8d {
                        let rex = *code.get(at.checked_sub(1)?)?;
                        if !matches!(rex, 0x48 | 0x4c) || code.get(at + 1)? & 0xc7 != 5 {
                            return None;
                        }
                        (at - 1, at + 2)
                    } else {
                        (at, at + 1)
                    };
                    let by = i32::from_le_bytes(
                        code.get(displacement..displacement + 4)?.try_into().ok()?,
                    );
                    let target = (section.virtual_address + displacement + 4)
                        .checked_add_signed(by as isize)?;
                    (target < self.image_stamp[1] as usize)
                        .then_some((target as u32, (section.virtual_address + site) as u32))
                })
            })
            .collect::<Vec<_>>();
        found.par_sort_unstable();
        found
    }

    /// The functions that call what a slot for an imported function holds.
    pub(crate) fn users_of_slot(&self, slot: usize) -> Vec<usize> {
        const CALL: [u8; 2] = [0xff, 0x15];
        let Ok((section, code)) = self.section_bytes(b".text") else {
            return Vec::new();
        };
        let mut functions = memchr::memmem::find_iter(code, &CALL)
            .filter_map(|at| {
                let by = i32::from_le_bytes(code.get(at + 2..at + 6)?.try_into().ok()?);
                let site = section.virtual_address + at;
                let target = (site + 6).checked_add_signed(by as isize)?;
                (target == slot).then(|| self.function_of(site))?
            })
            .collect::<Vec<_>>();
        functions.dedup();
        functions
    }

    /// The functions this one calls or continues in.
    pub(crate) fn callees(&self, function: usize) -> Vec<usize> {
        let near = |i: &Instruction| match i.flow_control() {
            FlowControl::Call | FlowControl::UnconditionalBranch => {
                Some(i.near_branch_target() as usize)
            }
            _ => None,
        };
        let mut found = instructions(self, function as u64)
            .iter()
            .flatten()
            .filter_map(near)
            .filter(|target| {
                self.is_executable(*target) && self.function_of(*target) != Some(function)
            })
            .collect::<Vec<_>>();
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Every (target, function) pair in which the function refers to one of
    /// `targets`.
    pub(crate) fn callers(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let mut pairs = self
            .references(targets)
            .into_iter()
            .filter_map(|(target, site)| {
                let function = self.around(site)?;
                Some((target, function))
            })
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    /// The functions that refer to one of `targets`.
    pub(crate) fn users(&self, targets: &[usize]) -> Vec<usize> {
        let mut functions = self
            .callers(targets)
            .into_iter()
            .map(|(_, function)| function)
            .collect::<Vec<_>>();
        functions.sort_unstable();
        functions.dedup();
        functions
    }

    /// The address after an instruction.
    pub(crate) fn after(&self, at: usize) -> Option<usize> {
        let bytes = self.bytes.get(self.rva_to_offset(at).ok()?..)?;
        let i = Decoder::with_ip(64, bytes, at as u64, DecoderOptions::NONE).decode();
        (!i.is_invalid()).then(|| i.next_ip() as usize)
    }

    /// The functions that use every one of these texts.
    pub(crate) fn users_of_all(&self, texts: &[&str]) -> Vec<usize> {
        let users = |text: &&str| {
            let places = self.text(text);
            let uses = self.uses(&places).into_iter();
            let functions = uses.filter_map(|(_, site)| self.function_of(site));
            (!places.is_empty()).then(|| functions.collect::<BTreeSet<_>>())
        };
        let all = texts.iter().filter_map(users).reduce(|all, by| &all & &by);
        all.into_iter().flatten().collect()
    }

    /// Where code uses a text that lies at these places, as (place, site)
    /// pairs: it takes the address or, where no code does, copies the text
    /// piece by piece.
    pub(crate) fn uses(&self, places: &[usize]) -> Vec<(usize, usize)> {
        let uses = self.references(places);
        if uses.is_empty() && !places.is_empty() {
            self.reads(places)
        } else {
            uses
        }
    }

    fn reads(&self, places: &[usize]) -> Vec<(usize, usize)> {
        const CHUNK: usize = 1 << 20;
        const DISTANCE: usize = 4;
        let Ok((section, code)) = self.section_bytes(b".text") else {
            return Vec::new();
        };
        let named = |(at, by): (usize, &[u8])| {
            let by = i32::from_le_bytes(by.try_into().ok()?);
            let place = (at + DISTANCE).wrapping_add_signed(by as isize);
            places.contains(&place).then_some((place, at))
        };
        // The same bytes may be a part of something else.
        let read = |(place, at): (usize, usize)| {
            let code = self.listing(at)?;
            let mut around = (code.iter()).filter(|i| (i.ip()..i.next_ip()).contains(&(at as u64)));
            let read = around.find(|i| {
                i.is_ip_rel_memory_operand() && i.ip_rel_memory_address() == place as u64
            })?;
            Some((place, read.ip() as usize))
        };
        (0..code.len().div_ceil(CHUNK))
            .into_par_iter()
            .flat_map_iter(|chunk| {
                let start = chunk * CHUNK;
                let end = (start + CHUNK + DISTANCE - 1).min(code.len());
                (section.virtual_address + start..).zip(code[start..end].windows(DISTANCE))
            })
            .filter_map(named)
            .filter_map(read)
            .collect()
    }

    /// The slots in writable data that point at this from the start.
    pub(crate) fn variables(&self, target: usize) -> Vec<usize> {
        let Ok((section, bytes)) = self.section_bytes(b".data") else {
            return Vec::new();
        };
        let address = (self.image_base + target).to_le_bytes();
        let slots = memmem::find_iter(bytes, &address).map(|at| section.virtual_address + at);
        slots.filter(|at| at % 8 == 0).collect()
    }

    /// The slots in read-only data that point at one of `targets`.
    pub(crate) fn pointers(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let index = self.index.pointers.get_or_init(|| self.find_pointers());
        naming(index, targets)
    }

    fn find_pointers(&self) -> Vec<(u32, u32)> {
        let Ok((section, bytes)) = self.section_bytes(b".rdata") else {
            return Vec::new();
        };
        let mut found = bytes
            .par_chunks_exact(8)
            .enumerate()
            .filter_map(|(index, value)| {
                let target = (u64::from_le_bytes(value.try_into().unwrap()) as usize)
                    .checked_sub(self.image_base)?;
                (target < self.image_stamp[1] as usize)
                    .then_some((target as u32, (section.virtual_address + index * 8) as u32))
            })
            .collect::<Vec<_>>();
        found.par_sort_unstable();
        found
    }

    /// The tables of every runtime type whose mangled name begins with
    /// `prefix` and passes `accept`. The runtime keeps the readable name in
    /// the type as well, so types lie in writable data.
    pub(crate) fn tables(&self, prefix: &str, accept: impl Fn(&str) -> bool) -> Vec<Table<'a>> {
        let mut kinds = HashMap::new();
        for section in &self.sections {
            let Ok(bytes) = slice(self.bytes, section.raw_offset, section.raw_size) else {
                continue;
            };
            if section.characteristics & WRITABLE == 0 {
                continue;
            }
            for at in memmem::find_iter(bytes, prefix.as_bytes()) {
                let rva = section.virtual_address + at;
                if let Ok(kind) = self.string(rva)
                    && rva >= TYPE_NAME
                    && accept(kind)
                {
                    kinds.insert((rva - TYPE_NAME) as u32, kind);
                }
            }
        }
        let index = self.index.locators.get_or_init(|| self.find_locators());
        let locators = kinds
            .into_iter()
            .filter_map(|(rva, kind)| Some((kind, index.get(&rva)?)))
            .flat_map(|(kind, locators)| locators.iter().map(move |at| (at.at, (kind, at.offset))))
            .collect::<HashMap<_, _>>();
        self.pointers(&locators.keys().copied().collect::<Vec<_>>())
            .into_iter()
            .map(|(locator, slot)| {
                let (kind, offset) = locators[&locator];
                Table {
                    kind,
                    offset,
                    address: slot + 8,
                }
            })
            .collect()
    }

    fn find_locators(&self) -> HashMap<u32, Vec<Locator>> {
        let mut found = HashMap::<u32, Vec<Locator>>::new();
        let Ok((section, bytes)) = self.section_bytes(b".rdata") else {
            return found;
        };
        for (index, signature) in bytes.chunks_exact(4).enumerate() {
            if signature == [1, 0, 0, 0]
                && let Some(locator) = self.locator(section.virtual_address + index * 4)
            {
                found.entry(locator.kind as u32).or_default().push(locator);
            }
        }
        found
    }

    /// The table at the start of an object of exactly this runtime type.
    pub(crate) fn vtable(&self, kind: &str) -> Result<usize> {
        let found = self
            .tables(kind, |candidate| candidate == kind)
            .into_iter()
            .filter(|table| table.offset == 0)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            found.len() == 1,
            "Studio type {kind} has {} tables",
            found.len()
        );
        Ok(found[0].address)
    }

    fn locator(&self, at: usize) -> Option<Locator> {
        let bytes = slice(self.bytes, self.rva_to_offset(at).ok()?, 24).ok()?;
        let word = |offset| read_u32(bytes, offset).ok().map(|word| word as usize);
        (word(0)? == 1 && word(20)? == at).then_some(Locator {
            at,
            offset: word(4)?,
            kind: word(12)?,
            hierarchy: word(16)?,
        })
    }

    /// The runtime type of a whole object that begins with this table.
    pub(crate) fn type_of_table(&self, table: usize) -> Option<&'a str> {
        let locator = self.locator(self.pointer(table.checked_sub(8)?)?)?;
        (locator.offset == 0).then_some(())?;
        self.string(locator.kind + TYPE_NAME).ok()
    }

    /// The type a table belongs to and everything it inherits from.
    pub(crate) fn bases(&self, table: usize) -> Option<Vec<Base<'a>>> {
        let locator = self.locator(self.pointer(table.checked_sub(8)?)?)?;
        let word = |rva| {
            read_u32(self.bytes, self.rva_to_offset(rva).ok()?)
                .ok()
                .map(|word| word as usize)
        };
        let count = word(locator.hierarchy + 8)?;
        let entries = word(locator.hierarchy + 12)?;
        (0..count.min(256))
            .map(|index| {
                let base = word(entries + index * 4)?;
                Some(Base {
                    kind: self.string(word(base)? + TYPE_NAME).ok()?,
                    offset: word(base + 8)?,
                    indirect: word(base + 12)? != u32::MAX as usize,
                })
            })
            .collect()
    }

    /// The image address a pointer in the file holds.
    pub(crate) fn pointer(&self, rva: usize) -> Option<usize> {
        let at = self.rva_to_offset(rva).ok()?;
        (read_u64(self.bytes, at).ok()? as usize)
            .checked_sub(self.image_base)
            .filter(|rva| *rva < self.image_stamp[1] as usize)
    }

    /// The table a slot in read-only data is a part of.
    pub(crate) fn table_of(&self, slot: usize) -> Option<usize> {
        (0..=slot / 8)
            .map(|back| slot - back * 8)
            .take_while(|at| {
                self.pointer(*at)
                    .is_some_and(|method| self.is_executable(method))
            })
            .find(|table| {
                table
                    .checked_sub(8)
                    .and_then(|at| self.locator(self.pointer(at)?))
                    .is_some()
            })
    }

    /// The functions of a table, up to the first slot that holds none.
    pub(crate) fn methods(&self, table: usize) -> Vec<usize> {
        (0..1024)
            .map_while(|slot| self.pointer(table + slot * 8))
            .take_while(|method| self.is_executable(*method))
            .collect()
    }

    pub(crate) fn directory(&self, index: usize) -> Result<(usize, usize)> {
        let optional = read_u32(self.bytes, 0x3c)? as usize + 24;
        anyhow::ensure!(
            index < read_u32(self.bytes, optional + 108)? as usize,
            "PE directory is absent"
        );
        Ok((
            read_u32(self.bytes, optional + 112 + index * 8)? as usize,
            read_u32(self.bytes, optional + 116 + index * 8)? as usize,
        ))
    }

    pub(crate) fn imports(&self) -> Result<Vec<Import<'a>>> {
        let (rva, size) = self.directory(1)?;
        let mut found = Vec::new();
        for entry in (0..size / 20).map(|index| rva + index * 20) {
            let entry = self.rva_to_offset(entry)?;
            let library = read_u32(self.bytes, entry + 12)? as usize;
            if library == 0 {
                break;
            }
            let library = self.string(library)?;
            let slots = read_u32(self.bytes, entry + 16)? as usize;
            let names = match read_u32(self.bytes, entry)? as usize {
                0 => slots,
                names => names,
            };
            let names = self.rva_to_offset(names)?;
            for index in 0.. {
                let name = read_u64(self.bytes, names + index * 8)?;
                if name == 0 {
                    break;
                }
                if name >> 63 == 0 {
                    found.push(Import {
                        library,
                        name: self.string(name as usize + 2)?,
                        slot: slots + index * 8,
                    });
                }
            }
        }
        Ok(found)
    }

    /// The slot of one imported function.
    pub(crate) fn import(&self, name: &str) -> Result<usize> {
        let slots = self
            .imports()?
            .into_iter()
            .filter(|import| import.name == name)
            .map(|import| import.slot)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            slots.len() == 1,
            "Studio imports {name} {} times",
            slots.len()
        );
        Ok(slots[0])
    }

    /// The exported functions this library holds itself.
    pub(crate) fn exports(&self) -> Result<HashMap<&'a str, usize>> {
        let (rva, size) = self.directory(0)?;
        let start = self.rva_to_offset(rva)?;
        let count = read_u32(self.bytes, start + 24)? as usize;
        let functions = self.rva_to_offset(read_u32(self.bytes, start + 28)? as usize)?;
        let names = self.rva_to_offset(read_u32(self.bytes, start + 32)? as usize)?;
        let ordinals = self.rva_to_offset(read_u32(self.bytes, start + 36)? as usize)?;
        let mut found = HashMap::new();
        for index in 0..count {
            let ordinal = read_u16(self.bytes, ordinals + index * 2)? as usize;
            anyhow::ensure!(
                ordinal < read_u32(self.bytes, start + 20)? as usize,
                "Invalid PE export ordinal"
            );
            let target = read_u32(self.bytes, functions + ordinal * 4)? as usize;
            // An address inside the table itself names a function elsewhere.
            if !(rva..rva + size).contains(&target) {
                let name = self.string(read_u32(self.bytes, names + index * 4)? as usize)?;
                found.insert(name, target);
            }
        }
        Ok(found)
    }

    /// Where an exported function or value is.
    pub(crate) fn export(&self, name: &str) -> Result<usize> {
        self.exports()?
            .get(name)
            .copied()
            .with_context(|| format!("Required export {name} is absent"))
    }
}

impl Code for PeImage<'_> {
    fn range(&self, at: u64) -> Option<Range> {
        const LEAF: usize = 512;
        let rva = usize::try_from(at).ok()?;
        if !self.is_executable(rva) {
            return None;
        }
        Some(match self.unwind_entry(rva).ok()? {
            Ok((start, end, _)) => Range {
                start: start as u64,
                end: end as u64,
                function: self.function_of(rva)? as u64,
            },
            // A leaf function needs no unwind entry of its own.
            Err((_, following)) => Range {
                start: at,
                end: following.min(rva + LEAF) as u64,
                function: at,
            },
        })
    }

    fn bytes(&self, start: u64, end: u64) -> Option<&[u8]> {
        let at = self.rva_to_offset(usize::try_from(start).ok()?).ok()?;
        self.bytes
            .get(at..at.checked_add(usize::try_from(end.checked_sub(start)?).ok()?)?)
    }

    fn constant(&self, at: u64, size: usize) -> Option<u64> {
        const IMPORT_SLOTS: usize = 12;
        let rva = usize::try_from(at).ok()?;
        let section = self.sections.iter().find(|section| {
            (section.virtual_address..section.virtual_address + section.raw_size).contains(&rva)
        })?;
        if section.characteristics & WRITABLE != 0 || !matches!(size, 1 | 2 | 4 | 8) {
            return None;
        }
        if let Ok((slots, length)) = self.directory(IMPORT_SLOTS)
            && (slots..slots + length).contains(&rva)
        {
            return None;
        }
        let bytes = slice(self.bytes, self.rva_to_offset(rva).ok()?, size).ok()?;
        let mut value = [0; 8];
        value[..size].copy_from_slice(bytes);
        let value = u64::from_le_bytes(value);
        Some(match self.pointer(rva) {
            Some(target) if size == 8 => target as u64,
            _ => value,
        })
    }
}

pub(crate) fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(slice(bytes, offset, 2)?.try_into()?))
}

pub(crate) fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(slice(bytes, offset, 4)?.try_into()?))
}

pub(crate) fn read_i32(bytes: &[u8], offset: usize) -> Result<i32> {
    Ok(read_u32(bytes, offset)? as i32)
}

pub(crate) fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(slice(bytes, offset, 8)?.try_into()?))
}

pub(crate) fn slice(bytes: &[u8], offset: usize, size: usize) -> Result<&[u8]> {
    bytes
        .get(offset..offset.saturating_add(size))
        .context("Studio executable structure is truncated")
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Sample};
    use super::{read_i32, read_u32};
    use iced_x86::code_asm::*;

    #[test]
    fn a_number_is_read_with_its_sign_and_not_past_the_end() {
        let bytes = [7, 0xfe, 0xff, 0xff, 0xff, 0];
        assert_eq!(read_i32(&bytes, 1).unwrap(), -2);
        assert_eq!(read_u32(&bytes, 1).unwrap(), 0xffff_fffe);
        assert!(read_i32(&bytes, 3).is_err() && read_i32(&bytes, usize::MAX).is_err());
    }

    #[test]
    fn a_table_says_what_it_belongs_to_and_code_split_off_stays_with_its_function() {
        let mut sample = Sample::new();
        let text = sample.text("cold");
        let [method] = sample.others();
        let part = sample.function(|asm| {
            asm.lea_at(rcx, text)?;
            asm.jmp(method)
        });
        let whole = sample.function(|asm| {
            asm.test(rcx, rcx)?;
            asm.je(part)?;
            asm.ret()
        });
        sample.split_off(part, whole);
        let bases = [(".?AVWidget@RBX@@", 0), (".?AVListener@RBX@@", 0x90)];
        let table = sample.table(".?AVButton@RBX@@", 0, &bases, &[method, whole]);
        let listener = sample.table(".?AVButton@RBX@@", 0x90, &bases, &[method]);
        let [table, listener] = [table, listener].map(|table| table as usize);
        let image = sample.image();

        assert_eq!(image.users(&image.text("cold")), [whole as usize]);
        assert_eq!(image.callees(whole as usize), [method as usize]);
        assert_eq!(image.vtable(".?AVButton@RBX@@").unwrap(), table);
        assert!(image.vtable(".?AVWidget@RBX@@").is_err());
        assert_eq!(image.type_of_table(table), Some(".?AVButton@RBX@@"));
        assert_eq!(image.type_of_table(listener), None);
        assert_eq!(
            image.methods(table),
            [method, whole].map(|method| method as usize)
        );
        assert_eq!(image.table_of(table + 8), Some(table));
        let bases = image.bases(listener).unwrap();
        let bases = bases
            .iter()
            .map(|base| (base.kind, base.offset, base.indirect));
        assert_eq!(
            bases.collect::<Vec<_>>(),
            [
                (".?AVButton@RBX@@", 0, false),
                (".?AVWidget@RBX@@", 0, false),
                (".?AVListener@RBX@@", 0x90, false),
            ]
        );
    }

    #[test]
    fn a_text_is_used_by_who_takes_its_address_or_copies_it() {
        const TEXTS: [&str; 2] = ["a text long enough for its own memory", "another one"];
        let mut sample = Sample::new();
        let [text, other] = TEXTS.map(|text| sample.text(text));
        let copies = sample.function(|asm| {
            asm.copy_at(rax, text)?;
            asm.lea_at(rcx, other)?;
            asm.ret()
        }) as usize;
        assert_eq!(sample.image().users_of_all(&TEXTS), [copies]);
        let takes = sample.function(|asm| {
            asm.lea_at(rcx, text)?;
            asm.ret()
        });
        assert_eq!(sample.image().users_of_all(&TEXTS[..1]), [takes as usize]);
        assert!(sample.image().users_of_all(&TEXTS).is_empty());
    }
}
