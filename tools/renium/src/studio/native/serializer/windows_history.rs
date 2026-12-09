//! Find voxel playback through the reflected history method and decoded calls.
//! Unknown layouts fail before any code or transaction is changed.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Value {
    Entry,
    Direction,
    History,
    Terrain,
    Grid,
    Table,
}

fn voxel_playback(code: &[u8], address: usize) -> bool {
    let instructions = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE)
        .into_iter()
        .collect::<Vec<_>>();
    if instructions.iter().any(Instruction::is_invalid) {
        return false;
    }
    let mut registers = HashMap::from([
        (Register::RCX, Value::Entry),
        (Register::RDX, Value::Direction),
    ]);
    let mut grid_call = false;
    let mut voxel_call = false;
    for i in &instructions {
        if matches!(i.mnemonic(), Mnemonic::Mov | Mnemonic::Movzx)
            && i.op0_kind() == OpKind::Register
        {
            let value = if i.op1_kind() == OpKind::Register {
                registers.get(&i.op1_register().full_register()).copied()
            } else if i.op1_kind() == OpKind::Memory
                && i.memory_index() == Register::None
                && i.memory_size().size() == 8
            {
                let offset = i.memory_displacement64() as usize;
                match registers.get(&i.memory_base().full_register()) {
                    Some(Value::Entry) if offset == 0 => Some(Value::History),
                    Some(Value::History)
                        if (0x80..0x800).contains(&offset) && offset.is_multiple_of(8) =>
                    {
                        Some(Value::Terrain)
                    }
                    Some(Value::Terrain)
                        if (0x100..0x800).contains(&offset) && offset.is_multiple_of(8) =>
                    {
                        Some(Value::Grid)
                    }
                    Some(Value::Grid) if offset == 0 => Some(Value::Table),
                    _ => None,
                }
            } else {
                None
            };
            registers.remove(&i.op0_register().full_register());
            if let Some(value) = value {
                registers.insert(i.op0_register().full_register(), value);
            }
        } else if i.mnemonic() == Mnemonic::Call {
            if !grid_call {
                if i.op0_kind() != OpKind::Memory
                    || i.memory_index() != Register::None
                    || registers.get(&i.memory_base().full_register()) != Some(&Value::Table)
                    || registers.get(&Register::RCX) != Some(&Value::Grid)
                    || !(0x80..0x200).contains(&i.memory_displacement64())
                {
                    return false;
                }
                grid_call = true;
            } else if i.op0_kind() == OpKind::NearBranch64
                && registers.get(&Register::RCX) == Some(&Value::Entry)
                && registers.get(&Register::R8) == Some(&Value::Direction)
            {
                voxel_call = true;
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
                registers.remove(&register);
            }
        } else {
            let mut info = InstructionInfoFactory::new();
            for used in info.info(i).used_registers() {
                if matches!(
                    used.access(),
                    OpAccess::Write
                        | OpAccess::CondWrite
                        | OpAccess::ReadWrite
                        | OpAccess::ReadCondWrite
                ) {
                    registers.remove(&used.register().full_register());
                }
            }
        }
    }
    grid_call
        && voxel_call
        && instructions.iter().any(|i| {
            i.flow_control() == FlowControl::ConditionalBranch && i.near_branch_target() < i.ip()
        })
}

pub(super) fn function<'a>(image: &PeImage<'a>, address: usize) -> Option<&'a [u8]> {
    image.require_executable_rva(address).ok()?;
    let offset = image.rva_to_offset(address).ok()?;
    let (start, end) = image.function_bounds(offset).ok()?;
    (start == offset && (32..=16384).contains(&(end - start))).then_some(&image.bytes[start..end])
}

fn finish_playback_offset(code: &[u8], address: usize) -> Option<usize> {
    let instructions = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE)
        .into_iter()
        .collect::<Vec<_>>();
    if instructions.iter().any(Instruction::is_invalid) {
        return None;
    }
    let first_call = instructions
        .iter()
        .position(|i| i.mnemonic() == Mnemonic::Call)
        .unwrap_or(instructions.len());
    let byte_field = |i: &Instruction| -> Option<usize> {
        let offset = i.memory_displacement64() as usize;
        (i.mnemonic() == Mnemonic::Cmp
            && i.op0_kind() == OpKind::Memory
            && i.memory_base() == Register::RCX
            && i.memory_index() == Register::None
            && i.memory_size().size() == 1
            && i.op1_kind() == OpKind::Immediate8
            && i.immediate8() == 0
            && (0x80..0x800).contains(&offset))
        .then_some(offset)
    };
    let mut matches = Vec::new();
    for window in instructions[..first_call].windows(4) {
        let (Some(enabled), Some(playback)) = (byte_field(&window[0]), byte_field(&window[2]))
        else {
            continue;
        };
        if enabled == playback
            || window[1].mnemonic() != Mnemonic::Je
            || window[3].mnemonic() != Mnemonic::Jne
        {
            continue;
        }
        let target = window[1].near_branch_target();
        if target != window[3].near_branch_target() {
            continue;
        }
        let Some(epilogue_start) = instructions.iter().position(|i| i.ip() == target) else {
            continue;
        };
        let reaches_ret = instructions[epilogue_start..].iter().take(32).any(|i| {
            matches!(
                i.flow_control(),
                FlowControl::Return | FlowControl::UnconditionalBranch
            )
        });
        if reaches_ret {
            matches.push(playback);
        }
    }
    (matches.len() == 1).then(|| matches[0])
}

fn callback_checks_playback(code: &[u8], address: usize, expected: usize) -> bool {
    let instructions = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE)
        .into_iter()
        .collect::<Vec<_>>();
    if instructions.iter().any(Instruction::is_invalid) {
        return false;
    }
    let first_call = instructions
        .iter()
        .position(|i| i.mnemonic() == Mnemonic::Call)
        .unwrap_or(instructions.len());
    let prefix = &instructions[..first_call];
    let mut zero_regs = HashSet::new();
    for (index, i) in prefix.iter().enumerate() {
        if i.mnemonic() == Mnemonic::Xor
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Register
            && i.op0_register() == i.op1_register()
        {
            zero_regs.insert(i.op0_register().full_register());
            continue;
        }
        if i.mnemonic() == Mnemonic::Cmp
            && i.op0_kind() == OpKind::Memory
            && i.memory_base() == Register::RCX
            && i.memory_index() == Register::None
            && i.memory_size().size() == 1
            && i.memory_displacement64() as usize == expected
            && ((i.op1_kind() == OpKind::Immediate8 && i.immediate8() == 0)
                || (i.op1_kind() == OpKind::Register
                    && zero_regs.contains(&i.op1_register().full_register())))
        {
            let Some(branch) = prefix.get(index + 1) else {
                continue;
            };
            let target = branch.near_branch_target();
            let Some(target_idx) = instructions.iter().position(|inst| inst.ip() == target) else {
                continue;
            };
            if branch.mnemonic() == Mnemonic::Je
                && target > branch.next_ip()
                && instructions[index + 2..target_idx].iter().any(|inst| {
                    matches!(
                        inst.flow_control(),
                        FlowControl::Return | FlowControl::UnconditionalBranch
                    )
                })
            {
                return true;
            }
            if branch.mnemonic() == Mnemonic::Jne
                && instructions[target_idx..].iter().take(32).any(|inst| {
                    matches!(
                        inst.flow_control(),
                        FlowControl::Return | FlowControl::UnconditionalBranch
                    )
                })
            {
                return true;
            }
        }
        if i.op0_kind() == OpKind::Register {
            zero_regs.remove(&i.op0_register().full_register());
        }
    }
    false
}

#[derive(Clone, Copy)]
struct CachedHistoryAnalysis {
    playback_offset: u32,
    voxel: Option<(usize, usize)>,
}

type HistoryAnalysisKey = (PathBuf, [u32; 3], usize);
static HISTORY_ANALYSIS: OnceLock<Mutex<HashMap<HistoryAnalysisKey, CachedHistoryAnalysis>>> =
    OnceLock::new();

fn analyze_finish(
    studio: &ModuleEntry,
    image: &PeImage<'_>,
    finish_rva: usize,
) -> Result<CachedHistoryAnalysis> {
    let key = (studio.path.clone(), image.image_stamp, finish_rva);
    let cache = HISTORY_ANALYSIS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&cached) = cache.lock_recover().get(&key) {
        return Ok(cached);
    }
    let code = function(image, finish_rva).context("Missing FinishRecording function code")?;
    let from_finish = finish_playback_offset(code, finish_rva)
        .context("FinishRecording playback guard layout is unrecognized")?;
    let analyzed = CachedHistoryAnalysis {
        playback_offset: u32::try_from(from_finish)?,
        voxel: discover(image, finish_rva).ok(),
    };
    cache.lock_recover().insert(key, analyzed);
    Ok(analyzed)
}

fn validated_playback_offset(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    image: &PeImage<'_>,
    history_instance: usize,
    finish_rva: usize,
) -> Result<(u32, Option<(usize, usize)>)> {
    let analyzed = analyze_finish(studio, image, finish_rva)?;
    let expected = analyzed.playback_offset as usize;
    let vtable = memory.read_u64(history_instance)? as usize;
    let raw = memory.read_vec(vtable, 128 * 8)?;
    let mut confirmed = 0usize;
    for chunk in raw.chunks_exact(8) {
        let entry = u64::from_le_bytes(chunk.try_into().unwrap()) as usize;
        let Some(rva) = entry.checked_sub(studio.base) else {
            break;
        };
        if rva >= studio.size || image.require_executable_rva(rva).is_err() {
            break;
        }
        let Some(code) = function(image, rva) else {
            continue;
        };
        if callback_checks_playback(code, rva, expected) {
            confirmed += 1;
            if confirmed >= 3 {
                return Ok((analyzed.playback_offset, analyzed.voxel));
            }
        }
    }
    anyhow::bail!(
        "ChangeHistoryService callbacks did not confirm playback offset {expected:#x} ({confirmed} matches)"
    )
}

fn discover(image: &PeImage<'_>, finish: usize) -> Result<(usize, usize)> {
    let mut pending = VecDeque::from([(finish, 0)]);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    while let Some((address, depth)) = pending.pop_front() {
        if !seen.insert(address) {
            continue;
        }
        anyhow::ensure!(
            seen.len() <= 4096,
            "History call graph exceeds discovery limit"
        );
        let Some(code) = function(image, address) else {
            continue;
        };
        if voxel_playback(code, address) {
            found.push(address);
        }
        if depth >= 8 {
            continue;
        }
        for i in Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE) {
            if matches!(i.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
                && i.op0_kind() == OpKind::NearBranch64
            {
                let target = i.near_branch_target() as usize;
                // Follow the bounded history implementation, not allocator/VM graphs.
                if target.abs_diff(finish) < 2 * 1024 * 1024 {
                    pending.push_back((target, depth + 1));
                }
            }
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "Studio voxel history playback is missing or ambiguous ({} candidates {:x?} among {} reachable functions from finish {finish:#x})",
        found.len(),
        found,
        seen.len()
    );
    let target = found[0];
    let code = function(image, target).context("Missing voxel playback code")?;
    let mut length = 0;
    for i in Decoder::with_ip(64, code, target as u64, DecoderOptions::NONE) {
        anyhow::ensure!(
            !i.is_invalid()
                && i.flow_control() == FlowControl::Next
                && !i.is_ip_rel_memory_operand(),
            "Voxel playback prologue cannot be relocated"
        );
        length += i.len();
        if length >= 14 {
            break;
        }
    }
    anyhow::ensure!(
        (14..=32).contains(&length),
        "Invalid voxel playback prologue"
    );
    Ok((target, length))
}

pub(super) fn binding(prepared: &NativeProperty, pid: u32, title: &str) -> Result<Vec<u8>> {
    let current_modules = modules(pid)?;
    let studio = current_modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Missing Studio")?;
    let layout = package_layout(&studio.path)?;
    let model = active_data_model(pid, &prepared.memory, studio, layout.data, title)?;
    probe_binding(&prepared.memory, studio, &layout, &model)
}

pub(super) fn probe_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    let history = resolve_path(memory, model, &["ChangeHistoryService".into()], &[])?;
    let history_instance = history
        .last()
        .context("Missing ChangeHistoryService")?
        .instance;
    let descriptor =
        find_class_member_descriptor(memory, history_instance, model.layout, "FinishRecording")?;
    let kind = read_rtti_type(memory, descriptor, studio.base, studio.size)
        .context("Missing history descriptor type")?;
    anyhow::ensure!(
        matches_bound_func_rtti(
            &kind,
            ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@W4FinishRecordingOperation@Enums@2@V?$optional@V?$shared_ptr@$$CBVValueTable@Reflection@RBX@@@std@@@4@@Z$0A@$02@Reflection@RBX@@",
        ),
        "Unsupported FinishRecording calling convention"
    );
    let mapped = ImageView::open(&studio.path)?;
    let image = PeImage::parse(mapped.bytes())?;
    let table = memory.read_u64(descriptor)? as usize;
    let offset = functions::member_field(memory, studio, layout, descriptor, table)?;
    anyhow::ensure!(
        memory.read_u32(descriptor + offset + 8)? == 0,
        "Unsupported history receiver adjustment"
    );
    let finish = memory.read_u64(descriptor + offset)? as usize;
    if !(studio.base..studio.base + studio.size).contains(&finish) {
        return installed_binding(
            memory,
            studio,
            layout,
            history_instance,
            (descriptor, table, offset, finish),
            &image,
        );
    }
    let (playback_offset, playback) = validated_playback_offset(
        memory,
        studio,
        &image,
        history_instance,
        finish - studio.base,
    )?;
    if let Some((voxel, _)) = playback {
        verified_code(
            memory,
            studio,
            layout,
            studio.base + voxel,
            function(&image, voxel)
                .context("Missing verified voxel function")?
                .len(),
        )?;
    }
    verified_code(
        memory,
        studio,
        layout,
        finish,
        function(&image, finish - studio.base)
            .context("Missing verified history function")?
            .len(),
    )?;
    let mut binding = vec![0; 80];
    for (at, value) in [
        (0, descriptor),
        (8, memory.read_u64(descriptor)? as usize),
        (16, offset),
        (24, finish),
        (32, playback.map_or(0, |(voxel, _)| studio.base + voxel)),
    ] {
        put_u64(&mut binding, at, value);
    }
    put_u32(&mut binding, 44, playback_offset);
    if let Some((voxel, length)) = playback {
        put_u32(&mut binding, 40, length as u32);
        binding[48..48 + length].copy_from_slice(
            &function(&image, voxel).context("Missing verified voxel function")?[..length],
        );
    }
    Ok(binding)
}

fn export(image: &PeImage<'_>, name: &[u8]) -> Result<usize> {
    let bytes = image.bytes;
    let pe = read_u32(bytes, 0x3c)? as usize;
    let directory = image.rva_to_offset(read_u32(bytes, pe + 24 + 112)? as usize)?;
    let names = image.rva_to_offset(read_u32(bytes, directory + 32)? as usize)?;
    let ordinals = image.rva_to_offset(read_u32(bytes, directory + 36)? as usize)?;
    let functions = image.rva_to_offset(read_u32(bytes, directory + 28)? as usize)?;
    let count = read_u32(bytes, directory + 24)? as usize;
    anyhow::ensure!(
        count < 4096,
        "Helper export table exceeds its validation budget"
    );
    for index in 0..count {
        let at = image.rva_to_offset(read_u32(bytes, names + index * 4)? as usize)?;
        if bytes.get(at..at + name.len()) == Some(name) && bytes.get(at + name.len()) == Some(&0) {
            let ordinal = read_u16(bytes, ordinals + index * 2)? as usize;
            return Ok(read_u32(bytes, functions + ordinal * 4)? as usize);
        }
    }
    bail!(
        "History helper generation lacks its allocator-safe ABI certificate; restart this Studio window"
    )
}

fn installed_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    history_instance: usize,
    slot: (usize, usize, usize, usize),
    engine: &PeImage<'_>,
) -> Result<Vec<u8>> {
    let (descriptor, table, field, hook) = slot;
    let loaded = modules(memory.pid)?;
    let helper = loaded
        .iter()
        .find(|module| (module.base..module.base + module.size).contains(&hook))
        .context("History slot points outside a loaded helper")?;
    let mapped = ImageView::open(&helper.path)?;
    let bytes = mapped.bytes();
    anyhow::ensure!(
        helper
            .name
            .eq_ignore_ascii_case(&format!("renium-studio-helper-{:016x}.dll", fnv1a(bytes))),
        "History hook does not belong to a content-addressed helper"
    );
    let image = PeImage::parse(bytes)?;
    verify_loaded_image(memory, helper, image.image_stamp)?;
    let version = export(&image, b"ReniumHistoryAbiVersion")?;
    anyhow::ensure!(
        read_u32(bytes, image.rva_to_offset(version)?)? == 2
            && memory.read_u32(helper.base + version)? == 2,
        "History helper generation has an incompatible ownership ABI; restart this Studio window"
    );
    let entry = export(&image, b"ReniumHistoryFinish")?;
    anyhow::ensure!(
        hook == helper.base + entry,
        "History slot is not the certified helper entry point"
    );
    let code = function(&image, entry)
        .context("History helper entry has no verified function boundary")?;
    anyhow::ensure!(
        memory.read_vec(hook, code.len())? == code,
        "History helper entry differs from its image"
    );
    let mut binding =
        memory.read_vec(helper.base + export(&image, b"ReniumHistoryBinding")?, 80)?;
    anyhow::ensure!(
        read_u64(&binding, 0)? as usize == descriptor
            && read_u64(&binding, 8)? as usize == table
            && read_u64(&binding, 16)? as usize == field,
        "Installed history binding does not own this reflection slot"
    );
    let original = read_u64(&binding, 24)? as usize;
    let code = original
        .checked_sub(studio.base)
        .and_then(|rva| function(engine, rva))
        .context("Installed history original is outside Studio")?;
    verified_code(memory, studio, layout, original, code.len())?;
    let (playback_offset, _) = validated_playback_offset(
        memory,
        studio,
        engine,
        history_instance,
        original - studio.base,
    )?;
    if read_u32(&binding, 44)? == 0 {
        put_u32(&mut binding, 44, playback_offset);
    } else {
        anyhow::ensure!(
            read_u32(&binding, 44)? == playback_offset,
            "Installed history playback offset differs from Studio"
        );
    }
    // Voxel trampolines mutate engine code. Until their installed jump is
    // independently certified, keep that optional optimization unavailable.
    anyhow::ensure!(
        read_u64(&binding, 32)? == 0,
        "Installed voxel playback hook requires independent validation"
    );
    Ok(binding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_playback_offset_accepts_expected_and_rejects_inverted_guards() {
        // cmp byte ptr [rcx+0x169], 0; je +11; cmp byte ptr [rcx+0x168], 0; jne +2; nop; nop; ret
        let valid: &[u8] = &[
            0x80, 0xb9, 0x69, 0x01, 0x00, 0x00, 0x00, // cmp byte ptr [rcx+0x169], 0
            0x74, 0x0b, // je +11 (-> ret)
            0x80, 0xb9, 0x68, 0x01, 0x00, 0x00, 0x00, // cmp byte ptr [rcx+0x168], 0
            0x75, 0x02, // jne +2 (-> ret)
            0x90, 0x90, // body
            0xc3, // ret
        ];
        assert_eq!(finish_playback_offset(valid, 0x1000), Some(0x168));

        // Inverted second branch (je instead of jne) must be rejected.
        let mut inverted = valid.to_vec();
        inverted[16] = 0x74;
        assert_eq!(finish_playback_offset(&inverted, 0x1000), None);

        // Mismatched branch targets must be rejected.
        let mut mismatched = valid.to_vec();
        mismatched[17] = 0x01;
        assert_eq!(finish_playback_offset(&mismatched, 0x1000), None);
    }

    #[test]
    fn callback_checks_playback_accepts_zeroed_register_je_and_rejects_inverted() {
        // xor r15d, r15d; cmp byte ptr [rcx+0x168], r15b; je +2; jmp +1; nop; ret
        let valid: &[u8] = &[
            0x45, 0x33, 0xff, // xor r15d, r15d
            0x44, 0x38, 0xb9, 0x68, 0x01, 0x00, 0x00, // cmp byte ptr [rcx+0x168], r15b
            0x74, 0x02, // je +2 (-> nop)
            0xeb, 0x01, // jmp +1 (-> ret)
            0x90, // normal body
            0xc3, // ret
        ];
        assert!(callback_checks_playback(valid, 0x1000, 0x168));
        assert!(!callback_checks_playback(valid, 0x1000, 0x169));

        // Fallthrough without exit (no return/jump before je target) must be rejected.
        let mut no_exit = valid.to_vec();
        no_exit[12] = 0x90;
        no_exit[13] = 0x90;
        assert!(!callback_checks_playback(&no_exit, 0x1000, 0x168));

        // Comparison against a non-zeroed register must be rejected.
        let mut unzeroed = valid.to_vec();
        unzeroed[0] = 0x90;
        unzeroed[1] = 0x90;
        unzeroed[2] = 0x90;
        assert!(!callback_checks_playback(&unzeroed, 0x1000, 0x168));
    }
}
