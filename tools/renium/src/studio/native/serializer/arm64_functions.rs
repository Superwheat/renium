use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Base {
    Descriptor,
    Stack,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Value {
    Address(Base, i64),
    Field(i64, usize),
    Instance(i64),
    Adjustment(i64),
    Receiver(i64, i64),
    Argument(usize),
}

impl Value {
    fn offset(self, offset: i64) -> Option<Self> {
        match self {
            Self::Address(base, start) => Some(Self::Address(base, start.checked_add(offset)?)),
            Self::Instance(start) => Some(Self::Instance(start.checked_add(offset)?)),
            _ => None,
        }
    }
    fn slice(self, offset: usize, size: usize) -> Option<Self> {
        match self {
            Self::Field(field, length) if offset.checked_add(size)? <= length => {
                Some(Self::Field(field + offset as i64, size))
            }
            _ if offset == 0 && size == 8 => Some(self),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct State {
    registers: [Option<Value>; 32],
    stack: BTreeMap<i64, (usize, Value)>,
    null_comparison: Option<Value>,
}

impl State {
    fn load(&self, address: Option<Value>, size: usize) -> Option<Value> {
        let Value::Address(base, offset) = address? else {
            return None;
        };
        match base {
            Base::Descriptor if (8..=65520).contains(&offset) => Some(Value::Field(offset, size)),
            Base::Stack => {
                let (start, (length, value)) = self.stack.range(..=offset).next_back()?;
                let relative = usize::try_from(offset - start).ok()?;
                (relative.checked_add(size)? <= *length)
                    .then(|| value.slice(relative, size))
                    .flatten()
            }
            _ => None,
        }
    }
    fn store(&mut self, address: Option<Value>, size: usize, value: Option<Value>) {
        if let Some(Value::Address(Base::Stack, offset)) = address {
            self.stack.retain(|start, (length, _)| {
                *start + *length as i64 <= offset || *start >= offset + size as i64
            });
            if let Some(value) = value {
                self.stack.insert(offset, (size, value));
            }
        }
    }
    fn reg(&self, register: usize) -> Option<Value> {
        (register != 31)
            .then_some(self.registers[register])
            .flatten()
    }
    fn merge(&mut self, other: &Self) -> bool {
        let before = self.clone();
        for (left, right) in self.registers.iter_mut().zip(other.registers) {
            if *left != right {
                *left = None;
            }
        }
        self.stack
            .retain(|key, value| other.stack.get(key) == Some(value));
        if self.null_comparison != other.null_comparison {
            self.null_comparison = None;
        }
        *self != before
    }
    fn passed_origins(&self) -> bool {
        let mut values = Vec::new();
        for value in self.registers[..8].iter().flatten() {
            values.push(*value);
            if matches!(value, Value::Address(Base::Stack, _)) {
                values.extend(self.load(Some(*value), 8));
                values.extend(self.load(value.offset(8), 8));
            }
        }
        values
            .iter()
            .any(|value| matches!(value, Value::Instance(_)))
            && values.iter().any(|value| {
                matches!(
                    value,
                    Value::Field(..) | Value::Address(Base::Descriptor, _)
                )
            })
    }
    fn called_field(&self, register: usize) -> Option<(usize, i64)> {
        let Value::Field(field, 8) = self.reg(register)? else {
            return None;
        };
        let Value::Receiver(adjustment, instance) = self.registers[0]? else {
            return None;
        };
        (field % 8 == 0 && adjustment == field + 8)
            .then(|| usize::try_from(field).ok().map(|field| (field, instance)))
            .flatten()
    }
    fn single_memory(&mut self, word: u32) {
        let dst = (word & 31) as usize;
        let base = ((word >> 5) & 31) as usize;
        let vector = word & (1 << 26) != 0;
        let opc = (word >> 22) & 3;
        let size = if vector && opc & 2 != 0 {
            16
        } else {
            1 << (word >> 30)
        };
        let unsigned = word & 0x3b000000 == 0x39000000;
        let mode = (word >> 10) & 3;
        let offset = if unsigned {
            ((word >> 10) & 4095) as i64 * size as i64
        } else {
            ((word << 11) as i32 >> 23) as i64
        };
        let address = self.registers[base]
            .and_then(|v| v.offset(if !unsigned && mode == 1 { 0 } else { offset }));
        if opc & 1 != 0 || !vector && opc != 0 {
            if !vector {
                self.registers[dst] = if opc == 1 {
                    self.load(address, size)
                } else {
                    None
                };
            }
        } else {
            self.store(
                address,
                size,
                if vector {
                    None
                } else {
                    self.reg(dst).and_then(|v| v.slice(0, size))
                },
            );
        }
        if !unsigned && (mode == 1 || mode == 3) {
            self.registers[base] = self.registers[base].and_then(|v| v.offset(offset));
        }
    }

    fn pair_memory(&mut self, word: u32) {
        let dst = (word & 31) as usize;
        let base = ((word >> 5) & 31) as usize;
        let vector = word & (1 << 26) != 0;
        let size = if vector {
            4 << (word >> 30)
        } else if word >> 31 != 0 {
            8
        } else {
            4
        };
        let offset = (((word << 10) as i32 >> 25) as i64) * size as i64;
        let mode = (word >> 23) & 3;
        let address =
            self.registers[base].and_then(|v| v.offset(if mode == 1 { 0 } else { offset }));
        let second = ((word >> 10) & 31) as usize;
        if word & (1 << 22) != 0 {
            if !vector {
                let first = self.load(address, size);
                let next = self.load(address.and_then(|v| v.offset(size as i64)), size);
                self.registers[dst] = first;
                self.registers[second] = next;
            }
        } else {
            self.store(
                address,
                size,
                if vector {
                    None
                } else {
                    self.reg(dst).and_then(|v| v.slice(0, size))
                },
            );
            self.store(
                address.and_then(|v| v.offset(size as i64)),
                size,
                if vector {
                    None
                } else {
                    self.reg(second).and_then(|v| v.slice(0, size))
                },
            );
        }
        if mode == 1 || mode == 3 {
            self.registers[base] = self.registers[base].and_then(|v| v.offset(offset));
        }
    }

    fn data(&mut self, word: u32) {
        let dst = (word & 31) as usize;
        let base = ((word >> 5) & 31) as usize;
        let other = ((word >> 16) & 31) as usize;
        if word & 0xffe0ffe0 == 0xaa0003e0 {
            self.registers[dst] = self.reg(other);
        } else if word & 0x1f000000 == 0x11000000 {
            if word & (1 << 29) != 0 {
                self.null_comparison =
                    (dst == 31 && (word >> 10) & 4095 == 0 && word & (1 << 30) != 0)
                        .then(|| self.reg(base))
                        .flatten();
            }
            if word & (1 << 29) != 0 && dst == 31 {
                return;
            }
            let offset =
                (((word >> 10) & 4095) as i64) << if word & (1 << 22) != 0 { 12 } else { 0 };
            self.registers[dst] = if word >> 31 != 0 {
                self.registers[base].and_then(|v| {
                    v.offset(if word & (1 << 30) == 0 {
                        offset
                    } else {
                        -offset
                    })
                })
            } else {
                None
            };
        } else if word & 0xff200000 == 0x8b000000 {
            let shift = (word >> 10) & 63;
            let kind = (word >> 22) & 3;
            self.registers[dst] = match (self.reg(base), self.reg(other), kind, shift) {
                (Some(Value::Instance(at)), Some(Value::Field(field, 8)), 2, 1) => {
                    Some(Value::Receiver(field, at))
                }
                (Some(Value::Instance(at)), Some(Value::Adjustment(field)), 0, 0)
                | (Some(Value::Adjustment(field)), Some(Value::Instance(at)), 0, 0) => {
                    Some(Value::Receiver(field, at))
                }
                _ => None,
            };
        } else if word & 0xfffffc00 == 0x9341fc00 {
            self.registers[dst] = match self.reg(base) {
                Some(Value::Field(field, 8)) => Some(Value::Adjustment(field)),
                _ => None,
            };
        } else if word & 0x3a000000 == 0x28000000 {
            self.pair_memory(word);
        } else if word & 0x3b000000 == 0x39000000 || word & 0x3b200000 == 0x38000000 {
            self.single_memory(word);
        } else if word & 0x3b200c00 == 0x38200000 {
            self.registers[dst] = None;
            self.store(self.registers[base], 1 << (word >> 30), None);
        } else if word & 0xffe00c00 == 0x9a800000 {
            self.registers[dst] = if self.reg(base) == self.reg(other) {
                self.reg(base)
            } else if base == 31
                && (word >> 12) & 15 == 0
                && self.null_comparison == Some(Value::Instance(0))
                && matches!(self.reg(other), Some(Value::Instance(_)))
            {
                // C++ base adjustment preserves null; the bound live instance
                // is non-null, so retain its adjusted receiver provenance.
                self.reg(other)
            } else {
                None
            };
        } else if word & 0x3f00001f == 0x3100001f
            || word & 0x1f00001f == 0x0b00001f && word & (1 << 29) != 0
            || matches!(word, 0xd503201f | 0xd503233f | 0xd50323bf | 0xd503245f)
        {
            if word & (1 << 29) != 0 {
                self.null_comparison = None;
            }
        } else if word & 0x1e000000 != 0x0e000000 && dst != 31 {
            self.registers[dst] = None;
        } else if dst == 31
            && (word & 0x3f200000 == 0x0b200000
                || word & 0x1f000000 == 0x12000000 && word & 0x60000000 != 0x60000000)
        {
            self.registers[31] = None;
        }
    }
}

fn branch_target(pc: u64, word: u32, bits: u32, shift: u32) -> Option<u64> {
    let delta = ((word << (32 - bits - shift)) as i32 >> (32 - bits)) as i64 * 4;
    pc.checked_add_signed(delta)
}

struct Analysis<'a, C, D> {
    code: &'a mut C,
    descriptor: &'a mut D,
    budget: usize,
    custom_lua: bool,
}

impl<C: FnMut(u64) -> Option<Vec<u8>>, D: FnMut(usize) -> Option<u64>> Analysis<'_, C, D> {
    fn run(&mut self, entry: u64, initial: State, depth: usize) -> Option<HashSet<(usize, i64)>> {
        if depth > 8 {
            return None;
        }
        let bytes = (self.code)(entry)?;
        if bytes.len() > 65536 || bytes.len() % 4 != 0 {
            return None;
        }
        let words = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect::<Vec<_>>();
        let index = |pc: u64| {
            usize::try_from(pc.checked_sub(entry)?)
                .ok()
                .filter(|offset| offset % 4 == 0 && *offset < bytes.len())
                .map(|offset| offset / 4)
        };
        let mut states = HashMap::from([(entry, initial)]);
        let mut pending = VecDeque::from([entry]);
        while let Some(pc) = pending.pop_front() {
            self.budget = self.budget.checked_sub(1)?;
            let word = words[index(pc)?];
            let mut state = states[&pc].clone();
            let mut next = vec![pc + 4];
            if word & 0xfffffc1f == 0xd65f0000
                || word & 0xfffffc1f == 0xd61f0000
                || word & 0xffe0001f == 0xd4200000
            {
                next.clear();
            } else if word & 0xfc000000 == 0x14000000 {
                let target = branch_target(pc, word, 26, 0)?;
                next = if index(target).is_some() {
                    vec![target]
                } else {
                    vec![]
                };
            } else if word & 0xfc000000 == 0x94000000 || word & 0xfffffc1f == 0xd63f0000 {
                state.registers[..19].fill(None);
                state.null_comparison = None;
                // Mach-O function boundaries include exception cleanup. Clang
                // can end that region with a non-returning unwind call, with
                // no RET instruction. Never continue into the adjacent function.
                if pc + 4 == entry + bytes.len() as u64 {
                    next.clear();
                }
            } else if word & 0xff000010 == 0x54000000
                || word & 0x7e000000 == 0x34000000
                || word & 0x7e000000 == 0x36000000
            {
                let test_bit = word & 0x7e000000 == 0x36000000;
                let target = branch_target(pc, word, if test_bit { 14 } else { 19 }, 5)?;
                next.push(target);
                if test_bit
                    && let Some(Value::Field(field, _)) = state.reg((word & 31) as usize)
                    && let Some(value) = (self.descriptor)(usize::try_from(field).ok()?)
                {
                    let bit = ((word >> 19) & 31) | ((word >> 26) & 32);
                    let taken = (value & (1 << bit) != 0) == (word & (1 << 24) != 0);
                    next = vec![if taken { target } else { pc + 4 }];
                }
            } else {
                state.data(word);
            }
            for target in next {
                index(target)?;
                let changed = if let Some(existing) = states.get_mut(&target) {
                    existing.merge(&state)
                } else {
                    states.insert(target, state.clone());
                    true
                };
                if changed {
                    pending.push_back(target);
                }
            }
        }
        let mut fields = HashSet::new();
        for (pc, state) in states {
            let word = words[index(pc)?];
            if word & 0xfffffc1f == 0xd63f0000 || word & 0xfffffc1f == 0xd61f0000 {
                if !self.custom_lua || state.reg(1) == Some(Value::Argument(2)) {
                    fields.extend(state.called_field(((word >> 5) & 31) as usize));
                }
            } else if (word & 0xfc000000 == 0x94000000
                || word & 0xfc000000 == 0x14000000
                    && index(branch_target(pc, word, 26, 0)?).is_none())
                && state.passed_origins()
            {
                let mut callee = state;
                callee.registers[19..31].fill(None);
                fields.extend(self.run(branch_target(pc, word, 26, 0)?, callee, depth + 1)?);
            }
        }
        Some(fields)
    }
}

pub(super) fn dispatch_field(
    entry: u64,
    code: impl FnMut(u64) -> Option<Vec<u8>>,
    descriptor: impl FnMut(usize) -> Option<u64>,
) -> Option<usize> {
    let (field, adjustment) = adjusted_dispatch_field(entry, code, descriptor)?;
    (adjustment == 0).then_some(field)
}

pub(super) fn adjusted_dispatch_field(
    entry: u64,
    code: impl FnMut(u64) -> Option<Vec<u8>>,
    descriptor: impl FnMut(usize) -> Option<u64>,
) -> Option<(usize, i64)> {
    analyze_dispatch(entry, code, descriptor, false)
}

pub(super) fn custom_dispatch_field(
    entry: u64,
    code: impl FnMut(u64) -> Option<Vec<u8>>,
    descriptor: impl FnMut(usize) -> Option<u64>,
) -> Option<usize> {
    let (field, adjustment) = analyze_dispatch(entry, code, descriptor, true)?;
    (adjustment == 0).then_some(field)
}

fn analyze_dispatch(
    entry: u64,
    mut code: impl FnMut(u64) -> Option<Vec<u8>>,
    mut descriptor: impl FnMut(usize) -> Option<u64>,
    custom_lua: bool,
) -> Option<(usize, i64)> {
    let mut registers = [None; 32];
    registers[0] = Some(Value::Address(Base::Descriptor, 0));
    registers[1] = Some(Value::Instance(0));
    registers[2] = Some(Value::Argument(2));
    registers[31] = Some(Value::Address(Base::Stack, 0));
    let fields = Analysis {
        code: &mut code,
        descriptor: &mut descriptor,
        budget: 32768,
        custom_lua,
    }
    .run(
        entry,
        State {
            registers,
            stack: BTreeMap::new(),
            null_comparison: None,
        },
        0,
    )?;
    let (field, adjustment) = (fields.len() == 1).then(|| *fields.iter().next().unwrap())?;
    (descriptor(field + 8) == Some(0)).then_some((field, adjustment))
}

fn is_itanium_sub_id(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'Z'))
}

fn is_itanium_error_type(middle: &str, prefix: &str) -> bool {
    if let Some(sub) = middle.strip_prefix('S').and_then(|s| s.strip_suffix('_')) {
        return is_itanium_sub_id(sub.as_bytes()) && prefix.contains("12basic_stringIc");
    }
    if let Some(rest) = middle
        .strip_prefix("NSt3__")
        .and_then(|s| {
            s.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
                .then(|| s[1..].strip_prefix("12basic_stringIc"))
                .flatten()
        })
        .or_else(|| {
            let (sub, tail) = middle.strip_prefix("NS")?.split_once('_')?;
            is_itanium_sub_id(sub.as_bytes())
                .then(|| tail.strip_prefix("12basic_stringIc"))
                .flatten()
        })
    {
        return rest.ends_with("EE")
            && (rest.contains("11char_traitsIcEE")
                || (prefix.contains("11char_traitsIcE") && rest.starts_with('S')));
    }
    if let Some((sub, tail)) = middle.strip_prefix("NS").and_then(|s| s.split_once('_')) {
        return is_itanium_sub_id(sub.as_bytes())
            && matches!(tail, "3Lua15StructuredErrorE" | "15StructuredErrorE");
    }
    false
}

/// Match Itanium RTTI for `BoundFuncDesc` / `BoundYieldFuncDesc` across builds
/// where an error-type template argument (e.g. `std::string` or its
/// substitution, introduced in Studio 0.750) sits between the yield flag and
/// arity arguments.
pub(super) fn matches_bound_func_rtti(actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    if !(expected.starts_with("N3RBX10Reflection13BoundFuncDescI")
        || expected.starts_with("N3RBX10Reflection18BoundYieldFuncDescI"))
        || !expected.ends_with("EEE")
    {
        return false;
    }
    let Some(arity_pos) = expected.rfind("Li") else {
        return false;
    };
    let (prefix, suffix) = expected.split_at(arity_pos);
    if !(prefix.ends_with("ELb0E") || prefix.ends_with("ELb1E"))
        || !suffix
            .strip_prefix("Li")
            .and_then(|s| s.strip_suffix("EEE"))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let Some(middle) = actual
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
    else {
        return false;
    };
    is_itanium_error_type(middle, prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itanium_bound_func_rtti_matcher_accepts_749_and_750_and_rejects_mismatches() {
        let cases = [
            (
                "N3RBX10Reflection13BoundFuncDescINS_8InstanceEFNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEEiELb0ELi1EEE",
                "N3RBX10Reflection13BoundFuncDescINS_8InstanceEFNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEEiELb0ES9_Li1EEE",
            ),
            (
                "N3RBX10Reflection13BoundFuncDescINS_20ChangeHistoryServiceEFvNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEENS_5Enums24FinishRecordingOperationENS3_8optionalINS3_10shared_ptrIKNS0_10ValueTableEEEEEELb0ELi3EEE",
                "N3RBX10Reflection13BoundFuncDescINS_20ChangeHistoryServiceEFvNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEENS_5Enums24FinishRecordingOperationENS3_8optionalINS3_10shared_ptrIKNS0_10ValueTableEEEEEELb0ES9_Li3EEE",
            ),
            (
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ELi0EEE",
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ENSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEELi0EEE",
            ),
            (
                "N3RBX10Reflection18BoundYieldFuncDescINS_17HttpRbxApiServiceEFNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEES9_NS_18ThrottlingPriorityENS_15HttpRequestTypeEELb0ELi3EEE",
                "N3RBX10Reflection18BoundYieldFuncDescINS_17HttpRbxApiServiceEFNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEES9_NS_18ThrottlingPriorityENS_15HttpRequestTypeEELb0ES9_Li3EEE",
            ),
            (
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ELi0EEE",
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ENS3_12basic_stringIcNS3_11char_traitsIcEES6_EELi0EEE",
            ),
            (
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ELi0EEE",
                "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ENS_3Lua15StructuredErrorELi0EEE",
            ),
        ];
        for (v749, v750) in cases {
            assert!(matches_bound_func_rtti(v749, v749), "{v749}");
            assert!(matches_bound_func_rtti(v750, v749), "{v750}");
        }
        let expected = "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ELi0EEE";
        // Wrong arity, non-error extra param, and backref without prior std::string must fail.
        assert!(!matches_bound_func_rtti(
            "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ENSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEELi1EEE",
            expected,
        ));
        assert!(!matches_bound_func_rtti(
            "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0EiLi0EEE",
            expected,
        ));
        assert!(!matches_bound_func_rtti(
            "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ES9_Li0EEE",
            expected,
        ));
    }

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn wrapper(field: u32) -> Vec<u32> {
        vec![
            0xd10103ff,
            0xf9000be1,
            0x91000000 | (field << 10),
            0x910043e1,
            0x9400003c,
            0x910103ff,
            0xd65f03c0,
        ]
    }

    fn member_call() -> Vec<u32> {
        vec![
            0xd10103ff, 0xf9400028, 0xa9402415, 0x8b890514, 0x36000069, 0xf9400288, 0xb8754915,
            0xaa1403e0, 0xd63f02a0, 0x910103ff, 0xd65f03c0,
        ]
    }

    fn fixture(wrapper: &[u32], helper: &[u32], adjustment: u64) -> Option<usize> {
        dispatch_field(
            0,
            |address| match address {
                0 => Some(bytes(wrapper)),
                256 => Some(bytes(helper)),
                _ => None,
            },
            |_| Some(adjustment),
        )
    }

    #[test]
    fn wrong_receiver_pair_shift_and_overwritten_stack_are_rejected() {
        for (index, replacement) in [(7, 0xaa1303e0), (3, 0x8b890914), (3, 0x8b950514)] {
            let mut helper = member_call();
            helper[index] = replacement;
            assert_eq!(fixture(&wrapper(0x78), &helper, 0), None);
        }
        let mut code = wrapper(0x78);
        code[1] = 0xb90013ff;
        assert_eq!(fixture(&code, &member_call(), 0), None);
        let mut code = wrapper(0x78);
        code[0] = 0x8b2063ff;
        assert_eq!(fixture(&code, &member_call(), 0), None);
    }

    #[test]
    fn malformed_branches_adjacent_code_and_recursion_cannot_prove_a_binding() {
        let mut code = vec![0xd65f03c0];
        code.extend(wrapper(0x78));
        assert_eq!(fixture(&code, &member_call(), 0), None);
        assert_eq!(fixture(&[0x14000000], &member_call(), 0), None);
        assert_eq!(fixture(&[0x94000000, 0xd65f03c0], &member_call(), 0), None);
        assert_eq!(fixture(&[0x5400ffe0, 0xd65f03c0], &member_call(), 0), None);
    }

    #[test]
    fn custom_getter_selects_the_lua_dispatch_and_rejects_wrong_arguments() {
        let records: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../native/tests/arm64-value-dispatch.json"
        ))
        .unwrap();
        let code = |address| -> Option<Vec<u8>> {
            records
                .as_array()?
                .iter()
                .find(|row| row["entry"].as_u64() == Some(address))?["code"]
                .as_array()?
                .iter()
                .map(|b| b.as_u64().map(|b| b as u8))
                .collect()
        };
        assert_eq!(
            custom_dispatch_field(0x1008d4518, code, |_| Some(0)),
            Some(0x98)
        );
        assert_eq!(dispatch_field(0x107d9daec, code, |_| Some(0)), Some(0x88));
        assert_eq!(custom_dispatch_field(0x107d9daec, code, |_| Some(0)), None);
        assert_eq!(dispatch_field(0x1008bc300, code, |_| Some(0)), None);
        let mut moved = code(0x1008d4518).unwrap();
        let first = u32::from_le_bytes(moved[..4].try_into().unwrap());
        moved[..4].copy_from_slice(&((first & !(127 << 15)) | (40 << 15)).to_le_bytes());
        assert_eq!(
            custom_dispatch_field(0, |at| (at == 0).then(|| moved.clone()), |_| Some(0)),
            Some(0x140)
        );
        let at = moved
            .as_chunks::<4>()
            .0
            .iter()
            .position(|b| *b == 0xaa0203e1u32.to_le_bytes())
            .unwrap()
            * 4;
        moved[at..at + 4].copy_from_slice(&0xaa0303e1u32.to_le_bytes());
        assert_eq!(
            custom_dispatch_field(0, |at| (at == 0).then(|| moved.clone()), |_| Some(0)),
            None
        );
    }

    #[test]
    fn adjusted_property_getter_retains_its_complete_receiver() {
        let getter = [
            0xd107c028, 0xf100003f, 0x9a8803e8, 0x910c0108, 0x9a8803e8, 0xa940a401, 0x8b890500,
            0x36000069, 0xf9400008, 0xf8614901, 0xd61f0020,
        ];
        assert_eq!(
            adjusted_dispatch_field(0, |at| (at == 0).then(|| bytes(&getter)), |_| Some(0)),
            Some((8, 0x110))
        );
        assert_eq!(
            dispatch_field(0, |at| (at == 0).then(|| bytes(&getter)), |_| Some(0)),
            None
        );
        let mut moved = getter;
        moved[0] = 0xd1088028;
        moved[3] = 0x910c8108;
        assert_eq!(
            adjusted_dispatch_field(0, |at| (at == 0).then(|| bytes(&moved)), |_| Some(0)),
            Some((8, 0x100))
        );
        assert_eq!(
            adjusted_dispatch_field(0, |at| (at == 0).then(|| bytes(&getter)), |_| Some(2)),
            None
        );
    }
}
