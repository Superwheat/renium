//! What an ARM64 function does with what it receives, independent of how the
//! compiler wrote it. A function runs on symbolic values over all its paths:
//! registers, stack slots and object fields hold a constant, an argument, a
//! word loaded from one of them or nothing known. Lookups compare the calls,
//! stores and results this leaves, never instructions, registers or distances.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

/// Where a function's code and the words behind known addresses come from.
pub(super) trait Source {
    fn function(&self, address: u64) -> Option<Cow<'_, [u8]>>;
    fn word(&self, address: u64, size: usize) -> Option<u64>;
    /// The C++ allocator, whose result is a new object of its own.
    fn allocates(&self, _address: u64) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) enum Root {
    Constant,
    /// Register x0 to x8 as the function received it.
    Argument(u8),
    Stack,
    /// The object an allocator call returned.
    Heap(u32),
    /// x0 or x1 after the call at this instruction, a quarter of its address.
    Result(u32, u8),
    /// A word loaded from memory; see `Flow::origin`.
    Word(u32),
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct Value {
    pub root: Root,
    pub offset: i64,
}

impl Value {
    pub fn constant(value: u64) -> Self {
        Self {
            root: Root::Constant,
            offset: value as i64,
        }
    }
    pub fn argument(index: u8) -> Self {
        Self {
            root: Root::Argument(index),
            offset: 0,
        }
    }
    pub fn result(site: u64, index: u8) -> Self {
        Self {
            root: Root::Result((site / 4) as u32, index),
            offset: 0,
        }
    }
    pub fn add(self, offset: i64) -> Self {
        Self {
            offset: self.offset.wrapping_add(offset),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Word {
    address: Value,
    size: u8,
    /// The last call whose effects are unknown; a word read before it need
    /// not equal the same word read after it.
    since: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Comparison {
    left: Value,
    right: Value,
    /// CMP, CMN or TST.
    kind: u8,
    wide: bool,
}

/// Address, size and value.
type Written = (Value, u8, Option<Value>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct State {
    registers: [Option<Value>; 32],
    vectors: [Option<Value>; 32],
    /// What was written where, in order of address.
    memory: Rc<Vec<Written>>,
    comparison: Option<Comparison>,
    since: u64,
}

impl State {
    pub fn register(&self, index: usize) -> Option<Value> {
        self.registers[index]
    }
    /// Everything written so far.
    pub fn written(&self) -> &[Written] {
        &self.memory
    }
    fn read(&self, index: u32) -> Option<Value> {
        if index == 31 {
            return Some(Value::constant(0));
        }
        self.registers[index as usize]
    }
    fn set(&mut self, index: u32, value: Option<Value>) {
        if index != 31 {
            self.registers[index as usize] = value;
        }
    }
    /// The last thing written over any of these bytes, and its index.
    fn covering(&self, address: Value, size: u8) -> Option<usize> {
        let end = address.add(i64::from(size));
        let index = self
            .memory
            .partition_point(|(at, _, _)| *at < end)
            .checked_sub(1)?;
        let (at, length, _) = self.memory[index];
        (at.root == address.root && at.offset + i64::from(length) > address.offset).then_some(index)
    }
    fn store(&mut self, address: Value, size: u8, value: Option<Value>) {
        while let Some(index) = self.covering(address, size) {
            if self.memory[index] == (address, size, value) {
                return;
            }
            Rc::make_mut(&mut self.memory).remove(index);
        }
        let index = self.memory.partition_point(|(at, _, _)| *at < address);
        Rc::make_mut(&mut self.memory).insert(index, (address, size, value));
    }
    /// Keeps what both paths agree on; true when that is less than before.
    fn merge(&mut self, other: &Self, join: u64) -> bool {
        let mut changed = false;
        for (left, right) in self
            .registers
            .iter_mut()
            .chain(&mut self.vectors)
            .zip(other.registers.iter().chain(&other.vectors))
        {
            if left.is_some() && left != right {
                *left = None;
                changed = true;
            }
        }
        if !Rc::ptr_eq(&self.memory, &other.memory) {
            let mut left = self.memory.iter().peekable();
            let mut merged = Vec::with_capacity(self.memory.len());
            for right in other.memory.iter() {
                while let Some(only) = left.next_if(|only| only.0 < right.0) {
                    merged.push((only.0, only.1, None));
                    changed |= only.2.is_some();
                }
                match left.next_if(|same| same.0 == right.0) {
                    Some(same) => {
                        let value = same.2.filter(|_| same == right);
                        merged.push((same.0, same.1.max(right.1), value));
                        changed |= value != same.2 || right.1 > same.1;
                    }
                    None => {
                        merged.push((right.0, right.1, None));
                        changed = true;
                    }
                }
            }
            for only in left {
                merged.push((only.0, only.1, None));
                changed |= only.2.is_some();
            }
            if changed {
                self.memory = Rc::new(merged);
            }
        }
        if self.comparison.is_some() && self.comparison != other.comparison {
            self.comparison = None;
            changed = true;
        }
        if self.since != other.since && self.since != join {
            self.since = join;
            changed = true;
        }
        changed
    }
}

#[derive(Clone, Debug)]
pub(super) struct Call {
    pub site: u64,
    /// The last call before it that was not followed, 0 if there is none.
    pub after: u64,
    /// How many followed calls lie around it.
    pub depth: usize,
    pub target: Option<Value>,
    /// x0 to x7, then x8, where a returned object goes.
    pub arguments: [Option<Value>; 9],
}

/// What a function did on every path the known values leave open.
#[derive(Clone, Debug, Default)]
pub(super) struct Outcome {
    pub calls: Vec<Call>,
    /// Addresses written outside the function's own stack.
    pub stores: Vec<(Value, u8, Option<Value>)>,
    /// Addresses and sizes a branch or selection was decided by or left open.
    pub tested: BTreeSet<(Value, u8)>,
    /// Those whose contents are compared with a number, and that number.
    pub compared: BTreeSet<(Value, u8, u64)>,
    /// Registers and memory where it returns.
    pub exit: Option<State>,
}

pub(super) struct Flow<'a> {
    source: &'a dyn Source,
    words: RefCell<(Vec<Word>, HashMap<Word, u32>)>,
    assumed: HashMap<Value, u64>,
    heap: HashMap<(u64, u64), u32>,
    budget: usize,
}

const RETURN: u32 = 0xd65f_03c0;

fn signed(value: u32, bits: u32) -> i64 {
    i64::from(((value << (32 - bits)) as i32) >> (32 - bits))
}

pub(super) fn branch_target(word: u32, address: u64) -> Option<u64> {
    (word & 0x7c00_0000 == 0x1400_0000)
        .then(|| address.wrapping_add_signed(signed(word & 0x03ff_ffff, 26) * 4))
}

pub(super) fn conditional_target(word: u32, address: u64) -> Option<u64> {
    let delta = if word & 0xff00_0010 == 0x5400_0000 || word & 0x7e00_0000 == 0x3400_0000 {
        signed((word >> 5) & 0x7ffff, 19)
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        signed((word >> 5) & 0x3fff, 14)
    } else {
        return None;
    };
    Some(address.wrapping_add_signed(delta * 4))
}

/// Whether the program stops at this instruction.
pub(super) fn traps(word: u32) -> bool {
    word & 0xffe0_001f == 0xd420_0000 || word >> 16 == 0
}

/// The page an ADRP names.
pub(super) fn page(word: u32, address: u64) -> Option<u64> {
    (word & 0x9f00_0000 == 0x9000_0000).then(|| {
        let pages = signed((((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3), 21);
        (address & !0xfff).wrapping_add_signed(pages << 12)
    })
}

fn logical_immediate(word: u32) -> Option<u64> {
    let (n, r, s) = ((word >> 22) & 1, (word >> 16) & 63, (word >> 10) & 63);
    let length = 31 - ((n << 6) | (!s & 63)).leading_zeros();
    let size = 1u32 << length;
    let (s, r) = (s & (size - 1), r & (size - 1));
    if s == size - 1 {
        return None;
    }
    let mask = if size == 64 {
        u64::MAX
    } else {
        (1 << size) - 1
    };
    let ones = (1u64 << (s + 1)) - 1;
    let element = if r == 0 {
        ones
    } else {
        ((ones >> r) | (ones << (size - r))) & mask
    };
    Some((0..64 / size).fold(0, |all, copy| all | element << (copy * size)))
}

impl<'a> Flow<'a> {
    pub fn new(source: &'a dyn Source) -> Self {
        Self {
            source,
            words: RefCell::default(),
            assumed: HashMap::new(),
            heap: HashMap::new(),
            budget: 200_000,
        }
    }

    /// Runs the function as if the word at this address held this value.
    pub fn assume(mut self, address: Value, value: u64) -> Self {
        self.assumed.insert(address, value);
        self
    }

    /// Gives up on a function that takes more steps than this.
    pub fn within(mut self, steps: usize) -> Self {
        self.budget = steps;
        self
    }

    /// The address a loaded word came from.
    pub fn origin(&self, value: Value) -> Option<Value> {
        match value.root {
            Root::Word(index) if value.offset == 0 => {
                Some(self.words.borrow().0[index as usize].address)
            }
            _ => None,
        }
    }

    /// The address and size a value was loaded with.
    pub fn source_of(&self, value: Value) -> Option<(Value, u8)> {
        let address = self.origin(value)?;
        let Root::Word(index) = value.root else {
            return None;
        };
        Some((address, self.words.borrow().0[index as usize].size))
    }

    /// The object whose method table a call went through, and the slot.
    pub fn slot(&self, target: Value) -> Option<(Value, i64)> {
        let slot = self.origin(target)?;
        let object = self.origin(Value { offset: 0, ..slot })?;
        Some((object, slot.offset))
    }

    /// The number a value stands for, where the running state or file has it.
    pub fn known(&self, value: Value) -> Option<u64> {
        match value.root {
            Root::Constant => Some(value.offset as u64),
            Root::Word(index) => {
                let word = self.words.borrow().0[index as usize];
                let number = match self.assumed.get(&word.address) {
                    Some(number) => *number,
                    None => self
                        .source
                        .word(self.known(word.address)?, usize::from(word.size))?,
                };
                Some(number.wrapping_add_signed(value.offset))
            }
            _ => None,
        }
    }

    pub fn load(&self, state: &State, address: Value, size: u8) -> Option<Value> {
        if let Some(index) = state.covering(address, size) {
            let (at, length, value) = state.memory[index];
            let within = address.offset - at.offset;
            let value = value?;
            if at == address && length == size {
                return Some(value);
            }
            if within < 0 || within + i64::from(size) > i64::from(length) {
                return None;
            }
            return match value.root {
                Root::Constant if value.offset == 0 => Some(value),
                Root::Constant if within < 8 && size <= 8 => {
                    let shifted = value.offset as u64 >> (within * 8);
                    let mask = u64::MAX >> (64 - u32::from(size) * 8);
                    Some(Value::constant(shifted & mask))
                }
                Root::Word(index) if value.offset == 0 => {
                    let word = self.words.borrow().0[index as usize];
                    Some(self.word(Word {
                        address: word.address.add(within),
                        size,
                        ..word
                    }))
                }
                _ => None,
            };
        }
        Some(self.word(Word {
            address,
            size,
            since: if address.root == Root::Constant {
                0
            } else {
                state.since
            },
        }))
    }

    fn word(&self, word: Word) -> Value {
        let (list, index) = &mut *self.words.borrow_mut();
        let index = *index.entry(word).or_insert_with(|| {
            list.push(word);
            list.len() as u32 - 1
        });
        Value {
            root: Root::Word(index),
            offset: 0,
        }
    }

    /// Runs a function. `follow` sees every call and decides which direct or
    /// known ones are run as part of it; the others may do anything to the
    /// registers they own.
    pub fn run(
        &mut self,
        entry: u64,
        arguments: &[(usize, Value)],
        follow: &mut dyn FnMut(&Self, &Call, &State) -> bool,
    ) -> Option<Outcome> {
        let mut registers = [None; 32];
        for (index, register) in registers[..9].iter_mut().enumerate() {
            *register = Some(Value::argument(index as u8));
        }
        registers[31] = Some(Value {
            root: Root::Stack,
            offset: 0,
        });
        for (index, value) in arguments {
            registers[*index] = Some(*value);
        }
        let state = State {
            registers,
            vectors: [None; 32],
            memory: Rc::default(),
            comparison: None,
            since: 0,
        };
        self.function(entry, state, 0, follow)
    }

    fn function(
        &mut self,
        entry: u64,
        initial: State,
        depth: usize,
        follow: &mut dyn FnMut(&Self, &Call, &State) -> bool,
    ) -> Option<Outcome> {
        let source = self.source;
        let code = source.function(entry)?;
        let words = code.as_chunks::<4>().0;
        let within = |address: u64| {
            address
                .checked_sub(entry)
                .is_some_and(|offset| offset < code.len() as u64 && offset % 4 == 0)
        };
        let mut starts = BTreeSet::from([entry]);
        for (index, word) in words.iter().enumerate() {
            let address = entry + index as u64 * 4;
            let word = u32::from_le_bytes(*word);
            let conditional = conditional_target(word, address);
            starts.extend(conditional.filter(|target| within(*target)));
            if conditional.is_some() {
                starts.insert(address + 4);
            }
            starts.extend(
                branch_target(word, address)
                    .filter(|target| word >> 31 == 0 && *target != address && within(*target)),
            );
        }
        let saved: Vec<_> = (18..32).map(|index| initial.registers[index]).collect();
        let mut states = BTreeMap::from([(entry, initial)]);
        let mut pending = BTreeSet::from([entry]);
        let mut blocks: BTreeMap<u64, Outcome> = BTreeMap::new();
        while let Some(start) = pending.pop_first() {
            let mut state = states[&start].clone();
            let mut outcome = Outcome::default();
            let mut address = start;
            let mut next = Vec::new();
            while within(address) {
                self.budget = self.budget.checked_sub(1)?;
                let word = u32::from_le_bytes(words[((address - entry) / 4) as usize]);
                let jump = branch_target(word, address);
                if word & 0xffff_fc1f == RETURN & 0xffff_fc1f {
                    outcome.exit = Some(state);
                    break;
                } else if traps(word) {
                    break;
                } else if let Some(target) =
                    jump.filter(|target| word >> 31 == 0 && within(*target))
                {
                    next.push((target, state));
                    break;
                } else if jump.is_some() || word & 0xff9f_fc1f == 0xd61f_0000 {
                    let tail = if jump.is_some() {
                        word >> 31 == 0
                    } else {
                        word & 0xffff_fc1f == 0xd61f_0000
                    };
                    let target = match jump {
                        Some(target) => Some(Value::constant(target)),
                        None => state.registers[((word >> 5) & 31) as usize],
                    };
                    let returned =
                        self.call(address, target, state, depth, &mut outcome, follow)?;
                    let Some(after) = returned else { break };
                    state = after;
                    if tail {
                        outcome.exit = Some(state);
                        break;
                    }
                } else if let Some(target) = conditional_target(word, address) {
                    match self.taken(word, &state, &mut outcome.tested) {
                        Some(true) => next.push((target, state)),
                        Some(false) => next.push((address + 4, state)),
                        None => {
                            next.push((target, state.clone()));
                            next.push((address + 4, state));
                        }
                    }
                    break;
                } else {
                    self.step(word, address, &mut state, &mut outcome);
                }
                address += 4;
                if starts.contains(&address) {
                    next.push((address, state));
                    break;
                }
            }
            blocks.insert(start, outcome);
            for (target, state) in next {
                if !within(target) {
                    return None;
                }
                let changed = match states.get_mut(&target) {
                    Some(existing) => existing.merge(&state, target),
                    None => {
                        states.insert(target, state);
                        true
                    }
                };
                if changed {
                    pending.insert(target);
                }
            }
        }
        let mut result = Outcome::default();
        for (_, block) in blocks {
            result.calls.extend(block.calls);
            result.stores.extend(block.stores);
            result.tested.extend(block.tested);
            result.compared.extend(block.compared);
            if let Some(mut state) = block.exit {
                // The ABI gives these back whatever the epilogue looks like.
                state.registers[18..].copy_from_slice(&saved);
                match &mut result.exit {
                    Some(exit) => {
                        exit.merge(&state, entry);
                    }
                    None => result.exit = Some(state),
                }
            }
        }
        Some(result)
    }

    /// The state after a call, or nothing when it does not return.
    #[allow(clippy::option_option)]
    fn call(
        &mut self,
        site: u64,
        target: Option<Value>,
        mut state: State,
        depth: usize,
        outcome: &mut Outcome,
        follow: &mut dyn FnMut(&Self, &Call, &State) -> bool,
    ) -> Option<Option<State>> {
        let mut arguments = [None; 9];
        arguments.copy_from_slice(&state.registers[..9]);
        let address = target.and_then(|target| self.known(target));
        let call = Call {
            site,
            after: state.since,
            depth,
            target,
            arguments,
        };
        if follow(self, &call, &state)
            && depth < 12
            && let Some(address) = address
            && !self.source.allocates(address)
            && let Some(followed) = self.function(address, state.clone(), depth + 1, follow)
        {
            outcome.calls.push(call);
            outcome.calls.extend(followed.calls);
            outcome.stores.extend(followed.stores);
            outcome.tested.extend(followed.tested);
            outcome.compared.extend(followed.compared);
            return Some(followed.exit);
        }
        let allocated = address.is_some_and(|address| self.source.allocates(address));
        for index in 0..18 {
            state.registers[index] = None;
        }
        state.vectors = [None; 32];
        state.comparison = None;
        if allocated {
            let key = (site, state.registers[31].map_or(0, |sp| sp.offset as u64));
            let count = self.heap.len() as u32;
            state.registers[0] = Some(Value {
                root: Root::Heap(*self.heap.entry(key).or_insert(count)),
                offset: 0,
            });
        } else {
            state.since = site;
            for index in 0..2 {
                state.registers[usize::from(index)] = Some(Value::result(site, index));
            }
            // What a callee gets a pointer to may hold anything afterwards.
            let lost = |pointer: &Value, (at, _, value): &Written| {
                at.root == Root::Stack
                    && at.offset >= pointer.offset
                    && value.is_none_or(|value| value.root == Root::Constant)
            };
            for pointer in call.arguments.iter().flatten() {
                if pointer.root == Root::Stack
                    && state.memory.iter().any(|written| lost(pointer, written))
                {
                    Rc::make_mut(&mut state.memory).retain(|written| !lost(pointer, written));
                }
            }
        }
        outcome.calls.push(call);
        Some(Some(state))
    }

    fn differs(&self, left: Value, right: Value) -> Option<bool> {
        if left == right {
            return Some(false);
        }
        if let (Some(left), Some(right)) = (self.known(left), self.known(right)) {
            return Some(left != right);
        }
        // An object of this function's own is neither null nor one it was given.
        let own = |value: Value| matches!(value.root, Root::Stack | Root::Heap(_));
        let given = |value: Value| matches!(value.root, Root::Argument(_) | Root::Constant);
        let null = Value::constant(0);
        (left.root == right.root
            || own(left) && (own(right) || given(right))
            || own(right) && given(left)
            || left == Value::argument(0) && right == null
            || right == Value::argument(0) && left == null)
            .then_some(true)
    }

    fn condition(&self, state: &State, condition: u32) -> Option<bool> {
        let Comparison {
            left,
            right,
            kind,
            wide,
        } = state.comparison?;
        if condition >> 1 == 7 {
            return Some(true);
        }
        let holds = if kind == 0 && condition >> 1 == 0 {
            !self.differs(left, right)?
        } else {
            let (left, right) = (self.known(left)?, self.known(right)?);
            let bits = if wide { 64 } else { 32 };
            let mask = u64::MAX >> (64 - bits);
            let (left, right) = (left & mask, right & mask);
            let result = match kind {
                0 => left.wrapping_sub(right),
                1 => left.wrapping_add(right),
                _ => left & right,
            } & mask;
            let sign = |value: u64| value >> (bits - 1) & 1 != 0;
            let (negative, zero) = (sign(result), result == 0);
            let (carry, overflow) = match kind {
                0 => (
                    left >= right,
                    sign(left) != sign(right) && sign(left) != negative,
                ),
                1 => (
                    result < left,
                    sign(left) == sign(right) && sign(left) != negative,
                ),
                _ => (false, false),
            };
            match condition >> 1 {
                0 => zero,
                1 => carry,
                2 => negative,
                3 => overflow,
                4 => carry && !zero,
                5 => negative == overflow,
                _ => negative == overflow && !zero,
            }
        };
        Some(holds != (condition & 1 != 0))
    }

    fn taken(&self, word: u32, state: &State, tested: &mut BTreeSet<(Value, u8)>) -> Option<bool> {
        if word & 0xff00_0010 == 0x5400_0000 {
            if let Some(comparison) = state.comparison {
                self.test(comparison.left, tested);
                self.test(comparison.right, tested);
            }
            return self.condition(state, word & 15);
        }
        let value = state.read(word & 31)?;
        self.test(value, tested);
        let set = word & (1 << 24) != 0;
        if word & 0x7e00_0000 == 0x3400_0000 {
            let mask = if word >> 31 == 0 {
                u64::from(u32::MAX)
            } else {
                u64::MAX
            };
            return match self.known(value) {
                Some(number) => Some((number & mask != 0) == set),
                None => Some(self.differs(value, Value::constant(0))? == set),
            };
        }
        let bit = ((word >> 19) & 31) | ((word >> 26) & 32);
        Some((self.known(value)? >> bit & 1 != 0) == set)
    }

    fn test(&self, value: Value, tested: &mut BTreeSet<(Value, u8)>) {
        match value.root {
            Root::Word(index) if value.offset == 0 => {
                let word = self.words.borrow().0[index as usize];
                tested.insert((word.address, word.size));
            }
            Root::Argument(_) => {
                tested.insert((value, 8));
            }
            _ => {}
        }
    }

    fn binary(
        &self,
        left: Option<Value>,
        right: Option<Value>,
        operation: impl Fn(u64, u64) -> u64,
    ) -> Option<Value> {
        Some(Value::constant(operation(
            self.known(left?)?,
            self.known(right?)?,
        )))
    }

    fn sum(&self, left: Option<Value>, right: Option<Value>, subtract: bool) -> Option<Value> {
        let (left, right) = (left?, right?);
        if let Some(right) = self.known(right) {
            let right = right as i64;
            return Some(left.add(if subtract {
                right.wrapping_neg()
            } else {
                right
            }));
        }
        if subtract {
            return None;
        }
        Some(right.add(self.known(left)? as i64))
    }

    fn step(&mut self, word: u32, address: u64, state: &mut State, outcome: &mut Outcome) {
        let (dst, base, other) = (word & 31, (word >> 5) & 31, (word >> 16) & 31);
        let wide = word >> 31 != 0;
        let narrow = |value: u64| {
            if wide {
                value
            } else {
                value & u64::from(u32::MAX)
            }
        };
        match word >> 25 & 15 {
            0b1000 | 0b1001 => {
                let value = match word >> 23 & 7 {
                    0 | 1 => Some(Value::constant(match page(word, address) {
                        Some(page) => page,
                        None => {
                            let offset =
                                signed((((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3), 21);
                            address.wrapping_add_signed(offset)
                        }
                    })),
                    2 => {
                        let right = Value::constant(
                            u64::from((word >> 10) & 4095)
                                << if word & (1 << 22) != 0 { 12 } else { 0 },
                        );
                        let left = state.registers[base as usize];
                        let subtract = word & (1 << 30) != 0;
                        let result = self.sum(left, Some(right), subtract);
                        if word & (1 << 29) != 0 {
                            if let Some((at, size)) = left.and_then(|left| self.source_of(left)) {
                                outcome.compared.insert((at, size, right.offset as u64));
                            }
                            state.comparison = left.map(|left| Comparison {
                                left,
                                right,
                                kind: u8::from(!subtract),
                                wide,
                            });
                            state.set(dst, result);
                        } else {
                            state.registers[dst as usize] = result;
                        }
                        return;
                    }
                    4 => {
                        let right = logical_immediate(word).map(Value::constant);
                        let left = state.read(base);
                        if word >> 29 & 3 == 3 {
                            state.comparison = left.zip(right).map(|(left, right)| Comparison {
                                left,
                                right,
                                kind: 2,
                                wide,
                            });
                        }
                        let result = self.binary(left, right, |left, right| {
                            narrow(match word >> 29 & 3 {
                                1 => left | right,
                                2 => left ^ right,
                                _ => left & right,
                            })
                        });
                        if word >> 29 & 3 == 3 {
                            state.set(dst, result);
                        } else {
                            state.registers[dst as usize] = result;
                        }
                        return;
                    }
                    5 => {
                        let shift = (word >> 21 & 3) * 16;
                        let part = u64::from((word >> 5) & 0xffff) << shift;
                        match word >> 29 & 3 {
                            0 => Some(Value::constant(narrow(!part))),
                            2 => Some(Value::constant(part)),
                            _ => self.binary(
                                state.read(dst),
                                Some(Value::constant(part)),
                                |old, part| old & !(0xffff << shift) | part,
                            ),
                        }
                    }
                    6 => self.bitfield(word, state.read(base)),
                    _ => None,
                };
                state.set(dst, value);
            }
            0b0101 | 0b1101 => {
                let value = self.register_data(word, state);
                state.set(dst, value);
            }
            0b0111 | 0b1111 => {
                if word & 0x5f20_fc00 == 0x1e20_0000 && !matches!(word >> 16 & 7, 2 | 3 | 7)
                    || word & 0xbfe0_ec00 == 0x0e00_2c00
                {
                    state.set(dst, None);
                } else if word & 0x9ff8_fc00 == 0x0f00_e400 && word & 0x0007_03e0 == 0 {
                    state.vectors[dst as usize] = Some(Value::constant(0));
                } else if word & 0xbfe0_fc00 == 0x0ea0_1c00 && base == other {
                    state.vectors[dst as usize] = state.vectors[base as usize];
                } else {
                    state.vectors[dst as usize] = None;
                }
            }
            code if code & 0b0101 == 0b0100 => self.memory(word, address, state, outcome),
            _ if word & 0xfff0_0000 == 0xd530_0000 => state.set(dst, None),
            _ => {}
        }
    }

    fn bitfield(&self, word: u32, value: Option<Value>) -> Option<Value> {
        let wide = word >> 31 != 0;
        let bits = if wide { 64 } else { 32 };
        let (rotate, last) = (word >> 16 & 63, word >> 10 & 63);
        let kind = word >> 29 & 3;
        if rotate == 0 && last == 31 && matches!(kind, 0 | 2) && self.known(value?).is_none() {
            // UXTW and SXTW hand an int on unchanged.
            return value;
        }
        let number = self.known(value?)? & u64::MAX >> (64 - bits);
        let (field, width, at) = if last >= rotate {
            (number >> rotate, last - rotate + 1, 0)
        } else {
            (number, last + 1, bits - rotate)
        };
        let field = field & u64::MAX >> (64 - width);
        let field = match kind {
            0 if field >> (width - 1) & 1 != 0 && width < 64 => field | u64::MAX << width,
            1 => return None,
            _ => field,
        };
        Some(Value::constant(field << at & u64::MAX >> (64 - bits)))
    }

    fn register_data(&self, word: u32, state: &mut State) -> Option<Value> {
        let (base, other) = ((word >> 5) & 31, (word >> 16) & 31);
        let wide = word >> 31 != 0;
        let mask = if wide { u64::MAX } else { u64::from(u32::MAX) };
        let shifted = |value: Option<Value>, kind: u32, amount: u32| {
            if amount == 0 && kind != 3 {
                return value;
            }
            let number = self.known(value?)? & mask;
            Some(Value::constant(
                match kind {
                    0 => number << amount,
                    1 => number >> amount,
                    2 if wide => ((number as i64) >> amount) as u64,
                    2 => ((number as i32) >> amount) as u64,
                    _ => return None,
                } & mask,
            ))
        };
        if word & 0x1f00_0000 == 0x0a00_0000 {
            let right = shifted(state.read(other), word >> 22 & 3, word >> 10 & 63);
            let left = state.read(base);
            let invert = word & (1 << 21) != 0;
            let kind = word >> 29 & 3;
            if kind == 1 && !invert && base == 31 {
                return right;
            }
            if kind == 1 && !invert && right == Some(Value::constant(0)) {
                return left;
            }
            if kind == 3 {
                state.comparison =
                    left.zip(right)
                        .filter(|_| !invert)
                        .map(|(left, right)| Comparison {
                            left,
                            right,
                            kind: 2,
                            wide,
                        });
            }
            return self.binary(left, right, |left, right| {
                let right = if invert { !right } else { right };
                mask & match kind {
                    1 => left | right,
                    2 => left ^ right,
                    _ => left & right,
                }
            });
        }
        if word & 0x1f00_0000 == 0x0b00_0000 {
            let extended = word & (1 << 21) != 0;
            let (left, right) = if extended {
                let number = state.read(other).and_then(|value| {
                    let option = word >> 13 & 7;
                    match self.known(value) {
                        Some(number) => {
                            let bits = 8 << (option & 3);
                            let low = number & u64::MAX >> (64 - bits);
                            let whole = if option & 4 != 0 && bits < 64 && low >> (bits - 1) != 0 {
                                low | u64::MAX << bits
                            } else {
                                low
                            };
                            Some(Value::constant(whole << (word >> 10 & 7)))
                        }
                        None => (option & 3 == 3 && word >> 10 & 7 == 0).then_some(value),
                    }
                });
                (state.registers[base as usize], number)
            } else {
                (
                    state.read(base),
                    shifted(state.read(other), word >> 22 & 3, word >> 10 & 63),
                )
            };
            let subtract = word & (1 << 30) != 0;
            if word & (1 << 29) != 0 {
                state.comparison = left.zip(right).map(|(left, right)| Comparison {
                    left,
                    right,
                    kind: u8::from(!subtract),
                    wide,
                });
            }
            let result = self.sum(left, right, subtract);
            if extended && word & (1 << 29) == 0 && word & 31 == 31 {
                state.registers[31] = result;
            }
            return result;
        }
        if word & 0x1fe0_0000 == 0x1a80_0000 {
            let (left, right) = (state.read(base), state.read(other));
            let plain = word & 0x4000_0400 == 0;
            let taken = if word >> 12 & 14 == 14 {
                Some(true)
            } else {
                self.condition(state, word >> 12 & 15)
            };
            return match taken {
                Some(true) => left,
                Some(false) if plain => right,
                Some(false) => {
                    let number = self.known(right?)?;
                    Some(Value::constant(
                        mask & match (word >> 30 & 1, word >> 10 & 1) {
                            (0, _) => number.wrapping_add(1),
                            (_, 0) => !number,
                            _ => number.wrapping_neg(),
                        },
                    ))
                }
                None if plain && left == right => left,
                None => None,
            };
        }
        if word & 0x1fe0_0000 == 0x1a40_0000 {
            // CCMP: known only where the first condition is.
            let holds = self.condition(state, word >> 12 & 15);
            let right = if word & (1 << 11) != 0 {
                Some(Value::constant(u64::from(other)))
            } else {
                state.read(other)
            };
            state.comparison = match holds {
                Some(true) => state.read(base).zip(right).map(|(left, right)| Comparison {
                    left,
                    right,
                    kind: u8::from(word & (1 << 30) == 0),
                    wide,
                }),
                _ => None,
            };
            return None;
        }
        if word & 0x1fe0_8000 == 0x1b00_0000 && word >> 10 & 31 == 31 {
            return self.binary(state.read(base), state.read(other), |left, right| {
                left.wrapping_mul(right) & mask
            });
        }
        None
    }

    fn memory(&mut self, word: u32, address: u64, state: &mut State, outcome: &mut Outcome) {
        let (dst, base) = (word & 31, (word >> 5) & 31);
        let vector = word & (1 << 26) != 0;
        if word & 0x3a00_0000 == 0x2800_0000 {
            let size: u8 = if vector {
                4 << (word >> 30)
            } else if word >> 31 != 0 {
                8
            } else {
                4
            };
            let offset = signed(word >> 15 & 127, 7) * i64::from(size);
            let mode = word >> 23 & 3;
            let at = state.registers[base as usize];
            let first = at.map(|at| at.add(if mode == 1 { 0 } else { offset }));
            let second = first.map(|at| at.add(i64::from(size)));
            let load = word & (1 << 22) != 0;
            self.access(dst, first, size, vector, load, state, outcome);
            self.access(word >> 10 & 31, second, size, vector, load, state, outcome);
            if mode & 1 != 0 {
                state.registers[base as usize] = at.map(|at| at.add(offset));
            }
            return;
        }
        if word & 0x3b00_0000 == 0x1800_0000 {
            let at = address.wrapping_add_signed(signed(word >> 5 & 0x7ffff, 19) * 4);
            let size = if word >> 30 & 1 != 0 { 8 } else { 4 };
            self.access(
                dst,
                Some(Value::constant(at)),
                size,
                vector,
                true,
                state,
                outcome,
            );
            return;
        }
        if word & 0x3fff_fc00 == 0x08df_fc00 {
            let at = state.registers[base as usize];
            self.access(dst, at, 1 << (word >> 30), false, true, state, outcome);
            return;
        }
        if word & 0x3a00_0000 != 0x3800_0000 {
            // Other exclusive and ordered accesses and vector structures.
            if !vector {
                state.set(dst, None);
                state.set(word >> 16 & 31, None);
            }
            return;
        }
        let operation = word >> 22 & 3;
        let size: u8 = if vector && operation & 2 != 0 {
            16
        } else {
            1 << (word >> 30)
        };
        let at = state.registers[base as usize];
        let mode = word >> 10 & 3;
        let mut advance = None;
        let target = if word & (1 << 24) != 0 {
            at.map(|at| at.add(i64::from(word >> 10 & 4095) * i64::from(size)))
        } else if word & (1 << 21) != 0 {
            if mode != 2 {
                // Atomic read-modify-write.
                if !vector {
                    state.set(dst, None);
                }
                if let Some(at) = at {
                    state.store(at, size, None);
                }
                return;
            }
            let shift = if word & (1 << 12) != 0 {
                size.trailing_zeros()
            } else {
                0
            };
            let index = state
                .read(word >> 16 & 31)
                .and_then(|index| self.known(index))
                .map(|index| match word >> 13 & 7 {
                    2 => index & u64::from(u32::MAX),
                    6 => index as i32 as u64,
                    _ => index,
                });
            at.zip(index)
                .map(|(at, index)| at.add((index << shift) as i64))
        } else {
            let offset = signed(word >> 12 & 511, 9);
            if mode & 1 != 0 {
                advance = Some(offset);
            }
            at.map(|at| at.add(if mode == 1 { 0 } else { offset }))
        };
        let load = if vector {
            operation & 1 != 0
        } else {
            operation != 0
        };
        self.access(dst, target, size, vector, load, state, outcome);
        if let Some(offset) = advance {
            state.registers[base as usize] = at.map(|at| at.add(offset));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn access(
        &mut self,
        register: u32,
        address: Option<Value>,
        size: u8,
        vector: bool,
        load: bool,
        state: &mut State,
        outcome: &mut Outcome,
    ) {
        if load {
            let value = address.and_then(|address| self.load(state, address, size));
            if vector {
                state.vectors[register as usize] = value;
            } else {
                state.set(register, value);
            }
            return;
        }
        let value = if vector {
            state.vectors[register as usize]
        } else {
            state.read(register)
        };
        if let Some(address) = address {
            state.store(address, size, value);
            if address.root != Root::Stack {
                outcome.stores.push((address, size, value));
            }
        }
    }
}

/// The instructions the synthetic code of tests is written with.
#[cfg(test)]
pub(super) mod assembly {
    pub const RET: u32 = super::RETURN;
    pub const SP: u32 = 31;
    pub const ZERO: u32 = 31;

    pub fn mov(to: u32, from: u32) -> u32 {
        0xaa00_03e0 | from << 16 | to
    }
    pub fn set(to: u32, value: u32) -> u32 {
        0xd280_0000 | value << 5 | to
    }
    pub fn add(to: u32, from: u32, value: u32) -> u32 {
        0x9100_0000 | value << 10 | from << 5 | to
    }
    pub fn sub(to: u32, from: u32, value: u32) -> u32 {
        add(to, from, value) | 1 << 30
    }
    /// Clears the three low bits.
    pub fn untag(to: u32, from: u32) -> u32 {
        0x927d_f000 | from << 5 | to
    }
    pub fn load(to: u32, at: u32, offset: u32) -> u32 {
        0xf940_0000 | (offset / 8) << 10 | at << 5 | to
    }
    pub fn store(from: u32, at: u32, offset: u32) -> u32 {
        0xf900_0000 | (offset / 8) << 10 | at << 5 | from
    }
    pub fn load_byte(to: u32, at: u32, offset: u32) -> u32 {
        0x3940_0000 | offset << 10 | at << 5 | to
    }
    pub fn store_byte(from: u32, at: u32, offset: u32) -> u32 {
        0x3900_0000 | offset << 10 | at << 5 | from
    }
    pub fn call_register(register: u32) -> u32 {
        0xd63f_0000 | register << 5
    }
    pub fn jump_register(register: u32) -> u32 {
        0xd61f_0000 | register << 5
    }
    /// Skips this many instructions when a register is zero, or is not.
    pub fn skip_zero(register: u32, count: u32) -> u32 {
        0xb400_0000 | (count + 1) << 5 | register
    }
    pub fn skip_nonzero(register: u32, count: u32) -> u32 {
        skip_zero(register, count) | 1 << 24
    }
    pub fn jump(at: u64, to: u64) -> u32 {
        0x1400_0000 | (to.wrapping_sub(at) / 4) as u32 & 0x03ff_ffff
    }
    pub fn call(at: u64, to: u64) -> u32 {
        jump(at, to) | 1 << 31
    }
    pub fn address(register: u32, at: u64, of: u64) -> [u32; 2] {
        let pages = ((of >> 12).wrapping_sub(at >> 12)) as u32;
        [
            0x9000_0000 | (pages & 3) << 29 | (pages >> 2 & 0x7ffff) << 5 | register,
            add(register, register, of as u32 & 0xfff),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::assembly::*;
    use super::*;

    struct Code(HashMap<u64, Vec<u8>>);

    impl Source for Code {
        fn function(&self, address: u64) -> Option<Cow<'_, [u8]>> {
            self.0.get(&address).map(|code| Cow::Borrowed(&code[..]))
        }
        fn word(&self, _address: u64, _size: usize) -> Option<u64> {
            None
        }
    }

    fn run(functions: &[&[u32]]) -> Outcome {
        let code = Code(
            (0..)
                .step_by(0x100)
                .zip(functions)
                .map(|(at, words)| {
                    (
                        at,
                        words.iter().flat_map(|word| word.to_le_bytes()).collect(),
                    )
                })
                .collect(),
        );
        Flow::new(&code).run(0, &[], &mut |_, _, _| true).unwrap()
    }

    /// The third argument reaches a call as its first one and the call's
    /// result is returned, however the compiler keeps them meanwhile.
    #[test]
    fn arguments_and_results_are_followed_through_any_registers_and_frames() {
        let unknown = 0x9000;
        for (form, functions) in [
            (
                "moved",
                vec![vec![mov(9, 2), mov(0, 9), call(8, unknown), RET]],
            ),
            (
                "saved on the stack",
                vec![vec![
                    sub(SP, SP, 32),
                    store(2, SP, 24),
                    mov(2, ZERO),
                    load(0, SP, 24),
                    call(16, unknown),
                    add(SP, SP, 32),
                    RET,
                ]],
            ),
            ("tail call", vec![vec![mov(0, 2), jump(4, unknown)]]),
            (
                "through another function",
                vec![
                    vec![mov(1, 2), call(4, 0x100), RET],
                    vec![mov(0, 1), jump(0x104, unknown)],
                ],
            ),
            (
                "the same on both paths",
                vec![vec![
                    skip_zero(1, 2),
                    mov(0, 2),
                    jump(8, 16),
                    mov(0, 2),
                    call(16, unknown),
                    RET,
                ]],
            ),
        ] {
            let functions = functions.iter().map(Vec::as_slice).collect::<Vec<_>>();
            let outcome = run(&functions);
            let call = outcome.calls.last().unwrap();
            assert_eq!(call.target, Some(Value::constant(unknown)), "{form}");
            assert_eq!(call.arguments[0], Some(Value::argument(2)), "{form}");
            assert_eq!(
                outcome.exit.unwrap().register(0),
                Some(Value::result(call.site, 0)),
                "{form}"
            );
        }
        for (form, function) in [
            (
                "one path passes another",
                vec![
                    mov(0, 2),
                    skip_zero(1, 1),
                    mov(0, 1),
                    call(12, unknown),
                    RET,
                ],
            ),
            (
                "lost over a call",
                vec![
                    mov(9, 2),
                    call(4, unknown),
                    mov(0, 9),
                    call(12, unknown),
                    RET,
                ],
            ),
            (
                "partly overwritten",
                vec![
                    sub(SP, SP, 32),
                    store(2, SP, 24),
                    store_byte(ZERO, SP, 25),
                    load(0, SP, 24),
                    call(16, unknown),
                    RET,
                ],
            ),
        ] {
            let outcome = run(&[&function]);
            assert_eq!(outcome.calls.last().unwrap().arguments[0], None, "{form}");
        }
    }

    #[test]
    fn loops_end_and_keep_only_what_every_round_agrees_on() {
        let outcome = run(&[&[
            mov(9, 1),
            add(9, 9, 8),
            store(2, 0, 16),
            skip_zero(9, 1),
            jump(16, 4),
            RET,
        ]]);
        let exit = outcome.exit.unwrap();
        assert_eq!(exit.register(9), None);
        assert_eq!(exit.register(1), Some(Value::argument(1)));
        assert_eq!(
            exit.written(),
            [(Value::argument(0).add(16), 8, Some(Value::argument(2)))]
        );
    }
}
