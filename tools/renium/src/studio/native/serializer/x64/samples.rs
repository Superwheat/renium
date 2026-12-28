//! Small executables for tests, put together from functions as different
//! compilers could write them.
use super::image::{PeImage, PeSection};
use iced_x86::code_asm::{
    AsmRegister64, CodeAssembler, eax, qword_ptr, r8, rax, rcx, rdx, xmm0, xmmword_ptr,
};
use iced_x86::{Code, IcedError, Instruction, MemoryOperand, Register};
use std::collections::HashMap;

const BASE: usize = 0x1_4000_0000;
const HEADER: usize = 0x80;
const TEXT: usize = 0x1000;
const RDATA: usize = 0x2_0000;
const DATA: usize = 0x4_0000;
const PDATA: usize = 0x5_0000;
const END: usize = 0x5_1000;
/// Where every function keeps its unwind information, which says nothing.
const UNWIND: usize = RDATA;
const IMPORTS: usize = RDATA + 0x100;
const IMPORT_SLOTS: usize = RDATA + 0x300;

pub(super) type Built = Result<(), IcedError>;

pub(super) struct Sample {
    bytes: Vec<u8>,
    text: usize,
    rdata: usize,
    data: usize,
    functions: usize,
    imports: usize,
    kinds: HashMap<String, usize>,
}

impl Sample {
    pub(super) fn new() -> Self {
        let mut sample = Self {
            bytes: vec![0; END],
            text: TEXT,
            rdata: RDATA + 0x400,
            data: DATA,
            functions: 0,
            imports: 0,
            kinds: HashMap::new(),
        };
        let directories = HEADER + 24 + 112;
        sample.put_words(0x3c, &[HEADER]);
        sample.put_words(directories - 4, &[16]);
        sample.put_words(directories + 8, &[IMPORTS, 0x200]);
        sample.put_words(directories + 12 * 8, &[IMPORT_SLOTS, 0x100]);
        sample
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn put_words(&mut self, at: usize, words: &[usize]) {
        for (index, word) in words.iter().enumerate() {
            self.put(at + index * 4, &(*word as u32).to_le_bytes());
        }
    }

    fn read_only(&mut self, size: usize) -> usize {
        let at = self.rdata;
        self.rdata = (at + size + 15) & !7;
        assert!(self.rdata < DATA);
        at
    }

    pub(super) fn text(&mut self, text: &str) -> u64 {
        let at = self.read_only(text.len() + 1);
        self.put(at, text.as_bytes());
        at as u64
    }

    /// Read-only pointers into the image; a zero stays one.
    pub(super) fn pointers(&mut self, targets: &[u64]) -> u64 {
        let at = self.read_only(targets.len() * 8);
        for (index, target) in targets.iter().enumerate() {
            let value = if *target == 0 {
                0
            } else {
                BASE + *target as usize
            };
            self.put(at + index * 8, &value.to_le_bytes());
        }
        at as u64
    }

    pub(super) fn data(&mut self, size: usize) -> u64 {
        let at = self.data;
        self.data = (at + size + 15) & !15;
        assert!(self.data < PDATA);
        at as u64
    }

    /// Writable data that holds a pointer from the start.
    pub(super) fn pointer_at(&mut self, at: u64, target: u64) {
        self.put(at as usize, &(BASE + target as usize).to_le_bytes());
    }

    pub(super) fn function(&mut self, build: impl FnOnce(&mut CodeAssembler) -> Built) -> u64 {
        let start = self.leaf(build);
        self.put_words(
            PDATA + self.functions * 12,
            &[start as usize, self.text, UNWIND],
        );
        self.functions += 1;
        self.pad();
        start
    }

    /// A function without unwind information.
    pub(super) fn leaf(&mut self, build: impl FnOnce(&mut CodeAssembler) -> Built) -> u64 {
        self.pad();
        let mut asm = CodeAssembler::new(64).unwrap();
        build(&mut asm).unwrap();
        let start = self.text;
        let code = asm.assemble(start as u64).unwrap();
        self.put(start, &code);
        self.text += code.len();
        start as u64
    }

    fn pad(&mut self) {
        let next = (self.text + 15) & !15;
        self.bytes[self.text..next].fill(0xcc);
        self.text = next;
        assert!(self.text < RDATA);
    }

    /// Makes one function a part of another, as compilers split cold code off.
    pub(super) fn split_off(&mut self, part: u64, whole: u64) {
        let chained = self.read_only(16);
        self.put(chained, &[1 | 4 << 3]);
        self.put_words(chained + 4, &[whole as usize, 0, UNWIND]);
        let start = (part as u32).to_le_bytes();
        let row = (0..self.functions)
            .map(|index| PDATA + index * 12)
            .find(|row| self.bytes[*row..].starts_with(&start))
            .unwrap();
        self.put_words(row + 8, &[chained]);
    }

    /// Functions that do nothing but answer.
    pub(super) fn others<const COUNT: usize>(&mut self) -> [u64; COUNT] {
        [(); COUNT].map(|()| {
            self.function(|asm| {
                asm.xor(eax, eax)?;
                asm.ret()
            })
        })
    }

    /// A reflected member, with the initializer that registers it, and the
    /// methods of its descriptor.
    pub(super) fn member(&mut self, name: &str, kind: &str, methods: &[u64], function: u64) {
        let name = self.text(name);
        let table = self.table(kind, 0, &[], methods);
        let descriptor = self.data(0x80);
        let construct = self.function(|asm| {
            asm.lea_at(rax, table)?;
            asm.mov(qword_ptr(rcx), rax)?;
            asm.mov(qword_ptr(rcx + 8), rdx)?;
            asm.mov(qword_ptr(rcx + 0x40), r8)?;
            asm.mov(rax, rcx)?;
            asm.ret()
        });
        self.function(|asm| {
            asm.lea_at(r8, function)?;
            asm.lea_at(rdx, name)?;
            asm.lea_at(rcx, descriptor)?;
            asm.jmp(construct)
        });
    }

    fn kind(&mut self, kind: &str) -> usize {
        if let Some(at) = self.kinds.get(kind) {
            return *at;
        }
        let at = self.data(16 + kind.len() + 1) as usize;
        self.put(at + 16, kind.as_bytes());
        self.kinds.insert(kind.to_owned(), at);
        at
    }

    /// The table of a class, with its runtime type and what it inherits from.
    pub(super) fn table(
        &mut self,
        kind: &str,
        offset: usize,
        bases: &[(&str, usize)],
        methods: &[u64],
    ) -> u64 {
        let own = [(kind, 0)];
        let descriptors = own
            .iter()
            .chain(bases)
            .map(|(base, at)| {
                let kind = self.kind(base);
                let descriptor = self.read_only(28);
                self.put_words(descriptor, &[kind, 0, *at, u32::MAX as usize]);
                descriptor
            })
            .collect::<Vec<_>>();
        let list = self.read_only(descriptors.len() * 4);
        self.put_words(list, &descriptors);
        let hierarchy = self.read_only(16);
        self.put_words(hierarchy, &[0, 0, descriptors.len(), list]);
        let locator = self.read_only(24);
        let kind = self.kind(kind);
        self.put_words(locator, &[1, offset, 0, kind, hierarchy, locator]);
        let slots = [&[locator as u64], methods].concat();
        self.pointers(&slots) + 8
    }

    /// The slot of a function another library exports.
    pub(super) fn import(&mut self, library: &str, name: &str) -> u64 {
        let library = self.text(library) as usize;
        let hint = self.read_only(name.len() + 3);
        self.put(hint + 2, name.as_bytes());
        let slots = IMPORT_SLOTS + self.imports * 16;
        self.put_words(slots, &[hint]);
        self.put_words(IMPORTS + self.imports * 20, &[slots, 0, 0, library, slots]);
        self.imports += 1;
        slots as u64
    }

    pub(super) fn image(&self) -> PeImage<'_> {
        let section = |name: &[u8], start: usize, end: usize, characteristics| {
            let mut padded = [0; 8];
            padded[..name.len()].copy_from_slice(name);
            PeSection {
                name: padded,
                virtual_size: end - start,
                virtual_address: start,
                raw_size: end - start,
                raw_offset: start,
                characteristics,
            }
        };
        PeImage {
            bytes: &self.bytes,
            image_base: BASE,
            sections: vec![
                section(b".text", TEXT, RDATA, 0x6000_0020),
                section(b".rdata", RDATA, DATA, 0x4000_0040),
                section(b".data", DATA, PDATA, 0xc000_0040),
                section(b".pdata", PDATA, END, 0x4000_0040),
            ],
            image_stamp: [1, END as u32, 1],
            index: Default::default(),
        }
    }
}

/// Instructions with an operand at an address of the image.
pub(super) trait Addressed {
    fn at(&mut self, code: Code, register: AsmRegister64, target: u64) -> Built;
    fn lea_at(&mut self, register: AsmRegister64, target: u64) -> Built {
        self.at(Code::Lea_r64_m, register, target)
    }
    fn store_at(&mut self, target: u64, register: AsmRegister64) -> Built;
    /// Copies the first piece of what lies at an address.
    fn copy_at(&mut self, to: AsmRegister64, target: u64) -> Built;
    /// Calls what the slot at an address holds.
    fn call_at(&mut self, slot: u64) -> Built;
}

fn place(target: u64) -> MemoryOperand {
    MemoryOperand::with_base_displ(Register::RIP, target as i64)
}

impl Addressed for CodeAssembler {
    fn at(&mut self, code: Code, register: AsmRegister64, target: u64) -> Built {
        self.add_instruction(Instruction::with2(
            code,
            Register::from(register),
            place(target),
        )?)
    }

    fn store_at(&mut self, target: u64, register: AsmRegister64) -> Built {
        let code = Code::Mov_rm64_r64;
        self.add_instruction(Instruction::with2(
            code,
            place(target),
            Register::from(register),
        )?)
    }

    fn copy_at(&mut self, to: AsmRegister64, target: u64) -> Built {
        let code = Code::Movups_xmm_xmmm128;
        self.add_instruction(Instruction::with2(code, Register::XMM0, place(target))?)?;
        self.movups(xmmword_ptr(to), xmm0)
    }

    fn call_at(&mut self, slot: u64) -> Built {
        self.add_instruction(Instruction::with1(Code::Call_rm64, place(slot))?)
    }
}
