//! Protected reflection calls. Discovery and authorization stay in Rust; the
//! helper only owns C++ objects and calls engine methods on the DataModel queue.
use super::*;
use crate::system::LockRecover;
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};
use iced_x86::{InstructionInfoFactory, OpAccess};
use std::io::{Read, Seek, SeekFrom};

#[path = "windows_history.rs"]
mod history;

#[path = "windows_functions.rs"]
mod functions;
pub(super) use functions::ContinuationAbi;
pub(super) use functions::binding as function_binding;
pub(super) use functions::dispatch_code;

#[path = "windows_terrain.rs"]
mod terrain;
pub(super) use terrain::probe as probe_terrain;
pub(crate) use terrain::{NativeTerrain, prepare_terrain};
#[path = "windows_terrain_observation.rs"]
mod terrain_observation;
pub(crate) use terrain_observation::observe_terrain;

pub(super) fn probe_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<serde_json::Value> {
    let instance = model.outer + model.layout.data_model_instance;
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "Name")?;
    let (getter, setter) = reflection_functions(memory, studio, layout, descriptor)?;
    let (identity, identity_getter) = identity_binding(memory, studio, layout, model, instance)?;
    let parent = parent_offset(memory, model)?;
    Ok(serde_json::json!({
        "descriptor": descriptor, "getter": getter, "setter": setter,
        "identityBinding": identity, "identityGetter": identity_getter,
        "parentOffset": parent,
    }))
}

pub(super) fn probe_history(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    history::probe_binding(memory, studio, layout, model)
}

pub(super) fn probe_terrain_observation(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    terrain_observation::probe_binding(memory, studio, layout, model)
}

pub(super) fn member_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
) -> Result<(usize, usize)> {
    complete_reflection_type(memory, studio, descriptor)
        .context("Member descriptor is not a complete reflection object")?;
    functions::binding(
        memory,
        studio,
        layout,
        descriptor,
        memory.read_u64(descriptor)? as usize,
    )
}

pub(crate) fn register_history(pid: u32, title: &str, token: &str) -> Result<()> {
    anyhow::ensure!(
        !token.is_empty() && token.len() <= 256,
        "Invalid Studio recording token"
    );
    let mut prepared = prepare_property(
        pid,
        title,
        &["ChangeHistoryService".into()],
        &[],
        "Name",
        Duration::from_secs(3),
    )?;
    register_history_prepared(&mut prepared, pid, title, token)
}

pub(super) fn register_history_prepared(
    prepared: &mut NativeProperty,
    pid: u32,
    title: &str,
    token: &str,
) -> Result<()> {
    anyhow::ensure!(
        !token.is_empty() && token.len() <= 256,
        "Invalid Studio recording token"
    );
    prepared
        .memory
        .authorize(NativeOperation::History, title)
        .map_err(|error| {
            crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
        })?;
    prepared.invoke(6)?;
    let mut binding = prepared.parameters[96..176].to_vec();
    if binding.iter().all(|byte| *byte == 0) {
        binding = history::binding(prepared, pid, title).map_err(|error| {
            crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
        })?;
    }
    binding.extend_from_slice(token.as_bytes());
    put_u32(&mut prepared.parameters, 65916, binding.len() as u32);
    prepared.parameters[INPUT..INPUT + binding.len()].copy_from_slice(&binding);
    prepared.invoke(6)?;
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Operand {
    Descriptor,
    Output,
    Instance,
    Scratch,
    Input,
    DescriptorField,
    Binding(usize),
    Vtable(usize),
}

// Track ABI argument relationships, not the compiler's choice of scratch
// register or descriptor field offset. Decode instructions so byte sequences
// inside an immediate/displacement cannot masquerade as a call.
#[derive(Clone, Copy, Eq, PartialEq)]
enum GetterAbi {
    Text,
    Identity,
    Variant,
}

fn setter_operand(
    i: &Instruction,
    registers: &HashMap<Register, Operand>,
    bindings: &[usize],
) -> Option<Operand> {
    use Operand::*;
    if i.op1_kind() == OpKind::Register {
        return registers.get(&i.op1_register().full_register()).copied();
    }
    if i.op1_kind() != OpKind::Memory || i.memory_index() != Register::None {
        return None;
    }
    let base = i.memory_base().full_register();
    let offset = i.memory_displacement64() as usize;
    match (registers.get(&base), i.mnemonic()) {
        (Some(Descriptor), Mnemonic::Mov) if bindings.contains(&offset) => Some(Binding(offset)),
        (Some(Descriptor), Mnemonic::Mov) => Some(DescriptorField),
        (Some(Binding(field)), Mnemonic::Mov) if offset == 0 => Some(Vtable(*field)),
        (Some(Input), Mnemonic::Mov) if offset == 0 => Some(Input),
        (Some(Instance), Mnemonic::Lea) => Some(Instance),
        (_, Mnemonic::Lea) if matches!(base, Register::RSP | Register::RBP) => Some(Scratch),
        _ => None,
    }
}

#[derive(Clone)]
struct SetterPath {
    pc: u64,
    registers: HashMap<Register, Operand>,
    parsed_input: bool,
}

fn setter_instruction(
    i: &Instruction,
    state: &mut SetterPath,
    bindings: &[usize],
) -> Option<(usize, usize)> {
    use Operand::*;
    let r = &mut state.registers;
    let destination = i.op0_register().full_register();
    match i.mnemonic() {
        Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Lea if i.op0_kind() == OpKind::Register => {
            let value = setter_operand(i, r, bindings);
            r.remove(&destination);
            if let Some(value) = value {
                r.insert(destination, value);
            }
        }
        Mnemonic::Call => {
            let mut binding = None;
            if i.op0_kind() == OpKind::Memory && i.memory_index() == Register::None {
                if let Some(Vtable(field)) = r.get(&i.memory_base().full_register())
                    && r.get(&Register::RCX) == Some(&Binding(*field))
                    && r.get(&Register::RDX) == Some(&Instance)
                    && r.get(&Register::R8) == Some(&Scratch)
                    && state.parsed_input
                {
                    binding = Some((*field, i.memory_displacement64() as usize));
                }
            } else if i.op0_kind() == OpKind::NearBranch64 {
                state.parsed_input |= r.get(&Register::RCX) == Some(&Input)
                    && r.get(&Register::RDX) == Some(&Scratch)
                    || r.get(&Register::RCX) == Some(&DescriptorField)
                        && r.get(&Register::RDX) == Some(&Input)
                        && r.get(&Register::R8) == Some(&Scratch);
            }
            for register in [
                Register::RAX,
                Register::RCX,
                Register::RDX,
                Register::R8,
                Register::R9,
                Register::R10,
                Register::R11,
            ] {
                r.remove(&register);
            }
            return binding;
        }
        Mnemonic::Push | Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Nop => {}
        _ => {
            r.remove(&destination);
        }
    }
    None
}

// Follow both arms of conversion guards: bool setters can return false before
// their successful write path. Branch targets must be decoded boundaries, not
// incidental bytes inside an immediate. Unknown/looping layouts fail bounded.
fn setter_call(code: &[u8], bindings: &[usize]) -> Option<(usize, usize)> {
    let instructions = Decoder::new(64, code, DecoderOptions::NONE)
        .into_iter()
        .map(|i| (i.ip(), i))
        .collect::<HashMap<_, _>>();
    let mut pending = vec![SetterPath {
        pc: 0,
        parsed_input: false,
        registers: HashMap::from([
            (Register::RCX, Operand::Descriptor),
            (Register::RDX, Operand::Instance),
            (Register::R8, Operand::Input),
        ]),
    }];
    let mut calls = std::collections::HashSet::new();
    let mut steps = 0;
    while let Some(mut state) = pending.pop() {
        loop {
            steps += 1;
            if steps > 4096 || pending.len() > 64 {
                return None;
            }
            let i = instructions.get(&state.pc)?;
            if i.is_invalid() {
                return None;
            }
            match i.flow_control() {
                FlowControl::Return | FlowControl::Exception => break,
                FlowControl::ConditionalBranch => {
                    let mut branch = state.clone();
                    branch.pc = i.near_branch_target();
                    if branch.pc <= state.pc {
                        return None;
                    }
                    pending.push(branch);
                }
                FlowControl::UnconditionalBranch => {
                    let target = i.near_branch_target();
                    if target <= state.pc {
                        return None;
                    }
                    state.pc = target;
                    continue;
                }
                FlowControl::IndirectBranch => return None,
                _ => {
                    if let Some(call) = setter_instruction(i, &mut state, bindings) {
                        calls.insert(call);
                    }
                }
            }
            state.pc = i.next_ip();
        }
    }
    (calls.len() == 1).then(|| *calls.iter().next().unwrap())
}

fn getter_call(code: &[u8], bindings: &[usize], abi: GetterAbi) -> Option<(usize, usize)> {
    use Operand::*;
    let direct_binding = abi == GetterAbi::Identity;
    let mut registers = HashMap::from([
        (
            Register::RCX,
            if direct_binding {
                Binding(0)
            } else {
                Descriptor
            },
        ),
        (
            Register::RDX,
            if abi == GetterAbi::Variant {
                Instance
            } else {
                Output
            },
        ),
        (
            Register::R8,
            if abi == GetterAbi::Variant {
                Output
            } else {
                Instance
            },
        ),
    ]);
    let mut call = None;
    let mut returned_output = false;
    for instruction in Decoder::new(64, code, DecoderOptions::NONE) {
        if instruction.is_invalid() {
            return None;
        }
        let destination = instruction.op0_register().full_register();
        let base = instruction.memory_base().full_register();
        let displacement = instruction.memory_displacement64() as usize;
        match instruction.mnemonic() {
            Mnemonic::Ret => {
                return (abi == GetterAbi::Variant
                    || returned_output
                    || registers.get(&Register::RAX) == Some(&Output))
                .then_some(call)
                .flatten();
            }
            Mnemonic::Int3 => {} // abort arm of an allocator/security check, not the normal epilogue
            Mnemonic::Mov | Mnemonic::Lea if instruction.op0_kind() == OpKind::Register => {
                let value = if instruction.op1_kind() == OpKind::Register {
                    registers
                        .get(&instruction.op1_register().full_register())
                        .copied()
                } else if instruction.op1_kind() == OpKind::Memory
                    && instruction.memory_index() == Register::None
                {
                    match (registers.get(&base), instruction.mnemonic()) {
                        (Some(Descriptor), Mnemonic::Mov) if bindings.contains(&displacement) => {
                            Some(Binding(displacement))
                        }
                        (Some(Binding(offset)), Mnemonic::Mov) if displacement == 0 => {
                            Some(Vtable(*offset))
                        }
                        (Some(Instance), Mnemonic::Lea) => Some(Instance),
                        (_, Mnemonic::Lea) if matches!(base, Register::RSP | Register::RBP) => {
                            Some(Scratch)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                registers.remove(&destination);
                if destination == Register::RAX {
                    returned_output = value == Some(Output) && call.is_some();
                }
                if let Some(value) = value {
                    registers.insert(destination, value);
                }
            }
            Mnemonic::Call => {
                if instruction.op0_kind() == OpKind::Memory
                    && instruction.memory_index() == Register::None
                {
                    let target = registers.get(&base).copied();
                    let receiver = registers.get(&Register::RCX);
                    let instance = (registers.get(&Register::R8) == Some(&Instance)
                        && matches!(registers.get(&Register::RDX), Some(Output | Scratch)))
                        || (abi != GetterAbi::Variant
                            && registers.get(&Register::RDX) == Some(&Instance));
                    if let Some(Vtable(offset)) = target {
                        if receiver == Some(&Binding(offset))
                            && instance
                            && displacement.is_multiple_of(8)
                        {
                            call = Some((offset, displacement));
                        }
                    } else if direct_binding
                        && target == Some(Binding(0))
                        && receiver == Some(&Instance)
                        && registers.get(&Register::RDX) == Some(&Output)
                    {
                        call = Some((0, displacement));
                    }
                }
                for reg in [
                    Register::RAX,
                    Register::RCX,
                    Register::RDX,
                    Register::R8,
                    Register::R9,
                    Register::R10,
                    Register::R11,
                ] {
                    registers.remove(&reg);
                }
            }
            Mnemonic::Cmove => {} // nullable-this adjustment; the instance is known non-null
            Mnemonic::Push | Mnemonic::Pop | Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Nop => {}
            _ => {
                registers.remove(&destination);
                if destination == Register::RAX {
                    returned_output = false;
                }
            }
        }
    }
    None
}

pub(super) const SIZE: usize = 132048;
pub(super) const IDENTITY: usize = 65920;
pub(super) const EXPECTED_IDENTITY: usize = 65936;
pub(super) const INPUT: usize = 65952;
const LIMIT: usize = 65536;
const STATUS: usize = 84;
pub(super) const EXCEPTION_CODE: usize = 92;
const ERROR_TEXT: usize = 65632;
const ERROR_END: usize = ERROR_TEXT + 256;

#[derive(Clone)]
struct AbiCacheEntry {
    descriptor_binding_offset: Option<usize>,
    setter_supported: bool,
    functions: Vec<(usize, usize, Vec<u8>)>, // vtable byte offset, RVA, verified code
}

type AbiCacheKey = (PathBuf, [u32; 3], usize);
static TEXT_ABIS: OnceLock<Mutex<HashMap<AbiCacheKey, AbiCacheEntry>>> = OnceLock::new();
static IDENTITY_ABIS: OnceLock<Mutex<HashMap<AbiCacheKey, AbiCacheEntry>>> = OnceLock::new();

fn cached_abi(
    cache: &OnceLock<Mutex<HashMap<AbiCacheKey, AbiCacheEntry>>>,
    key: &AbiCacheKey,
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    descriptor: usize,
) -> Option<AbiCacheEntry> {
    let entry = cache.get()?.lock_recover().get(key)?.clone();
    let object = match entry.descriptor_binding_offset {
        Some(offset) => memory.read_u64(descriptor + offset).ok()? as usize,
        None => descriptor,
    };
    let vtable = memory.read_u64(object).ok()? as usize;
    if entry.functions.iter().all(|(offset, rva, code)| {
        memory.read_u64(vtable + offset).ok() == Some((studio.base + rva) as u64)
            && memory.read_vec(studio.base + rva, code.len()).ok().as_ref() == Some(code)
    }) {
        Some(entry)
    } else {
        cache.get()?.lock_recover().remove(key);
        None
    }
}

// Structured native failures preserve the existing public error messages.
#[derive(Debug)]
pub(super) enum NativeError {
    Task(u32, u32, String),
    Unsupported(String),
}
impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Task(exit, status, message) => write!(
                f,
                "Studio protected property call failed (0x{exit:X}/0x{status:X}): {message}"
            ),
            Self::Unsupported(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for NativeError {}
pub(super) fn task_result(exit: u32, parameters: &[u8]) -> Result<()> {
    let status = read_u32(parameters, STATUS)?;
    if exit != 0 || status != 4 {
        let exception = read_u32(parameters, EXCEPTION_CODE)?;
        let mut message = error_text_at(&parameters[..ERROR_END], ERROR_TEXT);
        if (0xE412..=0xE417).contains(&status) && read_u32(parameters, 65912).ok() == Some(9) {
            return Err(super::super::functions::FunctionFailure {
                code: status,
                sent: match exception {
                    0 => Some(false),
                    1 => Some(true),
                    _ => None,
                },
                message,
            }
            .into());
        }
        if exception != 0 {
            let description = match exception {
                0xE06D7363 => "C++ exception",
                0xC0000005 => "access violation (invalid memory access)",
                0xC0000006 => "in-page error (memory could not be loaded)",
                0xC000001D => "illegal instruction",
                0xC0000094 => "integer division by zero",
                0xC000008E => "floating-point division by zero",
                0xC00000FD => "stack overflow",
                0x80000002 => "misaligned memory access",
                0x80000003 => "breakpoint",
                _ => "Windows exception",
            };
            message = format!("{description} (0x{exception:08X}): {message}");
        }
        return Err(NativeError::Task(exit, status, message).into());
    }
    Ok(())
}

pub(crate) struct NativeProperty {
    pub(crate) class_name: String,
    pub(crate) instance_id: String,
    property: String,
    memory: std::rc::Rc<ProcessMemory>,
    parameters: Vec<u8>,
    entrypoint: usize,
    deadline: Instant,
}

impl NativeProperty {
    pub(crate) fn prepare_function(
        &mut self,
        pid: u32,
        title: &str,
        name: &str,
        arguments: &[serde_json::Value],
    ) -> Result<()> {
        let input = super::super::functions::input(&self.class_name, name, arguments)?;
        self.prepare_reflected_function(pid, title, name, input)
    }

    fn prepare_reflected_function(
        &mut self,
        pid: u32,
        title: &str,
        name: &str,
        mut input: super::super::functions::FunctionInput,
    ) -> Result<()> {
        let current = modules(pid)?;
        let studio = current
            .iter()
            .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
            .context("Studio module missing")?;
        let layout = package_layout(&studio.path)?;
        let model = active_data_model(pid, &self.memory, studio, layout.data, title)?;
        anyhow::ensure!(
            read_u64(&self.parameters, 32)? == model.owner as u64,
            "Function DataModel was replaced"
        );
        let target = read_u64(&self.parameters, 16)? as usize;
        // The package flag getter and a post are members of the DataModel.
        let of_model = matches!(input.mode, 4 | 5 | 10);
        let receiver_offset = if of_model {
            anyhow::ensure!(
                model.outer.checked_add(model.layout.data_model_instance) == Some(target),
                "Function target is not the selected DataModel"
            );
            let receiver = if input.mode == 4 { 52 } else { 40 };
            input.bytes[receiver..receiver + 4]
                .copy_from_slice(&u32::try_from(model.layout.data_model_instance)?.to_le_bytes());
            // Reuse the live shared DataModel reference used by discovery; the
            // engine task checks it again immediately before any flag access.
            let data = self.memory.read_vec(
                studio.base + layout.data.virtual_address,
                layout.data.virtual_size,
            )?;
            let reference = data
                .chunks_exact(8)
                .enumerate()
                .find_map(|(i, word)| {
                    (word == model.outer.to_le_bytes()
                        && data.get(i * 8 + 8..i * 8 + 16) == Some(&model.owner.to_le_bytes()))
                    .then_some(studio.base + layout.data.virtual_address + i * 8)
                })
                .context("Live DataModel reference is unavailable")?;
            input.bytes[32..40].copy_from_slice(&reference.to_le_bytes());
            model.layout.data_model_instance
        } else {
            0
        };
        let descriptor = find_class_member_descriptor(&self.memory, target, model.layout, name)?;
        let signature = read_rtti_type(&self.memory, descriptor, studio.base, studio.size)
            .context("Function descriptor has no RTTI")?;
        let string = "?AV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@";
        let (kind, tail) = match input.mode {
            1 => (
                "BoundYieldFuncDesc",
                "V34@W4ThrottlingPriority@2@W4HttpRequestType@2@@Z$0A@$02@Reflection@RBX@@",
            ),
            2 => (
                "BoundYieldFuncDesc",
                "V34@0W4ThrottlingPriority@2@W4HttpContentType@HttpContentTypeEnum@Enums@2@W4HttpRequestType@2@@Z$0A@$04@Reflection@RBX@@",
            ),
            5 | 10 => (
                "BoundYieldFuncDesc",
                "V34@00W4HttpRequestType@2@@Z$00$03@Reflection@RBX@@",
            ),
            _ => ("BoundFuncDesc", "V34@@Z$0A@$00@Reflection@RBX@@"),
        };
        anyhow::ensure!(
            signature
                == match input.mode {
                    4 => ".?AV?$BoundFuncDesc@VDataModel@RBX@@$$A6A_NV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@@Z$0A@$00@Reflection@RBX@@".to_string(),
                    5 | 10 => format!(".?AV?${kind}@VDataModel@RBX@@$$A6A{string}{tail}"),
                    _ => format!(".?AV?${kind}@VHttpRbxApiService@RBX@@$$A6A{string}{tail}"),
                },
            NativeError::Unsupported(format!(
                "function-signature detector: unsupported native function signature: {signature}"
            ))
        );
        let table = self.memory.read_u64(descriptor)? as usize;
        let locator = self.memory.read_u64(table - 8)? as usize;
        anyhow::ensure!(
            self.memory.read_u32(locator + 4)? == 0
                && studio
                    .base
                    .checked_add(self.memory.read_u32(locator + 20)? as usize)
                    == Some(locator),
            NativeError::Unsupported(
                "function-descriptor detector: not a complete reflection object".into()
            )
        );
        let (field, function) = if matches!(input.mode, 5 | 10) {
            functions::unadjusted_binding(
                &self.memory,
                studio,
                &layout,
                (descriptor, table),
                receiver_offset,
            )
            .context("function-entrypoint detector")?
        } else if of_model {
            functions::binding_for_receiver(
                &self.memory,
                studio,
                &layout,
                descriptor,
                table,
                receiver_offset,
            )?
        } else {
            functions::binding(&self.memory, studio, &layout, descriptor, table)
                .context("function-entrypoint detector")?
        };
        if input.mode == 10 {
            let member = functions::Member::of(5, Some(receiver_offset));
            let yield_contract = functions::qualify_yield(
                &self.memory,
                studio,
                &layout,
                table,
                (field, function),
                member,
            )
            .with_context(|| {
                format!(
                    "yield-call-contract: {name} candidate={}+0x{:X}",
                    studio.name,
                    function - studio.base
                )
            })
            .map_err(|error| super::super::functions::FunctionFailure {
                code: 0xE413,
                sent: Some(false),
                message: format!("{error:#}"),
            })?;
            match functions::post_plan(
                &self.memory,
                studio,
                &layout,
                function,
                yield_contract.layout,
            ) {
                Ok(plan) => input.attach_post_plan(&plan)?,
                Err(error) => {
                    crate::app::output::log_global(
                        3,
                        format_args!(
                            "[renium] direct uncompressed Http::post unavailable; falling back to DataModel.HttpPostAsync: {error:#}"
                        ),
                    );
                    input.downgrade_post_to_yield(yield_contract)?;
                }
            }
        } else if matches!(input.mode, 1 | 2 | 5) {
            let member = functions::Member::of(input.mode, of_model.then_some(receiver_offset));
            input
                .qualify_yield(|| {
                    functions::qualify_yield(
                        &self.memory,
                        studio,
                        &layout,
                        table,
                        (field, function),
                        member,
                    )
                    .with_context(|| {
                        format!(
                            "yield-call-contract: {name} candidate={}+0x{:X}",
                            studio.name,
                            function - studio.base
                        )
                    })
                })
                .map_err(|error| super::super::functions::FunctionFailure {
                    code: 0xE413,
                    sent: Some(false),
                    message: format!("{error:#}"),
                })?;
        }
        input.bytes[..8].copy_from_slice(&(descriptor as u64).to_le_bytes());
        input.bytes[8..16].copy_from_slice(&(table as u64).to_le_bytes());
        input.bytes[16..20].copy_from_slice(&(field as u32).to_le_bytes());
        input.bytes[24..32].copy_from_slice(&(function as u64).to_le_bytes());
        put_u32(&mut self.parameters, 65916, input.bytes.len() as u32);
        self.parameters[INPUT..INPUT + input.bytes.len()].copy_from_slice(&input.bytes);
        Ok(())
    }

    pub(crate) fn call_function(&mut self, timeout: Duration) -> Result<String> {
        self.deadline = Instant::now() + timeout.min(Duration::from_secs(30));
        self.invoke(9)?;
        function_value(&self.parameters)
    }

    /// Sends the prepared post with `body` and returns the answer as a
    /// yielding call does.
    pub(super) fn post(&mut self, body: &[u8], timeout: Duration) -> Result<serde_json::Value> {
        anyhow::ensure!(
            matches!(read_u32(&self.parameters, INPUT + 20)?, 5 | 10) && !body.is_empty(),
            NativeError::Unsupported("A post was not prepared".into())
        );
        self.parameters.truncate(SIZE);
        self.parameters.extend_from_slice(body);
        let answer = self.call_function_answer(timeout);
        self.parameters.truncate(SIZE);
        answer
    }

    pub(crate) fn call_function_answer(&mut self, timeout: Duration) -> Result<serde_json::Value> {
        let text = self.call_function(timeout)?;
        Ok(
            if matches!(read_u32(&self.parameters, INPUT + 20)?, 1 | 2 | 5 | 10) {
                serde_json::json!({"httpError":read_u32(&self.parameters, EXCEPTION_CODE)? == 1,"text":text})
            } else {
                serde_json::Value::String(text)
            },
        )
    }

    pub(super) fn package_flag(&mut self, candidate: Option<usize>) -> Result<bool> {
        anyhow::ensure!(
            read_u32(&self.parameters, INPUT + 20)? == 4,
            NativeError::Unsupported("Package flag getter was not prepared".into())
        );
        let size = 56 + read_u32(&self.parameters, INPUT + 44)? as usize;
        let length = usize::from(candidate.is_some()) * size_of::<usize>();
        if let Some(value) = candidate {
            put_u64(&mut self.parameters, INPUT + size, value);
        }
        put_u32(&mut self.parameters, INPUT + 48, length as u32);
        put_u32(&mut self.parameters, 65916, (size + length) as u32);
        match self.call_function(Duration::from_secs(30))?.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(NativeError::Unsupported(
                "GetFastFlag returned a non-boolean response; use the dialog watcher".into(),
            )
            .into()),
        }
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        anyhow::ensure!(
            read_u64(&self.parameters, 65904)? != 0,
            "This engine property has no supported setter"
        );
        Ok(())
    }

    /// Discovery, fencing and history registration spend the budget set at
    /// preparation; the engine calls that follow get their own.
    pub(crate) fn restart_deadline(&mut self, timeout: Duration) {
        self.deadline = Instant::now() + timeout.min(Duration::from_secs(30));
    }

    pub(crate) fn remaining(&self) -> Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .context("Protected property operation exceeded its deadline")
    }

    fn invoke(&mut self, operation: u32) -> Result<()> {
        let started = Instant::now();
        let remaining = self.remaining()?;
        let timeout = u32::try_from(
            remaining
                .as_millis()
                .clamp(1, if operation == 9 { 30000 } else { 3000 }),
        )?;
        put_u32(&mut self.parameters, 80, timeout);
        put_u32(&mut self.parameters, 84, 0);
        put_u32(&mut self.parameters, EXCEPTION_CODE, 0);
        put_u32(&mut self.parameters, 65912, operation);
        let mut remote = self.memory.allocate(self.parameters.len())?;
        if operation == 7 || (operation == 9 && self.parameters.len() > SIZE) {
            put_u64(&mut self.parameters, 132032, remote.address + SIZE);
            let length = self.parameters.len() - SIZE;
            put_u64(&mut self.parameters, 132040, length);
        }
        self.memory.write(remote.address, &self.parameters)?;
        let exit = remote.run(self.entrypoint, timeout + 500)?;
        self.memory
            .read(remote.address, &mut self.parameters[..SIZE])?;
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native property task: property={} operation={operation} total_ms={:.3} queue_ms={:.3}",
                self.property,
                started.elapsed().as_secs_f64() * 1000.0,
                read_u32(&self.parameters, 131500)? as f64 / 1000.0,
            ),
        );
        task_result(exit, &self.parameters)
    }

    pub(crate) fn read(&mut self) -> Result<String> {
        self.invoke(1)?;
        self.value()
    }

    pub(crate) fn write(&mut self, text: &str) -> Result<String> {
        self.ensure_writable()?;
        if text.len() > LIMIT {
            bail!("Protected property input exceeds 64 KiB");
        }
        put_u32(&mut self.parameters, 65916, text.len() as u32);
        self.parameters[INPUT..INPUT + text.len()].copy_from_slice(text.as_bytes());
        self.invoke(2)?;
        let mut actual = self.value()?;
        let mut pause_ms = 0;
        // Some engine setters (mesh collision cooking, for example) finish on
        // another task. Never repeat the mutation or block Studio's queue while
        // waiting for it. A setter acknowledgement alone is not success.
        while !crate::automation::property_access::property_text_matches(
            &self.class_name,
            &self.property,
            text,
            &actual,
        ) {
            if Instant::now() + Duration::from_millis(pause_ms) >= self.deadline {
                bail!(
                    "Studio accepted the write but its value was not verified before the deadline; it may still finish. Read the property before retrying"
                );
            }
            if pause_ms != 0 {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
            actual = self.read()?;
            pause_ms = (pause_ms * 2).clamp(1, 8);
        }
        Ok(actual)
    }

    fn value(&self) -> Result<String> {
        property_value(&self.parameters)
    }
}

fn property_value(parameters: &[u8]) -> Result<String> {
    let len = read_u32(parameters, 88)? as usize;
    if len > LIMIT {
        bail!("Studio returned an invalid property length");
    }
    String::from_utf8(parameters[96..96 + len].to_vec())
        .context("Property is not UTF-8 text; it requires a binary value codec")
}

fn function_value(parameters: &[u8]) -> Result<String> {
    property_value(parameters).map_err(|error| {
        if read_u32(parameters, INPUT + 20).is_ok_and(|mode| matches!(mode, 1 | 2 | 5 | 10)) {
            super::super::functions::FunctionFailure {
                code: 0xE415,
                sent: Some(true),
                message: format!("yield-response-text detector: {error:#}"),
            }
            .into()
        } else {
            error
        }
    })
}

// Read only the relevant executable bytes, not the whole Studio image on every
// lookup. The loaded image and the actual code both have to match the file.
pub(super) fn verified_code(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    address: usize,
    len: usize,
) -> Result<Vec<u8>> {
    let offset = address
        .checked_sub(studio.base + layout.text.virtual_address)
        .filter(|offset| {
            offset
                .checked_add(len)
                .is_some_and(|end| end <= layout.text.raw_size)
        })
        .context("Property function is outside Studio's executable section")?;
    let mut file = fs::File::open(&studio.path)?;
    file.seek(SeekFrom::Start((layout.text.raw_offset + offset) as u64))?;
    let mut expected = vec![0; len];
    file.read_exact(&mut expected)?;
    if memory.read_vec(address, len)? != expected {
        bail!("Studio property function differs from its executable; refusing an unverified call");
    }
    Ok(expected)
}

fn true_return(mut code: &[u8]) -> bool {
    if code.starts_with(&[0x40]) {
        code = &code[1..];
    }
    code.starts_with(&[0xb0, 1, 0xc3]) || code.starts_with(&[0xb8, 1, 0, 0, 0, 0xc3])
}

// Only fields referenced by the descriptor's executable virtual methods are
// candidates. The subsequent RTTI and getter ABI checks establish which field
// is the binding; adjacent allocations and arbitrary descriptor windows do not.
pub(super) fn referenced_pointer_fields(code: &[u8]) -> HashSet<(usize, usize)> {
    let mut aliases = HashSet::from([Register::RCX]);
    let mut pointers = HashMap::<Register, (usize, usize)>::new();
    let mut fields = HashSet::new();
    for i in Decoder::new(64, code, DecoderOptions::NONE) {
        if i.is_invalid() {
            break;
        }
        let loaded = if i.mnemonic() == Mnemonic::Mov
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Memory
            && i.memory_index() == Register::None
            && aliases.contains(&i.memory_base().full_register())
            && i.memory_size().size() == 8
        {
            let offset = i.memory_displacement64() as usize;
            ((8..=65520).contains(&offset) && offset.is_multiple_of(8))
                .then_some((offset, usize::MAX))
        } else if i.mnemonic() == Mnemonic::Mov
            && i.op0_kind() == OpKind::Register
            && i.op0_register().size() == 8
            && i.op1_kind() == OpKind::Register
        {
            pointers.get(&i.op1_register().full_register()).copied()
        } else if i.mnemonic() == Mnemonic::And
            && i.op0_kind() == OpKind::Register
            && i.op0_register().size() == 8
            && matches!(
                i.op1_kind(),
                OpKind::Immediate8to64 | OpKind::Immediate32to64
            )
        {
            pointers
                .get(&i.op0_register().full_register())
                .map(|(offset, mask)| (*offset, *mask & i.immediate(1) as usize))
        } else {
            None
        };
        let copied = i.mnemonic() == Mnemonic::Mov
            && i.op0_kind() == OpKind::Register
            && i.op0_register().size() == 8
            && i.op1_kind() == OpKind::Register
            && aliases.contains(&i.op1_register().full_register());
        let mut info = InstructionInfoFactory::new();
        for used in info.info(&i).used_registers() {
            if matches!(
                used.access(),
                OpAccess::Write
                    | OpAccess::CondWrite
                    | OpAccess::ReadWrite
                    | OpAccess::ReadCondWrite
            ) {
                aliases.remove(&used.register().full_register());
                pointers.remove(&used.register().full_register());
            }
        }
        if copied {
            aliases.insert(i.op0_register().full_register());
        }
        if let Some(field) = loaded {
            fields.insert(field);
            pointers.insert(i.op0_register().full_register(), field);
        }
        if i.mnemonic() == Mnemonic::Call {
            for reg in [
                Register::RAX,
                Register::RCX,
                Register::RDX,
                Register::R8,
                Register::R9,
                Register::R10,
                Register::R11,
            ] {
                aliases.remove(&reg);
                pointers.remove(&reg);
            }
        }
    }
    fields
}

pub(super) fn referenced_fields(code: &[u8]) -> HashSet<usize> {
    referenced_pointer_fields(code)
        .into_iter()
        .map(|(offset, _)| offset)
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum ScalarValue {
    Binding,
    Instance(i64),
    Zero,
    Integer(usize, usize),
    Input,
    Argument(usize),
}

fn scalar_flow(code: &[u8], dispatch: bool) -> Option<(usize, usize)> {
    scalar_flow_mode(code, dispatch, None)
}

fn scalar_move(
    i: &Instruction,
    registers: &HashMap<Register, ScalarValue>,
    dispatch: bool,
    setter_width: Option<usize>,
) -> Option<Option<ScalarValue>> {
    let src = i.op1_register().full_register();
    let value = if i.op1_kind() == OpKind::Register {
        registers.get(&src).copied()
    } else if setter_width.is_some()
        && i.op1_kind() == OpKind::Memory
        && i.memory_index() == Register::None
        && i.memory_displacement64() == 0
        && registers.get(&i.memory_base().full_register()) == Some(&ScalarValue::Input)
    {
        let width = i.memory_size().size();
        if Some(width) != setter_width {
            return None;
        }
        Some(ScalarValue::Argument(width))
    } else if !dispatch && i.op1_kind() == OpKind::Memory && i.memory_index() == Register::None {
        let ScalarValue::Instance(base) =
            registers.get(&i.memory_base().full_register()).copied()?
        else {
            return None;
        };
        let offset = base.checked_add(i.memory_displacement64() as i64)?;
        let width = i.memory_size().size();
        if !matches!(width, 1 | 4 | 8) {
            return None;
        }
        Some(ScalarValue::Integer(usize::try_from(offset).ok()?, width))
    } else {
        return None;
    };
    Some(value)
}

fn scalar_flow_mode(
    code: &[u8],
    dispatch: bool,
    setter_width: Option<usize>,
) -> Option<(usize, usize)> {
    let mut registers = if dispatch {
        HashMap::from([
            (Register::RCX, ScalarValue::Binding),
            (Register::RDX, ScalarValue::Instance(0)),
        ])
    } else {
        HashMap::from([(Register::RCX, ScalarValue::Instance(0))])
    };
    if setter_width.is_some() {
        registers.insert(Register::R8, ScalarValue::Input);
    }
    let mut nonnull = false;
    for i in Decoder::new(64, code, DecoderOptions::NONE) {
        let dst = i.op0_register().full_register();
        let src = i.op1_register().full_register();
        match i.mnemonic() {
            Mnemonic::Mov | Mnemonic::Movzx if i.op0_kind() == OpKind::Register => {
                let value = scalar_move(&i, &registers, dispatch, setter_width)?;
                registers.remove(&dst);
                if let Some(value) = value {
                    registers.insert(dst, value);
                }
            }
            Mnemonic::Lea
                if i.op1_kind() == OpKind::Memory && i.memory_index() == Register::None =>
            {
                let ScalarValue::Instance(base) =
                    registers.get(&i.memory_base().full_register()).copied()?
                else {
                    return None;
                };
                registers.insert(
                    dst,
                    ScalarValue::Instance(base.checked_add(i.memory_displacement64() as i64)?),
                );
            }
            Mnemonic::Add | Mnemonic::Sub
                if matches!(
                    i.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) =>
            {
                nonnull = false;
                let ScalarValue::Instance(base) = registers.get(&dst).copied()? else {
                    return None;
                };
                let delta = i.immediate(1) as i64;
                registers.insert(
                    dst,
                    ScalarValue::Instance(base.checked_add(if i.mnemonic() == Mnemonic::Add {
                        delta
                    } else {
                        -delta
                    })?),
                );
            }
            Mnemonic::Xor
                if i.op0_kind() == OpKind::Register
                    && i.op1_kind() == OpKind::Register
                    && dst == src =>
            {
                nonnull = false;
                registers.insert(dst, ScalarValue::Zero);
            }
            Mnemonic::Test
                if dst == src && matches!(registers.get(&dst), Some(ScalarValue::Instance(_))) =>
            {
                nonnull = true;
            }
            Mnemonic::Cmove
                if nonnull
                    && registers.get(&src) == Some(&ScalarValue::Zero)
                    && matches!(registers.get(&dst), Some(ScalarValue::Instance(_))) => {}
            // Reflection receives a validated, non-null Instance. Multiple
            // inheritance can first recover its complete object and then its
            // property base, with a null guard around each conversion. Follow
            // the non-null path; all offsets still come from the loaded code.
            Mnemonic::Je
                if dispatch
                    && nonnull
                    && i.op0_kind() == OpKind::NearBranch64
                    && i.near_branch_target() > i.next_ip()
                    && i.near_branch_target() < code.len() as u64 => {}
            Mnemonic::Jmp
                if dispatch
                    && i.op0_kind() == OpKind::Memory
                    && i.memory_index() == Register::None
                    && registers.get(&i.memory_base().full_register())
                        == Some(&ScalarValue::Binding) =>
            {
                let ScalarValue::Instance(adjustment) = registers.get(&Register::RCX).copied()?
                else {
                    return None;
                };
                if let Some(width) = setter_width
                    && registers.get(&Register::RDX) != Some(&ScalarValue::Argument(width))
                {
                    return None;
                }
                let field = usize::try_from(i.memory_displacement64()).ok()?;
                if field < 8 || !field.is_multiple_of(8) {
                    return None;
                }
                return Some((field, usize::try_from(adjustment).ok()?));
            }
            Mnemonic::Ret if !dispatch => {
                let ScalarValue::Integer(offset, width) = registers.get(&Register::RAX).copied()?
                else {
                    return None;
                };
                return Some((offset, width));
            }
            Mnemonic::Nop => {}
            _ => return None,
        }
    }
    None
}

pub(super) fn integer_setter_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    binding: usize,
    width: usize,
) -> Result<(usize, usize)> {
    let layout = package_layout(&studio.path)?;
    let table = memory.read_u64(binding)? as usize;
    let mut found = HashSet::new();
    for method in vtable_methods(memory, studio, &layout, table)? {
        let Ok(code) = functions::dispatch_code(memory, studio, &layout, method) else {
            continue;
        };
        if let Some((field, adjustment)) = scalar_flow_mode(&code, true, Some(width)) {
            let setter = memory.read_u64(binding + field)? as usize;
            verified_code(memory, studio, &layout, setter, 64)?;
            found.insert((setter, adjustment));
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "Integer property has no unique verified scalar setter binding"
    );
    Ok(*found.iter().next().unwrap())
}

pub(super) fn integer_field_layout(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    binding: usize,
) -> Result<(usize, usize)> {
    let layout = package_layout(&studio.path)?;
    let table = memory.read_u64(binding)? as usize;
    let mut found = HashSet::new();
    for method in vtable_methods(memory, studio, &layout, table)? {
        let Ok(code) = functions::dispatch_code(memory, studio, &layout, method) else {
            continue;
        };
        let Some((field, adjustment)) = scalar_flow(&code, true) else {
            continue;
        };
        let getter = memory.read_u64(binding + field)? as usize;
        let Ok(code) = functions::dispatch_code(memory, studio, &layout, getter) else {
            continue;
        };
        if let Some((offset, width)) = scalar_flow(&code, false)
            && let Some(offset) = offset.checked_add(adjustment)
        {
            found.insert((offset, width));
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "Integer property has no unique verified receiver/getter binding"
    );
    Ok(*found.iter().next().unwrap())
}

pub(super) fn object_pointer_fields(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    object: usize,
) -> Result<HashSet<(usize, usize)>> {
    #[derive(Clone)]
    struct Fields {
        methods: Vec<usize>,
        code: Vec<(usize, Vec<u8>)>,
        fields: HashSet<(usize, usize)>,
    }
    static CACHE: OnceLock<Mutex<HashMap<AbiCacheKey, Fields>>> = OnceLock::new();
    let table = memory.read_u64(object)? as usize;
    let key = (
        studio.path.clone(),
        layout.image_stamp,
        table
            .checked_sub(studio.base)
            .context("Object vtable is outside Studio")?,
    );
    let methods = vtable_methods(memory, studio, layout, table)?;
    let cached = CACHE
        .get_or_init(Default::default)
        .lock_recover()
        .get(&key)
        .cloned();
    if let Some(entry) = cached
        && entry.methods == methods
        && entry.code.iter().all(|(address, code)| {
            memory.read_vec(*address, code.len()).ok().as_ref() == Some(code)
        })
    {
        return Ok(entry.fields);
    }
    let mut fields = HashSet::new();
    let mut code = Vec::new();
    for method in &methods {
        let Ok(bytes) = functions::dispatch_code(memory, studio, layout, *method) else {
            // Unrelated leaf or control-flow methods need not expose object fields.
            // Only complete, image-verified methods can contribute a candidate.
            continue;
        };
        fields.extend(referenced_pointer_fields(&bytes));
        code.push((*method, bytes));
    }
    let mut cache = CACHE.get().unwrap().lock_recover();
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(
        key,
        Fields {
            methods,
            code,
            fields: fields.clone(),
        },
    );
    Ok(fields)
}

pub(super) fn vtable_methods(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    table: usize,
) -> Result<Vec<usize>> {
    let mut result = Vec::new();
    for slot in 0..256 {
        let method = memory.read_u64(table + slot * 8)? as usize;
        if method
            .checked_sub(studio.base + layout.text.virtual_address)
            .is_none_or(|offset| offset >= layout.text.raw_size)
        {
            return Ok(result);
        }
        result.push(method);
    }
    bail!("Reflection vtable exceeds its structural discovery budget")
}

pub(super) fn bindings(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    descriptor: usize,
) -> Result<Vec<(usize, usize)>> {
    let layout = package_layout(&studio.path)?;
    let table = memory.read_u64(descriptor)? as usize;
    let mut fields = HashSet::new();
    for method in vtable_methods(memory, studio, &layout, table)? {
        fields.extend(referenced_fields(&functions::dispatch_code(
            memory, studio, &layout, method,
        )?));
    }
    let mut result = Vec::new();
    for offset in fields {
        let Ok(pointer) = memory.read_u64(descriptor + offset) else {
            continue;
        };
        let pointer = pointer as usize;
        if !likely_pointer(pointer) {
            continue;
        }
        if complete_reflection_type(memory, studio, pointer).is_some_and(|kind| {
            (kind.starts_with(".?AV?$GetSetImpl@") || kind.starts_with(".?AV?$GetImpl@"))
                && kind.contains("@?$PropDescriptor@")
        }) {
            result.push((offset, pointer));
        }
    }
    Ok(result)
}

pub(super) fn complete_reflection_type(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    object: usize,
) -> Option<String> {
    let kind = read_rtti_type(memory, object, studio.base, studio.size)?;
    let table = memory.read_u64(object).ok()? as usize;
    let locator = memory.read_u64(table.checked_sub(8)?).ok()? as usize;
    (memory.read_u32(locator + 4).ok()? == 0
        && studio
            .base
            .checked_add(memory.read_u32(locator + 20).ok()? as usize)
            == Some(locator))
    .then_some(kind)
}

pub(super) fn reflection_functions(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
) -> Result<(usize, usize)> {
    let kind = complete_reflection_type(memory, studio, descriptor)
        .context("Property descriptor has no validated RTTI")?;
    if !kind.starts_with(".?AV?$PropDescriptor@") && !kind.starts_with(".?AV?$EnumPropDescriptor@")
    {
        bail!("Unsupported protected-property descriptor: {kind}");
    }
    let vtable = memory.read_u64(descriptor)? as usize;
    let key = (
        studio.path.clone(),
        layout.image_stamp,
        vtable
            .checked_sub(studio.base)
            .context("Property vtable is outside Studio")?,
    );
    if let Some(entry) = cached_abi(&TEXT_ABIS, &key, memory, studio, descriptor) {
        return Ok((
            studio.base + entry.functions[0].1,
            if entry.setter_supported {
                studio.base + entry.functions[1].1
            } else {
                0
            },
        ));
    }
    let bindings = bindings(memory, studio, descriptor)?;
    let offsets = bindings
        .iter()
        .map(|(offset, _)| *offset)
        .collect::<Vec<_>>();
    // Find the string-capability/get/set sequence by behavior rather than an
    // absolute address or a blindly assumed vtable index. Unknown layouts stop.
    let mut candidates = Vec::new();
    let methods = vtable_methods(memory, studio, layout, vtable)?;
    for slot in 0..methods.len().saturating_sub(2) {
        let capability = methods[slot];
        let Ok(code) = verified_code(memory, studio, layout, capability, 8) else {
            continue;
        };
        if !true_return(&code) {
            continue;
        }
        let getter = methods[slot + 1];
        let code = verified_code(memory, studio, layout, getter, 256)?;
        let Some((binding_offset, getter_slot)) = getter_call(&code, &offsets, GetterAbi::Text)
        else {
            continue;
        };
        let binding = bindings
            .iter()
            .find(|(offset, _)| *offset == binding_offset)
            .unwrap()
            .1;
        let binding_vtable = memory.read_u64(binding)? as usize;
        let bound_getter = memory.read_u64(binding_vtable + getter_slot)? as usize;
        verified_code(memory, studio, layout, bound_getter, 64)?;
        let setter = methods[slot + 2];
        let setter_code = verified_code(memory, studio, layout, setter, 512)?;
        let setter_supported = setter_call(&setter_code, &offsets)
            .is_some_and(|(field, slot)| field == binding_offset && slot.is_multiple_of(8));
        candidates.push(AbiCacheEntry {
            descriptor_binding_offset: None,
            setter_supported,
            functions: vec![
                ((slot + 1) * 8, getter - studio.base, code),
                ((slot + 2) * 8, setter - studio.base, setter_code),
            ],
        });
    }
    if candidates.len() != 1 {
        bail!(
            "Property has no uniquely validated text codec on this Studio build ({} matches)",
            candidates.len()
        );
    }
    let entry = candidates.remove(0);
    let functions = (
        studio.base + entry.functions[0].1,
        if entry.setter_supported {
            studio.base + entry.functions[1].1
        } else {
            0
        },
    );
    TEXT_ABIS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock_recover()
        .insert(key, entry);
    Ok(functions)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DebugIdOperand {
    Descriptor,
    Instance,
    Lua,
    Stack(i64),
    Field(usize, usize), // descriptor byte offset and loaded width
    Adjustment(usize),   // sign-extended int32, not a pointer-sized adjustment
    AdjustedInstance(usize),
    CallResult,
    Integer32,
}

#[derive(Clone)]
struct DebugIdPath {
    pc: u64,
    registers: HashMap<Register, DebugIdOperand>,
    member: Option<(usize, i64)>, // member field and result string's stack address
    consumed: bool,
}

impl DebugIdPath {
    fn register(&self, register: Register) -> Option<DebugIdOperand> {
        self.registers.get(&register.full_register()).copied()
    }

    fn value(
        &self,
        instruction: &Instruction,
        operand: u32,
        width: usize,
    ) -> Option<DebugIdOperand> {
        use DebugIdOperand::*;
        let value = match instruction.op_kind(operand) {
            OpKind::Register => self.register(instruction.op_register(operand))?,
            OpKind::Memory if instruction.memory_index() == Register::None => {
                let Descriptor = self.register(instruction.memory_base())? else {
                    return None;
                };
                let offset = usize::try_from(instruction.memory_displacement64()).ok()?;
                if offset.checked_add(width)? > 0x200 {
                    return None;
                }
                Field(offset, width)
            }
            _ => return None,
        };
        match (value, width) {
            (Field(offset, available), _) if width <= available => Some(Field(offset, width)),
            (CallResult | Integer32, 4) => Some(Integer32),
            (Descriptor | Instance | Lua | Stack(_) | Adjustment(_) | AdjustedInstance(_), 8) => {
                Some(value)
            }
            _ => None,
        }
    }

    fn clobber_call(&mut self) {
        for register in [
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
            self.registers.remove(&register.full_register());
        }
    }

    fn instruction(&mut self, i: &Instruction, info: &mut InstructionInfoFactory) -> Option<()> {
        use DebugIdOperand::*;
        let destination = i.op0_register();
        let result = match i.mnemonic() {
            Mnemonic::Mov
            | Mnemonic::Movups
            | Mnemonic::Movaps
            | Mnemonic::Movdqu
            | Mnemonic::Movdqa
            | Mnemonic::Movd
            | Mnemonic::Movq
                if i.op0_kind() == OpKind::Register =>
            {
                let width = match i.mnemonic() {
                    Mnemonic::Movd => 4,
                    Mnemonic::Movq => 8,
                    _ => destination.size(),
                };
                self.value(i, 1, width)
            }
            Mnemonic::Movsxd if destination.size() == 8 => match self.value(i, 1, 4) {
                Some(Field(offset, 4)) => Some(Adjustment(offset)),
                _ => None,
            },
            Mnemonic::Psrldq if i.immediate8() == 8 => match self.register(destination) {
                Some(Field(offset, 16)) => Some(Field(offset + 8, 8)),
                _ => None,
            },
            Mnemonic::Lea if destination.size() == 8 && i.memory_index() == Register::None => {
                match self.register(i.memory_base()) {
                    Some(Stack(offset)) => offset
                        .checked_add(i.memory_displacement64() as i64)
                        .map(Stack),
                    _ => None,
                }
            }
            Mnemonic::Add | Mnemonic::Sub if destination.size() == 8 => {
                match (self.register(destination), i.op1_kind()) {
                    (Some(Stack(offset)), OpKind::Immediate8to64 | OpKind::Immediate32to64) => {
                        let delta = i.immediate(1) as i64;
                        if i.mnemonic() == Mnemonic::Add {
                            offset.checked_add(delta).map(Stack)
                        } else {
                            offset.checked_sub(delta).map(Stack)
                        }
                    }
                    (Some(Adjustment(offset)), OpKind::Register)
                        if i.mnemonic() == Mnemonic::Add
                            && self.register(i.op1_register()) == Some(Instance) =>
                    {
                        Some(AdjustedInstance(offset))
                    }
                    (Some(Instance), OpKind::Register) if i.mnemonic() == Mnemonic::Add => {
                        match self.register(i.op1_register()) {
                            Some(Adjustment(offset)) => Some(AdjustedInstance(offset)),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let stack = match (i.mnemonic(), self.register(Register::RSP)) {
            (Mnemonic::Push, Some(Stack(offset))) => Some(Stack(offset.checked_sub(8)?)),
            (Mnemonic::Pop, Some(Stack(offset))) => Some(Stack(offset.checked_add(8)?)),
            _ => None,
        };
        // Unknown writes must kill provenance, including partial registers and
        // implicit destinations. A matching instruction suffix is not a proof.
        for used in info.info(i).used_registers() {
            if matches!(
                used.access(),
                OpAccess::Write
                    | OpAccess::CondWrite
                    | OpAccess::ReadWrite
                    | OpAccess::ReadCondWrite
            ) {
                self.registers.remove(&used.register().full_register());
            }
        }
        if let Some(value) = result {
            self.registers.insert(destination.full_register(), value);
        }
        if let Some(value) = stack {
            self.registers.insert(Register::RSP, value);
        }
        Some(())
    }
}

// BoundFuncDesc<Instance, string(int)> receives descriptor/Instance/Lua/index.
// Follow all forward paths through its argument conversion and member-pointer
// unpacking. The string must subsequently reach Lua with the same stack address.
// No descriptor offset, scratch register, or native RVA is a signature.
fn debug_id_member_field(code: &[u8]) -> Option<usize> {
    use DebugIdOperand::*;
    if code.len() > 1024 {
        return None;
    }
    let instructions = Decoder::new(64, code, DecoderOptions::NONE)
        .into_iter()
        .map(|i| (i.ip(), i))
        .collect::<HashMap<_, _>>();
    let mut pending = vec![DebugIdPath {
        pc: 0,
        registers: HashMap::from([
            (Register::RCX, Descriptor),
            (Register::RDX, Instance),
            (Register::R8, Lua),
            (Register::RSP, Stack(0)),
        ]),
        member: None,
        consumed: false,
    }];
    let mut info = InstructionInfoFactory::new();
    let mut fields = HashSet::new();
    let mut steps = 0;
    while let Some(mut state) = pending.pop() {
        loop {
            steps += 1;
            if steps > 8192 || pending.len() > 64 {
                return None;
            }
            let i = instructions.get(&state.pc)?;
            if i.is_invalid() {
                return None;
            }
            match i.flow_control() {
                FlowControl::Return => {
                    let (field, _) = state.member?;
                    if !state.consumed {
                        return None;
                    }
                    fields.insert(field);
                    break;
                }
                FlowControl::Exception => {
                    if !state.consumed {
                        return None;
                    }
                    break;
                }
                // MSVC's invalid-allocation cleanup ends in INT3. iced-x86
                // classifies it as Interrupt, not Exception. Only terminate
                // this abort arm after the native string reached Lua; normal
                // return paths must still establish one unambiguous binding.
                FlowControl::Interrupt if i.mnemonic() == Mnemonic::Int3 && state.consumed => break,
                FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch => {
                    let target = i.near_branch_target();
                    if target <= state.pc || !instructions.contains_key(&target) {
                        return None;
                    }
                    if i.flow_control() == FlowControl::UnconditionalBranch {
                        state.pc = target;
                        continue;
                    }
                    state.instruction(i, &mut info)?;
                    let mut branch = state.clone();
                    branch.pc = target;
                    pending.push(branch);
                }
                FlowControl::Call | FlowControl::IndirectCall => {
                    if i.op0_kind() == OpKind::Register {
                        let Field(field, 8) = state.register(i.op0_register())? else {
                            return None;
                        };
                        let Some(Stack(output)) = state.register(Register::RDX) else {
                            return None;
                        };
                        if !(0x40..=0x1f0).contains(&field)
                            || !field.is_multiple_of(8)
                            || state.register(Register::RCX) != Some(AdjustedInstance(field + 8))
                            || state.register(Register::R8) != Some(Integer32)
                            || state.member.is_some()
                        {
                            return None;
                        }
                        state.member = Some((field, output));
                    } else if i.op0_kind() == OpKind::NearBranch64 {
                        if let Some((_, output)) = state.member
                            && state.register(Register::RCX) == Some(Lua)
                            && state.register(Register::RDX) == Some(Stack(output))
                        {
                            state.consumed = true;
                        }
                    } else if !state.consumed {
                        return None;
                    }
                    state.clobber_call();
                    if i.op0_kind() == OpKind::NearBranch64 {
                        state.registers.insert(Register::RAX, CallResult);
                    }
                }
                FlowControl::Next => state.instruction(i, &mut info)?,
                _ => return None,
            }
            state.pc = i.next_ip();
        }
    }
    (fields.len() == 1).then(|| *fields.iter().next().unwrap())
}

fn debug_id_invoker(codes: &[(usize, Vec<u8>)]) -> Result<(usize, usize)> {
    let candidates = codes
        .iter()
        .filter_map(|(slot, code)| debug_id_member_field(code).map(|field| (*slot, field)))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        candidates.len() == 1,
        "Studio GetDebugId invoker resolved {} candidates",
        candidates.len()
    );
    Ok(candidates[0])
}

// The observed direct implementation calls its formatter and returns. Do not
// accept a virtual-dispatch thunk, an indirect call, or an unbounded jump chain.
fn debug_id_direct_target(code: &[u8], address: usize) -> Option<usize> {
    let mut target = None;
    for i in Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE) {
        if i.is_invalid() {
            return None;
        }
        match i.flow_control() {
            FlowControl::Return => return target,
            FlowControl::Call if i.op0_kind() == OpKind::NearBranch64 && target.is_none() => {
                target = Some(usize::try_from(i.near_branch_target()).ok()?);
            }
            FlowControl::Next => {}
            _ => return None,
        }
    }
    None
}

fn debug_id_direct_member(pair: &[u8]) -> Result<usize> {
    // MSVC stores an int32 this-adjustment after the function pointer. The
    // remaining four bytes in a SIMD-loaded pair are padding, not adjustment.
    anyhow::ensure!(
        read_u32(pair, 8)? as i32 == 0,
        "Studio GetDebugId requires an unsupported Instance adjustment"
    );
    Ok(read_u64(pair, 0)? as usize)
}

/// Read-only discovery. Call once per native capture, not once per Instance.
/// Returns the direct MSVC member entry: RCX=Instance, RDX=uninitialized engine
/// string storage, R8D=int32 scope; RAX returns that storage. The caller owns the
/// Instance lifetime and must destroy the engine string with its matching ABI.
pub(super) fn debug_id_function(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    instance: usize,
) -> Result<usize> {
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    anyhow::ensure!(
        layout.text.characteristics & 0x2000_0000 != 0,
        "Studio GetDebugId discovery requires an executable text section"
    );
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "GetDebugId")?;
    anyhow::ensure!(
        read_rtti_type(memory, descriptor, studio.base, studio.size).as_deref()
            == Some(concat!(
                ".?AV?$BoundFuncDesc@VInstance@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@",
                "V?$allocator@D@2@@std@@H@Z$0A@$00@Reflection@RBX@@"
            )),
        "Studio GetDebugId has an unsupported method signature"
    );
    let vtable = memory.read_u64(descriptor)? as usize;
    let locator = memory.read_u64(vtable - 8)? as usize;
    anyhow::ensure!(
        memory.read_u32(locator + 4)? == 0
            && studio
                .base
                .checked_add(memory.read_u32(locator + 20)? as usize)
                == Some(locator),
        "Studio GetDebugId descriptor is not a complete reflection object"
    );
    let mut codes = Vec::new();
    let mut functions = Vec::new();
    for slot in (0..64).step_by(8) {
        let function = memory.read_u64(vtable + slot)? as usize;
        if function
            .checked_sub(studio.base + layout.text.virtual_address)
            .is_none_or(|offset| offset >= layout.text.raw_size)
        {
            continue;
        }
        codes.push((slot, verified_code(memory, studio, layout, function, 1024)?));
        functions.push(function);
    }
    let (slot, field) = debug_id_invoker(&codes)?;
    let invoker_index = codes
        .iter()
        .position(|(candidate, _)| *candidate == slot)
        .unwrap();
    let invoker = functions[invoker_index];
    let pair_address = descriptor
        .checked_add(field)
        .context("GetDebugId field overflow")?;
    let pair = memory.read_vec(pair_address, 12)?;
    let function = debug_id_direct_member(&pair)?;
    let code = verified_code(memory, studio, layout, function, 64)?;
    let formatter = debug_id_direct_target(&code, function)
        .context("Studio GetDebugId is not the supported direct native entry")?;
    verified_code(memory, studio, layout, formatter, 64)?;
    anyhow::ensure!(
        memory.read_u64(descriptor)? as usize == vtable
            && memory.read_vec(pair_address, 12)? == pair
            && memory.read_u64(vtable + slot)? as usize == invoker
            && memory.read_vec(invoker, codes[invoker_index].1.len())? == codes[invoker_index].1,
        "Studio GetDebugId binding changed during discovery"
    );
    Ok(function)
}

pub(super) fn identity_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    instance: usize,
) -> Result<(usize, usize)> {
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "UniqueId")?;
    if read_rtti_type(memory, descriptor, studio.base, studio.size).as_deref()
        != Some(".?AV?$PropDescriptor@VInstance@RBX@@VUniqueId@2@@Reflection@RBX@@")
    {
        bail!("Studio instance identity descriptor is unsupported");
    }
    let descriptor_vtable = memory.read_u64(descriptor)? as usize;
    let key = (
        studio.path.clone(),
        layout.image_stamp,
        descriptor_vtable
            .checked_sub(studio.base)
            .context("Identity vtable is outside Studio")?,
    );
    if let Some(entry) = cached_abi(&IDENTITY_ABIS, &key, memory, studio, descriptor) {
        let binding =
            memory.read_u64(descriptor + entry.descriptor_binding_offset.unwrap())? as usize;
        return Ok((binding, studio.base + entry.functions[0].1));
    }
    let bindings = bindings(memory, studio, descriptor)?;
    let offsets = bindings
        .iter()
        .map(|(offset, _)| *offset)
        .collect::<Vec<_>>();
    let mut used = HashSet::new();
    for slot in 0..vtable_methods(memory, studio, layout, descriptor_vtable)?.len() {
        let function = memory.read_u64(descriptor_vtable + slot * 8)? as usize;
        let Ok(code) = verified_code(memory, studio, layout, function, 256) else {
            continue;
        };
        if let Some((offset, _)) = getter_call(&code, &offsets, GetterAbi::Variant) {
            used.insert(offset);
        }
    }
    if used.len() != 1 {
        bail!(
            "Studio identity binding resolved {} active candidates",
            used.len()
        );
    }
    let offset = *used.iter().next().unwrap();
    let binding = bindings
        .iter()
        .find(|(candidate, _)| *candidate == offset)
        .unwrap()
        .1;
    let kind = read_rtti_type(memory, binding, studio.base, studio.size).unwrap_or_default();
    if !kind.starts_with(".?AV?$GetSetImpl@P8InstanceProp@RBX@@EBA?AVUniqueId@") {
        bail!("Studio instance identity binding is unsupported");
    }
    let vtable = memory.read_u64(binding)? as usize;
    let mut candidates = Vec::new();
    for slot in 0..vtable_methods(memory, studio, layout, vtable)?.len() {
        let getter = memory.read_u64(vtable + slot * 8)? as usize;
        let Ok(code) = verified_code(memory, studio, layout, getter, 128) else {
            continue;
        };
        if let Some((_, member)) = getter_call(&code, &[], GetterAbi::Identity) {
            let function = memory.read_u64(binding + member)? as usize;
            verified_code(memory, studio, layout, function, 48)?;
            candidates.push((slot * 8, getter - studio.base, code));
        }
    }
    if candidates.len() != 1 {
        bail!(
            "Studio identity return-buffer ABI resolved {} candidates",
            candidates.len()
        );
    }
    let function = candidates.remove(0);
    let getter = studio.base + function.1;
    IDENTITY_ABIS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock_recover()
        .insert(
            key,
            AbiCacheEntry {
                descriptor_binding_offset: Some(offset),
                setter_supported: false,
                functions: vec![function],
            },
        );
    Ok((binding, getter))
}

pub(super) fn exact_ordinal_index(ordinal: Option<usize>, matches: usize) -> Option<usize> {
    match ordinal {
        Some(n) if n > 0 && n <= matches => Some(n - 1),
        None if matches == 1 => Some(0),
        _ => None,
    }
}

pub(super) fn validate_property_path(segments: &[String], ordinals: &[usize]) -> Result<()> {
    if segments.is_empty()
        || segments.len() > 64
        || segments.iter().any(String::is_empty)
        || (!ordinals.is_empty() && ordinals.len() != segments.len())
        || ordinals.contains(&0)
    {
        bail!("Property target needs 1-64 nonempty path segments and matching positive ordinals");
    }
    Ok(())
}

#[path = "windows_property_batch.rs"]
mod batch;
pub(crate) use batch::{NativePropertyBatch, NativePropertyPath};

pub(super) fn resolve_path(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
    segments: &[String],
    ordinals: &[usize],
) -> Result<Vec<SharedEntry>> {
    validate_property_path(segments, ordinals)?;
    let mut children = model.roots.clone();
    let mut ancestors = Vec::with_capacity(segments.len());
    for (index, name) in segments.iter().enumerate() {
        let matches = if index == 0 {
            matching_roots(memory, model, name)?
        } else {
            children
                .iter()
                .copied()
                .filter(|entry| {
                    read_instance_name(memory, entry.instance, model.layout).as_deref()
                        == Some(name)
                })
                .collect::<Vec<_>>()
        };
        let entry = match ordinals.get(index) {
            Some(ordinal) => matches.get(ordinal - 1).copied(),
            None if matches.len() == 1 => Some(matches[0]),
            _ => None,
        }
        .with_context(|| {
            format!(
                "Property path segment '{name}' has {} matches; use --ords for duplicates",
                matches.len()
            )
        })?;
        ancestors.push(entry);
        if index + 1 < segments.len() {
            children = read_children(memory, entry.instance, model.layout)
                .context("Property hierarchy changed during lookup")?;
        }
    }
    Ok(ancestors)
}

pub(super) fn parent_offset(memory: &ProcessMemory, model: &ActiveDataModel) -> Result<usize> {
    let instance = model.outer + model.layout.data_model_instance;
    let samples = model
        .roots
        .iter()
        .take(3)
        .map(|entry| memory.read_vec(entry.instance, 0x208))
        .collect::<Result<Vec<_>>>()?;
    if samples.len() < 3 {
        bail!("Not enough roots to validate Studio parent layout");
    }
    let candidates = (0..=0x200)
        .step_by(8)
        .filter(|offset| {
            samples
                .iter()
                .all(|bytes| read_u64(bytes, *offset).ok() == Some(instance as u64))
        })
        .collect::<Vec<_>>();
    if candidates.len() != 1 {
        bail!("Studio parent layout is ambiguous");
    }
    Ok(candidates[0])
}

/// Hidden diagnostic: dumps the FinishRecording descriptor's pointer slots so
/// a Studio build that moved the member-function slot can be recognised
/// without installing the history hook.
pub(crate) fn history_diagnostic(pid: u32, title: &str) -> Result<serde_json::Value> {
    let prepared = prepare_property(
        pid,
        title,
        &["ChangeHistoryService".into()],
        &[],
        "Name",
        Duration::from_secs(3),
    )?;
    let current_modules = modules(pid)?;
    let studio = current_modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Missing Studio")?;
    let layout = package_layout(&studio.path)?;
    let model = active_data_model(pid, &prepared.memory, studio, layout.data, title)?;
    let instance = read_u64(&prepared.parameters, 16)? as usize;
    let descriptor =
        find_class_member_descriptor(&prepared.memory, instance, model.layout, "FinishRecording")?;
    let kind = read_rtti_type(&prepared.memory, descriptor, studio.base, studio.size);
    let mapped = ImageView::open(&studio.path)?;
    let image = PeImage::parse(mapped.bytes())?;
    let fields = prepared.memory.read_vec(descriptor, 512)?;
    let mut slots = Vec::new();
    for offset in (0..512).step_by(8) {
        let value = read_u64(&fields, offset)? as usize;
        let entry = match value.checked_sub(studio.base) {
            Some(rva) if rva < studio.size => {
                let function = history::function(&image, rva).map(|code| code.len());
                let executable = image.require_executable_rva(rva).is_ok();
                serde_json::json!({
                    "offset": offset,
                    "rva": format!("{rva:#x}"),
                    "executable": executable,
                    "functionLength": function,
                    "nextI32": read_i32(&fields, offset + 8).ok(),
                })
            }
            _ if likely_pointer(value) => serde_json::json!({
                "offset": offset,
                "pointer": format!("{value:#x}"),
                "rtti": read_rtti_type(&prepared.memory, value, studio.base, studio.size),
            }),
            _ => continue,
        };
        slots.push(entry);
    }
    Ok(serde_json::json!({
        "descriptor": format!("{descriptor:#x}"),
        "studioBase": format!("{:#x}", studio.base),
        "kind": kind,
        "slots": slots,
    }))
}

pub(crate) fn prepare_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
) -> Result<NativeProperty> {
    prepare(
        pid, title, segments, ordinals, property, timeout, None, None,
    )
    .map(|(prepared, _)| prepared)
}

/// A trusted snapshot read captures identity and value on the same engine task.
/// It does not create a write grant or change the ordinary approval flow.
pub(crate) fn read_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    class: &str,
    property: &str,
    timeout: Duration,
) -> Result<String> {
    prepare(
        pid,
        title,
        segments,
        ordinals,
        property,
        timeout,
        Some(class),
        None,
    )
    .map(|(_, value)| value)
}

#[allow(clippy::too_many_arguments)]
fn prepare(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
    read_class: Option<&str>,
    model_path: Option<&[String]>,
) -> Result<(NativeProperty, String)> {
    let deadline = Instant::now() + timeout;
    let mut batch = NativePropertyBatch::new(
        pid,
        title,
        &[NativePropertyPath { segments, ordinals }],
        timeout,
        model_path,
    )?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .context("Protected property discovery exceeded its deadline; retry the operation")?;
    batch.prepare_read(0, property, remaining, read_class)
}

pub(super) use batch::prepare_package_flag;

/// Posts `body` to a Roblox address under the Studio login of the place
/// `pid` has open, through `DataModel.HttpPostAsync`, and returns the answer
/// with whether it is an HTTP error. `declared` are the HTTP enum items the
/// engine names.
pub(crate) fn studio_post(
    pid: u32,
    (url, content_type): (&str, &str),
    body: &[u8],
    declared: &serde_json::Value,
) -> Result<serde_json::Value> {
    let input = super::super::functions::post_input(url, content_type)?;
    input.validate_enums(declared)?;
    batch::prepare_post(pid, input)?.post(body, Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    #[test]
    fn property_batch_matches_single_reads_and_validates_each_field() {
        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-property-exception-test.exe"),
        )
        .arg("--batch")
        .output()
        .expect("run isolated property batch regression");
        assert!(
            result.status.success(),
            "native batch regression: {:?}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn functions_failure_transport_preserves_sent_state_and_detector_code() {
        for (code, discriminator, sent) in [
            (0xE413, 0, Some(false)),
            (0xE414, 1, Some(true)),
            (0xE415, 1, Some(true)),
            (0xE416, 0, Some(false)),
            (0xE412, 2, None),
            (0xE417, 2, None),
        ] {
            let mut parameters = vec![0; SIZE];
            put_u32(&mut parameters, 65912, 9);
            put_u32(&mut parameters, STATUS, code);
            put_u32(&mut parameters, EXCEPTION_CODE, discriminator);
            parameters[ERROR_TEXT..ERROR_TEXT + 8].copy_from_slice(b"detector");
            let error = task_result(code, &parameters).unwrap_err();
            let failure = error
                .downcast_ref::<super::super::super::functions::FunctionFailure>()
                .unwrap();
            assert_eq!((failure.code, failure.sent), (code, sent));
            assert_eq!(failure.message, "detector");
        }
        let mut parameters = vec![0; SIZE];
        put_u32(&mut parameters, INPUT + 20, 1);
        put_u32(&mut parameters, 88, 1);
        parameters[96] = 0xff;
        let error = function_value(&parameters).unwrap_err();
        let failure = error
            .downcast_ref::<super::super::super::functions::FunctionFailure>()
            .unwrap();
        assert_eq!((failure.code, failure.sent), (0xE415, Some(true)));
        assert!(failure.message.contains("yield-response-text detector"));
    }

    #[test]
    fn property_exception_messages_and_native_result_layout() {
        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-property-exception-test.exe"),
        )
        .output()
        .expect("run isolated property exception regression");
        assert!(
            result.status.success(),
            "native regression: {:?}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        let layout = [SIZE, STATUS, EXCEPTION_CODE, ERROR_TEXT, ERROR_END];
        for (index, expected) in layout.into_iter().enumerate() {
            assert_eq!(
                read_u64(&result.stdout, index * 8).unwrap() as usize,
                expected
            );
        }
        let results = &result.stdout[layout.len() * 8..];
        assert_eq!(results.len(), SIZE * 25);
        for (index, parameters) in results.chunks_exact(SIZE).enumerate() {
            let status = if index == 0 {
                4
            } else if index == 1 {
                0xE404
            } else {
                0xE405
            };
            assert_eq!(read_u32(parameters, STATUS).unwrap(), status);
            let exception = match index {
                0 | 1 => 0,
                8 => 0xC0000005,
                9 => 0xC000001D,
                _ => 0xE06D7363,
            };
            assert_eq!(read_u32(parameters, EXCEPTION_CODE).unwrap(), exception);
            let outcome = task_result(if index == 0 { 0 } else { status }, parameters);
            if index == 0 {
                outcome.unwrap();
                continue;
            }
            let message = outcome.unwrap_err().to_string();
            let expected = match index {
                1 => "standard refusal",
                2 => "literal refusal",
                3 => "short refusal",
                4 => "xxxxxxxxxxxxxxxx",
                5 | 10 => "UnfamiliarException",
                _ => "Studio raised an exception while reading the property",
            };
            assert!(message.contains(expected), "case {index}: {message}");
            if matches!(index, 8 | 9) {
                assert!(
                    message.contains("fault=") && message.contains("+0x"),
                    "{message}"
                );
                assert!(
                    message.contains("stage=identity") && message.contains("entry="),
                    "{message}"
                );
            }
            if exception != 0 {
                assert!(message.contains(&format!("0x{exception:08X}")), "{message}");
                assert!(
                    message.contains(match index {
                        8 => "access violation",
                        9 => "illegal instruction",
                        _ => "C++ exception",
                    }),
                    "{message}"
                );
            }
        }
    }

    #[test]
    fn scalar_property_flow_follows_guarded_multiple_inheritance_conversion() {
        for outer_adjustment in [-0x1f0i32, -0x288, -0x3a0] {
            for property_base in [0x4c0i32, 0x620] {
                for field in [8i32, 0x40] {
                    // Save the binding, recover the outer object, preserve null,
                    // then convert the non-null object to its property base.
                    let mut code = vec![0x4c, 0x8b, 0xc1, 0x48, 0x8d, 0x82];
                    code.extend_from_slice(&outer_adjustment.to_le_bytes());
                    code.extend_from_slice(&[
                        0x33, 0xc9, 0x48, 0x85, 0xd2, 0x48, 0x0f, 0x44, 0xc1, 0x48, 0x85, 0xc0,
                        0x74, 0x07, 0x48, 0x8d, 0x88,
                    ]);
                    code.extend_from_slice(&property_base.to_le_bytes());
                    code.extend_from_slice(&[0x41, 0xff, 0xa0]);
                    code.extend_from_slice(&field.to_le_bytes());
                    assert_eq!(
                        scalar_flow(&code, true),
                        Some((field as usize, (outer_adjustment + property_base) as usize))
                    );
                    let mut wrong_condition = code.clone();
                    wrong_condition[22] = 0x75; // JNE must not skip the conversion.
                    assert_eq!(scalar_flow(&wrong_condition, true), None);
                    let mut clobbered_flags = code.clone();
                    clobbered_flags.splice(22..22, [0x45, 0x33, 0xc9]);
                    assert_eq!(scalar_flow(&clobbered_flags, true), None);
                    let mut unknown_receiver = code;
                    unknown_receiver[21] = 0xdb; // TEST RBX,RBX has no proven receiver.
                    assert_eq!(scalar_flow(&unknown_receiver, true), None);
                }
            }
        }
    }

    #[test]
    fn scalar_property_flow_follows_relocated_member_and_receiver() {
        // Zero-preserving receiver conversion, followed by the engine member.
        for field in [8i32, 0x30, 0x200] {
            for adjustment in [0xc8i32, 0x180, 0x300] {
                let mut dispatch = vec![
                    0x45, 0x33, 0xc0, 0x48, 0x8b, 0xc1, 0x48, 0x85, 0xd2, 0x48, 0x8d, 0x8a,
                ];
                dispatch.extend_from_slice(&adjustment.to_le_bytes());
                dispatch.extend_from_slice(&[0x49, 0x0f, 0x44, 0xc8, 0xff, 0xa0]);
                dispatch.extend_from_slice(&field.to_le_bytes());
                assert_eq!(
                    scalar_flow(&dispatch, true),
                    Some((field as usize, adjustment as usize))
                );
                dispatch[1] = 0x8b; // extra incoming argument is no longer initialized to zero
                assert_eq!(scalar_flow(&dispatch, true), None);
            }
        }
        for (prefix, width) in [
            (&[0x48, 0x8b, 0x81][..], 8),
            (&[0x8b, 0x81][..], 4),
            (&[0x0f, 0xb6, 0x81][..], 1),
        ] {
            let mut getter = prefix.to_vec();
            getter.extend_from_slice(&0x456i32.to_le_bytes());
            getter.push(0xc3);
            assert_eq!(scalar_flow(&getter, false), Some((0x456, width)));
        }
    }

    use super::*;

    #[test]
    fn engine_allocator_preserves_history_strings_and_delayed_callbacks() {
        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("allocator-test/renium-allocator-test.exe"),
        )
        .arg(std::path::Path::new(env!("OUT_DIR")).join("renium-studio-helper.dll"))
        .output()
        .expect("run isolated allocator regression");
        assert!(
            result.status.success(),
            "allocator ownership regression failed: {}\n{}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    #[ignore]
    fn live_function_dispatch() -> Result<()> {
        let pid = std::env::var("RENIUM_INSPECT_PID")?.parse()?;
        let title = crate::studio::input::studio_window_title(pid)?;
        let mut native = prepare_property(
            pid,
            &title,
            &["HttpRbxApiService".into()],
            &[],
            "Name",
            Duration::from_secs(3),
        )?;
        for _ in 0..2 {
            for name in [
                "GetDocumentationUrl",
                "GetAsync",
                "GetAsyncFullUrl",
                "PostAsync",
                "PostAsyncFullUrl",
            ] {
                let mut arguments = vec![serde_json::json!(if name.ends_with("FullUrl") {
                    "https://apis.roblox.com/"
                } else if name.ends_with("Async") {
                    "/Folder"
                } else {
                    "Folder"
                })];
                if name.starts_with("Post") {
                    arguments.push(serde_json::json!(""));
                }
                native
                    .prepare_function(pid, &title, name, &arguments)
                    .with_context(|| format!("Discover {name}"))?;
            }
        }
        Ok(())
    }

    fn debug_id_fixture(field: i32, variant: usize) -> Vec<u8> {
        // Move the saved descriptor/Instance/Lua, SSE pair, signed adjustment,
        // and indirect-call register independently; none is a fixed signature.
        let (descriptor, instance, lua, pair, high, adjust, method) = match variant {
            0 => (5, 6, 14, 1, 0, 1, 0),
            1 => (3, 7, 15, 4, 3, 10, 11),
            _ => (12, 13, 14, 6, 7, 9, 10),
        };
        fn rr(code: &mut Vec<u8>, opcode: u8, dest: u8, src: u8, wide: bool) {
            code.extend_from_slice(&[
                0x40 | (u8::from(wide) * 8) | ((dest >> 3) * 4) | (src >> 3),
                opcode,
                0xc0 | ((dest & 7) * 8) | (src & 7),
            ]);
        }
        let mut code = Vec::new();
        rr(&mut code, 0x8b, descriptor, 1, true);
        rr(&mut code, 0x8b, instance, 2, true);
        rr(&mut code, 0x8b, lua, 8, true);
        code.extend_from_slice(&[0xe8, 0, 0, 0, 0]); // argument conversion, int32 in EAX
        rr(&mut code, 0x8b, 8, 0, false);
        code.extend_from_slice(&[
            0x40 | (descriptor >> 3),
            0x0f,
            0x10,
            0x80 | (pair * 8) | (descriptor & 7),
        ]);
        // R12 needs a SIB byte even with no index.
        if descriptor & 7 == 4 {
            code.push(0x24);
        }
        code.extend_from_slice(&field.to_le_bytes());
        code.extend_from_slice(&[
            0x66,
            0x0f,
            0x6f,
            0xc0 | (high * 8) | pair, // copy the pair
            0x66,
            0x0f,
            0x73,
            0xd8 | high,
            8, // high half contains the adjustment
            0x66,
            0x0f,
            0x7e,
            0xc2 | (high * 8), // movd EDX,XMMhigh
        ]);
        rr(&mut code, 0x63, adjust, 2, true); // signed int32 -> 64
        rr(&mut code, 0x03, adjust, instance, true);
        rr(&mut code, 0x8b, 1, adjust, true);
        code.extend_from_slice(&[
            0x48,
            0x8d,
            0x54,
            0x24,
            0x20, // RDX = string storage
            0x66,
            0x48 | (method >> 3),
            0x0f,
            0x7e,
            0xc0 | (pair * 8) | (method & 7),
            0x40 | (method >> 3),
            0xff,
            0xd0 | (method & 7),
            0x48,
            0x8d,
            0x54,
            0x24,
            0x20,
        ]);
        rr(&mut code, 0x8b, 1, lua, true);
        code.extend_from_slice(&[0xe8, 0, 0, 0, 0, 0xc3]); // consume string in Lua
        code
    }

    fn hex_bytes(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn debug_id_discovery_accepts_observed_invoker_with_all_conversion_and_cleanup_paths() {
        // Complete 0.737 invoker: SSO name branches, scope conversion, SSE member
        // unpacking, Lua string consumption, allocation cleanup and cookie check.
        let code = hex_bytes(concat!(
            "4053555657415641574883ec68488b056432480b4833c44889442450458bf94d8bf0488bf2488be9",
            "488b790848837f18107203488b3f488b4218488b580848837b18107203488b1b498bcee8302d8c05",
            "448bc8452bcf488b859000000048897c243048895c2438488d4c243048894c2428488944242041b8",
            "01000000418bd7498bcee8790526020f108d80000000660f6fc1660f73d808660f7ec24863ca4803ce",
            "448bc0488d54243066480f7ec8ffd090488d542430498bcee822e326028bd8488b5424484883fa107235",
            "48ffc2488b4c2430488bc14881fa00100000721c4883c227488b49f8482bc14883c0f84883f81f7607",
            "ff1536e2d206cce8a05c15068bc3488b4c24504833cce891514c064883c468415f415e5f5e5d5bc3"
        ));
        assert_eq!(debug_id_member_field(&code), Some(0x80));
    }

    #[test]
    fn debug_id_discovery_follows_relocated_member_fields_and_registers() {
        for field in [0x48, 0x80, 0xd8, 0x180, 0x1f0] {
            for variant in 0..3 {
                assert_eq!(
                    debug_id_member_field(&debug_id_fixture(field, variant)),
                    Some(field as usize)
                );
            }
        }
        for field in [0x20, 0x81, 0x1f8, 0x200, -8] {
            assert_eq!(debug_id_member_field(&debug_id_fixture(field, 0)), None);
        }
    }

    #[test]
    fn debug_id_discovery_rejects_wrong_abi_and_lost_provenance() {
        let original = debug_id_fixture(0xb0, 0);
        for (needle, replacement) in [
            (vec![0x44, 0x8b, 0xc0], vec![0x4c, 0x8b, 0xc0]), // R8, not R8D
            (vec![0x48, 0x63, 0xca], vec![0x48, 0x8b, 0xca]), // no signed adjustment
            (vec![0x48, 0x03, 0xce], vec![0x48, 0x03, 0xcd]), // descriptor, not Instance
            // sret in RCX instead of RDX
            (
                vec![0x48, 0x8d, 0x54, 0x24, 0x20],
                vec![0x48, 0x8d, 0x4c, 0x24, 0x20],
            ),
            (
                vec![0x66, 0x0f, 0x73, 0xd8, 8],
                vec![0x66, 0x0f, 0x73, 0xd8, 4],
            ),
        ] {
            let offset = original
                .windows(needle.len())
                .position(|bytes| bytes == needle)
                .unwrap();
            let mut code = original.clone();
            code[offset..offset + needle.len()].copy_from_slice(&replacement);
            assert_eq!(debug_id_member_field(&code), None);
        }
        let call = original
            .windows(3)
            .position(|bytes| bytes == [0x40, 0xff, 0xd0])
            .unwrap();
        for clobber in [
            vec![0x31, 0xc9],
            vec![0x41, 0xb0, 0],
            vec![0x66, 0x0f, 0xef, 0xc9],
        ] {
            let mut code = original.clone();
            // Clear the pair before it is read into RAX; clear RCX/R8 immediately before the call.
            let offset = if clobber.len() == 4 { call - 5 } else { call };
            code.splice(offset..offset, clobber);
            assert_eq!(debug_id_member_field(&code), None);
        }
        let mut wrong_result = original.clone();
        let result = wrong_result
            .windows(5)
            .rposition(|bytes| bytes == [0x48, 0x8d, 0x54, 0x24, 0x20])
            .unwrap();
        wrong_result[result + 4] = 0x28;
        assert_eq!(debug_id_member_field(&wrong_result), None);
    }

    #[test]
    fn debug_id_discovery_rejects_ambiguity_and_unbounded_or_invalid_paths() {
        let code = debug_id_fixture(0xa0, 1);
        assert_eq!(
            debug_id_invoker(&[(0x28, code.clone())]).unwrap(),
            (0x28, 0xa0)
        );
        assert!(debug_id_invoker(&[]).is_err());
        assert!(debug_id_invoker(&[(0x10, code.clone()), (0x18, code.clone())]).is_err());
        for field in [0xa0, 0xb0] {
            let mut branched = vec![0x0f, 0x84];
            branched.extend_from_slice(&(code.len() as i32).to_le_bytes());
            branched.extend_from_slice(&code);
            branched.extend_from_slice(&debug_id_fixture(field, 2));
            assert_eq!(
                debug_id_member_field(&branched),
                (field == 0xa0).then_some(0xa0)
            );
        }
        for prefix in [&[0xeb, 0xfe][..], &[0x75, 1], &[0xc3]] {
            let mut invalid = prefix.to_vec();
            invalid.extend_from_slice(&code);
            assert_eq!(debug_id_member_field(&invalid), None);
        }
        let mut twice = code.clone();
        twice.pop();
        twice.extend_from_slice(&debug_id_fixture(0xb0, 0));
        assert_eq!(debug_id_member_field(&twice), None);
        assert_eq!(debug_id_member_field(&[0x90; 1025]), None);
        assert_eq!(debug_id_member_field(&code[..code.len() - 1]), None);
    }

    #[test]
    fn debug_id_discovery_accepts_only_post_result_int3_abort_paths() {
        let mut code = debug_id_fixture(0xb0, 1);
        code.pop();
        // One normal return plus the observed allocator-failure abort arm.
        code.extend_from_slice(&[0x74, 1, 0xc3, 0xcc]);
        assert_eq!(debug_id_member_field(&code), Some(0xb0));

        code.pop();
        code.extend_from_slice(&[0xcd, 0x80]); // Other interrupts remain unsupported.
        assert_eq!(debug_id_member_field(&code), None);

        let mut early_abort = vec![0x75, 1, 0xcc];
        early_abort.extend_from_slice(&debug_id_fixture(0xb0, 1));
        assert_eq!(debug_id_member_field(&early_abort), None);

        let mut no_return = debug_id_fixture(0xb0, 1);
        *no_return.last_mut().unwrap() = 0xcc;
        assert_eq!(debug_id_member_field(&no_return), None);
    }

    #[test]
    fn debug_id_direct_entry_rejects_virtual_thunks_and_jump_chains() {
        let code = hex_bytes("40534883ec204883c130488bdae8ce9f8705488bc34883c4205bc3");
        assert_eq!(debug_id_direct_target(&code, 0x1538680), Some(0x6db2660));
        for code in [
            &[0x48, 0x8b, 0x01, 0xff, 0x20][..],
            &[0xe9, 0, 0, 0, 0],
            &[0xff, 0xd0, 0xc3],
            &[0xc3],
            &[0xe8, 0, 0, 0, 0, 0xe8, 0, 0, 0, 0, 0xc3],
        ] {
            assert_eq!(debug_id_direct_target(code, 0x10000), None);
        }
    }

    #[test]
    fn debug_id_member_adjustment_is_signed32_and_ignores_upper_padding() {
        let function = 0x140123450_u64;
        let mut pair = [0; 16];
        pair[..8].copy_from_slice(&function.to_le_bytes());
        for padding in [0_u32, 1, 0xdeadbeef, u32::MAX] {
            pair[12..].copy_from_slice(&padding.to_le_bytes());
            assert_eq!(debug_id_direct_member(&pair).unwrap(), function as usize);
            assert_eq!(
                debug_id_direct_member(&pair[..12]).unwrap(),
                function as usize
            );
            for adjustment in [1_i32, -1, i32::MIN, i32::MAX] {
                pair[8..12].copy_from_slice(&adjustment.to_le_bytes());
                assert!(debug_id_direct_member(&pair).is_err());
            }
            pair[8..12].fill(0);
        }
        assert!(debug_id_direct_member(&pair[..11]).is_err());
    }

    #[test]
    fn setter_discovery_follows_conversion_branches_and_relocated_binding_slots() {
        for field in [0x70_i32, 0x98, 0x148] {
            for slot in [0x18, 0x20, 0x38] {
                let mut code = vec![
                    0x48, 0x8b, 0xfa, // instance -> RDI
                    0x48, 0x8b, 0xd9, // descriptor -> RBX
                    0x48, 0x8d, 0x54, 0x24, 0x20, // parser output
                    0x49, 0x8b, 0xc8, // input -> RCX
                    0xe8, 0, 0, 0, 0, // conversion call
                    0x84, 0xc0, 0x75, 1, 0xc3, // early conversion-failure return
                    0x48, 0x8b, 0x8b,
                ];
                code.extend_from_slice(&field.to_le_bytes());
                code.extend_from_slice(&[
                    0x48, 0x8b, 0xd7, 0x4c, 0x8d, 0x44, 0x24, 0x20, 0x48, 0x8b, 0x01, 0xff, 0x50,
                    slot, 0xb0, 1, 0xc3,
                ]);
                assert_eq!(
                    setter_call(&code, &[field as usize]),
                    Some((field as usize, slot as usize))
                );
                assert_eq!(setter_call(&code, &[]), None);
                let mut invalid = code.clone();
                invalid[13] = 0xc9; // R9 is not the string input.
                assert_eq!(setter_call(&invalid, &[field as usize]), None);
                invalid = code;
                invalid[22] = 2; // Not a decoded branch boundary.
                assert_eq!(setter_call(&invalid, &[field as usize]), None);
            }
        }
    }
    #[test]
    fn capability_check_accepts_only_an_unconditional_true_return() {
        assert!(true_return(&[0xb0, 1, 0xc3]));
        assert!(true_return(&[0xb8, 1, 0, 0, 0, 0xc3]));
        assert!(!true_return(&[0xb0, 0, 0xc3]));
        assert!(!true_return(&[0xb0, 1, 0x90]));
    }

    #[test]
    fn getter_discovery_follows_relocated_fields_slots_and_registers() {
        for (save, restore) in [(0xda, 0xc3), (0xfa, 0xc7), (0xf2, 0xc6)] {
            for offset in [0x8_i32, 0x80, 0x90, 0x98, 0x150, 0x300, 0x2000] {
                for slot in [0x18, 0x20, 0x28] {
                    let mut code = vec![0x48, 0x8b, save, 0x48, 0x8b, 0x89];
                    code.extend_from_slice(&offset.to_le_bytes());
                    code.extend_from_slice(&[
                        0x49, 0x8b, 0xd0, 0x48, 0x8b, 0x01, 0xff, 0x50, slot, 0x48, 0x8b, restore,
                        0xc3,
                    ]);
                    let fields = referenced_fields(&code).into_iter().collect::<Vec<_>>();
                    assert_eq!(fields, vec![offset as usize]);
                    assert_eq!(
                        getter_call(&code, &fields, GetterAbi::Text),
                        Some((offset as usize, slot as usize))
                    );
                    assert_eq!(
                        getter_call(&code, &[offset as usize + 8], GetterAbi::Text),
                        None
                    );
                    // Wrong instance argument must not validate merely because the byte pattern matches.
                    code[12] = 0xd1;
                    assert_eq!(
                        getter_call(&code, &[offset as usize], GetterAbi::Text),
                        None
                    );
                }
            }
        }
    }
}
