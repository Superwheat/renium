//! ARM64 history discovery from reflected types and bounded native call graphs.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq)]
enum Value {
    Entry,
    Direction,
    History,
    Terrain,
    Grid,
    Table,
    Function,
}

fn voxel_playback(code: &[u8], address: u64) -> bool {
    let mut registers = [None; 32];
    registers[0] = Some(Value::Entry);
    registers[1] = Some(Value::Direction);
    let mut grid_call = false;
    let mut voxel_call = false;
    let mut loop_branch = false;
    for (offset, bytes) in code.as_chunks::<4>().0.iter().enumerate() {
        let word = u32::from_le_bytes(*bytes);
        let dst = (word & 31) as usize;
        let base = ((word >> 5) & 31) as usize;
        if word & 0xffe0ffe0 == 0xaa0003e0 {
            registers[dst] = registers[((word >> 16) & 31) as usize];
        } else if word & 0xffc00000 == 0xf9400000 {
            let field = ((word >> 10) & 4095) as usize * 8;
            registers[dst] = match registers[base] {
                Some(Value::Entry) if field == 0 => Some(Value::History),
                Some(Value::History) if (0x80..0x800).contains(&field) => Some(Value::Terrain),
                Some(Value::Terrain) if (0x100..0x800).contains(&field) => Some(Value::Grid),
                Some(Value::Grid) if field == 0 => Some(Value::Table),
                Some(Value::Table) if (0x80..0x200).contains(&field) => Some(Value::Function),
                _ => None,
            };
        } else if word & 0xfffffc1f == 0xd63f0000 || word & 0xfc000000 == 0x94000000 {
            if !grid_call {
                if word & 0xfffffc1f != 0xd63f0000
                    || registers[base] != Some(Value::Function)
                    || registers[0] != Some(Value::Grid)
                {
                    return false;
                }
                grid_call = true;
            } else if word & 0xfc000000 == 0x94000000
                && registers[0] == Some(Value::Entry)
                && registers[2] == Some(Value::Direction)
            {
                voxel_call = true;
            }
            registers[..19].fill(None);
        } else if word & 0x7e000000 == 0x34000000 || word & 0xff000010 == 0x54000000 {
            let delta = ((word << 8) as i32 >> 11) as i64;
            loop_branch |= (address + offset as u64 * 4).wrapping_add_signed(delta)
                < address + offset as u64 * 4;
        } else if word & 0x3b000000 != 0x29000000 // pair loads/stores
            && word & 0x3b000000 != 0x39000000 // stores
            && word & 0x7c000000 != 0x14000000 // branches
            && word & 0x7e000000 != 0x36000000 // test-bit branches
            && dst!=31
        {
            registers[dst] = None;
        }
    }
    grid_call && voxel_call && loop_branch
}

fn function<'a>(image: &MachImage<'a>, address: u64) -> Option<&'a [u8]> {
    let index = image.function_starts.binary_search(&address).ok()?;
    let end = *image.function_starts.get(index + 1)?;
    let length = usize::try_from(end - address).ok()?;
    if !(32..=16384).contains(&length) {
        return None;
    }
    let offset = image.text_offset_for_address(address)?;
    image.bytes.get(offset..offset + length)
}

fn discover(image: &MachImage<'_>, finish: u64) -> Result<u64> {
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
        for (offset, bytes) in code.as_chunks::<4>().0.iter().enumerate() {
            let word = u32::from_le_bytes(*bytes);
            if word & 0x7c000000 == 0x14000000 {
                let target = (address + offset as u64 * 4)
                    .wrapping_add_signed(((word << 6) as i32 >> 4) as i64);
                if target.abs_diff(finish) < 2 * 1024 * 1024 {
                    pending.push_back((target, depth + 1));
                }
            }
        }
    }
    anyhow::ensure!(
        found.len() == 1,
        "Studio voxel history playback is missing or ambiguous"
    );
    let target = found[0];
    for bytes in function(image, target).unwrap()[..16].as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*bytes);
        anyhow::ensure!(
            word & 0xffc003ff == 0xd10003ff || word & 0xffc003e0 == 0xa90003e0,
            "Voxel playback prologue cannot be relocated"
        );
    }
    Ok(target)
}

fn arm64_ldrb_offset(word: u32) -> Option<(u32, u32, usize)> {
    // LDRB Wt, [Xn, #imm12]
    ((word & 0xffc00000) == 0x39400000).then(|| {
        let rt = word & 31;
        let rn = (word >> 5) & 31;
        let imm = ((word >> 10) & 0xfff) as usize;
        (rt, rn, imm)
    })
}

fn arm64_branch_target(word: u32, pc: u64) -> Option<(u64, bool)> {
    if (word & 0x7e000000) == 0x36000000 {
        // TBZ (bit 24 == 0) / TBNZ (bit 24 == 1)
        let bit = ((word >> 31) << 5) | ((word >> 19) & 0x1f);
        if bit != 0 {
            return None;
        }
        let delta = (((word >> 5) & 0x3fff) as i32) << 18 >> 16;
        let nonzero = ((word >> 24) & 1) == 1;
        return Some((pc.wrapping_add_signed(delta as i64), nonzero));
    }
    if (word & 0x7e000000) == 0x34000000 {
        // CBZ (bit 24 == 0) / CBNZ (bit 24 == 1)
        let delta = (((word >> 5) & 0x7ffff) as i32) << 13 >> 11;
        let nonzero = ((word >> 24) & 1) == 1;
        return Some((pc.wrapping_add_signed(delta as i64), nonzero));
    }
    None
}

fn arm64_epilogue_reaches_ret(code: &[u8], base: u64, target: u64) -> bool {
    let Some(delta) = target.checked_sub(base) else {
        return false;
    };
    let Ok(start_index) = usize::try_from(delta / 4) else {
        return false;
    };
    if delta % 4 != 0 || start_index >= code.len() / 4 {
        return false;
    }
    let words = code.as_chunks::<4>().0;
    for &bytes in words[start_index..].iter().take(24) {
        let word = u32::from_le_bytes(bytes);
        if word == 0xd65f03c0 {
            return true;
        }
        // Reject indirect branches or calls in the early-return epilogue.
        if (word & 0xfc000000) == 0x94000000 || (word & 0xfffffc1f) == 0xd63f0000 {
            return false;
        }
    }
    false
}

fn finish_playback_offset(code: &[u8], address: u64) -> Option<usize> {
    let words = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect::<Vec<_>>();
    let first_call = words
        .iter()
        .position(|&w| (w & 0xfc000000) == 0x94000000 || (w & 0xfffffc1f) == 0xd63f0000)
        .unwrap_or(words.len());
    let prefix = &words[..first_call];
    // Track aliases of x0 (`mov xN, x0`).
    let mut self_regs = [false; 32];
    self_regs[0] = true;
    let mut enabled_guard: Option<(usize, u64)> = None;
    let mut matches = Vec::new();
    for i in 0..prefix.len() {
        let w = prefix[i];
        if (w & 0xffe0ffe0) == 0xaa0003e0 {
            let dst = (w & 31) as usize;
            let src = ((w >> 16) & 31) as usize;
            if dst < 31 {
                self_regs[dst] = self_regs[src];
            }
            continue;
        }
        let Some((rt, rn, field)) = arm64_ldrb_offset(w) else {
            continue;
        };
        if !self_regs[rn as usize] || !(0x80..0x800).contains(&field) {
            continue;
        }
        // Check enabled guard: `cmp wR, #1; b.ne target` or `tbz/cbz wR, target`
        if enabled_guard.is_none() {
            let mut target = None;
            if i + 2 < prefix.len()
                && prefix[i + 1] == (0x7100041f | (rt << 5))
                && (prefix[i + 2] & 0xff00001f) == 0x54000001
            {
                let delta = (((prefix[i + 2] >> 5) & 0x7ffff) as i32) << 13 >> 11;
                target = Some((address + (i as u64 + 2) * 4).wrapping_add_signed(delta as i64));
            } else if i + 1 < prefix.len()
                && (prefix[i + 1] & 31) == rt
                && let Some((t, nonzero)) =
                    arm64_branch_target(prefix[i + 1], address + (i as u64 + 1) * 4)
                && !nonzero
            {
                target = Some(t);
            }
            if let Some(t) = target
                && arm64_epilogue_reaches_ret(code, address, t)
            {
                enabled_guard = Some((field, t));
            }
            continue;
        }
        // Check playback guard: `tbnz/cbnz wR, epilogue` or `cmp wR, #0; b.ne epilogue`
        let (enabled_field, epilogue) = enabled_guard.unwrap();
        if field == enabled_field {
            continue;
        }
        let mut target = None;
        if i + 1 < prefix.len()
            && (prefix[i + 1] & 31) == rt
            && let Some((t, nonzero)) =
                arm64_branch_target(prefix[i + 1], address + (i as u64 + 1) * 4)
            && nonzero
        {
            target = Some(t);
        } else if i + 2 < prefix.len()
            && prefix[i + 1] == (0x7100001f | (rt << 5))
            && (prefix[i + 2] & 0xff00001f) == 0x54000001
        {
            let delta = (((prefix[i + 2] >> 5) & 0x7ffff) as i32) << 13 >> 11;
            target = Some((address + (i as u64 + 2) * 4).wrapping_add_signed(delta as i64));
        }
        if target == Some(epilogue) {
            matches.push(field);
        }
    }
    (matches.len() == 1).then(|| matches[0])
}

fn callback_checks_playback(code: &[u8], address: u64, expected: usize) -> bool {
    let words = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect::<Vec<_>>();
    let first_call = words
        .iter()
        .position(|&w| (w & 0xfc000000) == 0x94000000 || (w & 0xfffffc1f) == 0xd63f0000)
        .unwrap_or(words.len());
    let prefix = &words[..first_call];
    let mut self_regs = [false; 32];
    self_regs[0] = true;
    for i in 0..prefix.len() {
        let w = prefix[i];
        if (w & 0xffe0ffe0) == 0xaa0003e0 {
            let dst = (w & 31) as usize;
            let src = ((w >> 16) & 31) as usize;
            if dst < 31 {
                self_regs[dst] = self_regs[src];
            }
            continue;
        }
        let Some((rt, rn, field)) = arm64_ldrb_offset(w) else {
            continue;
        };
        if !self_regs[rn as usize] || field != expected {
            continue;
        }
        if i + 1 < prefix.len()
            && (prefix[i + 1] & 31) == rt
            && let Some((target, nonzero)) =
                arm64_branch_target(prefix[i + 1], address + (i as u64 + 1) * 4)
            && nonzero
            && arm64_epilogue_reaches_ret(code, address, target)
        {
            return true;
        }
    }
    false
}

#[derive(Clone)]
struct CachedHistoryAnalysis {
    finish_len: usize,
    playback_offset: u32,
    voxel: Option<(u64, usize, [u8; 16])>,
    callbacks: Vec<u64>,
}

type HistoryAnalysisKey = ([u8; 16], u64);
static HISTORY_ANALYSIS: OnceLock<Mutex<HashMap<HistoryAnalysisKey, CachedHistoryAnalysis>>> =
    OnceLock::new();

fn live_vtable_entries(prepared: &NativeProperty, instance: u64) -> Result<Vec<u64>> {
    let vtable = prepared.memory.pointer(instance)?;
    let raw = prepared.memory.read(vtable, 128 * 8)?;
    let mut entries = Vec::with_capacity(128);
    for chunk in raw.chunks_exact(8) {
        let entry = u64::from_le_bytes(chunk.try_into().unwrap());
        let Some(native) = entry
            .checked_sub(prepared.memory.base)
            .and_then(|rva| rva.checked_add(prepared.memory.trace.image_base))
        else {
            break;
        };
        entries.push(native);
    }
    Ok(entries)
}

fn analyze_finish(
    prepared: &NativeProperty,
    instance: u64,
    finish_native: u64,
) -> Result<CachedHistoryAnalysis> {
    let key = (prepared.memory.trace.image_uuid, finish_native);
    let cache = HISTORY_ANALYSIS.get_or_init(|| Mutex::new(HashMap::new()));
    let live_entries = live_vtable_entries(prepared, instance)?;
    if let Some(cached) = cache.lock_recover().get(&key).cloned() {
        anyhow::ensure!(
            cached.callbacks.len() >= 3
                && cached.callbacks.iter().all(|cb| live_entries.contains(cb)),
            "Live ChangeHistoryService vtable no longer confirms cached playback offset {:#x}",
            cached.playback_offset
        );
        return Ok(cached);
    }
    let bytes = fs::read(&prepared.memory.executable)?;
    let image = MachImage::parse(&bytes)?;
    anyhow::ensure!(
        image.cpu == CPU_TYPE_ARM64,
        "Terrain history requires the native ARM64 engine ABI"
    );
    let finish_code =
        function(&image, finish_native).context("Missing verified history function")?;
    let from_finish = finish_playback_offset(finish_code, finish_native)
        .context("FinishRecording playback guard layout is unrecognized")?;
    let mut callbacks = Vec::new();
    for &native in &live_entries {
        let Some(code) = function(&image, native) else {
            continue;
        };
        if callback_checks_playback(code, native, from_finish) {
            callbacks.push(native);
        }
    }
    anyhow::ensure!(
        callbacks.len() >= 3,
        "ChangeHistoryService callbacks did not confirm playback offset {from_finish:#x} ({} matches)",
        callbacks.len()
    );
    let voxel = discover(&image, finish_native).ok().map(|addr| {
        let code = function(&image, addr).unwrap();
        let mut prefix = [0u8; 16];
        prefix.copy_from_slice(&code[..16]);
        (addr, code.len(), prefix)
    });
    let analyzed = CachedHistoryAnalysis {
        finish_len: finish_code.len(),
        playback_offset: u32::try_from(from_finish)?,
        voxel,
        callbacks,
    };
    cache.lock_recover().insert(key, analyzed.clone());
    Ok(analyzed)
}

pub(super) fn binding(prepared: &NativeProperty) -> Result<Vec<u8>> {
    let instance = read_u64(&prepared.parameters, 8).unwrap();
    let descriptor = prepared.memory.member(
        instance,
        read_u64(&prepared.parameters, 80).unwrap(),
        "FinishRecording",
    )?;
    anyhow::ensure!(
        matches_bound_func_rtti(
            &prepared.memory.rtti(descriptor)?,
            "N3RBX10Reflection13BoundFuncDescINS_20ChangeHistoryServiceEFvNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEENS_5Enums24FinishRecordingOperationENS3_8optionalINS3_10shared_ptrIKNS0_10ValueTableEEEEEELb0ELi3EEE",
        ),
        "Unsupported FinishRecording calling convention"
    );
    let table = prepared.memory.pointer(descriptor)?;
    let offset = prepared.memory.function_field(descriptor, table)?;
    anyhow::ensure!(
        prepared.memory.pointer(descriptor + offset as u64 + 8)? == 0,
        "Unsupported history receiver adjustment"
    );
    let finish = prepared.memory.pointer(descriptor + offset as u64)?;
    let image_base = prepared.memory.trace.image_base;
    if prepared.memory.code(finish, 64).is_err() {
        // Protocol 12 certifies the ownership-safe helper and returns only its
        // immutable installation state, without invoking or registering a hook.
        let installed = prepared.memory.request(6, &[0], "")?;
        anyhow::ensure!(
            installed.len() == 88
                && read_u64(&installed, 0) == Some(descriptor)
                && read_u64(&installed, 8) == Some(table)
                && read_u64(&installed, 16) == Some(offset as u64)
                && read_u64(&installed, 80) == Some(finish),
            "History slot does not belong to the certified helper generation"
        );
        let original = read_u64(&installed, 24).context("Missing original history function")?;
        let native = original
            .checked_sub(prepared.memory.base)
            .and_then(|rva| rva.checked_add(image_base))
            .context("Installed history original is outside Studio")?;
        let analyzed = analyze_finish(prepared, instance, native)?;
        prepared.memory.code(original, analyzed.finish_len)?;
        let mut binding = installed[..80].to_vec();
        if read_u32(&binding, 44).unwrap_or(0) == 0 {
            put32(&mut binding, 44, analyzed.playback_offset);
        } else {
            anyhow::ensure!(
                read_u32(&binding, 44) == Some(analyzed.playback_offset),
                "Installed history playback offset differs from Studio"
            );
        }
        anyhow::ensure!(
            read_u64(&installed, 32) == Some(0),
            "Installed voxel playback hook requires independent validation"
        );
        return Ok(binding);
    }
    let native = finish
        .checked_sub(prepared.memory.base)
        .and_then(|rva| rva.checked_add(image_base))
        .context("History member is outside Studio")?;
    let analyzed = analyze_finish(prepared, instance, native)?;
    let mut target = 0;
    if let Some((voxel, len, _)) = analyzed.voxel {
        target = prepared.memory.base + voxel - image_base;
        prepared.memory.code(target, len)?;
    }
    prepared.memory.code(finish, analyzed.finish_len)?;
    let mut binding = vec![0; 80];
    for (at, value) in [
        (0, descriptor),
        (8, table),
        (16, offset as u64),
        (24, finish),
        (32, target),
    ] {
        put64(&mut binding, at, value);
    }
    put32(&mut binding, 44, analyzed.playback_offset);
    if let Some((_, _, prefix)) = analyzed.voxel {
        put32(&mut binding, 40, 16);
        binding[48..64].copy_from_slice(&prefix);
    }
    Ok(binding)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words_to_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn arm64_finish_playback_offset_accepts_expected_and_rejects_inverted_guards() {
        // ldrb w8, [x0, #0x161]; cmp w8, #1; b.ne +20; mov x19, x0;
        // ldrb w8, [x0, #0x160]; tbnz w8, #0, +8; nop; ret
        let valid = words_to_bytes(&[
            0x39458408, // ldrb w8, [x0, #0x161]
            0x7100051f, // cmp w8, #1
            0x540000a1, // b.ne +0x14 (index 7: ret)
            0xaa0003f3, // mov x19, x0
            0x39458008, // ldrb w8, [x0, #0x160]
            0x37000048, // tbnz w8, #0, +0x8 (index 7: ret)
            0xd503201f, // nop
            0xd65f03c0, // ret
        ]);
        assert_eq!(finish_playback_offset(&valid, 0x1000), Some(0x160));
        assert!(callback_checks_playback(&valid, 0x1000, 0x160));

        // Inverted playback branch (tbz instead of tbnz) must be rejected.
        let inverted = words_to_bytes(&[
            0x39458408, 0x7100051f, 0x540000a1, 0xaa0003f3, 0x39458008, 0x36000048, // tbz
            0xd503201f, 0xd65f03c0,
        ]);
        assert_eq!(finish_playback_offset(&inverted, 0x1000), None);
        assert!(!callback_checks_playback(&inverted, 0x1000, 0x160));
    }
}
