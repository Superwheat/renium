//! Follows arguments, fields and results through x86-64 code. What it reports
//! does not depend on the registers, stack slots, order or distances the
//! compiler picked, so a detector asks what a function does, not how it reads.
use iced_x86::{
    ConditionCode, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory,
    Mnemonic, OpAccess, OpKind, Register,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

const MAX_INSTRUCTIONS: usize = 40_000;
const MAX_STEPS: usize = 4_000_000;
const MAX_DEPTH: usize = 8;
const RETURN_ADDRESS: i64 = 8;
const HOME: i64 = 0x20;
const SAVED: [Register; 8] = [
    Register::RBX,
    Register::RBP,
    Register::RSI,
    Register::RDI,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];
/// How many different values a place is known to hold one of.
const CHOICES: usize = 4;

/// What a register or memory cell holds. Two equal values are the same value.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Value {
    /// A number, or an address inside the image.
    Const(u64),
    /// An address in the traced function's frame, from its entry stack pointer.
    Frame(i64),
    /// The numbered argument of the traced function.
    Argument(usize),
    /// What the call at this address returned.
    Result(u64),
    /// Something this place made that is not followed further.
    Opaque(u64, u32),
    /// What an address holds where paths that left different values there meet.
    Met(u64, Rc<Value>),
    /// One of a few values, where paths that computed them meet.
    Either(Rc<BTreeSet<Value>>),
    Offset(Rc<Value>, i64),
    Sum(Rc<Value>, Rc<Value>),
    /// A value with only these bits left.
    Masked(Rc<Value>, u64),
    /// The contents, this many bytes wide, at an address.
    Load(Rc<Value>, usize),
}

impl Value {
    pub(crate) fn plus(&self, by: i64) -> Self {
        match self {
            Self::Const(value) => Self::Const(value.wrapping_add_signed(by)),
            Self::Frame(at) => Self::Frame(at.wrapping_add(by)),
            Self::Offset(base, at) => match at.wrapping_add(by) {
                0 => (**base).clone(),
                at => Self::Offset(base.clone(), at),
            },
            _ if by == 0 => self.clone(),
            Self::Either(values) => {
                Self::Either(Rc::new(values.iter().map(|value| value.plus(by)).collect()))
            }
            _ => Self::Offset(Rc::new(self.clone()), by),
        }
    }

    /// The sum of two values, the same whichever comes first.
    pub(crate) fn add(&self, other: &Self) -> Self {
        let ((left, by), (right, from)) = (self.split(), other.split());
        match (&left, &right) {
            (Self::Const(_), _) => other.plus(by),
            (_, Self::Const(_)) => self.plus(from),
            _ => {
                let (first, second) = (left.clone().min(right.clone()), left.max(right));
                Self::Sum(Rc::new(first), Rc::new(second)).plus(by.wrapping_add(from))
            }
        }
    }

    /// Every value this may be.
    pub(crate) fn choices(&self) -> impl Iterator<Item = &Self> {
        let (one, several) = match self {
            Self::Either(values) => (None, Some(values.iter())),
            value => (Some(value), None),
        };
        one.into_iter().chain(several.into_iter().flatten())
    }

    pub(crate) fn may_be(&self, other: &Self) -> bool {
        self.choices().any(|value| value == other)
    }

    fn either(values: BTreeSet<Self>) -> Option<Self> {
        match values.len() {
            1 => values.into_iter().next(),
            2..=CHOICES => Some(Self::Either(Rc::new(values))),
            _ => None,
        }
    }

    /// Whether it was computed from another value.
    pub(crate) fn mentions(&self, other: &Self) -> bool {
        self.comes_from(&|value| value == other)
    }

    /// Whether it is, or was computed from, a value that passes `test`.
    pub(crate) fn comes_from(&self, test: &dyn Fn(&Self) -> bool) -> bool {
        test(self)
            || match self {
                Self::Met(_, inner)
                | Self::Offset(inner, _)
                | Self::Masked(inner, _)
                | Self::Load(inner, _) => inner.comes_from(test),
                Self::Sum(left, right) => left.comes_from(test) || right.comes_from(test),
                Self::Either(values) => values.iter().any(|value| value.comes_from(test)),
                _ => false,
            }
    }

    pub(super) fn masked(&self, mask: u64) -> Self {
        match self {
            Self::Const(value) => Self::Const(value & mask),
            Self::Masked(value, before) => Self::Masked(value.clone(), before & mask),
            Self::Either(values) => {
                let values = values.iter().map(|value| value.masked(mask)).collect();
                Self::either(values).unwrap_or_else(|| self.clone())
            }
            _ => Self::Masked(Rc::new(self.clone()), mask),
        }
    }

    /// What is left of it in its lowest bytes.
    fn low(&self, size: usize) -> Self {
        match self {
            Self::Const(value) if size < 8 => Self::Const(value & ((1 << (size * 8)) - 1)),
            Self::Load(address, width) if *width > size => Self::Load(address.clone(), size),
            Self::Either(values) => {
                let values = values.iter().map(|value| value.low(size)).collect();
                Self::either(values).unwrap_or_else(|| self.clone())
            }
            _ => self.clone(),
        }
    }

    pub(crate) fn load(&self, size: usize) -> Self {
        Self::Load(Rc::new(self.clone()), size)
    }

    /// The object an address points into, and how far.
    pub(crate) fn split(&self) -> (Self, i64) {
        match self {
            Self::Const(value) => (Self::Const(0), *value as i64),
            Self::Frame(at) => (Self::Frame(0), *at),
            Self::Offset(base, at) => ((**base).clone(), *at),
            _ => (self.clone(), 0),
        }
    }

    pub(crate) fn constant(&self) -> Option<u64> {
        match self {
            Self::Const(value) => Some(*value),
            _ => None,
        }
    }

    /// The address a value was read from.
    pub(crate) fn source(&self) -> Option<&Self> {
        match self {
            Self::Load(address, _) => Some(address),
            _ => None,
        }
    }

    /// The offset of the field a value was read from, in the object at `base`.
    pub(crate) fn field_of(&self, base: &Self) -> Option<i64> {
        let (object, at) = self.source()?.split();
        let (expected, from) = base.split();
        (object == expected).then_some(at - from)
    }
}

pub(crate) struct Range {
    pub(crate) start: u64,
    pub(crate) end: u64,
    /// The entry of the function this range is a part of.
    pub(crate) function: u64,
}

pub(crate) trait Code {
    fn range(&self, at: u64) -> Option<Range>;
    fn bytes(&self, start: u64, end: u64) -> Option<&[u8]>;
    /// Read-only image data; an address in it comes back relative to the image.
    fn constant(&self, at: u64, size: usize) -> Option<u64>;
    /// What an argument or a field the function has not written holds.
    fn given(&self, _: &Value) -> Option<u64> {
        None
    }
}

/// Code run with some of its arguments and fields known.
struct Given<'a> {
    code: &'a dyn Code,
    known: &'a dyn Fn(&Value) -> Option<u64>,
}

impl Code for Given<'_> {
    fn range(&self, at: u64) -> Option<Range> {
        self.code.range(at)
    }
    fn bytes(&self, start: u64, end: u64) -> Option<&[u8]> {
        self.code.bytes(start, end)
    }
    fn constant(&self, at: u64, size: usize) -> Option<u64> {
        self.code.constant(at, size)
    }
    fn given(&self, value: &Value) -> Option<u64> {
        (self.known)(value)
    }
}

fn first_seen(code: &dyn Code, value: Value) -> Value {
    code.given(&value).map_or(value, Value::Const)
}

#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub(crate) at: u64,
    /// How many followed calls deep this happened.
    pub(crate) depth: usize,
    pub(crate) kind: Kind,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Call {
        target: Value,
        arguments: Vec<Value>,
        tail: bool,
    },
    Write {
        address: Value,
        size: usize,
        value: Value,
        atomic: bool,
    },
    /// The comparison a conditional jump, set or move depends on. Whether a
    /// value is above a number reads as whether it reaches the next one.
    Decision {
        left: Value,
        right: Value,
        test: bool,
    },
    Return(Value),
}

pub(crate) struct Trace {
    /// In an order in which nothing comes before what leads to it.
    pub(crate) events: Vec<Event>,
    /// What every returning path left in memory.
    pub(crate) memory: Vec<(Value, usize, Value)>,
}

#[derive(Clone, Copy)]
pub(crate) struct Call<'a> {
    /// Its place among the events.
    pub(crate) index: usize,
    pub(crate) at: u64,
    pub(crate) target: &'a Value,
    pub(crate) arguments: &'a [Value],
}

impl Trace {
    pub(crate) fn calls(&self) -> impl DoubleEndedIterator<Item = Call<'_>> {
        self.events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| match &event.kind {
                Kind::Call {
                    target, arguments, ..
                } => Some(Call {
                    index,
                    at: event.at,
                    target,
                    arguments,
                }),
                _ => None,
            })
    }

    /// What was last written to an address before the event at `index`.
    pub(crate) fn stored(&self, index: usize, to: &Value) -> Option<&Value> {
        self.events[..index]
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                Kind::Write { address, value, .. } if address == to => Some(value),
                _ => None,
            })
    }

    /// The addresses it changes with a locked instruction.
    pub(crate) fn locked(&self) -> impl Iterator<Item = &Value> {
        self.events.iter().filter_map(|event| match &event.kind {
            Kind::Write {
                address,
                atomic: true,
                ..
            } => Some(address),
            _ => None,
        })
    }

    /// Every value the function computed an effect from: call targets and
    /// arguments, stored and compared values, results.
    pub(crate) fn values(&self) -> impl Iterator<Item = &Value> {
        self.events.iter().flat_map(|event| match &event.kind {
            Kind::Call {
                target, arguments, ..
            } => std::iter::once(target).chain(arguments).collect::<Vec<_>>(),
            Kind::Write { address, value, .. } => vec![address, value],
            Kind::Decision { left, right, .. } => vec![left, right],
            Kind::Return(value) => vec![value],
        })
    }
}

/// Which calls are followed into the called function.
pub(crate) type Follow<'a> = &'a dyn Fn(u64, &[Value], usize) -> bool;

pub(crate) fn not_followed(_: u64, _: &[Value], _: usize) -> bool {
    false
}

/// Every instruction control flow can reach from `entry` without leaving the
/// function.
pub(crate) fn instructions(code: &dyn Code, entry: u64) -> Option<Vec<Instruction>> {
    let body = Run::new(code, &not_followed).decode(entry)?;
    Some(body.instructions.into_values().collect())
}

pub(crate) fn trace(code: &dyn Code, entry: u64, follow: Follow<'_>) -> Option<Trace> {
    let mut run = Run::new(code, follow);
    let end = run.function(entry, State::entry(code), 0, true)?;
    Some(Trace {
        events: run.events,
        memory: end
            .into_iter()
            .flat_map(|state| state.memory)
            .map(|((base, at), (size, value))| (base.plus(at), size, value))
            .collect(),
    })
}

/// Whether the instruction at `at` can run again after it ran.
pub(crate) fn repeats(code: &dyn Code, entry: u64, at: u64) -> Option<bool> {
    let body = Run::new(code, &not_followed).decode(entry)?;
    let mut seen = BTreeSet::new();
    let mut pending = vec![at];
    while let Some(from) = pending.pop() {
        let next = (body.instructions.get(&from))
            .map(|i| successors(i, |to| body.instructions.contains_key(&to)));
        pending.extend(next.into_iter().flatten().filter(|to| seen.insert(*to)));
    }
    Some(seen.contains(&at))
}

/// The conditional jumps that decide whether the instruction at `at` runs, each
/// with whether it runs when the jump is taken.
pub(crate) fn decisions(code: &dyn Code, entry: u64, at: u64) -> Option<Vec<(Instruction, bool)>> {
    let body = Run::new(code, &not_followed).decode(entry)?;
    let leaders = body.order.iter().copied().collect::<BTreeSet<_>>();
    let runs = *leaders.range(..=at).next_back()?;
    let mut certain = BTreeSet::from([runs]);
    loop {
        let before = certain.len();
        for block in body.order.iter().rev() {
            let next = body.after(*block, &leaders);
            if !next.is_empty() && next.iter().all(|to| certain.contains(to)) {
                certain.insert(*block);
            }
        }
        if certain.len() == before {
            break;
        }
    }
    Some(
        body.order
            .iter()
            .filter(|block| **block != runs)
            .filter_map(|block| {
                let jump = body.end(*block, &leaders)?;
                (jump.flow_control() == FlowControl::ConditionalBranch).then_some(())?;
                let [taken, next] =
                    [jump.near_branch_target(), jump.next_ip()].map(|to| certain.contains(&to));
                (taken != next).then_some((*jump, taken))
            })
            .collect(),
    )
}

/// What the function does when the arguments and fields `known` answers for
/// hold these numbers: only the paths left then are taken.
pub(crate) fn trace_given(
    code: &dyn Code,
    entry: u64,
    follow: Follow<'_>,
    known: &dyn Fn(&Value) -> Option<u64>,
) -> Option<Trace> {
    trace(&Given { code, known }, entry, follow)
}

#[derive(Clone, PartialEq)]
struct State {
    registers: [Value; 16],
    vectors: Vec<[Value; 2]>,
    memory: BTreeMap<(Value, i64), (usize, Value)>,
    compared: Option<Compared>,
}

/// What the flags say: how two values of this many bytes compare, or for a
/// `test` what their common bits are.
#[derive(Clone, PartialEq)]
struct Compared {
    left: Value,
    right: Value,
    test: bool,
    size: usize,
}

impl Compared {
    /// Whether a condition is met, once both values are known numbers.
    fn meets(&self, condition: ConditionCode) -> Option<bool> {
        let (left, right) = (self.left.constant()?, self.right.constant()?);
        let (left, right) = if self.test {
            (left & right, 0)
        } else {
            (left, right)
        };
        let unused = 64 - 8 * self.size.clamp(1, 8);
        let signed = |value: u64| (value << unused) as i64;
        Some(match condition {
            ConditionCode::e => left == right,
            ConditionCode::ne => left != right,
            ConditionCode::b => left < right,
            ConditionCode::ae => left >= right,
            ConditionCode::be => left <= right,
            ConditionCode::a => left > right,
            ConditionCode::l => signed(left) < signed(right),
            ConditionCode::ge => signed(left) >= signed(right),
            ConditionCode::le => signed(left) <= signed(right),
            ConditionCode::g => signed(left) > signed(right),
            ConditionCode::s => signed(left.wrapping_sub(right)) < 0,
            ConditionCode::ns => signed(left.wrapping_sub(right)) >= 0,
            _ => return None,
        })
    }
}

impl State {
    fn entry(code: &dyn Code) -> Self {
        let mut registers = std::array::from_fn(|index| Value::Opaque(0, index as u32));
        for (index, register) in [Register::RCX, Register::RDX, Register::R8, Register::R9]
            .into_iter()
            .enumerate()
        {
            registers[register.number()] = first_seen(code, Value::Argument(index));
        }
        registers[Register::RSP.number()] = Value::Frame(0);
        Self {
            registers,
            vectors: (0..16)
                .map(|index| [Value::Opaque(0, 32 + index), Value::Opaque(0, 64 + index)])
                .collect(),
            memory: BTreeMap::new(),
            compared: None,
        }
    }

    fn read(&self, code: &dyn Code, address: &Value, size: usize) -> Value {
        if let Value::Either(places) = address {
            let values = places
                .iter()
                .flat_map(|place| {
                    let value = self.read(code, place, size);
                    value.choices().cloned().collect::<Vec<_>>()
                })
                .collect();
            return Value::either(values).unwrap_or_else(|| address.load(size));
        }
        if let Some((_, value)) = self.memory.get(&address.split()) {
            return value.clone();
        }
        match address {
            Value::Const(at) => code
                .constant(*at, size)
                .map_or_else(|| first_seen(code, address.load(size)), Value::Const),
            Value::Frame(at)
                if *at >= RETURN_ADDRESS + HOME
                    && (at - RETURN_ADDRESS) % 8 == 0
                    && *at < 0x200 =>
            {
                let argument = Value::Argument(((at - RETURN_ADDRESS) / 8) as usize);
                first_seen(code, argument).low(size)
            }
            _ if self.covers(address) => Value::Met(0, Rc::new(address.clone())),
            _ => first_seen(code, address.load(size)),
        }
    }

    /// Whether a wider write left this address without a value of its own.
    fn covers(&self, address: &Value) -> bool {
        let (base, at) = address.split();
        self.memory
            .range((base.clone(), at - 31)..(base, at))
            .any(|((_, start), (size, _))| start + *size as i64 > at)
    }

    fn write(&mut self, address: &Value, size: usize, value: Value) {
        if let Value::Either(places) = address {
            for place in places.iter() {
                let known = self.memory.get(&place.split());
                let mut cell = known.map_or_else(|| place.load(size), |(_, known)| known.clone());
                meet(&mut cell, &value, || address.load(size));
                self.write(place, size, cell);
            }
            return;
        }
        let (base, at) = address.split();
        let covered = self
            .memory
            .range((base.clone(), at - 31)..(base.clone(), at + size as i64))
            .filter(|((_, start), (length, _))| start + *length as i64 > at)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in covered {
            self.memory.remove(&key);
        }
        self.memory.insert((base, at), (size, value));
    }

    /// Joins what two paths know. A place they disagree about holds a value of
    /// its own, named after where they meet.
    fn join(&mut self, other: &Self, at: u64) {
        let mut place = 1 << 16;
        let mut merge = |left: &mut Value, right: &Value| {
            place += 1;
            meet(left, right, || Value::Opaque(at, place));
        };
        for (left, right) in self.registers.iter_mut().zip(&other.registers) {
            merge(left, right);
        }
        for (left, right) in self.vectors.iter_mut().zip(&other.vectors) {
            merge(&mut left[0], &right[0]);
            merge(&mut left[1], &right[1]);
        }
        let known = self.memory.keys().cloned().collect::<BTreeSet<_>>();
        let one_sided = |key: &(Value, i64), size: usize, value: &mut Value| match key.0 {
            // An object made on one path only is there on that path only.
            Value::Result(_) => true,
            Value::Frame(_) => false,
            _ => {
                let address = key.0.plus(key.1);
                meet(value, &address.load(size), || {
                    Value::Met(at, Rc::new(address.clone()))
                });
                true
            }
        };
        self.memory
            .retain(|key, (size, value)| match other.memory.get(key) {
                Some((length, right)) if length == size => {
                    meet(value, right, || Value::Met(at, Rc::new(key.0.plus(key.1))));
                    true
                }
                Some(_) => false,
                None => one_sided(key, *size, value),
            });
        for (key, (size, value)) in &other.memory {
            let mut value = value.clone();
            if !known.contains(key) && one_sided(key, *size, &mut value) {
                self.memory.insert(key.clone(), (*size, value));
            }
        }
        if self.compared != other.compared {
            self.compared = None;
        }
    }

    /// What is known once a conditional jump went one way: a value that may be
    /// the number it was compared with is that number, or no longer may be.
    fn after(&self, jump: &Instruction, taken: bool) -> Self {
        let mut state = self.clone();
        let equal = match jump.condition_code() {
            ConditionCode::e => taken,
            ConditionCode::ne => !taken,
            _ => return state,
        };
        let Some(compared) = &self.compared else {
            return state;
        };
        let number = match &compared.right {
            right if compared.test && *right == compared.left => Value::Const(0),
            number @ Value::Const(_) if !compared.test => number.clone(),
            _ => return state,
        };
        let Value::Either(values) = &compared.left else {
            return state;
        };
        let mut rest = (**values).clone();
        if !rest.remove(&number) {
            return state;
        }
        let left = match Value::either(rest) {
            _ if equal => number,
            Some(left) => left,
            None => return state,
        };
        let cells = state.memory.values_mut().map(|(_, value)| value);
        for value in state.registers.iter_mut().chain(cells) {
            if *value == compared.left {
                *value = left.clone();
            }
        }
        state
    }

    fn register(&self, register: Register) -> Value {
        self.registers[register.full_register().number()].clone()
    }

    fn set(&mut self, register: Register, value: Value) {
        self.registers[register.full_register().number()] = value.low(register.size());
    }

    fn stack(&self) -> Value {
        self.registers[Register::RSP.number()].clone()
    }

    fn arguments(&self, code: &dyn Code) -> Vec<Value> {
        let mut arguments = [Register::RCX, Register::RDX, Register::R8, Register::R9]
            .map(|register| self.register(register))
            .to_vec();
        for index in 0..12 {
            let address = self.stack().plus(HOME + index * 8);
            if !self.memory.contains_key(&address.split()) {
                break;
            }
            arguments.push(self.read(code, &address, 8));
        }
        arguments
    }

    /// A call owns the scratch registers and whatever it was handed the
    /// address of, up to the next object in the frame.
    fn called(&mut self, code: &dyn Code, at: u64, arguments: &[Value], objects: &BTreeSet<i64>) {
        for (index, register) in [
            Register::RCX,
            Register::RDX,
            Register::R8,
            Register::R9,
            Register::R10,
            Register::R11,
        ]
        .into_iter()
        .enumerate()
        {
            self.set(register, Value::Opaque(at, index as u32));
        }
        for index in 0..6 {
            self.vectors[index] =
                [0, 1].map(|half| Value::Opaque(at, 32 + 2 * index as u32 + half));
        }
        self.memory
            .retain(|(base, start), (size, value)| match base {
                Value::Const(_) | Value::Result(_) => true,
                Value::Frame(_) => {
                    !arguments
                        .iter()
                        .flat_map(Value::choices)
                        .any(|argument| match argument {
                            // An argument kept behind an object is a saved register, no part of it.
                            Value::Frame(object)
                                if object != start && matches!(value, Value::Argument(_)) =>
                            {
                                false
                            }
                            Value::Frame(object) => {
                                let end = objects
                                    .range(object + 1..)
                                    .next()
                                    .copied()
                                    .unwrap_or(i64::MAX);
                                (*object..end).contains(start)
                            }
                            _ => false,
                        })
                }
                // What is given only changes as this function itself changes it.
                _ => code.given(&base.plus(*start).load(*size)).is_some(),
            });
        self.compared = None;
    }
}

/// Joins two values of one place; `place` names what it holds once they are too
/// many to tell.
fn meet(left: &mut Value, right: &Value, place: impl FnOnce() -> Value) {
    if left == right {
        return;
    }
    let mut values = left
        .choices()
        .chain(right.choices())
        .cloned()
        .collect::<BTreeSet<_>>();
    // A failed allocation leaves null where the object would be.
    if values.iter().any(|value| matches!(value, Value::Result(_))) {
        values.remove(&Value::Const(0));
    }
    let place = place();
    // What a loop makes of its own last value never settles.
    *left = if values.iter().any(|value| value.mentions(&place)) {
        place
    } else {
        Value::either(values).unwrap_or(place)
    };
}

struct Body {
    instructions: BTreeMap<u64, Instruction>,
    /// The blocks, in reverse postorder.
    order: Vec<u64>,
}

struct Run<'a> {
    code: &'a dyn Code,
    follow: Follow<'a>,
    info: InstructionInfoFactory,
    functions: HashMap<u64, Option<Rc<Body>>>,
    /// Where the objects in the frame begin.
    objects: BTreeSet<i64>,
    steps: usize,
    events: Vec<Event>,
}

/// One function on the way, and whether this is the pass that reports it.
struct Scope<'a> {
    body: &'a Body,
    position: HashMap<u64, usize>,
    stack: Value,
    depth: usize,
    record: bool,
}

enum Next {
    Blocks(Vec<(u64, State)>),
    Returned,
    Ended,
}

fn successors(i: &Instruction, inside: impl Fn(u64) -> bool) -> Vec<u64> {
    match i.flow_control() {
        FlowControl::Next | FlowControl::Call | FlowControl::IndirectCall => vec![i.next_ip()],
        FlowControl::ConditionalBranch => vec![i.next_ip(), i.near_branch_target()],
        FlowControl::UnconditionalBranch if inside(i.near_branch_target()) => {
            vec![i.near_branch_target()]
        }
        _ => Vec::new(),
    }
}

impl<'a> Run<'a> {
    fn new(code: &'a dyn Code, follow: Follow<'a>) -> Self {
        Self {
            code,
            follow,
            info: InstructionInfoFactory::new(),
            functions: HashMap::new(),
            objects: BTreeSet::new(),
            steps: 0,
            events: Vec::new(),
        }
    }

    fn body(&mut self, entry: u64) -> Option<Rc<Body>> {
        if let Some(body) = self.functions.get(&entry) {
            return body.clone();
        }
        let body = self.decode(entry).map(Rc::new);
        self.functions.insert(entry, body.clone());
        body
    }

    fn decode(&self, entry: u64) -> Option<Body> {
        let whole = self.code.range(entry)?;
        // A leaf function may have no unwind entry; then only its own bytes
        // say what belongs to it.
        let inside = |at: u64, function: u64| {
            function == whole.function || (whole.start..whole.end).contains(&at)
        };
        let mut instructions = BTreeMap::new();
        let mut leaders = BTreeSet::from([entry]);
        let mut pending = vec![entry];
        while let Some(start) = pending.pop() {
            let Some(range) = self.code.range(start) else {
                continue;
            };
            if !inside(start, range.function) || instructions.contains_key(&start) {
                continue;
            }
            let bytes = self.code.bytes(start, range.end)?;
            for i in Decoder::with_ip(64, bytes, start, DecoderOptions::NONE) {
                if i.is_invalid() || instructions.len() >= MAX_INSTRUCTIONS {
                    return None;
                }
                if instructions.insert(i.ip(), i).is_some() {
                    break;
                }
                let next = successors(&i, |to| {
                    self.code
                        .range(to)
                        .is_some_and(|range| inside(to, range.function))
                });
                if i.flow_control() == FlowControl::Next {
                    if i.next_ip() >= range.end {
                        pending.push(i.next_ip());
                    }
                    continue;
                }
                if !matches!(
                    i.flow_control(),
                    FlowControl::Call | FlowControl::IndirectCall
                ) {
                    leaders.extend(next.iter().copied());
                    pending.extend(next);
                    break;
                }
            }
        }
        let mut body = Body {
            instructions,
            order: Vec::new(),
        };
        // Depth-first, so that a block comes before everything it leads to.
        let mut seen = BTreeSet::from([entry]);
        let mut stack = vec![(entry, body.after(entry, &leaders))];
        while let Some((block, next)) = stack.last_mut() {
            if let Some(to) = next.pop() {
                if seen.insert(to) {
                    stack.push((to, body.after(to, &leaders)));
                }
            } else {
                body.order.push(*block);
                stack.pop();
            }
        }
        body.order.reverse();
        Some(body)
    }

    /// Runs a function from `state`; the state it returns with, or `None` in
    /// it when it never returns.
    fn function(
        &mut self,
        entry: u64,
        state: State,
        depth: usize,
        record: bool,
    ) -> Option<Option<State>> {
        let body = self.body(entry)?;
        let mut scope = Scope {
            body: &body,
            position: body
                .order
                .iter()
                .enumerate()
                .map(|(index, block)| (*block, index))
                .collect(),
            stack: state.stack(),
            depth,
            record: false,
        };
        let mut edges = HashMap::from([(entry, BTreeMap::from([(0, state)]))]);
        let mut settled: HashMap<u64, State> = HashMap::new();
        let mut visits: HashMap<u64, usize> = HashMap::new();
        let mut pending = BTreeSet::from([0usize]);
        while let Some(index) = pending.pop_first() {
            let block = body.order[index];
            let count = visits.entry(block).or_default();
            *count += 1;
            let mut incoming = edges[&block].values();
            let mut state = incoming.next()?.clone();
            for other in incoming {
                state.join(other, block);
            }
            if let Some(before) = settled.get(&block) {
                if *count > 6 {
                    state.join(before, block);
                }
                if *before == state {
                    continue;
                }
            }
            settled.insert(block, state.clone());
            if let Next::Blocks(next) = self.block(&scope, block, &mut state)? {
                for (to, state) in next {
                    if let Some(position) = scope.position.get(&to) {
                        edges.entry(to).or_default().insert(block, state);
                        pending.insert(*position);
                    }
                }
            }
        }
        scope.record = record;
        let mut returned: Option<State> = None;
        for block in &body.order {
            let Some(mut state) = settled.remove(block) else {
                continue;
            };
            if let Next::Returned = self.block(&scope, *block, &mut state)? {
                match &mut returned {
                    Some(before) => before.join(&state, !entry),
                    None => returned = Some(state),
                }
            }
        }
        Some(returned)
    }

    fn report(&mut self, scope: &Scope<'_>, at: u64, kind: Kind) {
        if scope.record {
            self.events.push(Event {
                at,
                depth: scope.depth,
                kind,
            });
        }
    }

    fn block(&mut self, scope: &Scope<'_>, block: u64, state: &mut State) -> Option<Next> {
        let mut at = block;
        loop {
            let i = *scope.body.instructions.get(&at)?;
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return None;
            }
            match i.flow_control() {
                FlowControl::Next => self.step(&i, state, scope),
                FlowControl::Call | FlowControl::IndirectCall => {
                    if !self.call(&i, state, scope, false)? {
                        return Some(Next::Ended);
                    }
                }
                FlowControl::ConditionalBranch => {
                    self.decide(&i, state, scope);
                    let met = holds(&i, state);
                    return Some(Next::Blocks(
                        [(false, i.next_ip()), (true, i.near_branch_target())]
                            .into_iter()
                            .filter(|(taken, _)| met.is_none_or(|met| met == *taken))
                            .map(|(taken, to)| (to, state.after(&i, taken)))
                            .collect(),
                    ));
                }
                FlowControl::UnconditionalBranch
                    if scope.position.contains_key(&i.near_branch_target()) =>
                {
                    return Some(Next::Blocks(vec![(i.near_branch_target(), state.clone())]));
                }
                FlowControl::Return => {
                    let value = state.register(Register::RAX);
                    self.report(scope, i.ip(), Kind::Return(value));
                    let stack = state.stack().plus(8);
                    state.set(Register::RSP, stack);
                    return Some(Next::Returned);
                }
                FlowControl::UnconditionalBranch | FlowControl::IndirectBranch
                    if state.stack() == scope.stack =>
                {
                    if !self.call(&i, state, scope, true)? {
                        return Some(Next::Ended);
                    }
                    let value = state.register(Register::RAX);
                    self.report(scope, i.ip(), Kind::Return(value));
                    return Some(Next::Returned);
                }
                _ => return Some(Next::Ended),
            }
            at = i.next_ip();
            if scope.position.contains_key(&at) {
                return Some(Next::Blocks(vec![(at, state.clone())]));
            }
        }
    }

    /// Whether this is a short helper that never touches RAX, like the
    /// compiler's own checks of a frame: whatever its caller holds there stays.
    fn answers_nothing(&mut self, entry: u64) -> bool {
        const LONGEST: u64 = 0x100;
        let short = |range: Range| range.end - range.start <= LONGEST;
        if !self.code.range(entry).is_some_and(short) {
            return false;
        }
        let Some(body) = self.body(entry) else {
            return false;
        };
        let mut instructions = body.instructions.values();
        let mut returns = false;
        instructions.all(|i| {
            returns |= i.flow_control() == FlowControl::Return;
            let calls = matches!(
                i.flow_control(),
                FlowControl::Call | FlowControl::IndirectCall
            );
            let used = self.info.info(i).used_registers();
            !calls
                && !used.iter().any(|used| {
                    changes(used.access()) && used.register().full_register() == Register::RAX
                })
        }) && returns
    }

    /// Whether the called function returns here.
    fn call(
        &mut self,
        i: &Instruction,
        state: &mut State,
        scope: &Scope<'_>,
        tail: bool,
    ) -> Option<bool> {
        let target = match i.op0_kind() {
            OpKind::NearBranch64 => Value::Const(i.near_branch_target()),
            OpKind::Register => state.register(i.op0_register()),
            _ => state.read(self.code, &address(i, state), 8),
        };
        let stack = state.stack();
        // A tail call finds its stack arguments above the return address.
        let after = if tail { stack.plus(8) } else { stack.clone() };
        state.set(Register::RSP, after.clone());
        let arguments = state.arguments(self.code);
        let kind = Kind::Call {
            target: target.clone(),
            arguments: arguments.clone(),
            tail,
        };
        self.report(scope, i.ip(), kind);
        if let Value::Const(entry) = target
            && scope.depth < MAX_DEPTH
            && (self.follow)(entry, &arguments, scope.depth)
        {
            let mut inner = state.clone();
            inner.set(Register::RSP, after.plus(-8));
            if let Some(end) = self.function(entry, inner, scope.depth + 1, scope.record) {
                let Some(end) = end else {
                    return Some(false);
                };
                let before = std::mem::replace(state, end);
                // Every function hands these back as it found them.
                for register in SAVED {
                    state.set(register, before.register(register));
                }
                state.vectors[6..].clone_from_slice(&before.vectors[6..]);
                state.set(Register::RSP, after);
                state.compared = None;
                return Some(true);
            }
        }
        let result = match target {
            Value::Const(entry) if self.answers_nothing(entry) => state.register(Register::RAX),
            _ => Value::Result(i.ip()),
        };
        state.called(self.code, i.ip(), &arguments, &self.objects);
        state.set(Register::RAX, result);
        Some(true)
    }

    fn decide(&mut self, i: &Instruction, state: &State, scope: &Scope<'_>) {
        if let Some(Compared {
            left,
            mut right,
            test,
            ..
        }) = state.compared.clone()
        {
            // Above zero means that it is not zero.
            if let Value::Const(number @ 1..) = &mut right
                && matches!(i.condition_code(), ConditionCode::a | ConditionCode::be)
                && !test
            {
                *number = number.saturating_add(1);
            }
            self.report(scope, i.ip(), Kind::Decision { left, right, test });
        }
    }

    fn step(&mut self, i: &Instruction, state: &mut State, scope: &Scope<'_>) {
        if i.condition_code() != ConditionCode::None {
            self.decide(i, state, scope);
        }
        if i.mnemonic() == Mnemonic::Lea
            && let Value::Frame(object) = address(i, state)
        {
            self.objects.insert(object);
        }
        let size = operand_size(i);
        let sides = |state: &State| [0, 1].map(|side| operand(self.code, i, side, state).low(size));
        let compared = match i.mnemonic() {
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Sub => {
                let [left, right] = sides(state);
                let test = i.mnemonic() == Mnemonic::Test;
                Some(Compared {
                    left,
                    right,
                    test,
                    size,
                })
            }
            _ => None,
        };
        if matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test) {
            state.compared = compared;
            return;
        }
        let mut written = Vec::new();
        if !effects(self.code, i, state, &mut written) {
            written.clear();
            let info = self.info.info(i);
            for used in info
                .used_registers()
                .iter()
                .filter(|used| changes(used.access()))
            {
                let register = used.register();
                let number = register.number();
                if register.is_gpr() {
                    state.set(register, Value::Opaque(i.ip(), number as u32));
                } else if register.is_vector_register() && number < 16 {
                    state.vectors[number] =
                        [32, 64].map(|half| Value::Opaque(i.ip(), half + number as u32));
                }
            }
            if info.used_memory().iter().any(|used| changes(used.access()))
                && i.op0_kind() == OpKind::Memory
            {
                let size = i.memory_size().size().min(32);
                written.push((address(i, state), size, Value::Opaque(i.ip(), 128)));
            }
        }
        if i.rflags_modified() != 0 {
            let logical = matches!(i.mnemonic(), Mnemonic::And | Mnemonic::Or | Mnemonic::Xor)
                && i.op0_kind() == OpKind::Register
                && whole(i.op0_register());
            state.compared = compared.or_else(|| {
                logical.then(|| {
                    let result = state.register(i.op0_register()).low(size);
                    Compared {
                        left: result.clone(),
                        right: result,
                        test: true,
                        size,
                    }
                })
            });
        }
        for (address, size, value) in written {
            let kind = Kind::Write {
                address: address.clone(),
                size,
                value: value.clone(),
                atomic: i.has_lock_prefix() || i.mnemonic() == Mnemonic::Xchg,
            };
            self.report(scope, i.ip(), kind);
            state.write(&address, size, value);
        }
    }
}

/// Whether the condition of a jump, move or set is met.
fn holds(i: &Instruction, state: &State) -> Option<bool> {
    state.compared.as_ref()?.meets(i.condition_code())
}

fn operand_size(i: &Instruction) -> usize {
    match i.op0_kind() {
        OpKind::Register => i.op0_register().size(),
        _ => i.memory_size().size(),
    }
}

fn changes(access: OpAccess) -> bool {
    matches!(
        access,
        OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite
    )
}

impl Body {
    /// The last instruction of a block.
    fn end(&self, block: u64, leaders: &BTreeSet<u64>) -> Option<&Instruction> {
        let mut i = self.instructions.get(&block)?;
        while matches!(
            i.flow_control(),
            FlowControl::Next | FlowControl::Call | FlowControl::IndirectCall
        ) && !leaders.contains(&i.next_ip())
        {
            i = self.instructions.get(&i.next_ip())?;
        }
        Some(i)
    }

    fn after(&self, block: u64, leaders: &BTreeSet<u64>) -> Vec<u64> {
        self.end(block, leaders)
            .map(|i| successors(i, |to| self.instructions.contains_key(&to)))
            .unwrap_or_default()
    }
}

fn address(i: &Instruction, state: &State) -> Value {
    if i.is_ip_rel_memory_operand() {
        return Value::Const(i.ip_rel_memory_address());
    }
    let displacement = i.memory_displacement64() as i64;
    let base = match i.memory_base() {
        Register::None => Value::Const(0),
        register => state.register(register),
    };
    let index = match i.memory_index() {
        Register::None => return base.plus(displacement),
        register => state.register(register),
    };
    match &index {
        Value::Const(index) => base.plus(
            (index.wrapping_mul(u64::from(i.memory_index_scale())) as i64)
                .wrapping_add(displacement),
        ),
        _ if i.memory_index_scale() == 1 => base.add(&index).plus(displacement),
        _ => Value::Opaque(i.ip(), 129),
    }
}

/// A register whose value is the low part of its full register.
fn whole(register: Register) -> bool {
    register.is_gpr()
        && !matches!(
            register,
            Register::AH | Register::BH | Register::CH | Register::DH
        )
}

fn operand(code: &dyn Code, i: &Instruction, index: u32, state: &State) -> Value {
    match i.op_kind(index) {
        OpKind::Register if whole(i.op_register(index)) => {
            let register = i.op_register(index);
            state.register(register).low(register.size())
        }
        OpKind::Register => Value::Opaque(i.ip(), 130 + index),
        OpKind::Memory => state.read(code, &address(i, state), i.memory_size().size()),
        _ => Value::Const(i.immediate(index)),
    }
}

type Written = Vec<(Value, usize, Value)>;

/// Updates the registers and lists what the instruction stored; false when it
/// does something this does not follow.
fn effects(code: &dyn Code, i: &Instruction, state: &mut State, written: &mut Written) -> bool {
    use Mnemonic::*;
    let same = i.op_count() == 2
        && i.op0_kind() == OpKind::Register
        && i.op1_kind() == OpKind::Register
        && i.op0_register() == i.op1_register();
    let value = match i.mnemonic() {
        Nop | Endbr64 | Prefetchw | Prefetcht0 => return true,
        Push => {
            let value = operand(code, i, 0, state);
            let stack = state.stack().plus(-8);
            state.set(Register::RSP, stack.clone());
            written.push((stack, 8, value));
            return true;
        }
        Pop if i.op0_kind() == OpKind::Register => {
            let stack = state.stack();
            let value = state.read(code, &stack, 8);
            state.set(i.op0_register(), value);
            state.set(Register::RSP, stack.plus(8));
            return true;
        }
        Movaps | Movups | Movapd | Movupd | Movdqa | Movdqu | Movq | Movsd | Movss | Movd
        | Xorps | Xorpd | Pxor | Movlps | Movhps | Psrldq
            if i.op_count() == 2 =>
        {
            return vectors(code, i, state, written);
        }
        Mov | Movzx | Movsxd => operand(code, i, 1, state),
        Movsx => match operand(code, i, 1, state) {
            Value::Const(_) => return false,
            value => value,
        },
        _ if i.condition_code() != ConditionCode::None => match (i.op_count(), holds(i, state)) {
            (1, Some(met)) => Value::Const(met.into()),
            (1, None) => Value::Opaque(i.ip(), 131),
            (_, Some(met)) => operand(code, i, met.into(), state),
            _ => {
                let mut value = operand(code, i, 0, state);
                meet(&mut value, &operand(code, i, 1, state), || {
                    Value::Opaque(i.ip(), 131)
                });
                value
            }
        },
        Lea => address(i, state),
        Xor | Sub if same && whole(i.op0_register()) => Value::Const(0),
        And if i.op0_register() == Register::RSP => state.stack(),
        Add | Sub | Inc | Dec | And | Or | Xor | Shl | Shr => {
            let left = operand(code, i, 0, state);
            let right = match i.mnemonic() {
                Inc | Dec => Value::Const(1),
                _ => operand(code, i, 1, state),
            };
            let size = operand_size(i);
            match (i.mnemonic(), left, right) {
                (Add | Inc, left, right) if size == 8 => left.add(&right),
                (Add | Inc, left, Value::Const(by)) => left.plus(by as i64),
                (Add, Value::Const(by), right) => right.plus(by as i64),
                (Sub | Dec, left, Value::Const(by)) => left.plus((by as i64).wrapping_neg()),
                (And, left, Value::Const(mask)) if size >= 4 => {
                    left.masked(mask & (u64::MAX >> (64 - 8 * size)))
                }
                (Or, Value::Const(left), Value::Const(right)) => Value::Const(left | right),
                (Xor, Value::Const(left), Value::Const(right)) => Value::Const(left ^ right),
                (Shl, Value::Const(left), Value::Const(by)) => {
                    Value::Const(left.wrapping_shl(by as u32))
                }
                (Shr, Value::Const(left), Value::Const(by)) => {
                    Value::Const(left.wrapping_shr(by as u32))
                }
                _ => return false,
            }
        }
        _ => return false,
    };
    if i.op0_kind() == OpKind::Memory {
        written.push((address(i, state), i.memory_size().size(), value));
        return true;
    }
    if !whole(i.op0_register()) {
        return false;
    }
    state.set(i.op0_register(), value);
    true
}

fn vectors(code: &dyn Code, i: &Instruction, state: &mut State, written: &mut Written) -> bool {
    use Mnemonic::*;
    let zero = Value::Const(0);
    if matches!(i.mnemonic(), Xorps | Xorpd | Pxor) {
        if i.op1_kind() != OpKind::Register || i.op0_register() != i.op1_register() {
            return false;
        }
        state.vectors[i.op0_register().number()] = [zero.clone(), zero];
        return true;
    }
    if i.mnemonic() == Psrldq {
        const HALF: u64 = 8;
        let vector = &mut state.vectors[i.op0_register().number()];
        *vector = [vector[1].clone(), zero];
        return i.immediate(1) == HALF;
    }
    let size = match i.mnemonic() {
        Movq | Movsd | Movlps => 8,
        Movss | Movd => 4,
        Movhps => return false,
        _ => 16,
    };
    let source = match i.op1_kind() {
        OpKind::Memory => {
            let from = address(i, state);
            let low = state.read(code, &from, size.min(8));
            if size == 16 {
                [low, state.read(code, &from.plus(8), 8)]
            } else {
                [low, zero]
            }
        }
        OpKind::Register if i.op1_register().is_vector_register() => {
            state.vectors[i.op1_register().number()].clone()
        }
        OpKind::Register if i.op1_register().is_gpr() => [state.register(i.op1_register()), zero],
        _ => return false,
    };
    match i.op0_kind() {
        OpKind::Memory => {
            let to = address(i, state);
            let [low, high] = source;
            written.push((to.clone(), size.min(8), low));
            if size == 16 {
                written.push((to.plus(8), 8, high));
            }
            true
        }
        OpKind::Register if i.op0_register().is_gpr() => {
            state.set(i.op0_register(), source[0].clone());
            true
        }
        OpKind::Register if i.op0_register().is_vector_register() => {
            let [low, high] = source;
            let to = &mut state.vectors[i.op0_register().number()];
            to[0] = low;
            if size == 16 || i.op1_kind() == OpKind::Memory {
                to[1] = high;
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    type Form = (&'static str, fn(&mut CodeAssembler, u64, u64) -> Built);

    /// What a function hands the one it is given first; the other is just called.
    fn handed(build: fn(&mut CodeAssembler, u64, u64) -> Built) -> Vec<Value> {
        let mut sample = Sample::new();
        let [target, other] = [(); 2].map(|_| sample.function(|asm| asm.ret()));
        let entry = sample.function(|asm| build(asm, target, other));
        let image = sample.image();
        let trace = trace(&image, entry, &not_followed).unwrap();
        let mut calls = trace.calls();
        let call = calls.find(|call| *call.target == Value::Const(target));
        call.unwrap().arguments.to_vec()
    }

    #[test]
    fn arguments_are_the_same_whatever_carried_them() {
        let forms: [Form; 6] = [
            ("moved right before the call", |asm, target, _| {
                asm.sub(rsp, 0x28)?;
                asm.mov(rcx, qword_ptr(rcx + 0x30))?;
                asm.mov(r8d, 5)?;
                asm.call(target)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            }),
            ("kept in saved registers", |asm, target, other| {
                asm.push(rbx)?;
                asm.push(rsi)?;
                asm.sub(rsp, 0x28)?;
                asm.mov(rbx, rcx)?;
                asm.mov(rsi, rdx)?;
                asm.call(other)?;
                asm.xor(r8d, r8d)?;
                asm.mov(rdx, rsi)?;
                asm.add(r8d, 5)?;
                asm.mov(rcx, qword_ptr(rbx + 0x30))?;
                asm.call(target)?;
                asm.add(rsp, 0x28)?;
                asm.pop(rsi)?;
                asm.pop(rbx)?;
                asm.ret()
            }),
            (
                "kept beside an object the other call fills",
                |asm, target, other| {
                    asm.push(rbp)?;
                    asm.mov(rbp, rsp)?;
                    asm.sub(rsp, 0x60)?;
                    asm.mov(qword_ptr(rbp - 8), rcx)?;
                    asm.mov(qword_ptr(rbp - 0x10), rdx)?;
                    asm.lea(rcx, ptr(rbp - 0x30))?;
                    asm.call(other)?;
                    asm.mov(rax, qword_ptr(rbp - 8))?;
                    asm.mov(r8d, 5)?;
                    asm.mov(rdx, qword_ptr(rbp - 0x10))?;
                    asm.mov(rcx, qword_ptr(rax + 0x30))?;
                    asm.call(target)?;
                    asm.add(rsp, 0x60)?;
                    asm.pop(rbp)?;
                    asm.ret()
                },
            ),
            ("left where they are for a tail call", |asm, target, _| {
                asm.add(rcx, 0x40)?;
                asm.mov(r8d, 5)?;
                asm.mov(rcx, qword_ptr(rcx - 0x10))?;
                asm.jmp(target)
            }),
            ("set on both sides of a branch", |asm, target, _| {
                let (mut zero, mut call) = (asm.create_label(), asm.create_label());
                asm.mov(rcx, qword_ptr(rcx + 0x30))?;
                asm.test(rdx, rdx)?;
                asm.je(zero)?;
                asm.mov(r8d, 5)?;
                asm.jmp(call)?;
                asm.set_label(&mut zero)?;
                asm.mov(r8d, 5)?;
                asm.set_label(&mut call)?;
                asm.jmp(target)
            }),
            ("copied through vectors", |asm, target, _| {
                asm.sub(rsp, 0x38)?;
                asm.movq(xmm1, rdx)?;
                asm.movups(xmm0, xmmword_ptr(rcx + 0x30))?;
                asm.movaps(xmmword_ptr(rsp + 0x20), xmm0)?;
                asm.mov(rcx, qword_ptr(rsp + 0x20))?;
                asm.movq(rdx, xmm1)?;
                asm.mov(r8d, 5)?;
                asm.call(target)?;
                asm.add(rsp, 0x38)?;
                asm.ret()
            }),
        ];
        let expected = [
            Value::Argument(0).plus(0x30).load(8),
            Value::Argument(1),
            Value::Const(5),
        ];
        for (name, build) in forms {
            assert_eq!(handed(build)[..3], expected, "{name}");
        }
    }

    #[test]
    fn a_checked_pointer_is_no_longer_null() {
        let forms: [Form; 2] = [
            ("tested", |asm, target, _| {
                let (mut made, mut out) = (asm.create_label(), asm.create_label());
                asm.xor(eax, eax)?;
                asm.test(rcx, rcx)?;
                asm.je(made)?;
                asm.mov(rax, qword_ptr(rcx + 8))?;
                asm.set_label(&mut made)?;
                asm.test(rax, rax)?;
                asm.je(out)?;
                asm.mov(rcx, qword_ptr(rax + 0x18))?;
                asm.jmp(target)?;
                asm.set_label(&mut out)?;
                asm.ret()
            }),
            ("compared", |asm, target, _| {
                let mut some = asm.create_label();
                asm.xor(edx, edx)?;
                asm.mov(rax, rcx)?;
                asm.test(rcx, rcx)?;
                asm.cmovne(rax, qword_ptr(rcx + 8))?;
                asm.cmove(rax, rdx)?;
                asm.cmp(rax, 0)?;
                asm.jne(some)?;
                asm.ret()?;
                asm.set_label(&mut some)?;
                asm.mov(rcx, qword_ptr(rax + 0x18))?;
                asm.jmp(target)
            }),
        ];
        for (name, build) in forms {
            let first = handed(build).swap_remove(0);
            let made = Value::Argument(0).plus(8).load(8).plus(0x18).load(8);
            assert!(first.may_be(&made), "{name}: {first:?}");
            assert!(
                !first.may_be(&Value::Const(0x18).load(8)),
                "{name}: {first:?}"
            );
        }
    }

    /// The numbers a function answers with while its count is this.
    fn answers(build: fn(&mut CodeAssembler, u64, u64) -> Built, count: u64) -> Vec<Value> {
        let mut sample = Sample::new();
        let check = sample.function(|asm| {
            let mut failed = asm.create_label();
            asm.cmp(rcx, 0x40)?;
            asm.jne(failed)?;
            asm.ret()?;
            asm.set_label(&mut failed)?;
            asm.int3()
        });
        let entry = sample.function(|asm| build(asm, check, 0));
        let image = sample.image();
        let field = Value::Argument(0).plus(8).load(4);
        let trace = trace_given(&image, entry, &not_followed, &|value| {
            (*value == field).then_some(count)
        });
        trace
            .unwrap()
            .events
            .into_iter()
            .filter_map(|event| match event.kind {
                Kind::Return(value) => Some(value),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_known_field_leaves_only_the_way_it_opens() {
        let forms: [Form; 4] = [
            ("jumps", |asm, _, _| {
                let mut other = asm.create_label();
                asm.cmp(dword_ptr(rcx + 8), 3)?;
                asm.jne(other)?;
                asm.mov(eax, 7)?;
                asm.ret()?;
                asm.set_label(&mut other)?;
                asm.mov(eax, 8)?;
                asm.ret()
            }),
            ("moves by condition", |asm, _, _| {
                asm.mov(edx, 8)?;
                asm.mov(eax, 7)?;
                asm.cmp(dword_ptr(rcx + 8), 3)?;
                asm.cmovne(eax, edx)?;
                asm.ret()
            }),
            ("counts from a flag", |asm, _, _| {
                asm.xor(eax, eax)?;
                asm.mov(edx, dword_ptr(rcx + 8))?;
                asm.sub(edx, 3)?;
                asm.setne(al)?;
                asm.add(eax, 7)?;
                asm.ret()
            }),
            ("checks its frame last", |asm, check, _| {
                let (mut other, mut out) = (asm.create_label(), asm.create_label());
                asm.sub(rsp, 0x28)?;
                asm.mov(edx, dword_ptr(rcx + 8))?;
                asm.cmp(edx, 3)?;
                asm.jg(other)?;
                asm.mov(eax, 7)?;
                asm.jmp(out)?;
                asm.set_label(&mut other)?;
                asm.mov(eax, 8)?;
                asm.set_label(&mut out)?;
                asm.mov(rcx, qword_ptr(rsp + 0x20))?;
                asm.call(check)?;
                asm.add(rsp, 0x28)?;
                asm.ret()
            }),
        ];
        for (name, build) in forms {
            assert_eq!(answers(build, 3), [Value::Const(7)], "{name}");
            assert_eq!(answers(build, 4), [Value::Const(8)], "{name}");
        }
    }

    #[test]
    fn a_followed_function_gives_the_saved_registers_back() {
        let mut sample = Sample::new();
        let object = sample.data(16);
        let inner = sample.function(|asm| {
            asm.push(rbx)?;
            asm.xor(ebx, ebx)?;
            asm.mov(dword_ptr(rcx + 8), 1)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let entry = sample.function(|asm| {
            asm.push(rbx)?;
            asm.sub(rsp, 0x20)?;
            asm.lea_at(rbx, object)?;
            asm.mov(rcx, rbx)?;
            asm.call(inner)?;
            asm.mov(rax, rbx)?;
            asm.add(rsp, 0x20)?;
            asm.pop(rbx)?;
            asm.ret()
        });
        let trace = trace(&sample.image(), entry, &|_, _, _| true).unwrap();
        let object = Value::Const(object);
        assert!(trace.events.iter().any(|event| {
            matches!(&event.kind, Kind::Return(value) if event.depth == 0 && *value == object)
        }));
        assert!(trace.memory.contains(&(object.plus(8), 4, Value::Const(1))));
    }

    #[test]
    fn the_jumps_that_decide_about_an_instruction_are_the_ones_around_it() {
        let mut sample = Sample::new();
        let text = sample.text("refused");
        let entry = sample.function(|asm| {
            let (mut skip, mut out) = (asm.create_label(), asm.create_label());
            asm.test(rdx, rdx)?;
            asm.je(skip)?;
            asm.inc(rdx)?;
            asm.set_label(&mut skip)?;
            asm.cmp(qword_ptr(rcx + 8), 0)?;
            asm.jne(out)?;
            asm.lea_at(rax, text)?;
            asm.set_label(&mut out)?;
            asm.ret()
        });
        let image = sample.image();
        let site = image.references(&[text as usize])[0].1 as u64;
        let deciding = decisions(&image, entry, site).unwrap();
        let [(jump, runs_when_taken)] = deciding[..] else {
            panic!("{deciding:?}");
        };
        assert_eq!((jump.mnemonic(), runs_when_taken), (Mnemonic::Jne, false));
    }
}
