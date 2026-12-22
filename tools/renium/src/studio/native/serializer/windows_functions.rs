use super::*;
use crate::studio::native::serializer::functions::{PostPlan, YieldContract};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone)]
struct Binding {
    field: usize,
    table: Vec<u8>,
    code: Vec<(usize, Vec<u8>)>,
}

type BindingKey = ([u32; 3], usize, bool, Option<usize>);
static BINDINGS: OnceLock<Mutex<HashMap<BindingKey, Binding>>> = OnceLock::new();

#[path = "windows_functions_yield.rs"]
mod yield_abi;
pub(in super::super) use yield_abi::{ContinuationAbi, Member};

pub(super) fn post_plan(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    entry: usize,
    string_layout: u32,
) -> Result<PostPlan> {
    let mut cache = HashMap::new();
    let (http_ctor, http_post, http_dtor, size_slot, data_slot, what_slot) =
        extract_post_calls(entry as u64, &mut |at| {
            cache
                .entry(at)
                .or_insert_with(|| dispatch_code(memory, studio, layout, at as usize).ok())
                .clone()
        })?;
    let (status_error_vtable, body_offset) = match find_status_error_layout(
        memory,
        studio,
        layout,
        &mut |at| {
            cache
                .entry(at)
                .or_insert_with(|| dispatch_code(memory, studio, layout, at as usize).ok())
                .clone()
        },
    ) {
        Ok(layout) => layout,
        Err(error) => {
            crate::app::output::log_global(
                3,
                format_args!(
                    "[renium] Studio http_status_error layout unavailable; falling back to status text only: {error:#}"
                ),
            );
            (0, 0)
        }
    };
    Ok(PostPlan {
        layout: string_layout,
        http_ctor,
        http_post,
        http_dtor,
        status_error_vtable,
        body_offset,
        size_slot,
        data_slot,
        what_slot,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PostVal {
    Url,
    Data,
    ContentType,
    Zero,
    Stack(i64),
    Image(u64),
}

#[derive(Clone)]
struct PostState {
    regs: HashMap<Register, PostVal>,
    stack_alloc: u64,
    ctor: Option<(i64, u64)>,
    post: Option<(i64, u64)>,
    dtor: Option<(i64, u64)>,
    saw_compress_compare: bool,
    byte_28_zero: bool,
    byte_30_one: bool,
}

impl PostState {
    fn initial() -> Self {
        Self {
            regs: HashMap::from([
                (Register::RSP, PostVal::Stack(0)),
                (Register::RDX, PostVal::Url),
                (Register::R8, PostVal::Data),
                (Register::R9, PostVal::ContentType),
            ]),
            stack_alloc: 0,
            ctor: None,
            post: None,
            dtor: None,
            saw_compress_compare: false,
            byte_28_zero: false,
            byte_30_one: false,
        }
    }

    fn adjust_rsp(&mut self, delta: i64) {
        if let Some(PostVal::Stack(off)) = self.regs.get(&Register::RSP).copied() {
            self.regs.insert(Register::RSP, PostVal::Stack(off + delta));
        }
    }

    fn clear_volatile(&mut self) {
        for reg in [
            Register::RAX,
            Register::RCX,
            Register::RDX,
            Register::R8,
            Register::R9,
            Register::R10,
            Register::R11,
        ] {
            self.regs.remove(&reg);
        }
    }
}

fn step_post_instruction(i: &Instruction, state: &mut PostState, adapters: &mut Vec<u64>) {
    let dst = i.op0_register().full_register();
    match i.mnemonic() {
        Mnemonic::Sub
            if i.op0_kind() == OpKind::Register
                && i.op0_register() == Register::RSP
                && matches!(
                    i.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) =>
        {
            let delta = i.immediate(1) as i64;
            state.stack_alloc = state.stack_alloc.saturating_add(delta.unsigned_abs());
            state.adjust_rsp(-delta);
        }
        Mnemonic::Add
            if i.op0_kind() == OpKind::Register
                && i.op0_register() == Register::RSP
                && matches!(
                    i.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) =>
        {
            state.adjust_rsp(i.immediate(1) as i64);
        }
        Mnemonic::Push => state.adjust_rsp(-8),
        Mnemonic::Pop => {
            state.adjust_rsp(8);
            state.regs.remove(&dst);
        }
        Mnemonic::Xor
            if i.op0_kind() == OpKind::Register
                && i.op1_kind() == OpKind::Register
                && i.op0_register() == i.op1_register() =>
        {
            state.regs.insert(dst, PostVal::Zero);
        }
        Mnemonic::Mov if i.op0_kind() == OpKind::Register && i.op1_kind() == OpKind::Register => {
            if let Some(v) = state.regs.get(&i.op1_register().full_register()).copied() {
                state.regs.insert(dst, v);
            } else {
                state.regs.remove(&dst);
            }
        }
        Mnemonic::Mov if i.op0_kind() == OpKind::Memory && i.memory_base() == Register::RSP => {
            let disp = i.memory_displacement64();
            let is_zero = (i.op1_kind() == OpKind::Register
                && state.regs.get(&i.op1_register().full_register()) == Some(&PostVal::Zero))
                || (matches!(i.op1_kind(), OpKind::Immediate8 | OpKind::Immediate32)
                    && i.immediate(1) == 0);
            let is_one = matches!(i.op1_kind(), OpKind::Immediate8 | OpKind::Immediate32)
                && i.immediate(1) == 1;
            if disp == 0x28 && is_zero {
                state.byte_28_zero = true;
            } else if disp == 0x30 && is_one {
                state.byte_30_one = true;
            }
        }
        Mnemonic::Lea if i.op0_kind() == OpKind::Register => {
            if i.is_ip_rel_memory_operand() {
                let target = i.ip_rel_memory_address();
                state.regs.insert(dst, PostVal::Image(target));
                adapters.push(target);
            } else if i.memory_index() == Register::None
                && let Some(PostVal::Stack(base)) =
                    state.regs.get(&i.memory_base().full_register()).copied()
            {
                let off = base.wrapping_add(i.memory_displacement64() as i64);
                state.regs.insert(dst, PostVal::Stack(off));
            } else {
                state.regs.remove(&dst);
            }
        }
        Mnemonic::Cmp
            if i.op0_kind() == OpKind::Memory
                && state.regs.get(&i.memory_base().full_register()) == Some(&PostVal::Data)
                && i.memory_displacement64() == 0x10 =>
        {
            state.saw_compress_compare = true;
        }
        Mnemonic::Call => {
            if i.flow_control() == FlowControl::Call
                && let Some(PostVal::Stack(slot)) = state.regs.get(&Register::RCX).copied()
            {
                record_post_call(slot, i.near_branch_target(), state);
            }
            state.clear_volatile();
        }
        Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Nop => {}
        _ => {
            if i.op0_kind() == OpKind::Register {
                state.regs.remove(&dst);
            }
        }
    }
}

fn record_post_call(slot: i64, target: u64, state: &mut PostState) {
    if state.ctor.is_none()
        && state.regs.get(&Register::RDX) == Some(&PostVal::Url)
        && state.regs.get(&Register::R9) == Some(&PostVal::Zero)
    {
        state.ctor = Some((slot, target));
    } else if let Some((ctor_slot, _)) = state.ctor
        && slot == ctor_slot
    {
        if state.post.is_none()
            && state.regs.get(&Register::RDX) == Some(&PostVal::Data)
            && state.regs.get(&Register::R8) == Some(&PostVal::ContentType)
            && state.saw_compress_compare
            && state.byte_28_zero
            && state.byte_30_one
        {
            state.post = Some((slot, target));
        } else if state.post.is_some() && state.dtor.is_none() {
            state.dtor = Some((slot, target));
        }
    }
}

fn verify_post_adapter(candidate: u64, code: &mut impl FnMut(u64) -> Option<Vec<u8>>) -> bool {
    let Some(adapter_bytes) = code(candidate) else {
        return false;
    };
    let mut saw_slot8 = 0usize;
    let mut saw_slot16 = 0usize;
    for i in Decoder::with_ip(64, &adapter_bytes, candidate, DecoderOptions::NONE) {
        if i.flow_control() == FlowControl::IndirectCall
            && i.op0_kind() == OpKind::Memory
            && i.memory_index() == Register::None
        {
            match i.memory_displacement64() {
                8 => saw_slot8 += 1,
                16 => saw_slot16 += 1,
                _ => {}
            }
        }
    }
    saw_slot8 >= 2 && saw_slot16 >= 1
}

fn find_post_calls_in_function(
    entry: u64,
    bytes: &[u8],
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Option<(u64, u64, u64, u32, u32, u32)> {
    let mut insns = Vec::new();
    let mut ip_to_idx = HashMap::new();
    for i in Decoder::with_ip(64, bytes, entry, DecoderOptions::NONE) {
        if i.is_invalid() {
            return None;
        }
        ip_to_idx.insert(i.ip(), insns.len());
        insns.push(i);
    }
    let mut queue = VecDeque::from([(0usize, PostState::initial())]);
    let mut visited: HashSet<(usize, bool, bool)> = HashSet::new();
    let mut adapters: Vec<u64> = Vec::new();
    let mut matches: Vec<(u64, u64, u64)> = Vec::new();

    while let Some((mut idx, mut state)) = queue.pop_front() {
        let key = (idx, state.ctor.is_some(), state.post.is_some());
        if !visited.insert(key) || visited.len() > 512 {
            continue;
        }
        while let Some(i) = insns.get(idx) {
            step_post_instruction(i, &mut state, &mut adapters);
            if state.stack_alloc > 4096 {
                return None;
            }
            if let (Some((s1, c)), Some((s2, p)), Some((s3, d))) =
                (state.ctor, state.post, state.dtor)
                && s1 == s2
                && s2 == s3
            {
                matches.push((c, p, d));
                break;
            }
            match i.flow_control() {
                FlowControl::Return | FlowControl::IndirectBranch | FlowControl::Exception => break,
                FlowControl::UnconditionalBranch => {
                    if let Some(&next) = ip_to_idx.get(&i.near_branch_target()) {
                        queue.push_back((next, state));
                    }
                    break;
                }
                FlowControl::ConditionalBranch => {
                    if let Some(&taken) = ip_to_idx.get(&i.near_branch_target()) {
                        queue.push_back((taken, state.clone()));
                    }
                    idx += 1;
                }
                _ => idx += 1,
            }
        }
    }
    matches.sort_unstable();
    matches.dedup();
    if matches.len() != 1 {
        return None;
    }
    let (http_ctor, http_post, http_dtor) = matches[0];
    adapters.sort_unstable();
    adapters.dedup();
    adapters
        .into_iter()
        .any(|candidate| verify_post_adapter(candidate, code))
        .then_some((http_ctor, http_post, http_dtor, 8, 16, 8))
}

pub(super) fn extract_post_calls(
    entry: u64,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Result<(u64, u64, u64, u32, u32, u32)> {
    let entry_bytes = code(entry).context("post-call-contract: HttpPostAsync code unavailable")?;
    let mut candidates = vec![(entry, entry_bytes.clone())];
    for i in Decoder::with_ip(64, &entry_bytes, entry, DecoderOptions::NONE) {
        if matches!(
            i.flow_control(),
            FlowControl::Call | FlowControl::UnconditionalBranch
        ) {
            let target = i.near_branch_target();
            if !candidates.iter().any(|(at, _)| *at == target)
                && let Some(bytes) = code(target)
            {
                candidates.push((target, bytes));
            }
        }
    }
    let mut found = Vec::new();
    for (at, bytes) in candidates {
        if let Some(plan) = find_post_calls_in_function(at, &bytes, code) {
            found.push(plan);
        }
    }
    found.sort_unstable();
    found.dedup();
    anyhow::ensure!(
        found.len() == 1,
        "post-call-contract: could not uniquely verify Http::Http/post/~Http inside DataModel.HttpPostAsync"
    );
    Ok(found[0])
}

fn read_chained_function(
    start: u64,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut combined = code(start)?;
    for _ in 0..4 {
        let last = Decoder::with_ip(64, &combined, start, DecoderOptions::NONE)
            .into_iter()
            .last()?;
        if matches!(
            last.flow_control(),
            FlowControl::Return | FlowControl::UnconditionalBranch | FlowControl::IndirectBranch
        ) {
            break;
        }
        let Some(next) = code(start + combined.len() as u64) else {
            break;
        };
        if next.is_empty() {
            break;
        }
        combined.extend_from_slice(&next);
    }
    Some(combined)
}

pub(super) fn extract_status_error_body_offset(
    deleting_dtor: u64,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Result<u32> {
    let deleting = read_chained_function(deleting_dtor, code)
        .context("post-call-contract: http_status_error dtor unavailable")?;
    let mut targets = vec![(deleting_dtor, deleting.clone())];
    for i in Decoder::with_ip(64, &deleting, deleting_dtor, DecoderOptions::NONE) {
        if i.flow_control() == FlowControl::Call {
            let target = i.near_branch_target();
            if let Some(bytes) = read_chained_function(target, code) {
                targets.push((target, bytes));
            }
            break;
        }
    }
    let mut offsets = HashSet::new();
    for (at, bytes) in targets {
        let mut this_regs = HashSet::from([Register::RCX]);
        let mut field_regs: HashMap<Register, u32> = HashMap::new();
        for i in Decoder::with_ip(64, &bytes, at, DecoderOptions::NONE) {
            let dst = i.op0_register().full_register();
            if i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Register {
                if i.op1_kind() == OpKind::Register
                    && this_regs.contains(&i.op1_register().full_register())
                {
                    this_regs.insert(dst);
                } else if i.op1_kind() == OpKind::Memory
                    && i.memory_index() == Register::None
                    && this_regs.contains(&i.memory_base().full_register())
                {
                    let disp = i.memory_displacement64();
                    if (16..=256).contains(&disp) && disp % 8 == 0 {
                        field_regs.insert(dst, disp as u32);
                    }
                } else {
                    this_regs.remove(&dst);
                    field_regs.remove(&dst);
                }
            } else if i.mnemonic() == Mnemonic::Xadd
                && i.has_lock_prefix()
                && i.op0_kind() == OpKind::Memory
                && i.memory_displacement64() == 8
                && let Some(&ctrl_offset) = field_regs.get(&i.memory_base().full_register())
            {
                offsets.insert(ctrl_offset - 8);
            }
        }
    }
    anyhow::ensure!(
        offsets.len() == 1,
        "post-call-contract: could not uniquely verify http_status_error body offset ({offsets:?})"
    );
    Ok(*offsets.iter().next().unwrap())
}

fn find_rtti_vtable_rva(
    image: &PeImage<'_>,
    rdata: &PeSection,
    needle: &[u8],
) -> Result<(usize, usize)> {
    let mut td_rvas = Vec::new();
    for section in &image.sections {
        let start = section.raw_offset;
        let end = start
            .saturating_add(section.raw_size)
            .min(image.bytes.len());
        let slice = &image.bytes[start..end];
        let mut pos = 0;
        while let Some(found) = slice[pos..].windows(needle.len()).position(|w| w == needle) {
            let off = pos + found;
            let name_rva = section.virtual_address + off;
            if name_rva >= 16 {
                td_rvas.push(name_rva - 16);
            }
            pos = off + 1;
        }
    }
    anyhow::ensure!(
        td_rvas.len() == 1,
        "post-call-contract: expected unique http_status_error TypeDescriptor"
    );
    let td_rva = td_rvas[0] as u32;
    let rdata_start = rdata.raw_offset;
    let rdata_end = rdata_start
        .saturating_add(rdata.raw_size)
        .min(image.bytes.len());
    let rdata_bytes = &image.bytes[rdata_start..rdata_end];
    let mut cols = Vec::new();
    for off in (0..rdata_bytes.len().saturating_sub(23)).step_by(4) {
        let sig = u32::from_le_bytes(rdata_bytes[off..off + 4].try_into().unwrap());
        let offset = u32::from_le_bytes(rdata_bytes[off + 4..off + 8].try_into().unwrap());
        let type_rva = u32::from_le_bytes(rdata_bytes[off + 12..off + 16].try_into().unwrap());
        let self_rva = u32::from_le_bytes(rdata_bytes[off + 20..off + 24].try_into().unwrap());
        if sig == 1
            && offset == 0
            && type_rva == td_rva
            && self_rva == (rdata.virtual_address + off) as u32
        {
            cols.push(rdata.virtual_address + off);
        }
    }
    anyhow::ensure!(
        cols.len() == 1,
        "post-call-contract: expected unique http_status_error CompleteObjectLocator"
    );
    let col_rva = cols[0];
    let col_va = (image.image_base as u64 + col_rva as u64).to_le_bytes();
    let mut vtables = Vec::new();
    for off in (0..rdata_bytes.len().saturating_sub(15)).step_by(8) {
        if rdata_bytes[off..off + 8] == col_va {
            vtables.push(rdata.virtual_address + off + 8);
        }
    }
    anyhow::ensure!(
        vtables.len() == 1,
        "post-call-contract: expected unique http_status_error vtable"
    );
    Ok((vtables[0], col_rva))
}

fn find_status_error_layout(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Result<(u64, u32)> {
    let mapped = ImageView::open(&studio.path)?;
    let image = PeImage::parse(mapped.bytes())?;
    let rdata = layout
        .rdata
        .context("post-call-contract: Studio .rdata section missing")?;
    let (vtable_rva, col_rva) =
        find_rtti_vtable_rva(&image, &rdata, b".?AVhttp_status_error@RBX@@\0")?;
    let vtable = studio.base + vtable_rva;
    anyhow::ensure!(
        memory.read_u64(vtable - 8)? as usize == studio.base + col_rva,
        "post-call-contract: live http_status_error vtable locator mismatch"
    );
    let deleting_dtor = memory.read_u64(vtable)?;
    let body_offset = extract_status_error_body_offset(deleting_dtor, code)?;
    Ok((vtable as u64, body_offset))
}

pub(super) fn qualify_yield(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    table: usize,
    binding: (usize, usize),
    member: Member,
) -> Result<YieldContract> {
    let methods = properties::vtable_methods(memory, studio, layout, table)?;
    let copies = byte_copy_imports(memory, studio)?;
    let mut cache = HashMap::new();
    yield_abi::qualify(
        member,
        binding.0,
        binding.1 as u64,
        &methods.into_iter().map(|at| at as u64).collect::<Vec<_>>(),
        &mut |at| {
            cache
                .entry(at)
                .or_insert_with(|| dispatch_code(memory, studio, layout, at as usize).ok())
                .clone()
        },
        &mut |at| memory.read_u64(at as usize).ok(),
        &mut |at| {
            let Ok(bytes) = verified_code(memory, studio, layout, at as usize, 6) else {
                return false;
            };
            let i = Decoder::with_ip(64, &bytes, at, DecoderOptions::NONE).decode();
            i.flow_control() == FlowControl::IndirectBranch
                && i.is_ip_rel_memory_operand()
                && copies
                    .get(&(i.ip_rel_memory_address() as usize))
                    .is_some_and(|target| {
                        memory.read_u64(i.ip_rel_memory_address() as usize).ok()
                            == Some(*target as u64)
                    })
        },
    )
}

fn byte_copy_imports(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
) -> Result<HashMap<usize, usize>> {
    let mapped = ImageView::open(&studio.path)?;
    let image = PeImage::parse(mapped.bytes())?;
    let (rva, size) = probes::directory(&image, 1)?;
    let table = image.rva_to_offset(rva)?;
    let loaded = modules(memory.pid)?;
    let mut copies = HashMap::new();
    for offset in (0..size.saturating_sub(19)).step_by(20) {
        let row = table + offset;
        let name = read_u32(image.bytes, row + 12)? as usize;
        if name == 0 {
            break;
        }
        let dll = probes::image_string(&image, name)?;
        if !dll.to_ascii_lowercase().starts_with("vcruntime")
            && !dll.eq_ignore_ascii_case("ucrtbase.dll")
        {
            continue;
        }
        let names = image.rva_to_offset(read_u32(image.bytes, row)? as usize)?;
        let iat = read_u32(image.bytes, row + 16)? as usize;
        for slot in 0..4096 {
            let entry = read_u64(image.bytes, names + slot * 8)?;
            if entry == 0 {
                break;
            }
            if entry >> 63 != 0 {
                continue;
            }
            let name = probes::image_string(&image, entry as usize + 2)?;
            if !matches!(name, "memcpy" | "memmove") {
                continue;
            }
            let module = loaded
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(dll))
                .context("yield-payload-string: byte-copy module missing")?;
            let mapped = ImageView::open(&module.path)?;
            let imported = PeImage::parse(mapped.bytes())?;
            verify_loaded_image(memory, module, imported.image_stamp)?;
            let target = probes::exported_rva(&imported, name)?;
            // The export and each routine it jumps to are the file's code.
            let (mut at, mut proved) = (target, false);
            for _ in 0..3 {
                let live = memory.read_vec(module.base + at, 32)?;
                let file = (imported.require_executable_rva(at).is_ok()
                    && imported.require_executable_rva(at + 31).is_ok())
                .then(|| imported.rva_to_offset(at).ok())
                .flatten()
                .and_then(|offset| slice(imported.bytes, offset, 32).ok());
                match file.and_then(|file| copy_entry(&live, file, at)) {
                    Some(next) if next == at => {
                        proved = true;
                        break;
                    }
                    Some(next) => at = next,
                    None => break,
                }
            }
            anyhow::ensure!(proved, "yield-payload-string: byte-copy export changed");
            copies.insert(studio.base + iat + slot * 8, module.base + target);
        }
    }
    Ok(copies)
}

// Where the loaded bytes at `rva` of a copy export lead: `rva` itself where
// they are the file's code, the RVA they jump to where the file holds a jump.
// The C runtime points its memcpy export at the routine it picks for the CPU
// when it loads: the export stays a five-byte jump with another displacement.
// Nothing after a jump runs, so a neighbor the runtime moved as well does not
// count against it.
fn copy_entry(live: &[u8], file: &[u8], rva: usize) -> Option<usize> {
    let jump = |code: &[u8]| {
        (code.first() == Some(&0xe9))
            .then(|| code.get(1..5)?.try_into().ok().map(i32::from_le_bytes))
            .flatten()
    };
    if jump(file).is_none() {
        return (live == file).then_some(rva);
    }
    let next = usize::try_from(rva as i64 + 5 + jump(live)? as i64).ok()?;
    (next != rva).then_some(next)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Storage {
    Descriptor,
    Stack,
    Capture,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Value {
    ImagePointer(u64),
    Continuation(u8), // Symbolic incoming callback, used only by yield qualification.
    Integer(u64),
    TaggedPointer(u64, u8),
    Pointer(Storage, i64),
    Bytes(Storage, i64, usize),
    Instance,
    InstanceInput(i64),
    Lua,
    Adjustment(i64),
    AdjustedInstance(i64),
    VbTable(i64),
    VirtualAdjustment(i64, i64),
    VirtualInstance(i64, i64),
    VbOffset(i64, i64),
}

impl Value {
    fn slice(self, offset: usize, width: usize) -> Option<Self> {
        match self {
            Self::Bytes(storage, start, size) if offset.checked_add(width)? <= size => {
                Some(Self::Bytes(storage, start + offset as i64, width))
            }
            Self::Integer(value) if offset == 0 && width <= 8 => Some(Self::Integer(
                value & u64::MAX.checked_shr((64 - width * 8) as u32).unwrap_or(0),
            )),
            _ if offset == 0 && width == 8 => Some(self),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct State {
    registers: HashMap<Register, Value>,
    stack: BTreeMap<i64, (usize, Value)>,
    lua_callback: bool,
    zero: Option<bool>,
    complete_receiver: bool,
}

impl State {
    fn register(&self, reg: Register) -> Option<Value> {
        self.registers.get(&reg.full_register()).copied()
    }
    fn address(&self, i: &Instruction) -> Option<(Storage, i64)> {
        if i.memory_index() != Register::None {
            return None;
        }
        let Value::Pointer(storage, offset) = self.register(i.memory_base())? else {
            return None;
        };
        Some((
            storage,
            offset.checked_add(i.memory_displacement64() as i64)?,
        ))
    }
    fn read(&self, i: &Instruction, operand: u32, width: usize) -> Option<Value> {
        match i.op_kind(operand) {
            OpKind::Register if width <= i.op_register(operand).size() => {
                self.register(i.op_register(operand))?.slice(0, width)
            }
            OpKind::Memory => {
                if i.memory_index() == Register::None
                    && width == 8
                    && self.register(i.memory_base()) == Some(Value::Instance)
                {
                    return Some(Value::VbTable(i.memory_displacement64() as i64));
                }
                if width == 4
                    && i.memory_index_scale() == 1
                    && i.memory_displacement64() == 0
                    && let (Some(Value::Adjustment(field)), Some(Value::VbTable(offset))) = (
                        self.register(i.memory_base()),
                        self.register(i.memory_index()),
                    )
                {
                    return Some(Value::VirtualAdjustment(field, offset));
                }
                let (storage, offset) = self.address(i)?;
                match storage {
                    Storage::Descriptor if (8..=65520).contains(&offset) => {
                        Some(Value::Bytes(storage, offset, width))
                    }
                    Storage::Stack | Storage::Capture => {
                        let (start, (size, value)) = self.stack.range(..=offset).next_back()?;
                        let relative = usize::try_from(offset - start).ok()?;
                        (relative.checked_add(width)? <= *size)
                            .then(|| value.slice(relative, width))
                            .flatten()
                    }
                    _ => None,
                }
            }
            OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64 => Some(Value::Integer(i.immediate(operand))),
            _ => None,
        }
    }
    fn store(&mut self, address: i64, width: usize, value: Option<Value>) {
        self.stack.retain(|start, (size, _)| {
            *start + *size as i64 <= address || *start >= address + width as i64
        });
        if let Some(value) = value {
            self.stack.insert(address, (width, value));
        }
    }
    fn merge(&mut self, other: &Self) -> bool {
        let before = self.clone();
        if self.zero != other.zero {
            self.zero = None;
        }
        self.registers
            .retain(|key, value| other.registers.get(key) == Some(value));
        for (reg, value) in &before.registers {
            if matches!(value, Value::Continuation(0 | 1 | 4))
                && matches!(
                    other.registers.get(reg),
                    Some(Value::Continuation(0 | 1 | 4))
                )
                && other.registers.get(reg) != Some(value)
            {
                self.registers.insert(*reg, Value::Continuation(4));
            }
        }
        // Arity hazards are may-read facts: an unprovided input surviving on
        // either branch must not disappear when ordinary must-facts merge.
        for (reg, value) in before.registers.iter().chain(other.registers.iter()) {
            if matches!(value, Value::Continuation(2..)) {
                self.registers.insert(*reg, *value);
            }
        }
        self.stack
            .retain(|key, value| other.stack.get(key) == Some(value));
        *self != before
    }
    fn called_field(&self, i: &Instruction) -> Option<usize> {
        if self.lua_callback && self.register(Register::RDX) != Some(Value::Lua) {
            return None;
        }
        let Value::Bytes(Storage::Descriptor, field, 8) = self.read(i, 0, 8)? else {
            return None;
        };
        (field % 8 == 0
            && (self.register(Register::RCX) == Some(Value::AdjustedInstance(field + 8))
                || self.unadjusted_receiver()))
        .then(|| usize::try_from(field).ok())
        .flatten()
    }
    /// Whether the receiver passed is the converted instance itself: the
    /// descriptor then holds a function that takes it as it is, with no
    /// adjustment beside it.
    fn unadjusted_receiver(&self) -> bool {
        self.complete_receiver && self.register(Register::RCX) == Some(Value::Instance)
    }
    fn passed_origins(&self) -> bool {
        let mut values = Vec::new();
        for reg in [Register::RCX, Register::RDX, Register::R8, Register::R9] {
            if let Some(value) = self.register(reg) {
                values.push(value);
                if let Value::Pointer(Storage::Stack, offset) = value {
                    values.extend(self.stack.get(&offset).map(|(_, value)| *value));
                }
            }
        }
        values
            .iter()
            .any(|v| matches!(v, Value::Instance | Value::InstanceInput(_)))
            && values.iter().any(|value| {
                matches!(
                    value,
                    Value::Bytes(Storage::Descriptor, ..) | Value::Pointer(Storage::Descriptor, _)
                )
            })
    }
    fn moved_value(&self, i: &Instruction, width: usize) -> Option<Value> {
        let value = self.read(i, 1, width)?;
        if i.mnemonic() == Mnemonic::Movsxd
            && i.op0_register().size() == 8
            && let Value::Bytes(Storage::Descriptor, field, 4) = value
        {
            Some(Value::Adjustment(field))
        } else {
            Some(value)
        }
    }

    fn pop(&mut self, dst: Register) {
        self.registers.remove(&dst);
        if let Some(Value::Pointer(Storage::Stack, offset)) = self.register(Register::RSP) {
            if let Some((_, value)) = self.stack.remove(&offset) {
                self.registers.insert(dst, value);
            }
            self.registers
                .insert(Register::RSP, Value::Pointer(Storage::Stack, offset + 8));
        }
    }

    fn arithmetic_value(&self, i: &Instruction, dst: Register) -> Option<Value> {
        let left = self.register(dst);
        let right = self.read(i, 1, 8);
        match (left, right, i.mnemonic()) {
            (Some(Value::Adjustment(offset)), Some(Value::Instance), Mnemonic::Add)
            | (Some(Value::Instance), Some(Value::Adjustment(offset)), Mnemonic::Add) => {
                Some(Value::AdjustedInstance(offset))
            }
            (
                Some(Value::VirtualAdjustment(field, offset)),
                Some(Value::Instance),
                Mnemonic::Add,
            )
            | (
                Some(Value::Instance),
                Some(Value::VirtualAdjustment(field, offset)),
                Mnemonic::Add,
            ) => Some(Value::VirtualInstance(field, offset)),
            (
                Some(Value::VbOffset(field, offset)),
                Some(Value::VirtualInstance(high, base)),
                Mnemonic::Add,
            )
            | (
                Some(Value::VirtualInstance(high, base)),
                Some(Value::VbOffset(field, offset)),
                Mnemonic::Add,
            ) if high == field + 4 && base == offset => Some(Value::AdjustedInstance(field)),
            (Some(Value::Adjustment(field)), _, Mnemonic::Add)
                if matches!(
                    i.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) =>
            {
                Some(Value::VbOffset(field, i.immediate(1) as i64))
            }
            (Some(Value::Pointer(storage, offset)), _, _)
                if matches!(
                    i.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) =>
            {
                let delta = i.immediate(1) as i64;
                offset
                    .checked_add(if i.mnemonic() == Mnemonic::Add {
                        delta
                    } else {
                        -delta
                    })
                    .map(|offset| Value::Pointer(storage, offset))
            }
            _ => None,
        }
    }

    fn move_instruction(&mut self, i: &Instruction, width: usize, dst: Register) {
        let width = if matches!(i.mnemonic(), Mnemonic::Movd | Mnemonic::Movsxd) {
            4
        } else if i.mnemonic() == Mnemonic::Movq {
            8
        } else {
            width
        };
        let value = self.moved_value(i, width);
        if i.op0_kind() == OpKind::Register {
            self.registers.remove(&dst);
            // A number moved into the low byte or word leaves the rest of
            // the register as it was, which is not known here.
            let partial = i.op0_register().size() < 4 && matches!(value, Some(Value::Integer(_)));
            if let Some(value) = value.filter(|_| !partial) {
                self.registers.insert(dst, value);
            }
        } else if let Some((Storage::Stack | Storage::Capture, offset)) = self.address(i) {
            self.store(offset, width, value);
        }
    }

    fn nonnull_test(&self, i: &Instruction) -> bool {
        self.complete_receiver
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Register
            && i.op0_register() == i.op1_register()
            && i.op0_register().size() == 8
            && matches!(
                self.register(i.op0_register()),
                Some(Value::Instance | Value::InstanceInput(_))
            )
    }

    fn lea_value(&self, i: &Instruction, width: usize) -> Option<Value> {
        // A constant built from a known integer, as `lea edx,[rbx+88]`
        // after `xor ebx,ebx`.
        if i.memory_index() == Register::None
            && let Some(Value::Integer(base)) = self.register(i.memory_base())
        {
            let sum = base.wrapping_add(i.memory_displacement64());
            return match width {
                8 => Some(Value::Integer(sum)),
                4 => Some(Value::Integer(u64::from(sum as u32))),
                _ => None,
            };
        }
        if width != 8 {
            return None;
        }
        if i.is_ip_rel_memory_operand() {
            return Some(Value::ImagePointer(i.ip_rel_memory_address()));
        }
        if i.memory_index() == Register::None
            && matches!(self.register(i.memory_base()), Some(Value::InstanceInput(offset)) if offset.checked_add(i.memory_displacement64() as i64) == Some(0))
        {
            return Some(Value::Instance);
        }
        self.address(i)
            .map(|(storage, offset)| Value::Pointer(storage, offset))
    }

    fn step(&mut self, i: &Instruction) {
        let dst = i.op0_register().full_register();
        let width = if i.op0_kind() == OpKind::Memory {
            i.memory_size().size()
        } else {
            i.op0_register().size()
        };
        if i.rflags_modified() != 0 {
            self.zero = None;
        }
        match i.mnemonic() {
            Mnemonic::Xor | Mnemonic::Xorps | Mnemonic::Pxor
                if i.op0_kind() == OpKind::Register
                    && i.op1_kind() == OpKind::Register
                    && i.op0_register() == i.op1_register() =>
            {
                self.registers.insert(dst, Value::Integer(0));
            }
            Mnemonic::Test if self.nonnull_test(i) => {
                self.zero = Some(false);
            }
            Mnemonic::Cmove if self.zero == Some(false) => {}
            Mnemonic::Mov
            | Mnemonic::Movaps
            | Mnemonic::Movups
            | Mnemonic::Movdqa
            | Mnemonic::Movdqu
            | Mnemonic::Movd
            | Mnemonic::Movq
            | Mnemonic::Movsxd => {
                self.move_instruction(i, width, dst);
            }
            Mnemonic::Lea => {
                let value = self.lea_value(i, width);
                self.registers.remove(&dst);
                if let Some(value) = value {
                    self.registers.insert(dst, value);
                }
            }
            Mnemonic::Or | Mnemonic::And if i.op0_kind() == OpKind::Register && width == 8 => {
                let value = match (self.register(dst), i.op1_kind(), i.mnemonic()) {
                    (Some(Value::ImagePointer(at)), OpKind::Immediate8to64, Mnemonic::Or)
                        if matches!(i.immediate8to64(), 2 | 6) && at % 8 == 0 =>
                    {
                        Some(Value::TaggedPointer(at, i.immediate8to64() as u8))
                    }
                    (Some(Value::ImagePointer(at)), OpKind::Immediate8to64, Mnemonic::And)
                        if i.immediate8to64() == -5 && at % 8 == 0 =>
                    {
                        Some(Value::ImagePointer(at))
                    }
                    _ => None,
                };
                self.registers.remove(&dst);
                if let Some(value) = value {
                    self.registers.insert(dst, value);
                }
            }
            Mnemonic::Add | Mnemonic::Sub if i.op0_kind() == OpKind::Register && width == 8 => {
                let value = self.arithmetic_value(i, dst);
                self.registers.remove(&dst);
                if let Some(value) = value {
                    self.registers.insert(dst, value);
                }
            }
            Mnemonic::Shr if i.op1_kind() == OpKind::Immediate8 && i.immediate8() == 32 => {
                let value = self.register(dst).and_then(|value| value.slice(4, 4));
                self.registers.remove(&dst);
                if let Some(value) = value {
                    self.registers.insert(dst, value);
                }
            }
            Mnemonic::Psrldq => {
                let value = self.register(dst).and_then(|value| {
                    value.slice(
                        i.immediate8() as usize,
                        16usize.saturating_sub(i.immediate8() as usize),
                    )
                });
                self.registers.remove(&dst);
                if let Some(value) = value {
                    self.registers.insert(dst, value);
                }
            }
            Mnemonic::Push => {
                if let Some(Value::Pointer(Storage::Stack, offset)) = self.register(Register::RSP) {
                    self.store(offset - 8, 8, self.read(i, 0, 8));
                    self.registers
                        .insert(Register::RSP, Value::Pointer(Storage::Stack, offset - 8));
                }
            }
            Mnemonic::Pop => self.pop(dst),
            Mnemonic::Call => {
                self.zero = None;
                self.invalidate_call_arguments();
                for reg in [
                    Register::RAX,
                    Register::RCX,
                    Register::RDX,
                    Register::R8,
                    Register::R9,
                    Register::R10,
                    Register::R11,
                    Register::XMM0,
                    Register::XMM1,
                    Register::XMM2,
                    Register::XMM3,
                    Register::XMM4,
                    Register::XMM5,
                ] {
                    self.registers.remove(&reg.full_register());
                }
            }
            _ => self.forget_written(i),
        }
    }

    // An instruction nothing above models: what it writes is no longer known.
    fn forget_written(&mut self, i: &Instruction) {
        for reg in InstructionInfoFactory::new().info(i).used_registers() {
            if matches!(
                reg.access(),
                OpAccess::Write
                    | OpAccess::CondWrite
                    | OpAccess::ReadWrite
                    | OpAccess::ReadCondWrite
            ) {
                self.registers.remove(&reg.register().full_register());
            }
        }
        if i.op0_kind() == OpKind::Memory
            && !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test)
            && let Some((Storage::Stack | Storage::Capture, offset)) = self.address(i)
        {
            self.store(offset, i.memory_size().size(), None);
        }
    }

    fn invalidate_call_arguments(&mut self) {
        // A pointer into the capture is just as capable of mutating ownership
        // as one to the callable's start. Outgoing stack slots are not arguments
        // unless the callee's arity is known; they can contain stale pointers.
        let passed = [Register::RCX, Register::RDX, Register::R8, Register::R9]
            .iter()
            .filter_map(|reg| self.register(*reg))
            .collect::<Vec<_>>();
        let ranges = self
            .stack
            .iter()
            .filter_map(|(at, (width, value))| match value {
                Value::ImagePointer(_)
                    if self.stack.get(&(at + 56))
                        == Some(&(8, Value::Pointer(Storage::Stack, *at))) =>
                {
                    Some((*at, 64))
                }
                Value::TaggedPointer(..) => Some((*at - 24, 32)),
                Value::Continuation(0 | 1 | 4) if *width == 32 => Some((*at, 32)),
                _ => None,
            })
            .collect::<Vec<_>>();
        for (start, size) in ranges {
            if passed.iter().any(|value| matches!(value, Value::Pointer(Storage::Stack | Storage::Capture, at) if *at >= start && *at < start + size as i64)) {
                self.store(start, size, None);
            }
        }
    }
}

struct Flow {
    instructions: HashMap<u64, Instruction>,
    states: HashMap<u64, State>,
}

// `State::step` of a call, with what the callee does to the callables it is handed.
fn step_call(
    state: &mut State,
    i: &Instruction,
    code: &mut dyn FnMut(u64, bool) -> Option<Vec<u8>>,
) {
    let target = i.near_branch_target();
    let constructed = yield_abi::constructor(state, target, &mut |at| code(at, false));
    let copied = yield_abi::copied_origin(state, target, &mut |at| code(at, false));
    let copied_fields = if copied.is_none() {
        yield_abi::captures::copied_fields(state, target, &mut |at| code(at, false), 0)
    } else {
        None
    };
    let heap = yield_abi::captures::heap_fields(state, target, &mut |at| code(at, false));
    let source = state.register(Register::RDX);
    state.step(i);
    if let Some((object, origin, preserves)) = copied {
        if preserves && let Some(Value::Pointer(Storage::Stack | Storage::Capture, source)) = source
        {
            state.store(source, 32, Some(Value::Continuation(origin)));
        }
        state.store(object, 32, Some(Value::Continuation(origin)));
    }
    if let Some(updates) = copied_fields {
        for at in updates.consumed {
            state.store(at, 32, None);
        }
        for (at, width, value) in updates.fields {
            state.store(at, width, Some(value));
        }
        if let Some(value) = updates.returned {
            state.registers.insert(Register::RAX, value);
        }
    }
    if let Some((_, _, updates)) = heap {
        for at in updates.consumed {
            state.store(at, 32, None);
        }
    }
    if let Some((object, table)) = constructed {
        let value = Value::Pointer(Storage::Stack, object);
        state.store(object, 8, Some(Value::ImagePointer(table)));
        state.store(object + 56, 8, Some(value));
        state.registers.insert(Register::RAX, value);
    }
}

fn flow(
    entry: u64,
    initial: State,
    code: &mut dyn FnMut(u64, bool) -> Option<Vec<u8>>,
    budget: &mut usize,
) -> Option<Flow> {
    let bytes = code(entry, true)?;
    if bytes.len() > 65536 {
        return None;
    }
    let mut code_budget = 65536usize.checked_sub(bytes.len())?;
    let mut instructions = Decoder::with_ip(64, &bytes, entry, DecoderOptions::NONE)
        .into_iter()
        .map(|i| (i.ip(), i))
        .collect::<HashMap<_, _>>();
    let mut states = HashMap::from([(entry, initial)]);
    let mut queue = VecDeque::from([entry]);
    while let Some(pc) = queue.pop_front() {
        *budget = budget.checked_sub(1)?;
        if !instructions.contains_key(&pc) {
            // MSVC can split a single control-flow graph into several unwind
            // ranges. Verify every reached fragment instead of either skipping
            // the method or assuming adjacent executable bytes belong to it.
            let bytes = code(pc, true)?;
            code_budget = code_budget.checked_sub(bytes.len())?;
            for instruction in Decoder::with_ip(64, &bytes, pc, DecoderOptions::NONE) {
                if let Some(previous) = instructions.insert(instruction.ip(), instruction)
                    && previous != instruction
                {
                    return None;
                }
            }
        }
        let i = instructions.get(&pc)?;
        if i.is_invalid() {
            return None;
        }
        let mut state = states[&pc].clone();
        if i.flow_control() == FlowControl::Call {
            step_call(&mut state, i, code);
        } else {
            state.step(i);
        }
        let successors = match i.flow_control() {
            FlowControl::Return
            | FlowControl::Exception
            | FlowControl::Interrupt
            | FlowControl::IndirectBranch => vec![],
            FlowControl::UnconditionalBranch
                if instructions.contains_key(&i.near_branch_target()) =>
            {
                vec![i.near_branch_target()]
            }
            FlowControl::UnconditionalBranch => vec![],
            FlowControl::ConditionalBranch => vec![i.next_ip(), i.near_branch_target()],
            _ => vec![i.next_ip()],
        };
        for next in successors {
            let changed = if let Some(existing) = states.get_mut(&next) {
                existing.merge(&state)
            } else {
                states.insert(next, state.clone());
                true
            };
            if changed {
                queue.push_back(next);
            }
        }
    }
    Some(Flow {
        instructions,
        states,
    })
}

fn dispatch_fields(
    entry: u64,
    initial: State,
    code: &mut impl FnMut(u64, bool) -> Option<Vec<u8>>,
    budget: &mut usize,
    depth: usize,
    accept: &mut impl FnMut(usize, &State) -> bool,
) -> Option<HashSet<usize>> {
    if depth > 8 {
        return None;
    }
    let Flow {
        instructions,
        states,
    } = flow(entry, initial, code, budget)?;
    let mut fields = HashSet::new();
    for (pc, mut state) in states {
        let i = &instructions[&pc];
        if matches!(
            i.flow_control(),
            FlowControl::IndirectCall | FlowControl::IndirectBranch
        ) {
            if let Some(field) = state.called_field(i) {
                if !accept(field, &state) {
                    return None;
                }
                fields.insert(field);
            }
        } else if (i.flow_control() == FlowControl::Call
            || i.flow_control() == FlowControl::UnconditionalBranch
                && !instructions.contains_key(&i.near_branch_target()))
            && state.passed_origins()
        {
            state.registers.retain(|reg, _| {
                matches!(
                    reg,
                    Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::RSP
                )
            });
            if i.flow_control() == FlowControl::Call
                && let Some(Value::Pointer(Storage::Stack, offset)) = state.register(Register::RSP)
            {
                state
                    .registers
                    .insert(Register::RSP, Value::Pointer(Storage::Stack, offset - 8));
                state.store(offset - 8, 8, None);
            }
            fields.extend(dispatch_fields(
                i.near_branch_target(),
                state,
                code,
                budget,
                depth + 1,
                accept,
            )?);
        }
    }
    Some(fields)
}

fn dispatch_field(entry: u64, mut code: impl FnMut(u64) -> Option<Vec<u8>>) -> Option<usize> {
    dispatch_field_for(entry, &mut code, false)
}

fn dispatch_field_for(
    entry: u64,
    mut code: impl FnMut(u64) -> Option<Vec<u8>>,
    lua_callback: bool,
) -> Option<usize> {
    dispatch_field_checked(entry, &mut code, lua_callback, &mut |_, _| true)
}

fn dispatch_field_checked(
    entry: u64,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
    lua_callback: bool,
    accept: &mut impl FnMut(usize, &State) -> bool,
) -> Option<usize> {
    dispatch_field_fetch(entry, &mut |at, _| code(at), lua_callback, None, accept)
}

fn dispatch_field_fetch(
    entry: u64,
    code: &mut impl FnMut(u64, bool) -> Option<Vec<u8>>,
    lua_callback: bool,
    receiver_offset: impl Into<Option<usize>>,
    accept: &mut impl FnMut(usize, &State) -> bool,
) -> Option<usize> {
    let fields = dispatch_analysis(entry, code, lua_callback, receiver_offset.into(), accept)?;
    (fields.len() == 1).then(|| *fields.iter().next().unwrap())
}

fn dispatch_analysis(
    entry: u64,
    code: &mut impl FnMut(u64, bool) -> Option<Vec<u8>>,
    lua_callback: bool,
    receiver_offset: impl Into<Option<usize>>,
    accept: &mut impl FnMut(usize, &State) -> bool,
) -> Option<HashSet<usize>> {
    let receiver_offset = receiver_offset.into();
    let initial = State {
        registers: HashMap::from([
            (Register::RCX, Value::Pointer(Storage::Descriptor, 0)),
            (
                Register::RDX,
                match receiver_offset {
                    None | Some(0) => Value::Instance,
                    Some(offset) => Value::InstanceInput(i64::try_from(offset).ok()?),
                },
            ),
            (Register::R8, Value::Lua),
            (Register::RSP, Value::Pointer(Storage::Stack, 0)),
        ]),
        stack: BTreeMap::new(),
        lua_callback,
        zero: None,
        complete_receiver: receiver_offset.is_some(),
    };
    dispatch_fields(entry, initial, code, &mut 32768, 0, accept)
}

pub(in super::super) fn binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
    table: usize,
) -> Result<(usize, usize)> {
    resolve(
        memory,
        studio,
        layout,
        descriptor,
        member_field(memory, studio, layout, descriptor, table)?,
    )
}

pub(in super::super) fn binding_for_receiver(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
    table: usize,
    receiver_offset: usize,
) -> Result<(usize, usize)> {
    resolve(
        memory,
        studio,
        layout,
        descriptor,
        member_field_for(memory, studio, layout, table, Some(receiver_offset), false)?,
    )
}

/// The binding of a member the descriptor stores as a function that takes
/// the converted receiver as it is, with no adjustment beside it.
pub(in super::super) fn unadjusted_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    (descriptor, table): (usize, usize),
    receiver_offset: usize,
) -> Result<(usize, usize)> {
    let field = member_field_for(memory, studio, layout, table, Some(receiver_offset), true)?;
    let function = memory.read_u64(descriptor + field)? as usize;
    verified_code(memory, studio, layout, function, 64)?;
    Ok((field, function))
}

pub(in super::super) fn member_field(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    _descriptor: usize,
    table: usize,
) -> Result<usize> {
    member_field_for(memory, studio, layout, table, None, false)
}

/// The descriptor field the dispatch of `table` calls. `unadjusted` asks
/// for a function called with the converted receiver as it is, and refuses
/// one called with an adjusted receiver; without it the reverse.
fn member_field_for(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    table: usize,
    receiver_offset: Option<usize>,
    unadjusted: bool,
) -> Result<usize> {
    let key = (
        layout.image_stamp,
        table.wrapping_sub(studio.base),
        unadjusted,
        receiver_offset,
    );
    let cached = BINDINGS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock_recover()
        .get(&key)
        .cloned();
    if let Some(binding) = cached
        && memory.read_vec(table, binding.table.len()).ok().as_ref() == Some(&binding.table)
        && binding.code.iter().all(|(rva, code)| {
            memory.read_vec(studio.base + rva, code.len()).ok().as_ref() == Some(code)
        })
    {
        return Ok(binding.field);
    }
    let mut candidates = HashSet::new();
    let mut methods = HashMap::new();
    let mut table_bytes = Vec::new();
    let mut terminated = false;
    for slot in (0..2048).step_by(8) {
        let method = memory.read_u64(table + slot)? as usize;
        table_bytes.extend_from_slice(&(method as u64).to_le_bytes());
        let rva = method.wrapping_sub(studio.base);
        if rva
            .checked_sub(layout.text.virtual_address)
            .is_none_or(|offset| offset >= layout.text.raw_size)
        {
            terminated = true;
            break;
        }
        let mut error = None;
        let field = dispatch_field_fetch(
            method as u64,
            &mut |address, required| {
                let address = usize::try_from(address).ok()?;
                let rva = address.checked_sub(studio.base)?;
                if let Some(code) = methods.get(&rva) {
                    return Some(Vec::clone(code));
                }
                match dispatch_code(memory, studio, layout, address) {
                    Ok(code) => {
                        methods.insert(rva, code.clone());
                        Some(code)
                    }
                    Err(message) => {
                        if required {
                            error = Some(message);
                        }
                        None
                    }
                }
            },
            false,
            receiver_offset,
            &mut |_, state| state.unadjusted_receiver() == unadjusted,
        );
        if let Some(error) = error {
            let message = format!("Could not verify reflection dispatch: {error:#}");
            if matches!(
                error.downcast_ref::<properties::NativeError>(),
                Some(properties::NativeError::Unsupported(_))
            ) {
                return Err(properties::NativeError::Unsupported(message).into());
            }
            bail!("{message}");
        }
        #[cfg(test)]
        if std::env::var_os("RENIUM_DISPATCH_TRACE").is_some() {
            eprintln!(
                "slot={slot:x} rva={rva:x} field={field:?} spans={:?}",
                methods
                    .iter()
                    .map(|(rva, code)| (rva, code.len()))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(field) = field {
            candidates.insert(field);
        }
    }
    anyhow::ensure!(
        terminated && candidates.len() == 1,
        properties::NativeError::Unsupported(format!(
            "Reflection dispatch resolved {} function bindings; no call was executed",
            candidates.len()
        ))
    );
    let result = *candidates.iter().next().unwrap();
    let mut cache = BINDINGS.get().unwrap().lock_recover();
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(
        key,
        Binding {
            field: result,
            table: table_bytes,
            code: methods.into_iter().collect(),
        },
    );
    Ok(result)
}

pub(super) fn void_dispatch_field(code: &[u8]) -> Option<usize> {
    let mut calls = 0;
    let mut inputs = HashSet::from([Register::R8, Register::R9]);
    for i in Decoder::new(64, code, DecoderOptions::NONE) {
        if i.is_invalid() {
            return None;
        }
        if i.flow_control() == FlowControl::IndirectCall {
            calls += 1;
        } else if !matches!(i.flow_control(), FlowControl::Next | FlowControl::Return) {
            return None;
        }
        let mut info = InstructionInfoFactory::new();
        for reg in info.info(&i).used_registers() {
            let register = reg.register().full_register();
            if inputs.contains(&register)
                && matches!(
                    reg.access(),
                    OpAccess::Read
                        | OpAccess::CondRead
                        | OpAccess::ReadWrite
                        | OpAccess::ReadCondWrite
                )
            {
                return None;
            }
            if reg.access() == OpAccess::Write {
                inputs.remove(&register);
            }
        }
    }
    if calls != 1 {
        return None;
    }
    dispatch_field(0, |address| (address == 0).then(|| code.to_vec()))
}

fn leaf_dispatch_length(bytes: &[u8]) -> Option<usize> {
    let mut boundaries = HashSet::new();
    let mut branches = Vec::new();
    for instruction in Decoder::new(64, bytes, DecoderOptions::NONE) {
        if instruction.is_invalid() {
            return None;
        }
        boundaries.insert(instruction.ip());
        match instruction.flow_control() {
            FlowControl::Return
            | FlowControl::Exception
            | FlowControl::Interrupt
            | FlowControl::IndirectBranch
            | FlowControl::UnconditionalBranch => {
                // A leaf null guard may jump over a receiver conversion to
                // this same tail dispatch. Do not cross the first terminal,
                // accept backward edges, or admit a target inside an operand.
                return branches
                    .iter()
                    .all(|target| boundaries.contains(target))
                    .then_some(instruction.next_ip() as usize);
            }
            FlowControl::ConditionalBranch
                if instruction.op0_kind() == OpKind::NearBranch64
                    && instruction.near_branch_target() >= instruction.next_ip() =>
            {
                branches.push(instruction.near_branch_target());
            }
            FlowControl::Next => {}
            _ => return None,
        }
    }
    None
}

pub(in super::super) fn dispatch_code(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    address: usize,
) -> Result<Vec<u8>> {
    let rva = address
        .checked_sub(studio.base)
        .context("Invalid reflection dispatch address")?;
    let index = layout
        .function_ranges
        .partition_point(|(start, _)| *start <= rva);
    if let Some((start, end)) = index
        .checked_sub(1)
        .and_then(|index| layout.function_ranges.get(index))
        .filter(|(start, _)| *start == rva)
    {
        let length = end - start;
        anyhow::ensure!(
            length <= 65536,
            properties::NativeError::Unsupported(
                "Reflection dispatch exceeds its analysis budget".into()
            )
        );
        return verified_code(memory, studio, layout, address, length);
    }
    let bytes = verified_code(memory, studio, layout, address, 256)?;
    if let Some(length) = leaf_dispatch_length(&bytes) {
        return Ok(bytes[..length].to_vec());
    }
    bail!(properties::NativeError::Unsupported(
        "Reflection dispatch has no verified function boundary".into()
    ))
}

fn resolve(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
    field: usize,
) -> Result<(usize, usize)> {
    let function = memory.read_u64(descriptor + field)? as usize;
    anyhow::ensure!(
        memory.read_u32(descriptor + field + 8)? == 0,
        properties::NativeError::Unsupported(
            "Function receiver requires an unsupported adjustment".into()
        )
    );
    verified_code(memory, studio, layout, function, 64)?;
    Ok((field, function))
}

#[cfg(test)]
mod tests {
    #[test]
    fn custom_lua_callback_requires_the_original_lua_state() {
        for field in [0xa8i32, 0x300, 0x2000] {
            let mut code = vec![0x48, 0x8b, 0x81];
            code.extend(field.to_le_bytes());
            code.extend([0x48, 0x63, 0x89]);
            code.extend((field + 8).to_le_bytes());
            code.extend([0x48, 0x01, 0xd1, 0x4c, 0x89, 0xc2, 0xff, 0xe0]);
            assert_eq!(
                dispatch_field_for(0, |_| Some(code.clone()), true),
                Some(field as usize)
            );
            // An output buffer substituted for the Lua state must not bind.
            let position = code.len() - 5;
            code.splice(position..position + 3, [0x48, 0x89, 0xe2]);
            assert_eq!(dispatch_field_for(0, |_| Some(code.clone()), true), None);
        }
    }
    #[test]
    fn leaf_dispatch_null_guards_stay_within_verified_instruction_boundaries() {
        let code = [
            0x48, 0x85, 0xc0, // TEST RAX,RAX
            0x74, 0x07, // JE to the tail dispatch
            0x48, 0x8d, 0x88, 0x20, 0x04, 0x00, 0x00, 0x41, 0xff, 0x60, 0x08, // JMP [R8+8]
            0xcc,
        ];
        assert_eq!(leaf_dispatch_length(&code), Some(16));
        for target in [0u8, 1, 6, 8, 0x7f, 0xfb] {
            let mut broken = code;
            broken[4] = target;
            // A zero-length conditional edge remains a valid boundary.
            assert_eq!(leaf_dispatch_length(&broken), (target == 0).then_some(16));
        }
        assert_eq!(leaf_dispatch_length(&[0xe8, 0, 0, 0, 0, 0xc3]), None);
        assert_eq!(leaf_dispatch_length(&[0x90, 0x0f]), None);
        assert_eq!(leaf_dispatch_length(&[0x74, 1, 0xc3, 0xc3]), None);
        // MSVC can put a terminating trap just beyond a .pdata range. It is
        // its own verified fragment, never permission to read the next function.
        assert_eq!(leaf_dispatch_length(&[0xcc, 0xc3]), Some(1));
        assert_eq!(leaf_dispatch_length(&[0x74, 1, 0xcc, 0xc3]), None);
    }

    use super::*;

    #[test]
    fn void_dispatch_preserves_virtual_base_adjustment() {
        let template = vec![
            0x48, 0x83, 0xec, 0x28, 0xf, 0x10, 0x89, 0x90, 0x0, 0x0, 0x0, 0x66, 0xf, 0x6f, 0xc1,
            0x66, 0xf, 0x73, 0xd8, 0x8, 0x66, 0x49, 0xf, 0x7e, 0xc1, 0x49, 0x8b, 0xc1, 0x48, 0xc1,
            0xe8, 0x20, 0x48, 0x63, 0xc8, 0x48, 0x8b, 0x82, 0xd0, 0x0, 0x0, 0x0, 0x48, 0x63, 0x4,
            0x1, 0x48, 0x3, 0xc2, 0x49, 0x63, 0xc9, 0x48, 0x81, 0xc1, 0xd0, 0x0, 0x0, 0x0, 0x48,
            0x3, 0xc8, 0x66, 0x48, 0xf, 0x7e, 0xc8, 0xff, 0xd0, 0x33, 0xc0, 0x48, 0x83, 0xc4, 0x28,
            0xc3,
        ];
        for field in [0x90i32, 0x300, 0x2000] {
            for vbtable in [0xd0i32, 0x180, 0x400] {
                let mut code = template.clone();
                code[7..11].copy_from_slice(&field.to_le_bytes());
                code[38..42].copy_from_slice(&vbtable.to_le_bytes());
                code[55..59].copy_from_slice(&vbtable.to_le_bytes());
                assert_eq!(void_dispatch_field(&code), Some(field as usize));
                // A mismatched adjustment must not certify an instance receiver.
                code[55..59].copy_from_slice(&(vbtable + 8).to_le_bytes());
                assert_eq!(void_dispatch_field(&code), None);
            }
        }
    }

    fn scalar(field: i32, adjustment: i32) -> Vec<u8> {
        let mut code = vec![0x49, 0x89, 0xcb, 0x48, 0x63, 0x89];
        code.extend_from_slice(&adjustment.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x01, 0xd1, 0x49, 0x8b, 0x83]);
        code.extend_from_slice(&field.to_le_bytes());
        code.extend_from_slice(&[0xff, 0xd0, 0xc3]);
        code
    }

    fn vector(field: i32) -> Vec<u8> {
        let mut code = vec![
            0x49, 0x89, 0xca, 0x49, 0x89, 0xd3, 0x48, 0x83, 0xec, 0x38, 0x41, 0x0f, 0x10, 0x82,
        ];
        code.extend_from_slice(&field.to_le_bytes());
        code.extend_from_slice(&[
            0x0f, 0x11, 0x44, 0x24, 0x20, 0x66, 0x0f, 0x73, 0xd8, 8, 0x66, 0x0f, 0x7e, 0xc1, 0x48,
            0x63, 0xc9, 0x4c, 0x01, 0xd9, 0x48, 0x8b, 0x44, 0x24, 0x20, 0xff, 0xd0, 0x48, 0x83,
            0xc4, 0x38, 0xc3,
        ]);
        code
    }

    fn inline(code: &[u8]) -> Option<usize> {
        dispatch_field(0, |address| (address == 0).then(|| code.to_vec()))
    }

    #[test]
    fn studio_s_key_and_mouse_button_dispatch_resolves() {
        let send_key_event = "\
            48895c2418488954241055565741544155415641574881eca0000000418bf1498be84c8bf1488b79\
            0848837f18107203488b3f488b4218488b580848837b18107203488b1b488bcde8c3ef38fa448bf8\
            442bfe498b86d800000048897c245048895c2458488d4c245048894c2430488944242844897c2420\
            41b904000000448bc6488bd5488d8c2490000000e83faae9fa4c8be8498b8ed000000048897c2460\
            48895c2468488d442460488944242848894c2420458bcf41b8030000008bd6488bcde8a9b3e9fa88\
            8424f80000004d8ba6c80000004183ff027c2ae8507784f7448d46024c8d8c24e0000000488bd548\
            8bc8e8a924eafa84c0740a448ba424e0000000eb1b4c89642420458bcf41b8020000008bd6488bcd\
            e813a083f7448be0498b8ec000000048897c247048895c2478488d442470488944242848894c2420\
            458bcf41b8010000008bd6488bcde81db3e9fa440fb6d0410f1086b00000000f2984248000000066\
            0f73d808660f7ec14863c948038c24e80000000f57c0f30f7f442440498b55084885d27408f0ff42\
            08498b5508498b450048894424404889542448488d4424404889442420440fb68c24f8000000458b\
            c4410fb6d2ff94248000000090488b9c24980000004885db742cbfffffffff8bc7f00fc1430883f8\
            01751b488b03488bcbff10f00fc17b0c83ff017509488b03488bcbff500833c0488b9c24f0000000\
            4881c4a0000000415f415e415d415c5f5e5dc3";
        let send_mouse_button_event = "\
            4c89442418555356574154415541564157488d6c24e14881ece8000000458be94d8be04c8bfa4c8b\
            f1488b710848837e18107203488b36488b4218488b780848837f18107203488b3f498bcce8cffd38\
            fa8bd8412bdd498b86e80000004889759748897d9f488d4d9748894c24284889442420448bcb41b8\
            06000000418bd5498bcce8b9afe9fa894567498b8ee0000000488975a748897daf488d45a7488944\
            243048894c2428895c242041b905000000458bc5498bd4488d4d07e820b8e9fa4c8be0498b8ed800\
            0000488975b748897dbf488d45b7488944242848894c2420448bcb41b804000000418bd5488b4d77\
            e88bc1e9fa88457f498b8ed0000000488975c748897dcf488d45c7488944242848894c2420448bcb\
            41b803000000418bd5488b4d77e816afe9fa89456f498b8ec8000000488975d748897ddf488d45d7\
            488944242848894c2420448bcb41b802000000418bd5488b4d77e8e1aee9fa89442440498b8ec000\
            0000488975e748897def488d45e7488944242848894c2420448bcb41b801000000418bd5488b4d77\
            e8abaee9fa448bd0410f1086b00000000f2945f7660f73d808660f7ec14863c94903cf0f57c0f30f\
            7f442448498b5424084885d27409f0ff4208498b542408498b04244889442448488955878b456789\
            442430488d44244848894424280fb6457f88442420448b4d6f448b442440418bd2ff55f790488b5d\
            0f4885db742cbfffffffff8bc7f00fc1430883f801751b488b03488bcbff10f00fc17b0c83ff0175\
            09488b03488bcbff500833c04881c4e8000000415f415e415d415c5f5e5b5dc3";
        for hex in [send_key_event, send_mouse_button_event] {
            let code = (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(inline(&code), Some(0xb0));
        }
    }

    #[test]
    fn wrong_receiver_adjustment_width_and_overwritten_spills_are_rejected() {
        assert_eq!(inline(&scalar(0x78, 0x88)), None);
        let mut code = scalar(0x78, 0x80);
        code[10..13].copy_from_slice(&[0x4c, 0x01, 0xd9]);
        assert_eq!(inline(&code), None);
        let mut code = scalar(0x78, 0x80);
        code[3] = 0x40;
        assert_eq!(inline(&code), None);
        let mut code = vector(0x300);
        code.splice(40..40, [0xc7, 0x44, 0x24, 0x20, 0, 0, 0, 0]);
        assert_eq!(inline(&code), None);
    }

    #[test]
    fn complete_receiver_binding_requires_the_selected_instance_conversion() {
        for offset in [32i32, 160, 640] {
            let mut code = vec![0x48, 0x85, 0xd2, 0x48, 0x8d, 0x92]; // test rdx,rdx; lea rdx,[rdx-offset]
            code.extend((-offset).to_le_bytes());
            code.extend([0x49, 0x0f, 0x44, 0xd0]); // cmove rdx,r8 (known not taken)
            code.extend(scalar(0x78, 0x80));
            let check = |bytes: &[u8], selected| {
                dispatch_field_fetch(
                    0,
                    &mut |at, _| (at == 0).then(|| bytes.to_vec()),
                    false,
                    selected,
                    &mut |_, _| true,
                )
            };
            assert_eq!(check(&code, offset as usize), Some(0x78));
            assert_eq!(check(&code, offset as usize + 8), None);
            code[2] = 0xc0; // test rax,rax cannot prove the null guard is not taken.
            assert_eq!(check(&code, offset as usize), None);
        }
    }

    #[test]
    fn a_function_stored_without_an_adjustment_takes_the_converted_receiver() {
        // mov r10,[rcx+0x78]; test rdx,rdx; lea rcx,[rdx-0x1f0]; jmp r10
        let mut code = vec![0x4c, 0x8b, 0x51, 0x78, 0x48, 0x85, 0xd2, 0x48, 0x8d, 0x8a];
        code.extend((-0x1f0i32).to_le_bytes());
        code.extend([0x41, 0xff, 0xe2]);
        let bound = |bytes: &[u8], receiver: Option<usize>| {
            let mut unadjusted = None;
            let field = dispatch_field_fetch(
                0,
                &mut |at, _| (at == 0).then(|| bytes.to_vec()),
                false,
                receiver,
                &mut |_, state| {
                    unadjusted = Some(state.unadjusted_receiver());
                    true
                },
            );
            (field, unadjusted)
        };
        assert_eq!(bound(&code, Some(0x1f0)), (Some(0x78), Some(true)));
        assert_eq!(bound(&code, Some(0x1f8)), (None, None), "another receiver");
        assert_eq!(bound(&code, None), (None, None), "the instance unconverted");
        // mov r10,[rcx+0x78]; mov rcx,rdx; jmp r10
        let passed = [0x4c, 0x8b, 0x51, 0x78, 0x48, 0x89, 0xd1, 0x41, 0xff, 0xe2];
        assert_eq!(
            bound(&passed, None),
            (None, None),
            "an instance no receiver was proved for"
        );
        // mov bl,15; mov rax,rbx: the rest of rbx is not known.
        let mut state = State {
            registers: HashMap::from([(Register::RBX, Value::Integer(0))]),
            stack: BTreeMap::new(),
            lua_callback: false,
            zero: None,
            complete_receiver: false,
        };
        let low = [0xb3, 0x0f, 0x48, 0x89, 0xd8];
        for i in Decoder::with_ip(64, &low, 0, DecoderOptions::NONE) {
            state.step(&i);
        }
        assert_eq!(state.register(Register::RAX), None);
        let adjusted = bound(&scalar(0x78, 0x80), None);
        assert_eq!(adjusted, (Some(0x78), Some(false)));
    }
}
