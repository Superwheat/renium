//! A Studio executable as a file: its code, types, strings and references.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::ops::{Deref, DerefMut, RangeInclusive};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::super::arm64_flow::{Flow, Root, Source, Value, branch_target, page};
use super::{read_u32, read_u64};

const ARM64: u32 = 0x0100_000c;
/// `operator new` and `std::ostream::write`.
const NEW: &[u8] = b"__Znwm\0";
const STREAM_WRITE: &[u8] = b"__ZNSt3__113basic_ostreamIcNS_11char_traitsIcEEE5writeEPKcl\0";
/// Objects an initializer allocates get addresses no image uses.
const HEAP: u64 = 0x7e00_0000_0000;

/// A private view of a file; the system drops its pages when memory is short.
struct Mapping {
    start: *mut u8,
    length: usize,
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let length = usize::try_from(file.metadata()?.len())?;
        ensure!(length > 0, "The file is empty");
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut::<c_void>(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        ensure!(
            start != libc::MAP_FAILED,
            "{}",
            std::io::Error::last_os_error()
        );
        Ok(Self {
            start: start.cast(),
            length,
        })
    }
}

impl Deref for Mapping {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.start, self.length) }
    }
}

impl DerefMut for Mapping {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.start, self.length) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.start.cast(), self.length) };
    }
}

#[derive(Clone, Copy)]
pub(super) struct Section {
    pub address: u64,
    pub size: u64,
    pub offset: usize,
    pub stub_size: usize,
    code: bool,
    writable: bool,
}

pub(super) struct Image {
    pub path: PathBuf,
    bytes: Mapping,
    pub base: u64,
    pub uuid: [u8; 16],
    pub sections: Vec<Section>,
    pub text: Section,
    pub functions: Vec<u64>,
    /// Functions the loader or Studio runs before anything else.
    initializers: BTreeSet<u64>,
    allocators: Vec<u64>,
    /// Where code calls what writes bytes to a stream.
    pub stream_writers: BTreeSet<u64>,
    /// The instructions that Renium Studio changed, as the file has them.
    changed: Vec<(u64, [u8; 4])>,
}

/// A reflected member: the words of its descriptor and of the objects that
/// one owns, as its registration leaves them or as a running Studio has them.
#[derive(Deserialize, Serialize)]
pub(super) struct Member {
    pub descriptor: u64,
    pub words: BTreeMap<u64, u64>,
}

/// The file with a member's words over its own.
pub(super) struct View<'a> {
    pub image: &'a Image,
    pub member: &'a Member,
}

#[link(name = "c++abi")]
unsafe extern "C" {
    fn __cxa_demangle(
        name: *const c_char,
        buffer: *mut c_char,
        length: *mut usize,
        status: *mut c_int,
    ) -> *mut c_char;
}

/// The C++ type a run-time type name spells, without what only the library's
/// build decides: inline namespaces and the parameters of `std::string`.
pub(super) fn type_name(mangled: &str) -> Option<String> {
    let mangled = CString::new(mangled).ok()?;
    let mut status = 0;
    let name = unsafe {
        let text = __cxa_demangle(
            mangled.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut status,
        );
        if text.is_null() {
            return None;
        }
        let name = CStr::from_ptr(text).to_str().map(str::to_owned);
        libc::free(text.cast());
        name.ok()?
    };
    let mut plain = String::with_capacity(name.len());
    let mut rest = name.as_str();
    while let Some(at) = rest.find("std::__") {
        let tail = &rest[at + 7..];
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        plain.push_str(&rest[..at + 5]);
        rest = tail[digits..].strip_prefix("::").unwrap_or(&rest[at + 5..]);
        if rest.len() == name.len() {
            return None;
        }
    }
    plain.push_str(rest);
    Some(plain.replace("> >", ">>").replace(
        "std::basic_string<char, std::char_traits<char>, std::allocator<char>>",
        "std::string",
    ))
}

/// `name` and arguments of `name<arguments>`.
pub(super) fn template(name: &str) -> Option<(&str, Vec<&str>)> {
    let open = name.find('<')?;
    let inner = name[open + 1..].strip_suffix('>')?;
    let (mut depth, mut start, mut arguments) = (0i32, 0, Vec::new());
    for (at, byte) in inner.bytes().enumerate() {
        match byte {
            b'<' | b'(' => depth += 1,
            b'>' | b')' => depth -= 1,
            b',' if depth == 0 => {
                arguments.push(inner[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    arguments.push(inner[start..].trim());
    Some((&name[..open], arguments))
}

pub(super) fn one<T: Copy + Ord + std::fmt::LowerHex>(
    found: impl IntoIterator<Item = T>,
    what: impl std::fmt::Display,
) -> Result<T> {
    let found = found.into_iter().collect::<BTreeSet<_>>();
    match found.first() {
        Some(only) if found.len() == 1 => Ok(*only),
        _ => bail!(
            "{what} has {} candidates{}",
            found.len(),
            found
                .iter()
                .take(4)
                .map(|value| format!(" {value:#x}"))
                .collect::<String>()
        ),
    }
}

/// The functions and data a library offers by name.
pub(super) fn exports(path: &Path) -> Result<Vec<String>> {
    let bytes =
        Mapping::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    ensure!(
        read_u32(&bytes, 0) == Some(0xfeed_facf) && read_u32(&bytes, 4) == Some(ARM64),
        "{} is not an Apple Silicon library",
        path.display()
    );
    let mut at = 32;
    for _ in 0..read_u32(&bytes, 16).unwrap_or(0) {
        let word = |offset: usize| {
            read_u32(&bytes, at + offset)
                .map(|word| word as usize)
                .context("Library is truncated")
        };
        if word(0)? == 2 {
            let (table, count, strings) = (word(8)?, word(12)?, word(16)?);
            return Ok((0..count)
                .filter_map(|index| {
                    let entry = table + index * 16;
                    // External and defined in a section of its own.
                    (bytes.get(entry + 4)? & 0xef == 0x0f).then_some(())?;
                    let name = strings + read_u32(&bytes, entry)? as usize;
                    let name = CStr::from_bytes_until_nul(bytes.get(name..)?).ok()?;
                    Some(name.to_str().ok()?.strip_prefix('_')?.to_owned())
                })
                .collect());
        }
        at += word(4)?;
    }
    bail!("{} has no symbol table", path.display())
}

/// Writes the pointers a chained-fixups table describes as the plain addresses
/// they stand for. Older linkers leave plain addresses in the file.
fn rebase(bytes: &mut [u8]) -> Result<()> {
    let word = |bytes: &[u8], at: usize| {
        read_u32(bytes, at)
            .map(|word| word as usize)
            .context("Studio pointer fixups are truncated")
    };
    let half = |bytes: &[u8], at: usize| word(bytes, at).map(|word| word & 0xffff);
    let (mut segments, mut table, mut at) = (Vec::new(), None, 32);
    for _ in 0..word(bytes, 16)? {
        match word(bytes, at)? {
            0x19 => segments.push((
                read_u64(bytes, at + 24).context("Studio pointer fixups are truncated")?,
                word(bytes, at + 40)?,
            )),
            0x8000_0034 => table = Some(word(bytes, at + 8)?),
            _ => {}
        }
        at += word(bytes, at + 4)?;
    }
    let Some(table) = table else { return Ok(()) };
    let base = segments
        .iter()
        .find(|(address, offset)| *address != 0 && *offset == 0)
        .context("Studio executable has no text segment")?
        .0;
    let image = table + word(bytes, table + 4)?;
    for (index, (_, file)) in segments.iter().enumerate().take(word(bytes, image)?) {
        let entry = word(bytes, image + 4 + index * 4)?;
        if entry == 0 {
            continue;
        }
        let segment = image + entry;
        let (page, format) = (half(bytes, segment + 4)?, half(bytes, segment + 6)?);
        ensure!(
            matches!(format, 2 | 6),
            "Studio uses pointer fixup format {format}"
        );
        for number in 0..half(bytes, segment + 20)? {
            let first = half(bytes, segment + 22 + number * 2)?;
            if first == 0xffff {
                continue;
            }
            let mut at = file + number * page + first;
            loop {
                let raw = read_u64(bytes, at).context("Studio pointer fixups are truncated")?;
                let target = match raw >> 63 {
                    0 => (raw & 0xf_ffff_ffff) + if format == 6 { base } else { 0 },
                    _ => 0,
                };
                bytes[at..at + 8].copy_from_slice(&target.to_le_bytes());
                let next = (raw >> 51 & 0xfff) as usize * 4;
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }
    Ok(())
}

impl Image {
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = Mapping::open(path);
        let bytes = bytes.with_context(|| format!("Could not read {}", path.display()))?;
        let mut image = Self::parse(path, bytes)?;
        let words = path.with_extension("words");
        if words.is_file() {
            image.put_back(&std::fs::read(words)?)?;
        }
        Ok(image)
    }

    /// Puts back the instructions that Renium Studio changed in its copy of
    /// Studio. A file beside that has the address of each and what was there.
    pub fn put_back(&mut self, words: &[u8]) -> Result<()> {
        for word in words.chunks_exact(12) {
            let (address, word) = word.split_at(8);
            let address = u64::from_le_bytes(address.try_into()?);
            let section = self.section(address).filter(|section| section.code);
            let section = section.context("A changed instruction is outside of Studio's code")?;
            let at = section.offset + usize::try_from(address - section.address)?;
            let here = &mut self.bytes[at..at + 4];
            self.changed.push((address, (&*here).try_into()?));
            here.copy_from_slice(word);
        }
        Ok(())
    }

    /// The code of a function as the file has it, and so a Studio that runs.
    pub fn running(&self, function: u64) -> Option<Cow<'_, [u8]>> {
        let mut code = self.function(function)?;
        for (address, word) in &self.changed {
            let at = address.checked_sub(function).map(|at| at as usize);
            if let Some(at) = at.filter(|at| at + 4 <= code.len()) {
                code.to_mut()[at..at + 4].copy_from_slice(word);
            }
        }
        Some(code)
    }

    fn parse(path: &Path, mut bytes: Mapping) -> Result<Self> {
        rebase(&mut bytes)?;
        let word = |at: usize| read_u32(&bytes, at).context("Studio executable is truncated");
        let long = |at: usize| read_u64(&bytes, at).context("Studio executable is truncated");
        ensure!(
            word(0)? == 0xfeed_facf && word(4)? == ARM64,
            "Only an Apple Silicon Roblox Studio executable is supported"
        );
        let name = |at: usize| {
            let name = bytes.get(at..at + 16).unwrap_or_default();
            &name[..name.iter().position(|byte| *byte == 0).unwrap_or(16)]
        };
        let (mut base, mut uuid, mut starts, mut symbols) = (None, None, None, None);
        let (mut sections, mut text, mut indirect) = (Vec::new(), None, (0, 0));
        let (mut reserved, mut started) = (Vec::new(), Vec::new());
        let mut at = 32;
        for _ in 0..word(16)? {
            let size = word(at + 4)? as usize;
            ensure!(size >= 8, "Studio executable has an invalid load command");
            match word(at)? {
                0x19 => {
                    let writable = word(at + 60)? & 2 != 0
                        && word(at + 68)? & 0x10 == 0
                        && name(at + 8) != b"__DATA_CONST";
                    if name(at + 8) == b"__TEXT" {
                        base = Some(long(at + 24)?);
                    }
                    for index in 0..word(at + 64)? as usize {
                        let entry = at + 72 + index * 80;
                        let flags = word(entry + 64)?;
                        let section = Section {
                            address: long(entry + 32)?,
                            size: long(entry + 40)?,
                            offset: word(entry + 48)? as usize,
                            stub_size: if flags & 0xff == 8 {
                                word(entry + 72)? as usize
                            } else {
                                0
                            },
                            code: flags & 0x8000_0000 != 0,
                            writable,
                        };
                        ensure!(
                            section.offset == 0
                                || usize::try_from(section.size)
                                    .ok()
                                    .and_then(|size| section.offset.checked_add(size))
                                    .is_some_and(|end| end <= bytes.len()),
                            "Studio executable has a truncated section"
                        );
                        if matches!(flags & 0xff, 9 | 0x16)
                            || memchr::memmem::find(name(entry), b"init").is_some()
                        {
                            started.push((section, flags & 0xff == 0x16));
                        }
                        if name(entry) == b"__text" {
                            text = Some(section);
                        }
                        if section.stub_size > 0 {
                            reserved.push((section, word(entry + 68)? as usize));
                        }
                        sections.push(section);
                    }
                }
                0x1b => uuid = bytes.get(at + 8..at + 24).and_then(|id| id.try_into().ok()),
                0x26 => starts = Some((word(at + 8)? as usize, word(at + 12)? as usize)),
                2 => {
                    symbols = Some((
                        word(at + 8)? as usize,
                        word(at + 12)? as usize,
                        word(at + 16)? as usize,
                    ));
                }
                0xb => indirect = (word(at + 56)? as usize, word(at + 60)? as usize),
                _ => {}
            }
            at += size;
        }
        let base = base.context("Studio executable has no text segment")?;
        let (start, length) = starts.context("Studio executable has no function starts")?;
        let mut functions = Vec::new();
        let (mut address, mut delta, mut shift) = (base, 0u64, 0);
        for byte in bytes
            .get(start..start + length)
            .context("Studio function starts are truncated")?
        {
            delta |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                if delta == 0 {
                    break;
                }
                address += delta;
                functions.push(address);
                (delta, shift) = (0, 0);
            }
            ensure!(shift < 63, "Studio function start overflowed");
        }
        // A function by its symbol, defined here or imported through a stub.
        let called = |wanted: &[u8]| {
            let mut found = Vec::new();
            let Some((table, count, strings)) = symbols else {
                return found;
            };
            let named = |index: usize| {
                let entry = table + index * 16;
                let name = strings + read_u32(&bytes, entry)? as usize;
                (bytes.get(name..name + wanted.len())? == wanted).then_some(entry)
            };
            found.extend(
                (0..count)
                    .filter_map(named)
                    .filter_map(|entry| read_u64(&bytes, entry + 8))
                    .filter(|address| *address != 0),
            );
            for (section, first) in &reserved {
                for index in 0..section.size as usize / section.stub_size {
                    let slot = first + index;
                    if slot < indirect.1
                        && read_u32(&bytes, indirect.0 + slot * 4)
                            .is_some_and(|symbol| named(symbol as usize).is_some())
                    {
                        found.push(section.address + (index * section.stub_size) as u64);
                    }
                }
            }
            found
        };
        let (allocators, stream_writers) = (called(NEW), called(STREAM_WRITE));
        let mut image = Self {
            path: path.to_owned(),
            base,
            uuid: uuid.context("Studio executable has no UUID")?,
            text: text.context("Studio executable has no code")?,
            sections,
            functions,
            initializers: BTreeSet::new(),
            allocators,
            stream_writers: stream_writers.into_iter().collect(),
            changed: Vec::new(),
            bytes,
        };
        for (section, offsets) in started {
            let step = if offsets { 4 } else { 8 };
            image.initializers.extend(
                (section.address..section.address + section.size)
                    .step_by(step)
                    .filter_map(|at| {
                        if offsets {
                            read_u32(&image.read(at, 4)?, 0).map(|offset| base + u64::from(offset))
                        } else {
                            image.pointer(at)
                        }
                    })
                    .collect::<Vec<_>>(),
            );
        }
        Ok(image)
    }

    fn section(&self, address: u64) -> Option<&Section> {
        self.sections.iter().find(|section| {
            address
                .checked_sub(section.address)
                .is_some_and(|offset| offset < section.size)
        })
    }

    /// What the file holds at an address; zeros where it holds nothing.
    pub fn read(&self, address: u64, size: usize) -> Option<Cow<'_, [u8]>> {
        let section = self.section(address)?;
        let offset = usize::try_from(address - section.address).ok()?;
        if offset + size > section.size as usize {
            return None;
        }
        if section.offset == 0 {
            return Some(Cow::Owned(vec![0; size]));
        }
        self.bytes
            .get(section.offset + offset..section.offset + offset + size)
            .map(Cow::Borrowed)
    }

    pub fn pointer(&self, address: u64) -> Option<u64> {
        read_u64(&self.read(address, 8)?, 0)
    }

    pub fn holds(&self, address: u64) -> bool {
        self.section(address).is_some()
    }

    pub fn writable(&self, address: u64) -> bool {
        self.section(address)
            .is_some_and(|section| section.writable)
    }

    pub fn is_code(&self, address: u64) -> bool {
        self.section(address).is_some_and(|section| section.code)
    }

    pub fn string(&self, address: u64) -> Option<&str> {
        let section = self
            .section(address)
            .filter(|section| section.offset != 0)?;
        let start = section.offset + usize::try_from(address - section.address).ok()?;
        let bytes = &self.bytes[start..section.offset + section.size as usize];
        std::str::from_utf8(&bytes[..memchr::memchr(0, bytes)?]).ok()
    }

    fn constants(&self) -> impl Iterator<Item = (&Section, &[u8])> {
        self.sections
            .iter()
            .filter(|section| section.offset != 0 && !section.code && !section.writable)
            .map(|section| {
                (
                    section,
                    &self.bytes[section.offset..section.offset + section.size as usize],
                )
            })
    }

    /// Where this string is, also as the end of a longer one: a linker may
    /// share those.
    pub fn strings(&self, text: &str) -> BTreeSet<u64> {
        let mut needle = text.as_bytes().to_vec();
        needle.push(0);
        let (mut whole, mut shared) = (BTreeSet::new(), BTreeSet::new());
        for (section, bytes) in self.constants() {
            for at in memchr::memmem::find_iter(bytes, &needle) {
                let own = at == 0 || bytes[at - 1] == 0;
                if own { &mut whole } else { &mut shared }.insert(section.address + at as u64);
            }
        }
        if whole.is_empty() { shared } else { whole }
    }

    /// Where data holds an address in this range that passes, and that address.
    fn pointers(
        &self,
        range: RangeInclusive<u64>,
        wanted: impl Fn(u64) -> bool + Sync,
    ) -> Vec<(u64, u64)> {
        self.sections
            .iter()
            .filter(|section| section.offset != 0 && !section.code)
            .flat_map(|section| {
                self.bytes[section.offset..section.offset + section.size as usize]
                    .par_chunks_exact(8)
                    .enumerate()
                    .filter_map(|(index, bytes)| {
                        let target = u64::from_le_bytes(bytes.try_into().unwrap());
                        (range.contains(&target) && wanted(target))
                            .then_some((section.address + index as u64 * 8, target))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn pointers_to(&self, targets: &BTreeSet<u64>) -> Vec<(u64, u64)> {
        let (Some(first), Some(last)) = (targets.first(), targets.last()) else {
            return Vec::new();
        };
        self.pointers(*first..=*last, |target| targets.contains(&target))
    }

    fn text_words(&self) -> &[[u8; 4]] {
        self.bytes[self.text.offset..self.text.offset + self.text.size as usize]
            .as_chunks::<4>()
            .0
    }

    pub fn containing(&self, address: u64) -> Option<u64> {
        let index = self
            .functions
            .partition_point(|start| *start <= address)
            .checked_sub(1)?;
        Some(self.functions[index])
    }

    /// Where code forms or reads one of these addresses.
    pub fn references(&self, targets: &BTreeSet<u64>) -> Vec<(u64, u64)> {
        let words = self.text_words();
        let pages = targets
            .iter()
            .map(|at| at & !0xfff)
            .collect::<BTreeSet<_>>();
        words
            .par_iter()
            .enumerate()
            .filter_map(|(index, word)| {
                let word = u32::from_le_bytes(*word);
                let at = self.text.address + index as u64 * 4;
                let page = page(word, at).filter(|page| pages.contains(page))?;
                Some((index, at, page, word & 31))
            })
            .flat_map_iter(|(index, at, page, register)| {
                let end = self
                    .functions
                    .get(self.functions.partition_point(|start| *start <= at))
                    .map_or(words.len(), |end| ((end - self.text.address) / 4) as usize);
                let mut found = Vec::new();
                for word in &words[index + 1..end] {
                    let word = u32::from_le_bytes(*word);
                    let scale = match word & 0xffc0_0000 {
                        0x9100_0000 => Some(0),
                        load if load & 0x3b00_0000 == 0x3900_0000 => {
                            let vector = word & (1 << 26) != 0 && word & (1 << 23) != 0;
                            Some(if vector { 4 } else { word >> 30 })
                        }
                        _ => None,
                    };
                    if let Some(scale) = scale.filter(|_| word >> 5 & 31 == register) {
                        let target = page + (u64::from(word >> 10 & 4095) << scale);
                        if targets.contains(&target) {
                            found.push((at, target));
                        }
                    }
                    if word & 31 == register
                        && (word & 0x9f00_0000 == 0x9000_0000 || word & 0xffc0_0000 == 0x9100_0000)
                    {
                        break;
                    }
                }
                found
            })
            .collect()
    }

    /// Direct calls and tail calls to these functions, as the calling
    /// function, the instruction and its target.
    pub fn callers(&self, targets: &BTreeSet<u64>) -> Vec<(u64, u64, u64)> {
        let (Some(low), Some(high)) = (targets.first(), targets.last()) else {
            return Vec::new();
        };
        self.text_words()
            .par_iter()
            .enumerate()
            .filter_map(|(index, word)| {
                let at = self.text.address + index as u64 * 4;
                let target = branch_target(u32::from_le_bytes(*word), at)
                    .filter(|to| to >= low && to <= high && targets.contains(to))?;
                let caller = self.containing(at)?;
                (caller != target).then_some((caller, at, target))
            })
            .collect()
    }

    /// The functions a function calls directly.
    pub fn callees(&self, function: u64) -> BTreeSet<u64> {
        let code = Source::function(self, function).unwrap_or_default();
        code.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(index, word)| {
                branch_target(u32::from_le_bytes(*word), function + index as u64 * 4)
            })
            .filter(|target| *target != function && self.functions.binary_search(target).is_ok())
            .collect()
    }

    /// The direct bases of a type with their offsets in it.
    pub fn bases(&self, info: u64) -> Vec<(u64, String)> {
        let name = |info: u64| type_name(self.string(self.pointer(info + 8)?)?);
        if let Some(only) = self.pointer(info + 16)
            && let Some(name) = name(only)
        {
            return vec![(0, name)];
        }
        let count = self.word(info + 20, 4).unwrap_or(0);
        (0..count)
            .map_while(|index| {
                let entry = info + 24 + index * 16;
                let place = self.pointer(entry + 8)?;
                Some((place, name(self.pointer(entry)?)?))
            })
            // Bit 0 marks a virtual base, whose offset only the object knows.
            .filter(|(place, _)| place & 1 == 0)
            .map(|(place, name)| (place >> 8, name))
            .collect()
    }

    /// The run-time type descriptions whose C++ name passes the test; `part`
    /// is a piece of the mangled name that every such type has.
    pub fn types(&self, part: &str, wanted: impl Fn(&str) -> bool) -> BTreeMap<u64, String> {
        // A name may follow other data, so only a pointer shows where it starts.
        let names = self
            .constants()
            .flat_map(|(section, bytes)| {
                memchr::memmem::find_iter(bytes, part.as_bytes())
                    .map(|at| {
                        let start = memchr::memrchr(0, &bytes[..at]).map_or(0, |end| end + 1);
                        (section.address + at as u64, section.address + start as u64)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<BTreeMap<_, _>>();
        let (Some((_, first)), Some((last, _))) = (names.first_key_value(), names.last_key_value())
        else {
            return BTreeMap::new();
        };
        self.pointers(*first..=*last, |target| {
            names
                .range(target..)
                .next()
                .is_some_and(|(_, start)| *start <= target)
        })
        .into_iter()
        .filter_map(|(at, name)| {
            let name = type_name(self.string(name)?)?;
            wanted(&name).then_some((at - 8, name))
        })
        .collect()
    }

    /// The method tables of these types with each one's offset in the object.
    pub fn tables(&self, types: &BTreeSet<u64>) -> Vec<(u64, i64, u64)> {
        self.pointers_to(types)
            .into_iter()
            .filter_map(|(at, of)| {
                let top = -(read_u64(&self.read(at - 8, 8)?, 0)? as i64);
                (self.is_code(self.pointer(at + 8)?) && (0..0x1_0000).contains(&top)).then_some((
                    at + 8,
                    top,
                    of,
                ))
            })
            .collect()
    }

    /// The methods of a method table.
    pub fn methods(&self, table: u64) -> Vec<u64> {
        (table..)
            .step_by(8)
            .map_while(|slot| self.pointer(slot).filter(|method| self.is_code(*method)))
            .collect()
    }

    /// The C++ type of the objects with this method table.
    pub fn kind(&self, table: u64) -> Option<String> {
        let info = self.pointer(table.checked_sub(8)?)?;
        type_name(self.string(self.pointer(info + 8)?)?)
    }

    /// The registrations of reflected members: the static initializer that
    /// names one runs until the descriptor and what it owns are complete.
    pub fn members(&self, wanted: &[(&str, &str)]) -> Vec<Result<Member>> {
        let names = wanted
            .iter()
            .map(|(_, name)| self.strings(name))
            .collect::<Vec<_>>();
        let sites = self.references(&names.iter().flatten().copied().collect());
        wanted
            .par_iter()
            .zip(&names)
            .map(|((class, name), names)| {
                ensure!(!names.is_empty(), "This Studio has no member named {name}");
                let mut found = sites
                    .iter()
                    .filter(|(_, target)| names.contains(target))
                    .filter_map(|(at, _)| self.containing(*at))
                    .filter(|function| self.initializers.contains(function))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .flat_map(|function| self.registered(function, names))
                    .filter(|member| {
                        let kind = member.kind(self, member.descriptor);
                        kind.is_some_and(|kind| {
                            template(&kind).is_some_and(|(_, types)| types[0] == *class)
                        })
                    })
                    .map(|member| (member.descriptor, member))
                    .collect::<BTreeMap<_, _>>();
                let only = one(found.keys().copied(), format!("{class}.{name}"))?;
                Ok(found.remove(&only).unwrap())
            })
            .collect()
    }

    fn registered(&self, function: u64, names: &BTreeSet<u64>) -> Vec<Member> {
        let mut flow = Flow::new(self);
        let named = |call_arguments: &[Option<Value>]| {
            call_arguments
                .iter()
                .flatten()
                .any(|value| value.root == Root::Constant && names.contains(&(value.offset as u64)))
        };
        let object = |value: Option<Value>| {
            value.is_some_and(|value| match value.root {
                Root::Constant => self.writable(value.offset as u64),
                Root::Heap(_) => true,
                _ => false,
            })
        };
        let mut descriptors = BTreeSet::new();
        let outcome = flow.run(function, &[], &mut |_, call, _| {
            if call.depth > 0 {
                return object(call.arguments[0]) || object(call.arguments[8]);
            }
            let named = named(&call.arguments);
            if named && object(call.arguments[0]) {
                descriptors.insert(call.arguments[0].unwrap().offset as u64);
            }
            named
        });
        let Some(exit) = outcome.and_then(|outcome| outcome.exit) else {
            return Vec::new();
        };
        let address = |value: Value| match value.root {
            Root::Heap(index) => Some(HEAP + (u64::from(index) << 16) + value.offset as u64),
            _ => flow.known(value),
        };
        let mut words = BTreeMap::new();
        for (at, size, value) in exit.written() {
            if *size == 8
                && let Some(at) = address(*at)
                && let Some(value) = value.and_then(address)
            {
                words.insert(at, value);
            }
        }
        descriptors
            .into_iter()
            .map(|descriptor| Member {
                descriptor,
                words: words
                    .range(descriptor..descriptor + 0x400)
                    .chain(words.range(HEAP..))
                    .map(|(at, value)| (*at, *value))
                    .collect(),
            })
            .collect()
    }
}

impl Member {
    pub fn word(&self, image: &Image, address: u64) -> Option<u64> {
        View {
            image,
            member: self,
        }
        .word(address, 8)
    }
    /// The C++ type of a whole object the registration built.
    pub fn kind(&self, image: &Image, object: u64) -> Option<String> {
        let table = self.word(image, object)?;
        (image.pointer(table.checked_sub(16)?)? == 0)
            .then(|| image.kind(table))
            .flatten()
    }
}

impl Source for View<'_> {
    fn function(&self, address: u64) -> Option<Cow<'_, [u8]>> {
        self.image.function(address)
    }
    fn word(&self, address: u64, size: usize) -> Option<u64> {
        match self.member.words.range(..=address).next_back() {
            Some((at, word)) if (1..=8).contains(&size) && address + size as u64 <= at + 8 => {
                Some(word >> ((address - at) * 8) & u64::MAX >> (64 - size * 8))
            }
            _ => self.image.word(address, size),
        }
    }
    fn allocates(&self, address: u64) -> bool {
        self.image.allocates(address)
    }
}

impl Source for Image {
    fn function(&self, address: u64) -> Option<Cow<'_, [u8]>> {
        if let Ok(index) = self.functions.binary_search(&address) {
            let end = self
                .functions
                .get(index + 1)
                .copied()
                .unwrap_or(self.text.address + self.text.size);
            return self.read(address, usize::try_from(end - address).ok()?);
        }
        let stub = self
            .section(address)
            .filter(|section| section.stub_size > 0)?;
        ((address - stub.address).is_multiple_of(stub.stub_size as u64))
            .then(|| self.read(address, stub.stub_size))
            .flatten()
    }

    fn word(&self, address: u64, size: usize) -> Option<u64> {
        // A running Studio may have changed what the file starts with.
        if self.writable(address) {
            return None;
        }
        let bytes = self.read(address, size.min(8))?;
        let mut number = [0; 8];
        number[..bytes.len()].copy_from_slice(&bytes);
        Some(u64::from_le_bytes(number))
    }

    fn allocates(&self, address: u64) -> bool {
        self.allocators.contains(&address)
    }
}

#[cfg(test)]
#[path = "macos_image_tests.rs"]
mod tests;

/// A small executable for tests: functions 0x100 bytes apart, constants, data
/// and what runs first. Function 0 is `operator new`.
#[cfg(test)]
pub(super) mod sample {
    use super::super::super::arm64_flow::assembly::RET;
    use super::*;

    pub const BASE: u64 = 0x1_0000_0000;
    const CODE: usize = 0x1000;
    const CONSTANTS: usize = 0x4000;
    pub const DATA: u64 = BASE + 0x8000;
    const STARTED: usize = 0x8800;
    const LINKS: usize = 0x9000;

    pub struct Sample {
        functions: Vec<Vec<u32>>,
        constants: Vec<u8>,
        data: Vec<(u64, u64)>,
        started: Vec<u64>,
        stream_write: u64,
    }

    pub fn put(bytes: &mut [u8], at: usize, values: &[u32]) {
        for (index, value) in values.iter().enumerate() {
            bytes[at + index * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
    }

    pub fn segment(name: &str, writable: bool, sections: &[(&str, usize, usize, u32)]) -> Vec<u8> {
        let mut bytes = vec![0; 72 + sections.len() * 80];
        let size = bytes.len() as u32;
        put(&mut bytes, 0, &[0x19, size]);
        bytes[8..8 + name.len()].copy_from_slice(name.as_bytes());
        let (start, end) = (sections[0].1, sections.last().unwrap().1);
        let offset = if writable { start } else { 0 };
        put(&mut bytes, 24, &[(BASE as usize + offset) as u32, 1]);
        put(&mut bytes, 40, &[offset as u32, 0, (end - offset) as u32]);
        put(
            &mut bytes,
            60,
            &[if writable { 3 } else { 5 }, sections.len() as u32],
        );
        for (index, (name, start, size, flags)) in sections.iter().enumerate() {
            let at = 72 + index * 80;
            bytes[at..at + name.len()].copy_from_slice(name.as_bytes());
            put(
                &mut bytes,
                at + 32,
                &[(BASE as usize + start) as u32, 1, *size as u32, 0],
            );
            put(&mut bytes, at + 48, &[*start as u32]);
            put(&mut bytes, at + 64, &[*flags]);
        }
        bytes
    }

    impl Sample {
        pub fn new() -> Self {
            Self {
                functions: vec![vec![RET]],
                constants: Vec::new(),
                data: Vec::new(),
                started: Vec::new(),
                stream_write: 0,
            }
        }

        /// Adds what writes bytes to a stream.
        pub fn stream_write(&mut self) -> u64 {
            self.stream_write = self.function(|_| vec![RET]);
            self.stream_write
        }

        /// Adds a function, written for the address it gets.
        pub fn function(&mut self, code: impl FnOnce(u64) -> Vec<u32>) -> u64 {
            let at = BASE + (CODE + self.functions.len() * 0x100) as u64;
            let code = code(at);
            assert!(code.len() <= 0x40);
            self.functions.push(code);
            at
        }

        /// Writes another instruction at an address and gives the one before.
        pub fn exchange(&mut self, at: u64, word: u32) -> u32 {
            let at = (at - BASE) as usize - CODE;
            std::mem::replace(&mut self.functions[at / 0x100][at % 0x100 / 4], word)
        }

        pub fn initializer(&mut self, code: impl FnOnce(u64) -> Vec<u32>) {
            let at = self.function(code);
            self.started.push(at);
        }

        pub fn constants(&mut self, words: &[u64]) -> u64 {
            let at = BASE + (CONSTANTS + self.constants.len()) as u64;
            for word in words {
                self.constants.extend(word.to_le_bytes());
            }
            at
        }

        pub fn text(&mut self, text: &str) -> u64 {
            let at = self.constants(&[]);
            self.constants.extend(text.bytes());
            self.constants.resize(self.constants.len() / 8 * 8 + 8, 0);
            at
        }

        pub fn data(&mut self, at: u64, word: u64) {
            self.data.push((at, word));
        }

        /// The run-time type of a class with these bases at these offsets.
        pub fn class(&mut self, name: &str, bases: &[(u64, u64)]) -> u64 {
            let name = self.text(name);
            let mut words = vec![0, name, (bases.len() as u64) << 32];
            for (base, offset) in bases {
                words.extend([*base, offset << 8 | 2]);
            }
            self.constants(&words)
        }

        /// The method table of a class for the part of its objects at `offset`.
        pub fn table(&mut self, class: u64, offset: u64, methods: &[u64]) -> u64 {
            let at = self.constants(&[0u64.wrapping_sub(offset), class]);
            self.constants(methods);
            self.constants(&[0]);
            at + 16
        }

        pub fn image(&self) -> Image {
            let mut commands = vec![
                segment(
                    "__TEXT",
                    false,
                    &[
                        ("__text", CODE, CONSTANTS - CODE, 0x8000_0400),
                        ("__const", CONSTANTS, 0x4000, 0),
                    ],
                ),
                segment(
                    "__DATA",
                    true,
                    &[
                        ("__data", 0x8000, 0x800, 0),
                        ("__mod_init_func", STARTED, 0x100, 9),
                    ],
                ),
            ];
            let links = LINKS as u32;
            for words in [
                vec![0x1b, 24, 1, 2, 3, 4],
                vec![0x26, 16, links, 0x400],
                vec![2, 24, links + 0x400, 2, links + 0x500, 0x100],
            ] {
                let mut command = vec![0; words.len() * 4];
                put(&mut command, 0, &words);
                commands.push(command);
            }
            let mut bytes = vec![0; LINKS + 0x600];
            put(
                &mut bytes,
                0,
                &[0xfeed_facf, ARM64, 0, 2, commands.len() as u32],
            );
            bytes.splice(32..32 + commands.concat().len(), commands.concat());
            for (index, code) in self.functions.iter().enumerate() {
                put(&mut bytes, CODE + index * 0x100, code);
                let delta = if index == 0 {
                    [0x80, 0x20]
                } else {
                    [0x80, 0x02]
                };
                bytes[LINKS + index * 2..][..2].copy_from_slice(&delta);
            }
            bytes[CONSTANTS..][..self.constants.len()].copy_from_slice(&self.constants);
            for (at, word) in &self.data {
                bytes[(at - BASE) as usize..][..8].copy_from_slice(&word.to_le_bytes());
            }
            for (index, at) in self.started.iter().enumerate() {
                bytes[STARTED + index * 8..][..8].copy_from_slice(&at.to_le_bytes());
            }
            put(&mut bytes, LINKS + 0x408, &[(BASE + CODE as u64) as u32, 1]);
            bytes[LINKS + 0x500..][..NEW.len()].copy_from_slice(NEW);
            let written = self.stream_write;
            let named = [0x40, 0, written as u32, (written >> 32) as u32];
            put(&mut bytes, LINKS + 0x410, &named);
            bytes[LINKS + 0x540..][..STREAM_WRITE.len()].copy_from_slice(STREAM_WRITE);
            open(&bytes).unwrap()
        }
    }

    pub fn open(bytes: &[u8]) -> Result<Image> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static OPENED: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "renium-image-{}-{}",
            std::process::id(),
            OPENED.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, bytes).unwrap();
        let image = Image::open(&path);
        std::fs::remove_file(path).unwrap();
        image
    }

    #[test]
    fn chained_pointer_fixups_become_the_addresses_they_stand_for() {
        // A plain pointer, then one that also names the next, then an import.
        for (format, target) in [(2, BASE), (6, 0)] {
            let mut bytes = vec![0; 0x3000];
            put(&mut bytes, 0, &[0xfeed_facf, ARM64, 0, 2, 3]);
            let text = segment("__TEXT", false, &[("__text", CODE, 0x100, 0)]);
            let data = segment("__DATA", true, &[("__data", 0x2000, 0x100, 0)]);
            let commands = [text, data].concat();
            bytes[32..32 + commands.len()].copy_from_slice(&commands);
            put(
                &mut bytes,
                32 + commands.len(),
                &[0x8000_0034, 16, 0x1800, 0x100],
            );
            // Header, starts of both segments, then those of the second one.
            put(&mut bytes, 0x1804, &[0x20]);
            put(&mut bytes, 0x1820, &[2, 0, 0x10]);
            put(&mut bytes, 0x1830, &[0x18, 0x1000 | format << 16]);
            put(&mut bytes, 0x1844, &[2 | 0x10 << 16, 0xffff]);
            let chained: [u64; 3] = [
                (target + 0x1040) | 2 << 51,
                (target + 0x1080) | 2 << 51,
                1 << 63 | 5,
            ];
            for (index, word) in chained.iter().enumerate() {
                bytes[0x2010 + index * 8..][..8].copy_from_slice(&word.to_le_bytes());
            }
            rebase(&mut bytes).unwrap();
            let found = [0, 8, 16].map(|at| read_u64(&bytes, 0x2010 + at).unwrap());
            assert_eq!(found, [BASE + 0x1040, BASE + 0x1080, 0], "format {format}");
        }
    }
}
