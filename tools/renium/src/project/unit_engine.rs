//! How `rbx test --offline` runs Luau: which code becomes machine code, and
//! what ends a run that takes too long.

use std::ffi::{CStr, CString, c_int, c_uint, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mlua::ffi;
use mlua::{Compiler, Function, Lua, Table};

/// The globals whose members change while a script runs. All others are looked
/// up once, when it is loaded.
const MUTABLE: [&str; 8] = [
    "game",
    "Game",
    "workspace",
    "Workspace",
    "script",
    "shared",
    "_G",
    "plugin",
];
/// Both know Renium's stand-ins for Roblox's values, Luau's own do not.
const REPLACED: [&str; 2] = ["type", "typeof"];

pub(super) fn compiler() -> Compiler {
    Compiler::new()
        .set_type_info_level(1)
        .set_vector_ctor("Vector3.new")
        .set_vector_type("Vector3")
        .set_mutable_globals(MUTABLE)
        .set_disabled_builtins(REPLACED)
}

/// Whether a script asks Roblox for machine code.
pub(super) fn is_native(source: &[u8]) -> bool {
    let mut lines = source.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
    (lines.by_ref())
        .take_while(|line| line.is_empty() || line.starts_with(b"--"))
        .any(|line| line == b"--!native")
}

/// Loads a script whose globals are `env`; with `is_hot` as machine code from
/// the start.
pub(super) fn load(
    lua: &Lua,
    name: &str,
    source: &[u8],
    env: &Table,
    is_hot: bool,
) -> mlua::Result<Function> {
    let Ok(code) = compiler().compile(source) else {
        // The error comes with the name of the script that way.
        let chunk = lua.load(source).set_name(format!("={name}"));
        return chunk.set_environment(env.clone()).into_function();
    };
    load_code(lua, name, &code, env, is_hot)
}

/// Loads what a compiler made, whose globals are `env`; with `is_hot` as
/// machine code from the start.
pub(super) fn load_code(
    lua: &Lua,
    name: &str,
    code: &[u8],
    env: &Table,
    is_hot: bool,
) -> mlua::Result<Function> {
    let name = CString::new(format!("={name}")).map_err(mlua::Error::external)?;
    unsafe {
        lua.exec_raw(env, |state| {
            // Luau looks names up in the globals of the thread that loads.
            let thread = ffi::lua_newthread(state);
            ffi::lua_xpush(state, thread, -2);
            ffi::lua_setsafeenv(thread, -1, 1);
            ffi::lua_replace(thread, ffi::LUA_GLOBALSINDEX);
            let status = ffi::luau_load(thread, name.as_ptr(), code.as_ptr().cast(), code.len(), 0);
            if status == ffi::LUA_OK && is_hot {
                ffi::luau_codegen_compile(thread, -1);
            }
            ffi::lua_xmove(thread, state, 1);
            if status != ffi::LUA_OK {
                ffi::lua_error(state);
            }
            ffi::lua_replace(state, 1);
            ffi::lua_settop(state, 1);
        })
    }
}

/// When the first look is taken at what runs. Whatever ends before never pays
/// for machine code.
const FIRST_LOOK: Duration = Duration::from_millis(8);
/// How often one is taken after it.
const LOOK: Duration = Duration::from_millis(1);

type Interrupt = unsafe extern "C-unwind" fn(*mut ffi::lua_State, c_int);

/// Where Luau asks at every loop and call whether somebody wants to interrupt
/// it. Without anybody that costs next to nothing.
#[derive(Clone, Copy)]
struct Bell(*const AtomicPtr<()>);

// Luau reads the place at every turn, so that other threads can write it.
unsafe impl Send for Bell {}

impl Bell {
    fn of(state: *mut ffi::lua_State) -> Self {
        let place = unsafe { ptr::addr_of_mut!((*ffi::lua_callbacks(state)).interrupt) };
        Self(place.cast_const().cast())
    }

    fn ring(self, who: Interrupt) {
        unsafe { (*self.0).store(who as *mut (), Ordering::Release) };
    }

    fn hush(self) {
        unsafe { (*self.0).store(ptr::null_mut(), Ordering::Release) };
    }
}

/// How many functions of the stack are made machine code at a time.
const DEEP: c_int = 6;
/// In kilobytes: a fault that gathers without end stops here, not when the
/// computer has nothing left.
const MOST_MEMORY: c_int = 4 << 20;

/// Makes machine code of the functions that run at this moment.
unsafe extern "C-unwind" fn warm(state: *mut ffi::lua_State, gc: c_int) {
    if gc >= 0 {
        return;
    }
    Bell::of(state).hush();
    unsafe {
        ffi::lua_rawcheckstack(state, 3);
        if ffi::lua_gc(state, ffi::LUA_GCCOUNT, 0) >= MOST_MEMORY {
            end(state, c"the tests hold 4 GB of memory");
        }
        let mut about = std::mem::zeroed::<ffi::lua_Debug>();
        for level in 0..DEEP {
            if ffi::lua_getinfo(state, level, c"fsa".as_ptr(), &mut about) == 0 {
                break;
            }
            if ffi::lua_iscfunction(state, -1) == 0 && !is_own_top(state, &about) {
                ffi::luau_codegen_compile(state, -1);
                // Machine code trusts the types of parameters, which it only
                // looks at when a function begins.
                if about.nparams == 0 {
                    go_on_native(state, level);
                }
            }
            ffi::lua_pop(state, 1);
        }
    }
}

/// Whether the function on the stack is the top of a part of Renium's own side,
/// which has a lot in it and nothing to repeat.
unsafe fn is_own_top(state: *mut ffi::lua_State, about: &ffi::lua_Debug) -> bool {
    unsafe {
        if CStr::from_ptr(about.what) != c"main" {
            return false;
        }
        ffi::lua_getfenv(state, -1);
        let is_own = ffi::lua_rawequal(state, -1, ffi::LUA_GLOBALSINDEX) != 0;
        ffi::lua_pop(state, 1);
        is_own
    }
}

/// The begin of Luau's `lua_State`, `CallInfo`, `Closure` and `Proto`.
#[repr(C)]
struct Thread {
    head: [u8; 8],
    top: *mut c_void,
    base: *mut c_void,
    global: *mut c_void,
    call: *mut Call,
}
#[repr(C)]
struct Call {
    base: *mut c_void,
    function: *mut *const Closure,
    top: *mut c_void,
    next: *const c_uint,
    results: c_int,
    flags: c_uint,
}
#[repr(C)]
struct Closure {
    head: [u8; 8],
    list: *mut c_void,
    env: *mut c_void,
    code: *const Code,
}
#[repr(C)]
struct Code {
    head: [u8; 8],
    constants: *mut c_void,
    first: *const c_uint,
    inner: *mut c_void,
    entry: *const c_uint,
}
/// `LUA_CALLINFO_NATIVE`
const NATIVE: c_uint = 1 << 2;

/// Lets a function that has run for long, and is on the stack, go on as machine
/// code once the call it waits for returns: Luau looks at this flag then.
unsafe fn go_on_native(state: *mut ffi::lua_State, level: c_int) {
    unsafe {
        let thread = &*state.cast::<Thread>();
        let call = thread.call.sub(level as usize);
        let closure = *(*call).function;
        let is_as_known =
            (*thread.call).base == thread.base && closure.cast() == ffi::lua_topointer(state, -1);
        debug_assert!(is_as_known, "this Luau has another layout");
        if !is_as_known {
            return;
        }
        let code = &*(*closure).code;
        if code.entry != code.first {
            (*call).flags |= NATIVE;
        }
    }
}

/// Ends what runs with an error that names its place.
unsafe fn end(state: *mut ffi::lua_State, why: &CStr) -> ! {
    unsafe {
        ffi::luaL_where(state, 0);
        ffi::lua_pushstring(state, why.as_ptr());
        ffi::lua_concat(state, 2);
        ffi::lua_error(state)
    }
}

unsafe extern "C-unwind" fn stop(state: *mut ffi::lua_State, gc: c_int) {
    if gc < 0 {
        unsafe {
            ffi::lua_rawcheckstack(state, 3);
            end(state, c"the tests ran for 120 s");
        }
    }
}

/// Watches a run from a thread of its own, until it is dropped.
pub(super) struct Watch {
    bell: Bell,
    over: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    /// With `warms` what runs long becomes machine code meanwhile.
    pub(super) fn over(lua: &Lua, longest: Duration, warms: bool) -> mlua::Result<Self> {
        let mut bell = None;
        unsafe { lua.exec_raw::<()>((), |state| bell = Some(Bell::of(state)))? };
        let bell = bell.expect("the state was read");
        let (over, ended) = mpsc::channel();
        let end = Instant::now() + longest;
        let thread = std::thread::spawn(move || {
            let bell = bell;
            let mut wait = FIRST_LOOK;
            while let Err(mpsc::RecvTimeoutError::Timeout) = ended.recv_timeout(wait) {
                wait = LOOK;
                if Instant::now() >= end {
                    bell.ring(stop);
                } else if warms {
                    bell.ring(warm);
                }
            }
        });
        Ok(Self {
            bell,
            over: Some(over),
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        drop(self.over.take());
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
        self.bell.hush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUM: &[u8] = b"local function sum(seconds)
    local clock, n, turns = os.clock, 0, 0
    local over = clock() + seconds
    repeat
        for i = 1, 1000 do n = (n * 7 + i) % 1009 end
        turns += 1
    until clock() > over
    return n, turns
end
return sum";

    fn sum(lua: &Lua, is_hot: bool) -> Function {
        let top = load(lua, "sum", SUM, &lua.globals(), is_hot).unwrap();
        top.call(()).unwrap()
    }

    fn is_machine_code(lua: &Lua, function: &Function) -> bool {
        let mut is_machine_code = false;
        unsafe {
            lua.exec_raw::<()>(function, |state| {
                let closure = ffi::lua_topointer(state, -1).cast::<Closure>();
                let code = &*(*closure).code;
                is_machine_code = code.entry != code.first;
                ffi::lua_settop(state, 0);
            })
        }
        .unwrap();
        is_machine_code
    }

    #[test]
    fn what_runs_long_becomes_machine_code_while_it_runs() {
        for (seconds, warms, is_hot, expected) in [
            (0.1, true, false, true),
            (0.0, true, false, false),
            (0.1, false, false, false),
            (0.0, false, true, true),
        ] {
            let lua = Lua::new();
            lua.enable_jit(false);
            let sum = sum(&lua, is_hot);
            {
                let _watch = Watch::over(&lua, Duration::from_secs(60), warms).unwrap();
                let (n, turns) = sum.call::<(f64, u32)>(seconds).unwrap();
                let expected = (0..turns)
                    .flat_map(|_| 1..=1000)
                    .fold(0, |n, i| (n * 7 + i) % 1009);
                assert_eq!(n, f64::from(expected), "the same value after {turns} turns");
            }
            let found = is_machine_code(&lua, &sum);
            assert_eq!(found, expected, "{seconds} s, warms {warms}, hot {is_hot}");
        }
    }

    #[test]
    fn a_run_without_end_is_stopped_where_it_is() {
        let lua = Lua::new();
        let endless = load(
            &lua,
            "Loop",
            b"local n = 0\nwhile true do n += 1 end",
            &lua.globals(),
            false,
        );
        let _watch = Watch::over(&lua, Duration::from_millis(30), false).unwrap();
        let error = endless.unwrap().call::<()>(()).unwrap_err().to_string();
        assert!(error.contains("Loop:2: the tests ran for 120 s"), "{error}");
    }
}
