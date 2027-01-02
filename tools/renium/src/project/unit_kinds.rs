//! The values of Roblox that offline tests use most, such as CFrame and
//! Vector2, as userdata of Luau with what is asked of them most. What is rare
//! stands in unit_tests.luau, which gives each kind its metatable.

use std::ffi::{CStr, c_char, c_int};
use std::slice;

use mlua::ffi;
use mlua::{Function, Lua, Table};

type State = *mut ffi::lua_State;
type Run = unsafe extern "C-unwind" fn(State) -> c_int;
type Triple = [f32; 3];

macro_rules! atoms {
    ($($name:ident)*) => {
        /// The names of members that Luau hands over as a number.
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(i16)]
        enum Atom { $($name),* }
        const ATOMS: &[(&str, Atom)] = &[$((stringify!($name), Atom::$name)),*];
    };
}
atoms! {
    X Y Z x y z Position p Rotation LookVector lookVector RightVector UpVector XVector YVector
    ZVector Magnitude magnitude Unit unit R G B Scale Offset
    Width Height Inverse ToWorldSpace ToObjectSpace PointToWorldSpace PointToObjectSpace
    VectorToWorldSpace VectorToObjectSpace GetComponents Dot Cross Lerp Max Min
}

unsafe extern "C-unwind" fn atom_of(_: State, text: *const c_char, length: usize) -> i16 {
    let text = unsafe { slice::from_raw_parts(text.cast::<u8>(), length) };
    let known = ATOMS.iter().position(|(name, _)| name.as_bytes() == text);
    known.map_or(-1, |at| at as i16)
}

fn atom(number: c_int) -> Option<Atom> {
    usize::try_from(number).ok().map(|at| ATOMS[at].1)
}

/// The name scripts know the kind of an argument by.
unsafe fn named_kind(state: State, at: c_int) -> *const c_char {
    unsafe {
        if ffi::lua_type(state, at) == ffi::LUA_TTABLE && ffi::lua_getmetatable(state, at) != 0 {
            ffi::lua_rawgetfield(state, -1, c"__type".as_ptr());
            let name = ffi::lua_tostring(state, -1);
            if !name.is_null() {
                return name;
            }
        }
        match ffi::lua_type(state, at) {
            ffi::LUA_TNONE => c"nil".as_ptr(),
            _ => ffi::luaL_typename(state, at),
        }
    }
}

unsafe fn refuse(state: State, at: c_int, wanted: &CStr) -> ! {
    unsafe {
        let given = named_kind(state, at);
        ffi::luaL_error(
            state,
            c"invalid argument #%d (%s expected, got %s)".as_ptr(),
            at,
            wanted.as_ptr(),
            given,
        )
    }
}

/// Ends the call as Roblox does where a function takes exactly what it names.
unsafe fn refuse_cast(state: State, at: c_int, wanted: &CStr) -> ! {
    unsafe {
        if ffi::lua_isnoneornil(state, at) != 0 {
            ffi::luaL_error(state, c"Argument %d missing or nil".as_ptr(), at)
        }
        let given = match ffi::lua_type(state, at) {
            ffi::LUA_TNUMBER => c"double".as_ptr(),
            _ => named_kind(state, at),
        };
        ffi::luaL_error(
            state,
            c"Unable to cast %s to %s".as_ptr(),
            given,
            wanted.as_ptr(),
        )
    }
}

/// A number as Roblox keeps it; what is none counts as 0.
unsafe fn loose(state: State, at: c_int) -> f32 {
    unsafe { ffi::lua_tonumber(state, at) as f32 }
}

unsafe fn number(state: State, at: c_int) -> f64 {
    unsafe {
        let mut is_number = 0;
        let number = ffi::lua_tonumberx(state, at, &mut is_number);
        if is_number == 0 {
            refuse_cast(state, at, c"double");
        }
        number
    }
}

unsafe fn maybe_vector(state: State, at: c_int) -> Option<Triple> {
    let vector = unsafe { ffi::lua_tovector(state, at) };
    (!vector.is_null()).then(|| unsafe { *vector.cast::<Triple>() })
}

unsafe fn vector(state: State, at: c_int) -> Triple {
    unsafe { maybe_vector(state, at).unwrap_or_else(|| refuse(state, at, c"Vector3")) }
}

unsafe fn asked_vector(state: State, at: c_int) -> Triple {
    unsafe {
        maybe_vector(state, at)
            .unwrap_or_else(|| ffi::luaL_typeerror(state, at, c"Vector3".as_ptr()))
    }
}

unsafe fn push_vector(state: State, [x, y, z]: Triple) {
    unsafe { ffi::lua_pushvector(state, x, y, z) };
}

unsafe fn push_number(state: State, number: impl Into<f64>) {
    unsafe { ffi::lua_pushnumber(state, number.into()) };
}

/// A kind of value: its fields, its functions and how it is told apart.
trait Kind: Copy + PartialEq + 'static {
    const TAG: c_int;
    const NAME: &'static CStr;
    /// What it is called where a function takes nothing else.
    const CAST: &'static CStr = Self::NAME;
    /// The functions `call` has.
    const CALLS: &'static [Atom] = &[];

    unsafe fn push(self, state: State) {
        unsafe {
            let size = size_of::<Self>();
            let place = ffi::lua_newuserdatataggedwithmetatable(state, size, Self::TAG);
            place.cast::<Self>().write_unaligned(self);
        }
    }

    unsafe fn maybe(state: State, at: c_int) -> Option<Self> {
        let place = unsafe { ffi::lua_touserdatatagged(state, at, Self::TAG) };
        (!place.is_null()).then(|| unsafe { place.cast::<Self>().read_unaligned() })
    }

    unsafe fn get(state: State, at: c_int) -> Self {
        unsafe { Self::maybe(state, at).unwrap_or_else(|| refuse(state, at, Self::NAME)) }
    }

    unsafe fn cast(state: State, at: c_int) -> Self {
        unsafe { Self::maybe(state, at).unwrap_or_else(|| refuse_cast(state, at, Self::CAST)) }
    }

    /// Pushes a field.
    unsafe fn field(self, state: State, name: Atom) -> bool;

    /// Runs a function of it, whose arguments start at the second place.
    unsafe fn call(self, _state: State, _name: Atom) -> Option<c_int> {
        None
    }
}

unsafe extern "C-unwind" fn index<K: Kind>(state: State) -> c_int {
    unsafe {
        let mut known = -1;
        ffi::lua_tostringatom(state, 2, &mut known);
        if let (Some(name), Some(held)) = (atom(known), K::maybe(state, 1))
            && held.field(state, name)
        {
            return 1;
        }
        other_field(state)
    }
}

/// What the Luau side has under a name: a function, a rare field or an error.
unsafe fn other_field(state: State) -> c_int {
    unsafe {
        ffi::lua_settop(state, 2);
        ffi::lua_pushvalue(state, ffi::lua_upvalueindex(1));
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, 2, 1);
        1
    }
}

unsafe extern "C-unwind" fn namecall<K: Kind>(state: State) -> c_int {
    unsafe {
        let mut known = -1;
        let name = ffi::lua_namecallatom(state, &mut known);
        if let (Some(atom), Some(held)) = (atom(known), K::maybe(state, 1))
            && let Some(count) = held.call(state, atom)
        {
            return count;
        }
        other_call(state, name)
    }
}

unsafe fn other_call(state: State, name: *const c_char) -> c_int {
    unsafe {
        let given = ffi::lua_gettop(state);
        ffi::lua_pushvalue(state, ffi::lua_upvalueindex(1));
        ffi::lua_pushvalue(state, 1);
        ffi::lua_pushstring(state, name);
        ffi::lua_call(state, 2, 1);
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, given, ffi::LUA_MULTRET);
        ffi::lua_gettop(state)
    }
}

/// A function of a kind that is asked for without a colon.
unsafe extern "C-unwind" fn called<K: Kind>(state: State) -> c_int {
    unsafe {
        let name = atom(ffi::lua_tointeger(state, ffi::lua_upvalueindex(1)) as c_int);
        let held = K::cast(state, 1);
        name.and_then(|name| held.call(state, name)).unwrap_or(0)
    }
}

unsafe extern "C-unwind" fn equal<K: Kind>(state: State) -> c_int {
    unsafe {
        let same = K::maybe(state, 1)
            .zip(K::maybe(state, 2))
            .is_some_and(|(one, other)| one == other);
        ffi::lua_pushboolean(state, same.into());
        1
    }
}

// Three numbers --------------------------------------------------------------

fn each(one: Triple, other: Triple, run: impl Fn(f32, f32) -> f32) -> Triple {
    [0, 1, 2].map(|at| run(one[at], other[at]))
}

fn sum(one: Triple, other: Triple) -> Triple {
    each(one, other, |a, b| a + b)
}

fn less(one: Triple, other: Triple) -> Triple {
    each(one, other, |a, b| a - b)
}

fn dot(one: Triple, other: Triple) -> f32 {
    one[0] * other[0] + one[1] * other[1] + one[2] * other[2]
}

fn cross(one: Triple, other: Triple) -> Triple {
    [
        one[1] * other[2] - one[2] * other[1],
        one[2] * other[0] - one[0] * other[2],
        one[0] * other[1] - one[1] * other[0],
    ]
}

fn length(one: Triple) -> f32 {
    dot(one, one).sqrt()
}

fn unit(one: Triple) -> Triple {
    let by = 1.0 / length(one);
    one.map(|part| part * by)
}

// CFrame ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Frame {
    at: Triple,
    rows: [Triple; 3],
}

const STILL: Frame = Frame {
    at: [0.0; 3],
    rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
};

impl Frame {
    fn of(at: Triple, right: Triple, up: Triple, back: Triple) -> Self {
        let rows = [0, 1, 2].map(|row| [right[row], up[row], back[row]]);
        Self { at, rows }
    }

    fn side(self, column: usize) -> Triple {
        self.rows.map(|row| row[column])
    }

    fn turned(self, value: Triple) -> Triple {
        let [x, y, z] = value.map(f64::from);
        self.rows.map(|row| {
            let [a, b, c] = row.map(f64::from);
            (a * x + b * y + c * z) as f32
        })
    }

    fn point(self, value: Triple) -> Triple {
        sum(self.at, self.turned(value))
    }

    fn times(self, other: Self) -> Self {
        let [right, up, back] = [0, 1, 2].map(|column| self.turned(other.side(column)));
        Self::of(self.point(other.at), right, up, back)
    }

    fn inverse(self) -> Self {
        let away = self.at.map(|part| -part);
        let rows = [0, 1, 2].map(|column| self.side(column));
        Self {
            at: rows.map(|side| dot(side, away)),
            rows,
        }
    }

    /// The rotation of a quaternion of any length.
    fn turned_by(x: f64, y: f64, z: f64, w: f64) -> Self {
        let size = x * x + y * y + z * z + w * w;
        if size == 0.0 {
            return STILL;
        }
        let s = 2.0 / size;
        let rows = [
            [
                1.0 - s * (y * y + z * z),
                s * (x * y - z * w),
                s * (x * z + y * w),
            ],
            [
                s * (x * y + z * w),
                1.0 - s * (x * x + z * z),
                s * (y * z - x * w),
            ],
            [
                s * (x * z - y * w),
                s * (y * z + x * w),
                1.0 - s * (x * x + y * y),
            ],
        ];
        Self {
            at: [0.0; 3],
            rows: rows.map(|row| row.map(|part| part as f32)),
        }
    }

    fn about(axis: Triple, angle: f64) -> Self {
        let by = (angle / 2.0).sin() as f32;
        let [x, y, z] = unit(axis).map(|part| f64::from(part * by));
        Self::turned_by(x, y, z, (angle / 2.0).cos())
    }

    /// The product of a rotation about each axis, in the order given.
    fn angles(angles: [f64; 3], order: [usize; 3]) -> Self {
        let [one, two, three] = order.map(|axis| Self::about(STILL.rows[axis], angles[axis]));
        one.times(two).times(three)
    }

    fn look(at: Triple, target: Triple, up: Option<Triple>) -> Self {
        let back = unit(less(at, target));
        // Along the direction that is up, Studio takes X for it, then Y.
        for above in [up.unwrap_or(STILL.rows[1]), STILL.rows[0], STILL.rows[1]] {
            let right = cross(above, back);
            if f64::from(length(right)) >= 1e-6 {
                let right = unit(right);
                return Self::of(at, right, cross(back, right), back);
            }
        }
        Self::of(at, back, back, back)
    }
}

impl Kind for Frame {
    const TAG: c_int = 100;
    const NAME: &'static CStr = c"CFrame";
    const CAST: &'static CStr = c"CoordinateFrame";
    const CALLS: &'static [Atom] = &[
        Atom::Inverse,
        Atom::ToWorldSpace,
        Atom::ToObjectSpace,
        Atom::PointToWorldSpace,
        Atom::PointToObjectSpace,
        Atom::VectorToWorldSpace,
        Atom::VectorToObjectSpace,
        Atom::GetComponents,
    ];

    unsafe fn field(self, state: State, name: Atom) -> bool {
        let part = match name {
            Atom::X | Atom::x => self.at[0],
            Atom::Y | Atom::y => self.at[1],
            Atom::Z | Atom::z => self.at[2],
            _ => {
                let side = match name {
                    Atom::Position | Atom::p => self.at,
                    Atom::LookVector | Atom::lookVector => self.side(2).map(|part| -part),
                    Atom::RightVector | Atom::XVector => self.side(0),
                    Atom::UpVector | Atom::YVector => self.side(1),
                    Atom::ZVector => self.side(2),
                    Atom::Rotation => {
                        let at = [0.0; 3];
                        unsafe { Self { at, ..self }.push(state) };
                        return true;
                    }
                    _ => return false,
                };
                unsafe { push_vector(state, side) };
                return true;
            }
        };
        unsafe { push_number(state, part) };
        true
    }

    unsafe fn call(self, state: State, name: Atom) -> Option<c_int> {
        let given = unsafe { ffi::lua_gettop(state) };
        // Each of these takes any number of arguments, and gives back as many.
        let points = |run: &dyn Fn(Triple) -> Triple| unsafe {
            ffi::luaL_checkstack(state, given, c"too many points".as_ptr());
            if given == 1 {
                push_vector(state, run([0.0; 3]));
                return Some(1);
            }
            for at in 2..=given {
                push_vector(state, run(vector(state, at)));
            }
            Some(given - 1)
        };
        let frames = |run: &dyn Fn(Self) -> Self| unsafe {
            ffi::luaL_checkstack(state, given, c"too many CFrames".as_ptr());
            for at in 2..=given.max(2) {
                run(Self::get(state, at)).push(state);
            }
            Some(given.max(2) - 1)
        };
        match name {
            Atom::Inverse => unsafe {
                self.inverse().push(state);
                Some(1)
            },
            Atom::ToWorldSpace => frames(&|other| self.times(other)),
            Atom::ToObjectSpace => {
                let back = self.inverse();
                frames(&|other| back.times(other))
            }
            Atom::PointToWorldSpace => points(&|point| self.point(point)),
            Atom::PointToObjectSpace => {
                let back = self.inverse();
                points(&|point| back.point(point))
            }
            Atom::VectorToWorldSpace => points(&|value| self.turned(value)),
            Atom::VectorToObjectSpace => {
                let back = self.inverse();
                points(&|value| back.turned(value))
            }
            Atom::GetComponents => unsafe {
                ffi::luaL_checkstack(state, 12, c"too many numbers".as_ptr());
                for part in self.at.iter().chain(self.rows.iter().flatten()) {
                    push_number(state, *part);
                }
                Some(12)
            },
            _ => None,
        }
    }
}

unsafe extern "C-unwind" fn frame_times(state: State) -> c_int {
    unsafe {
        let one = Frame::get(state, 1);
        match maybe_vector(state, 2) {
            Some(value) => push_vector(state, one.point(value)),
            None => match Frame::maybe(state, 2) {
                Some(other) => one.times(other).push(state),
                None => refuse(state, 2, c"Vector3"),
            },
        }
        1
    }
}

unsafe extern "C-unwind" fn frame_plus(state: State) -> c_int {
    unsafe {
        let (one, by) = (Frame::get(state, 1), vector(state, 2));
        let at = sum(one.at, by);
        Frame { at, ..one }.push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_less(state: State) -> c_int {
    unsafe {
        let (one, by) = (Frame::get(state, 1), vector(state, 2));
        let at = less(one.at, by);
        Frame { at, ..one }.push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_new(state: State) -> c_int {
    unsafe {
        let made = match (maybe_vector(state, 1), maybe_vector(state, 2)) {
            (Some(at), Some(target)) => Frame::look(at, target, None),
            (Some(at), None) => Frame { at, ..STILL },
            _ => {
                let given = ffi::lua_gettop(state);
                let turn = match given {
                    0 | 3 => STILL,
                    1 | 2 => ffi::luaL_typeerror(state, 1, c"Vector3".as_ptr()),
                    7 => {
                        let [x, y, z, w] = [4, 5, 6, 7].map(|at| ffi::lua_tonumber(state, at));
                        Frame::turned_by(x, y, z, w)
                    }
                    12 => Frame {
                        rows: [4, 7, 10].map(|row| [0, 1, 2].map(|at| loose(state, row + at))),
                        ..STILL
                    },
                    _ => ffi::luaL_error(state, c"Invalid number of arguments: %d".as_ptr(), given),
                };
                let at = [1, 2, 3].map(|at| loose(state, at));
                Frame { at, ..turn }
            }
        };
        made.push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_look(state: State) -> c_int {
    unsafe {
        let (at, target, up) = (
            asked_vector(state, 1),
            asked_vector(state, 2),
            maybe_vector(state, 3),
        );
        Frame::look(at, target, up).push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_along(state: State) -> c_int {
    unsafe {
        let (at, way, up) = (
            asked_vector(state, 1),
            asked_vector(state, 2),
            maybe_vector(state, 3),
        );
        Frame::look(at, sum(at, way), up).push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_about(state: State) -> c_int {
    unsafe {
        Frame::about(vector(state, 1), number(state, 2)).push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_angles(state: State) -> c_int {
    unsafe {
        let order = ffi::lua_tostring(state, ffi::lua_upvalueindex(1)).cast::<u8>();
        let order = [0, 1, 2].map(|at| usize::from(*order.add(at) - b'X'));
        let [z, y, x] = [3, 2, 1].map(|at| number(state, at));
        let angles = [x, y, z];
        Frame::angles(angles, order).push(state);
        1
    }
}

unsafe extern "C-unwind" fn frame_matrix(state: State) -> c_int {
    unsafe {
        let (at, right, up) = (
            asked_vector(state, 1),
            asked_vector(state, 2),
            asked_vector(state, 3),
        );
        let back = maybe_vector(state, 4).unwrap_or_else(|| unit(cross(right, up)));
        Frame::of(at, right, up, back).push(state);
        1
    }
}

// Vector2 --------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Pair([f32; 2]);

impl Kind for Pair {
    const TAG: c_int = 101;
    const NAME: &'static CStr = c"Vector2";
    const CALLS: &'static [Atom] = &[Atom::Dot, Atom::Cross, Atom::Lerp];

    unsafe fn field(self, state: State, name: Atom) -> bool {
        let [x, y] = self.0.map(f64::from);
        let size = (x * x + y * y).sqrt();
        unsafe {
            match name {
                Atom::X | Atom::x => push_number(state, x),
                Atom::Y | Atom::y => push_number(state, y),
                Atom::Magnitude | Atom::magnitude => push_number(state, size),
                Atom::Unit | Atom::unit => {
                    Self([x, y].map(|part| (part / size) as f32)).push(state)
                }
                _ => return false,
            }
        }
        true
    }

    unsafe fn call(self, state: State, name: Atom) -> Option<c_int> {
        if !Self::CALLS.contains(&name) {
            return None;
        }
        unsafe {
            let ([x, y], [a, b]) = (self.0.map(f64::from), Self::cast(state, 2).0.map(f64::from));
            match name {
                Atom::Dot => push_number(state, x * a + y * b),
                Atom::Cross => push_number(state, x * b - y * a),
                _ => {
                    let share = number(state, 3);
                    let part = |from: f64, to: f64| {
                        let by = f64::from((to - from) as f32) * share;
                        (from + f64::from(by as f32)) as f32
                    };
                    Self([part(x, a), part(y, b)]).push(state);
                }
            }
        }
        Some(1)
    }
}

/// Vector2s, or one and a number for both of its parts.
unsafe fn pairs(state: State, run: impl Fn(f64, f64) -> f64) -> c_int {
    unsafe {
        let side = |at| match Pair::maybe(state, at) {
            Some(Pair(pair)) => pair.map(f64::from),
            None if ffi::lua_type(state, at) == ffi::LUA_TNUMBER => {
                [ffi::lua_tonumber(state, at); 2]
            }
            None => refuse(state, at, Pair::NAME),
        };
        let (one, other) = (side(1), side(2));
        Pair([0, 1].map(|at| run(one[at], other[at]) as f32)).push(state);
        1
    }
}

unsafe extern "C-unwind" fn pair_plus(state: State) -> c_int {
    unsafe {
        let (Pair(one), Pair(other)) = (Pair::get(state, 1), Pair::get(state, 2));
        Pair([one[0] + other[0], one[1] + other[1]]).push(state);
        1
    }
}

unsafe extern "C-unwind" fn pair_less(state: State) -> c_int {
    unsafe {
        let (Pair(one), Pair(other)) = (Pair::get(state, 1), Pair::get(state, 2));
        Pair([one[0] - other[0], one[1] - other[1]]).push(state);
        1
    }
}

unsafe extern "C-unwind" fn pair_times(state: State) -> c_int {
    unsafe {
        for at in [1, 2] {
            if Pair::maybe(state, at).is_none() && ffi::lua_type(state, at) != ffi::LUA_TNUMBER {
                ffi::luaL_error(
                    state,
                    c"attempt to multiply a Vector2 with an incompatible value type or nil"
                        .as_ptr(),
                );
            }
        }
        pairs(state, |a, b| a * b)
    }
}

unsafe extern "C-unwind" fn pair_over(state: State) -> c_int {
    unsafe { pairs(state, |a, b| a / b) }
}

unsafe extern "C-unwind" fn pair_whole(state: State) -> c_int {
    unsafe { pairs(state, |a, b| f64::from((a as f32 / b as f32).floor())) }
}

unsafe extern "C-unwind" fn pair_minus(state: State) -> c_int {
    unsafe {
        Pair(Pair::get(state, 1).0.map(|part| -part)).push(state);
        1
    }
}

unsafe extern "C-unwind" fn pair_new(state: State) -> c_int {
    unsafe {
        Pair([loose(state, 1), loose(state, 2)]).push(state);
        1
    }
}

// Color3 ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Color(Triple);

impl Kind for Color {
    const TAG: c_int = 102;
    const NAME: &'static CStr = c"Color3";
    const CALLS: &'static [Atom] = &[Atom::Lerp];

    unsafe fn field(self, state: State, name: Atom) -> bool {
        let part = match name {
            Atom::R => self.0[0],
            Atom::G => self.0[1],
            Atom::B => self.0[2],
            _ => return false,
        };
        unsafe { push_number(state, part) };
        true
    }

    unsafe fn call(self, state: State, name: Atom) -> Option<c_int> {
        if name != Atom::Lerp {
            return None;
        }
        unsafe {
            let (other, share) = (Self::cast(state, 2), number(state, 3));
            let part = |at: usize| {
                let (from, to) = (f64::from(self.0[at]), f64::from(other.0[at]));
                (from + (to - from) * share) as f32
            };
            Self([0, 1, 2].map(part)).push(state);
        }
        Some(1)
    }
}

unsafe extern "C-unwind" fn color_new(state: State) -> c_int {
    unsafe {
        Color([1, 2, 3].map(|at| loose(state, at))).push(state);
        1
    }
}

unsafe extern "C-unwind" fn color_bytes(state: State) -> c_int {
    unsafe {
        Color([1, 2, 3].map(|at| (ffi::lua_tonumber(state, at) / 255.0) as f32)).push(state);
        1
    }
}

// UDim and UDim2 -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Side([f32; 2]);

impl Kind for Side {
    const TAG: c_int = 103;
    const NAME: &'static CStr = c"UDim";

    unsafe fn field(self, state: State, name: Atom) -> bool {
        let part = match name {
            Atom::Scale => self.0[0],
            Atom::Offset => self.0[1],
            _ => return false,
        };
        unsafe { push_number(state, part) };
        true
    }
}

/// The two parts of a UDim, whose offset is whole.
unsafe fn side_at(state: State, at: c_int) -> [f32; 2] {
    unsafe { [loose(state, at), loose(state, at + 1).trunc()] }
}

unsafe extern "C-unwind" fn side_minus(state: State) -> c_int {
    unsafe {
        Side(Side::get(state, 1).0.map(|part| -part)).push(state);
        1
    }
}

unsafe extern "C-unwind" fn side_plus(state: State) -> c_int {
    unsafe {
        let (Side(one), Side(other)) = (Side::get(state, 1), Side::get(state, 2));
        Side([one[0] + other[0], one[1] + other[1]]).push(state);
        1
    }
}

unsafe extern "C-unwind" fn side_less(state: State) -> c_int {
    unsafe {
        let (Side(one), Side(other)) = (Side::get(state, 1), Side::get(state, 2));
        Side([one[0] - other[0], one[1] - other[1]]).push(state);
        1
    }
}

unsafe extern "C-unwind" fn side_new(state: State) -> c_int {
    unsafe {
        Side(side_at(state, 1)).push(state);
        1
    }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
struct Sides([f32; 4]);

impl Kind for Sides {
    const TAG: c_int = 104;
    const NAME: &'static CStr = c"UDim2";

    unsafe fn field(self, state: State, name: Atom) -> bool {
        let [a, b, c, d] = self.0;
        let side = match name {
            Atom::X | Atom::Width => [a, b],
            Atom::Y | Atom::Height => [c, d],
            _ => return false,
        };
        unsafe { Side(side).push(state) };
        true
    }
}

unsafe extern "C-unwind" fn sides_plus(state: State) -> c_int {
    unsafe {
        let (Sides(one), Sides(other)) = (Sides::get(state, 1), Sides::get(state, 2));
        Sides([0, 1, 2, 3].map(|at| one[at] + other[at])).push(state);
        1
    }
}

unsafe extern "C-unwind" fn sides_less(state: State) -> c_int {
    unsafe {
        let (Sides(one), Sides(other)) = (Sides::get(state, 1), Sides::get(state, 2));
        Sides([0, 1, 2, 3].map(|at| one[at] - other[at])).push(state);
        1
    }
}

unsafe extern "C-unwind" fn sides_new(state: State) -> c_int {
    unsafe {
        let parts = match (Side::maybe(state, 1), Side::maybe(state, 2)) {
            (Some(Side([a, b])), other) => {
                let Side([c, d]) = other.unwrap_or(Side([0.0; 2]));
                [a, b, c, d]
            }
            _ => {
                let ([a, b], [c, d]) = (side_at(state, 1), side_at(state, 3));
                [a, b, c, d]
            }
        };
        Sides(parts).push(state);
        1
    }
}

unsafe extern "C-unwind" fn sides_scale(state: State) -> c_int {
    unsafe {
        Sides([loose(state, 1), 0.0, loose(state, 2), 0.0]).push(state);
        1
    }
}

unsafe extern "C-unwind" fn sides_offset(state: State) -> c_int {
    unsafe {
        Sides([0.0, loose(state, 1).trunc(), 0.0, loose(state, 2).trunc()]).push(state);
        1
    }
}

// Vector3 --------------------------------------------------------------------

unsafe extern "C-unwind" fn vector_index(state: State) -> c_int {
    unsafe {
        let mut known = -1;
        ffi::lua_tostringatom(state, 2, &mut known);
        let held = vector(state, 1);
        match atom(known) {
            Some(Atom::X | Atom::x) => push_number(state, held[0]),
            Some(Atom::Y | Atom::y) => push_number(state, held[1]),
            Some(Atom::Z | Atom::z) => push_number(state, held[2]),
            Some(Atom::Magnitude | Atom::magnitude) => push_number(state, length(held)),
            Some(Atom::Unit | Atom::unit) => push_vector(state, unit(held)),
            _ => return other_field(state),
        }
        1
    }
}

unsafe extern "C-unwind" fn vector_namecall(state: State) -> c_int {
    unsafe {
        let mut known = -1;
        let name = ffi::lua_namecallatom(state, &mut known);
        let one = vector(state, 1);
        let name = match atom(known) {
            Some(atom @ (Atom::Dot | Atom::Cross | Atom::Lerp)) => atom,
            Some(atom @ (Atom::Max | Atom::Min)) if ffi::lua_gettop(state) == 2 => atom,
            _ => return other_call(state, name),
        };
        let other = vector(state, 2);
        match name {
            Atom::Dot => push_number(state, dot(one, other)),
            Atom::Cross => push_vector(state, cross(one, other)),
            Atom::Max => push_vector(state, each(one, other, |a, b| if b > a { b } else { a })),
            Atom::Min => push_vector(state, each(one, other, |a, b| if b < a { b } else { a })),
            _ => {
                let share = number(state, 3) as f32;
                push_vector(state, each(one, other, |a, b| a + (b - a) * share));
            }
        }
        1
    }
}

// What the Luau side gets ----------------------------------------------------

const TIMES: (&CStr, Run) = (c"__mul", frame_times);

unsafe fn put(state: State, name: &CStr, run: Run, upvalues: c_int) {
    unsafe {
        ffi::lua_pushcclosurek(state, run, name.as_ptr(), upvalues, None);
        ffi::lua_setfield(state, 1, name.as_ptr());
    }
}

/// Gives a metatable what the kind does, and Luau the metatable. On the stack
/// lie the metatable, what finds a rare member and the table of functions.
unsafe fn settle<K: Kind>(state: State, operators: &[(&CStr, Run)]) {
    unsafe {
        for (name, run) in [
            (c"__index", index::<K> as Run),
            (c"__namecall", namecall::<K>),
        ] {
            ffi::lua_pushvalue(state, 2);
            put(state, name, run, 1);
        }
        put(state, c"__eq", equal::<K>, 0);
        for (name, run) in operators {
            put(state, name, *run, 0);
        }
        for name in K::CALLS {
            let text = ATOMS[*name as usize].0;
            ffi::lua_pushlstring_(state, text.as_ptr().cast(), text.len());
            ffi::lua_pushinteger(state, *name as ffi::lua_Integer);
            ffi::lua_pushcclosurek(state, called::<K>, K::NAME.as_ptr(), 1, None);
            ffi::lua_rawset(state, 3);
        }
        // Luau does not keep the metatable of a tag alive by itself.
        ffi::lua_pushvalue(state, 1);
        ffi::lua_setfield(state, ffi::LUA_REGISTRYINDEX, K::NAME.as_ptr());
        ffi::lua_pushvalue(state, 1);
        ffi::lua_setuserdatametatable(state, K::TAG);
    }
}

unsafe fn settle_named(state: State, name: &str) {
    unsafe {
        match name {
            "CFrame" => settle::<Frame>(
                state,
                &[TIMES, (c"__add", frame_plus), (c"__sub", frame_less)],
            ),
            "Vector2" => settle::<Pair>(
                state,
                &[
                    (c"__add", pair_plus),
                    (c"__sub", pair_less),
                    (c"__mul", pair_times),
                    (c"__div", pair_over),
                    (c"__idiv", pair_whole),
                    (c"__unm", pair_minus),
                ],
            ),
            "Color3" => settle::<Color>(state, &[]),
            "UDim" => settle::<Side>(
                state,
                &[
                    (c"__add", side_plus),
                    (c"__sub", side_less),
                    (c"__unm", side_minus),
                ],
            ),
            "UDim2" => settle::<Sides>(state, &[(c"__add", sides_plus), (c"__sub", sides_less)]),
            _ => {
                for (name, run) in [
                    (c"__index", vector_index as Run),
                    (c"__namecall", vector_namecall),
                ] {
                    ffi::lua_pushvalue(state, 2);
                    put(state, name, run, 1);
                }
                ffi::lua_pushvector(state, 0.0, 0.0, 0.0);
                ffi::lua_pushvalue(state, 1);
                ffi::lua_setmetatable(state, -2);
            }
        }
        ffi::lua_settop(state, 0);
    }
}

/// By the name in `make`: what Roblox calls it, and what it runs.
const MAKERS: [(&str, &CStr, Run); 12] = [
    ("CFrame", c"new", frame_new),
    ("lookAt", c"lookAt", frame_look),
    ("lookAlong", c"lookAlong", frame_along),
    ("fromAxisAngle", c"fromAxisAngle", frame_about),
    ("fromMatrix", c"fromMatrix", frame_matrix),
    ("Vector2", c"new", pair_new),
    ("Color3", c"new", color_new),
    ("fromRGB", c"fromRGB", color_bytes),
    ("UDim", c"new", side_new),
    ("UDim2", c"new", sides_new),
    ("fromScale", c"fromScale", sides_scale),
    ("fromOffset", c"fromOffset", sides_offset),
];

/// `kind` gives a metatable to one of the kinds here, `make` has what makes
/// them.
pub(super) fn add_to(lua: &Lua, host: &Table) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<()>((), |state| {
            (*ffi::lua_callbacks(state)).useratom = Some(atom_of);
        })?;
    }
    host.set(
        "kind",
        lua.create_function(
            |lua, (name, meta, rare, functions): (String, Table, Function, Table)| unsafe {
                lua.exec_raw::<()>((meta, rare, functions), |state| settle_named(state, &name))
            },
        )?,
    )?;
    let make = lua.create_table()?;
    for (name, shown, run) in MAKERS {
        let made = unsafe {
            lua.exec_raw::<Function>((), |state| {
                ffi::lua_pushcclosurek(state, run, shown.as_ptr(), 0, None);
            })?
        };
        make.set(name, made)?;
    }
    host.set("make", make)?;
    host.set(
        "angles",
        lua.create_function(|lua, order: String| unsafe {
            lua.exec_raw::<Function>(order, |state| {
                ffi::lua_pushcclosurek(state, frame_angles, c"fromEulerAngles".as_ptr(), 1, None);
            })
        })?,
    )
}
