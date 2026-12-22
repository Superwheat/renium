//! Virtual gamepad, key and mouse button input through a Play client's
//! reflected VirtualInputManager.
use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::studio::native::serializer::functions as native_functions;

pub(super) struct Member {
    name: &'static str,
    pub(super) signature: &'static str,
}

const CONNECT: Member = Member {
    name: "HandleGamepadConnect",
    signature: ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@$00@Reflection@RBX@@",
};
const DISCONNECT: Member = Member {
    name: "HandleGamepadDisconnect",
    signature: CONNECT.signature,
};
const BUTTON: Member = Member {
    name: "HandleGamepadButtonInput",
    signature: ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXHW4KeyCode@2@H@Z$0A@$02@Reflection@RBX@@",
};
const AXIS: Member = Member {
    name: "HandleGamepadAxisInput",
    signature: ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXHW4KeyCode@2@MMM@Z$0A@$04@Reflection@RBX@@",
};
pub(super) const KEY: Member = Member {
    name: "SendKeyEvent",
    signature: ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AX_NW4KeyCode@2@0V?$shared_ptr@VInstance@RBX@@@std@@@Z$0A@$03@Reflection@RBX@@",
};
pub(super) const MOUSE_BUTTON: Member = Member {
    name: "SendMouseButtonEvent",
    signature: ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXHHH_NV?$shared_ptr@VInstance@RBX@@@std@@H@Z$0A@$05@Reflection@RBX@@",
};
const MEMBERS: [Member; 6] = [CONNECT, DISCONNECT, BUTTON, AXIS, KEY, MOUSE_BUTTON];

// UserInputService maps deviceId -> UserInputType and assigns the first free
// Gamepad1..Gamepad8 slot; 12345 sits outside Windows XInput's 0..3 ids.
pub(crate) const VIRTUAL_DEVICE_ID: i32 = 12345;
const HELPER_TIMEOUT_MS: u32 = 3000;
const RELEASE_TIMEOUT_MS: u32 = 1000;
const CLEANUP_TIMEOUT_MS: u32 = 400;

#[derive(Clone, Debug, Default)]
pub(crate) struct GamepadInitialState {
    pub(crate) player_name: String,
    pub(crate) nonce: String,
    pub(crate) existing_slot: Option<String>,
    pub(crate) held_buttons: Vec<(&'static str, i32)>,
    pub(crate) sticks: Vec<(&'static str, i32, f32, f32)>,
    pub(crate) triggers: Vec<(&'static str, i32, f32)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GamepadSessionReady {
    Connected(String),
    NeedsSlotDetection,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum GamepadAction {
    Button {
        name: &'static str,
        key_code: i32,
        pressed: bool,
    },
    Stick {
        name: &'static str,
        key_code: i32,
        x: f32,
        y: f32,
    },
    Trigger {
        name: &'static str,
        key_code: i32,
        value: f32,
    },
}

/// A key code, or a mouse button at a point of the client's window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeInput {
    pub(crate) code: i32,
    pub(crate) at: Option<(i32, i32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GamepadStateReport {
    pub(crate) slot: String,
    pub(crate) held_buttons: Vec<&'static str>,
    pub(crate) sticks: BTreeMap<&'static str, [f32; 2]>,
    pub(crate) triggers: BTreeMap<&'static str, f32>,
}

#[derive(Clone, Copy)]
struct ReflectedBinding {
    descriptor: usize,
    table: usize,
    field: usize,
    function: usize,
}

type Bindings = HashMap<&'static str, Result<ReflectedBinding>>;

struct PlayClientLookup<'a> {
    player_name: &'a str,
    nonce: Option<&'a str>,
    hint_outer: Option<usize>,
}

struct GamepadSession {
    pid: u32,
    outer: usize,
    owner: usize,
    layout: InstanceLayout,
    vim: SharedEntry,
    parameters: Vec<u8>,
    entrypoint: usize,
    task_abi: u32,
    bindings: Bindings,
    connected: bool,
    slot: Option<String>,
    held_buttons: BTreeMap<&'static str, i32>,
    sticks: BTreeMap<&'static str, (i32, f32, f32)>,
    triggers: BTreeMap<&'static str, (i32, f32)>,
    native_held: Vec<NativeInput>,
}

impl GamepadSession {
    fn state_report(&self) -> GamepadStateReport {
        GamepadStateReport {
            slot: self.slot.clone().unwrap_or_default(),
            held_buttons: self.held_buttons.keys().copied().collect(),
            sticks: self
                .sticks
                .iter()
                .map(|(&name, &(_, x, y))| (name, [x, y]))
                .collect(),
            triggers: self
                .triggers
                .iter()
                .map(|(&name, &(_, value))| (name, value))
                .collect(),
        }
    }

    fn auth_key(&self) -> String {
        format!(
            "cached:{}:{:x}:{:x}",
            self.task_abi, self.outer, self.vim.instance
        )
    }
}

enum SessionSlot {
    Uninitialized,
    Active(Box<GamepadSession>),
    Closed,
}

static GAMEPAD_SESSIONS: OnceLock<Mutex<HashMap<String, Arc<Mutex<SessionSlot>>>>> =
    OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, Arc<Mutex<SessionSlot>>>> {
    GAMEPAD_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn slot_for_runtime(runtime_id: &str) -> Arc<Mutex<SessionSlot>> {
    let mut map = sessions().lock_recover();
    Arc::clone(
        map.entry(runtime_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(SessionSlot::Uninitialized))),
    )
}

pub(crate) fn prune_gamepad_sessions(active_runtime_ids: &[String]) {
    let active: HashSet<&str> = active_runtime_ids.iter().map(String::as_str).collect();
    let mut map = sessions().lock_recover();
    map.retain(|runtime_id, slot| {
        if !active.contains(runtime_id.as_str()) {
            return false;
        }
        match slot.try_lock() {
            Ok(guard) => match &*guard {
                SessionSlot::Closed => false,
                SessionSlot::Active(session) => crate::daemon::is_process_alive(session.pid),
                SessionSlot::Uninitialized => true,
            },
            Err(_) => true,
        }
    });
}

pub(crate) fn has_live_gamepad_session(pid: u32, runtime_id: &str) -> Option<String> {
    let slot = {
        let map = sessions().lock_recover();
        map.get(runtime_id).cloned()
    }?;
    let guard = slot.lock_recover();
    let SessionSlot::Active(session) = &*guard else {
        return None;
    };
    let slot_name = session.slot.as_ref()?;
    if session.pid != pid || !session.connected {
        return None;
    }
    let memory = ProcessMemory::open_read_only(pid).ok()?;
    session_is_live(&memory, session).then(|| slot_name.clone())
}

fn open_session<'a>(
    slot: &'a mut SessionSlot,
    memory: &ProcessMemory,
    pid: u32,
    init: &GamepadInitialState,
) -> Result<&'a mut GamepadSession> {
    if matches!(slot, SessionSlot::Closed) {
        bail!("Play client session is closing");
    }
    let live = matches!(&*slot, SessionSlot::Active(session)
        if session.pid == pid && session_is_live(memory, session));
    if !live {
        *slot = SessionSlot::Active(Box::new(discover_session(memory, pid, init)?));
    }
    let SessionSlot::Active(session) = slot else {
        bail!("Play client session is closing");
    };
    memory.authorize(NativeOperation::Gamepad, &session.auth_key())?;
    Ok(session)
}

pub(crate) fn open_native_input(
    pid: u32,
    runtime_id: &str,
    init: &GamepadInitialState,
) -> Result<()> {
    let slot = slot_for_runtime(runtime_id);
    let mut guard = slot.lock_recover();
    let memory = ProcessMemory::open(pid)?;
    open_session(&mut guard, &memory, pid, init)?;
    Ok(())
}

/// Presses or releases a key or mouse button without the checks of
/// VirtualInput. Returns false while the client has no open session.
pub(crate) fn send_native_input(
    pid: u32,
    runtime_id: &str,
    input: NativeInput,
    down: bool,
) -> Result<bool> {
    let slot = slot_for_runtime(runtime_id);
    let mut guard = slot.lock_recover();
    let SessionSlot::Active(session) = &mut *guard else {
        return Ok(false);
    };
    let memory = ProcessMemory::open(pid)?;
    if session.pid != pid || !session_is_live(&memory, session) {
        return Ok(false);
    }
    memory.authorize(NativeOperation::Gamepad, &session.auth_key())?;
    play_native(&memory, session, input, down, HELPER_TIMEOUT_MS)?;
    Ok(true)
}

fn play_native(
    memory: &ProcessMemory,
    session: &mut GamepadSession,
    input: NativeInput,
    down: bool,
    timeout_ms: u32,
) -> Result<()> {
    if down {
        session.native_held.push(input);
    }
    let (member, request) = match input.at {
        None => (KEY, native_functions::key_input(input.code, down)),
        Some((x, y)) => (
            MOUSE_BUTTON,
            native_functions::mouse_button_input(input.code, x, y, down),
        ),
    };
    invoke_reflected(memory, session, member, request, timeout_ms)?;
    if !down {
        session
            .native_held
            .retain(|held| held.code != input.code || held.at.is_some() != input.at.is_some());
    }
    Ok(())
}

/// Lets go of every key and mouse button `send_native_input` still holds.
pub(crate) fn release_native_inputs(runtime_id: &str) {
    let slot = {
        let map = sessions().lock_recover();
        map.get(runtime_id).cloned()
    };
    let Some(slot) = slot else {
        return;
    };
    let mut guard = slot.lock_recover();
    let SessionSlot::Active(session) = &mut *guard else {
        return;
    };
    if session.native_held.is_empty() {
        return;
    }
    let Ok(memory) = ProcessMemory::open(session.pid) else {
        return;
    };
    if !session_is_live(&memory, session)
        || memory
            .authorize(NativeOperation::Gamepad, &session.auth_key())
            .is_err()
    {
        return;
    }
    for input in session.native_held.clone() {
        let _ = play_native(&memory, session, input, false, RELEASE_TIMEOUT_MS);
    }
}

pub(crate) fn connect_gamepad_session(
    pid: u32,
    runtime_id: &str,
    init: &GamepadInitialState,
) -> Result<GamepadSessionReady> {
    let slot = slot_for_runtime(runtime_id);
    let mut guard = slot.lock_recover();
    let memory = ProcessMemory::open(pid)?;
    let session = open_session(&mut guard, &memory, pid, init)?;
    if session.connected
        && let Some(slot_name) = session.slot.clone()
    {
        return Ok(GamepadSessionReady::Connected(slot_name));
    }
    let input = native_functions::gamepad_connection_input(true, VIRTUAL_DEVICE_ID);
    invoke_reflected(&memory, session, CONNECT, input, HELPER_TIMEOUT_MS)
        .context("Failed to connect virtual gamepad")?;
    session.connected = true;
    session.slot = init.existing_slot.clone();
    session.held_buttons = init.held_buttons.iter().copied().collect();
    session.sticks = init
        .sticks
        .iter()
        .map(|&(name, code, x, y)| (name, (code, x, y)))
        .collect();
    session.triggers = init
        .triggers
        .iter()
        .map(|&(name, code, value)| (name, (code, value)))
        .collect();
    Ok(match session.slot.clone() {
        Some(slot_name) => GamepadSessionReady::Connected(slot_name),
        None => GamepadSessionReady::NeedsSlotDetection,
    })
}

pub(crate) fn set_gamepad_slot(pid: u32, runtime_id: &str, slot_name: String) {
    let slot = {
        let map = sessions().lock_recover();
        map.get(runtime_id).cloned()
    };
    let Some(slot) = slot else {
        return;
    };
    let mut guard = slot.lock_recover();
    if let SessionSlot::Active(session) = &mut *guard
        && session.pid == pid
    {
        session.slot = Some(slot_name);
    }
}

pub(crate) fn set_gamepad_connected(pid: u32, runtime_id: &str, connected: bool) -> Result<()> {
    let slot = {
        let map = sessions().lock_recover();
        map.get(runtime_id).cloned()
    }
    .context("Virtual gamepad session is not active")?;
    let mut guard = slot.lock_recover();
    let SessionSlot::Active(session) = &mut *guard else {
        bail!("Virtual gamepad session is not active");
    };
    anyhow::ensure!(session.pid == pid, "Virtual gamepad session PID changed");
    let memory = ProcessMemory::open(pid)?;
    anyhow::ensure!(
        session_is_live(&memory, session),
        "Virtual gamepad session expired before reconnecting"
    );
    memory.authorize(NativeOperation::Gamepad, &session.auth_key())?;
    let member = if connected { CONNECT } else { DISCONNECT };
    let input = native_functions::gamepad_connection_input(connected, VIRTUAL_DEVICE_ID);
    invoke_reflected(&memory, session, member, input, HELPER_TIMEOUT_MS)?;
    session.connected = connected;
    if !connected {
        session.slot = None;
        session.held_buttons.clear();
        session.sticks.clear();
        session.triggers.clear();
    }
    Ok(())
}

pub(crate) fn execute_gamepad_actions(
    pid: u32,
    runtime_id: &str,
    actions: &[(usize, GamepadAction)],
) -> std::result::Result<GamepadStateReport, (usize, anyhow::Error)> {
    let first_step = actions.first().map_or(0, |&(step, _)| step);
    let slot = slot_for_runtime(runtime_id);
    let mut guard = slot.lock_recover();
    if matches!(*guard, SessionSlot::Closed) {
        return Err((
            first_step,
            anyhow::anyhow!("Play client session is closing"),
        ));
    }
    let SessionSlot::Active(session) = &mut *guard else {
        return Err((
            first_step,
            anyhow::anyhow!("Virtual gamepad session is not connected; retry once Play settles"),
        ));
    };
    let memory = ProcessMemory::open(pid).map_err(|err| (first_step, err))?;
    if session.pid != pid || !session.connected || !session_is_live(&memory, session) {
        return Err((
            first_step,
            anyhow::anyhow!(
                "Virtual gamepad session expired before the action ran; retry once Play settles"
            ),
        ));
    }
    memory
        .authorize(NativeOperation::Gamepad, &session.auth_key())
        .map_err(|err| (first_step, err))?;

    for &(step_index, action) in actions {
        apply_gamepad_action(&memory, session, action).map_err(|err| (step_index, err))?;
    }
    Ok(session.state_report())
}

fn apply_gamepad_action(
    memory: &ProcessMemory,
    session: &mut GamepadSession,
    action: GamepadAction,
) -> Result<()> {
    match action {
        GamepadAction::Button {
            name,
            key_code,
            pressed,
        } => {
            let input =
                native_functions::gamepad_button_input(VIRTUAL_DEVICE_ID, key_code, pressed);
            invoke_reflected(memory, session, BUTTON, input, HELPER_TIMEOUT_MS)?;
            if pressed {
                session.held_buttons.insert(name, key_code);
            } else {
                session.held_buttons.remove(name);
            }
        }
        GamepadAction::Stick {
            name,
            key_code,
            x,
            y,
        } => {
            let input =
                native_functions::gamepad_axis_input(VIRTUAL_DEVICE_ID, key_code, x, y, 0.0);
            invoke_reflected(memory, session, AXIS, input, HELPER_TIMEOUT_MS)?;
            if x == 0.0 && y == 0.0 {
                session.sticks.remove(name);
            } else {
                session.sticks.insert(name, (key_code, x, y));
            }
        }
        GamepadAction::Trigger {
            name,
            key_code,
            value,
        } => {
            let input =
                native_functions::gamepad_axis_input(VIRTUAL_DEVICE_ID, key_code, 0.0, 0.0, value);
            invoke_reflected(memory, session, AXIS, input, HELPER_TIMEOUT_MS)?;
            if value == 0.0 {
                session.triggers.remove(name);
            } else {
                session.triggers.insert(name, (key_code, value));
            }
        }
    }
    Ok(())
}

pub(crate) fn release_gamepad_inputs(pid: u32, runtime_id: &str) -> bool {
    let slot = {
        let map = sessions().lock_recover();
        map.get(runtime_id).cloned()
    };
    let Some(slot) = slot else {
        return false;
    };
    let mut guard = slot.lock_recover();
    let SessionSlot::Active(session) = &mut *guard else {
        return false;
    };
    if session.pid != pid || !session.connected {
        return false;
    }
    if session.held_buttons.is_empty() && session.sticks.is_empty() && session.triggers.is_empty() {
        return true;
    }
    let Ok(memory) = ProcessMemory::open(pid) else {
        return true;
    };
    if !session_is_live(&memory, session) {
        return false;
    }
    if memory
        .authorize(NativeOperation::Gamepad, &session.auth_key())
        .is_err()
    {
        return true;
    }
    release_tracked_inputs(&memory, session);
    true
}

fn release_tracked_inputs(memory: &ProcessMemory, session: &mut GamepadSession) {
    let buttons: Vec<(&'static str, i32)> = session
        .held_buttons
        .iter()
        .map(|(&name, &code)| (name, code))
        .collect();
    for (name, key_code) in buttons {
        let input = native_functions::gamepad_button_input(VIRTUAL_DEVICE_ID, key_code, false);
        if invoke_reflected(memory, session, BUTTON, input, RELEASE_TIMEOUT_MS).is_err() {
            return;
        }
        session.held_buttons.remove(name);
    }
    let sticks: Vec<(&'static str, i32)> = session
        .sticks
        .iter()
        .map(|(&name, &(code, _, _))| (name, code))
        .collect();
    for (name, key_code) in sticks {
        let input =
            native_functions::gamepad_axis_input(VIRTUAL_DEVICE_ID, key_code, 0.0, 0.0, 0.0);
        if invoke_reflected(memory, session, AXIS, input, RELEASE_TIMEOUT_MS).is_err() {
            return;
        }
        session.sticks.remove(name);
    }
    let triggers: Vec<(&'static str, i32)> = session
        .triggers
        .iter()
        .map(|(&name, &(code, _))| (name, code))
        .collect();
    for (name, key_code) in triggers {
        let input =
            native_functions::gamepad_axis_input(VIRTUAL_DEVICE_ID, key_code, 0.0, 0.0, 0.0);
        if invoke_reflected(memory, session, AXIS, input, RELEASE_TIMEOUT_MS).is_err() {
            return;
        }
        session.triggers.remove(name);
    }
}

pub(crate) fn disconnect_gamepad_runtimes(runtime_ids: &[String]) {
    let slots: Vec<Arc<Mutex<SessionSlot>>> = {
        let mut map = sessions().lock_recover();
        runtime_ids
            .iter()
            .filter_map(|runtime_id| map.remove(runtime_id))
            .collect()
    };
    for slot in slots {
        let mut guard = slot.lock_recover();
        let previous = std::mem::replace(&mut *guard, SessionSlot::Closed);
        if let SessionSlot::Active(mut session) = previous {
            cleanup_session(&mut session);
        }
    }
}

fn cleanup_session(session: &mut GamepadSession) {
    if !session.connected {
        return;
    }
    let Ok(memory) = ProcessMemory::open(session.pid) else {
        return;
    };
    if !session_is_live(&memory, session)
        || memory
            .authorize(NativeOperation::Gamepad, &session.auth_key())
            .is_err()
    {
        return;
    }
    let input = native_functions::gamepad_connection_input(false, VIRTUAL_DEVICE_ID);
    let _ = invoke_reflected(&memory, session, DISCONNECT, input, CLEANUP_TIMEOUT_MS);
    session.connected = false;
    session.held_buttons.clear();
    session.sticks.clear();
    session.triggers.clear();
}

pub(super) fn probe(
    memory: &ProcessMemory,
    pid: u32,
    title: &str,
    loaded: &[ModuleEntry],
) -> Result<Value> {
    let studio = loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;

    if let Some(rest) = title.strip_prefix("cached:") {
        return probe_cached(memory, studio, &layout, rest);
    }

    let model = if let Some(rest) = title.strip_prefix("player:") {
        let (player_name, nonce) = match rest.split_once(':') {
            Some((name, nonce)) if !nonce.is_empty() => (name, Some(nonce)),
            _ => (rest, None),
        };
        let lookup = PlayClientLookup {
            player_name,
            nonce,
            hint_outer: None,
        };
        find_play_client_data_model(memory, studio, &layout, &lookup)?
    } else {
        active_data_model(pid, memory, studio, layout.data, title)?
    };
    let vim = find_virtual_input_manager(memory, &model)
        .context("VirtualInputManager is not initialized in this DataModel")?;
    let mut functions = serde_json::Map::new();
    if !title.starts_with("player:") {
        for (name, binding) in resolve_bindings(memory, studio, &layout, &model, vim.instance) {
            functions.insert(
                name.to_owned(),
                json!(binding?.function.wrapping_sub(studio.base)),
            );
        }
    }
    let task_context = data_model_task_context(memory, studio, &layout, &model)?;
    properties::verified_code(
        memory,
        studio,
        &layout,
        studio.base + layout.submit_task,
        64,
    )?;
    let task_abi = task_abi::resolve(memory, studio, &layout, task_context)? as u32;
    Ok(json!({
        "imageStamp": layout.image_stamp,
        "dataModel": model.outer,
        "virtualInputManager": vim.instance,
        "taskContext": task_context,
        "submitTaskRva": layout.submit_task,
        "taskContinuationAbi": task_abi,
        "bindings": functions,
    }))
}

fn probe_cached(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    rest: &str,
) -> Result<Value> {
    let mut parts = rest.split(':');
    let abi: u32 = parts
        .next()
        .and_then(|value| value.parse().ok())
        .context("Invalid cached gamepad probe key")?;
    let outer = parts
        .next()
        .and_then(|value| usize::from_str_radix(value, 16).ok())
        .context("Invalid cached gamepad DataModel address")?;
    let vim = parts
        .next()
        .and_then(|value| usize::from_str_radix(value, 16).ok())
        .context("Invalid cached gamepad VirtualInputManager address")?;
    anyhow::ensure!(
        matches!(abi, 1 | 2)
            && read_rtti_type(memory, outer, studio.base, studio.size).as_deref()
                == Some(".?AVDataModel@RBX@@"),
        "Cached Play client DataModel is no longer live"
    );
    Ok(json!({
        "imageStamp": layout.image_stamp,
        "dataModel": outer,
        "virtualInputManager": vim,
        "taskContinuationAbi": abi,
        "cached": true,
    }))
}

fn session_is_live(memory: &ProcessMemory, session: &GamepadSession) -> bool {
    let Ok(loaded) = modules(session.pid) else {
        return false;
    };
    let Some(studio) = loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
    else {
        return false;
    };
    if read_rtti_type(memory, session.outer, studio.base, studio.size).as_deref()
        != Some(".?AVDataModel@RBX@@")
    {
        return false;
    }
    let Some(dm_instance) = session
        .outer
        .checked_add(session.layout.data_model_instance)
    else {
        return false;
    };
    if memory
        .read_u64(dm_instance + session.layout.self_pointer)
        .ok()
        .map(|value| value as usize)
        != Some(dm_instance)
        || memory
            .read_u64(dm_instance + session.layout.self_pointer + 8)
            .ok()
            .map(|value| value as usize)
            != Some(session.owner)
        || !valid_owner(memory, session.owner, studio.base, studio.size)
    {
        return false;
    }
    memory
        .read_u64(session.vim.instance + session.layout.self_pointer)
        .ok()
        .map(|value| value as usize)
        == Some(session.vim.instance)
        && memory
            .read_u64(session.vim.instance + session.layout.self_pointer + 8)
            .ok()
            .map(|value| value as usize)
            == Some(session.vim.owner)
        && valid_owner(memory, session.vim.owner, studio.base, studio.size)
}

fn cached_probe_data_model(pid: u32) -> Option<usize> {
    super::super::probes::cached(pid)
        .get("operations")
        .and_then(Value::as_array)
        .and_then(|ops| {
            ops.iter()
                .find(|entry| entry.get("operation").and_then(Value::as_str) == Some("gamepad"))
        })
        .and_then(|entry| entry.get("readings"))
        .and_then(|readings| readings.get("dataModel"))
        .and_then(Value::as_u64)
        .map(|addr| addr as usize)
}

fn discover_session(
    memory: &ProcessMemory,
    pid: u32,
    init: &GamepadInitialState,
) -> Result<GamepadSession> {
    memory.authorize(
        NativeOperation::Gamepad,
        &format!("player:{}:{}", init.player_name, init.nonce),
    )?;
    let loaded = modules(pid)?;
    let studio = loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found in the Play client process")?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;

    let lookup = PlayClientLookup {
        player_name: &init.player_name,
        nonce: (!init.nonce.is_empty()).then_some(init.nonce.as_str()),
        hint_outer: cached_probe_data_model(pid),
    };
    let model = find_play_client_data_model(memory, studio, &layout, &lookup)?;
    let vim = find_virtual_input_manager(memory, &model)?;
    let bindings = resolve_bindings(memory, studio, &layout, &model, vim.instance);
    let task_context = data_model_task_context(memory, studio, &layout, &model)?;
    let task_abi = memory
        .task_abi
        .get()
        .context("Native input task continuation ABI was not authorized")?;

    let helper = ensure_helper_loaded_with_timeout(pid, memory, &loaded, HELPER_TIMEOUT_MS)?;
    let entrypoint = helper.export("ReniumReadProperty")?;
    let parameters = build_helper_parameters(
        memory,
        studio,
        &layout,
        &model,
        vim,
        task_context,
        entrypoint,
    )?;

    Ok(GamepadSession {
        pid,
        outer: model.outer,
        owner: model.owner,
        layout: model.layout,
        vim,
        parameters,
        entrypoint,
        task_abi,
        bindings,
        connected: false,
        slot: None,
        held_buttons: BTreeMap::new(),
        sticks: BTreeMap::new(),
        triggers: BTreeMap::new(),
        native_held: Vec::new(),
    })
}

fn build_helper_parameters(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    vim: SharedEntry,
    task_context: usize,
    entrypoint: usize,
) -> Result<Vec<u8>> {
    let parent_offset = properties::parent_offset(memory, model)?;
    let name_descriptor = find_class_member_descriptor(memory, vim.instance, model.layout, "Name")?;
    let name_table = memory.read_u64(name_descriptor)? as usize;
    let (name_getter, name_setter) =
        properties::reflection_functions(memory, studio, layout, name_descriptor)?;
    let (identity_binding, identity_getter) =
        properties::identity_binding(memory, studio, layout, model, vim.instance)?;
    let vim_class = memory.read_u64(vim.instance + model.layout.class_descriptor)? as usize;
    let dm_instance = model
        .outer
        .checked_add(model.layout.data_model_instance)
        .context("Play client DataModel instance address overflowed")?;

    let mut parameters = vec![0u8; properties::SIZE];
    for (offset, value) in [
        (0, task_context),
        (8, studio.base + layout.submit_task),
        (16, vim.instance),
        (24, vim.owner),
        (32, model.owner),
        (40, name_descriptor),
        (48, name_getter),
        (56, vim_class),
        (64, name_table),
        (72, model.layout.class_descriptor),
        (65888, identity_binding),
        (65896, identity_getter),
        (65904, name_setter),
        (131488, parent_offset),
        (131504, vim.instance),
        (131512, dm_instance),
        (132024, model.layout.self_pointer),
    ] {
        put_u64(&mut parameters, offset, value);
    }
    put_u32(&mut parameters, 131496, 2);

    invoke_helper(memory, entrypoint, &mut parameters, 0, HELPER_TIMEOUT_MS)
        .context("Failed to capture VirtualInputManager identity")?;
    let identity: [u8; 16] =
        parameters[properties::IDENTITY..properties::IDENTITY + 16].try_into()?;
    parameters[properties::EXPECTED_IDENTITY..properties::EXPECTED_IDENTITY + 16]
        .copy_from_slice(&identity);
    Ok(parameters)
}

fn find_virtual_input_manager(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
) -> Result<SharedEntry> {
    let matches = model
        .roots
        .iter()
        .copied()
        .filter(|root| {
            read_instance_class(memory, root.instance, model.layout).as_deref()
                == Some("VirtualInputManager")
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        matches.len() == 1,
        "Play client DataModel has {} VirtualInputManager service roots (expected 1)",
        matches.len()
    );
    Ok(matches[0])
}

fn resolve_bindings(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    vim_instance: usize,
) -> Bindings {
    MEMBERS
        .iter()
        .map(|member| {
            let binding = resolve_binding(memory, studio, layout, model, vim_instance, member)
                .with_context(|| {
                    format!(
                        "VirtualInputManager.{} cannot be called on this Studio version",
                        member.name
                    )
                });
            (member.name, binding)
        })
        .collect()
}

fn resolve_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    vim_instance: usize,
    member: &Member,
) -> Result<ReflectedBinding> {
    let descriptor = find_class_member_descriptor(memory, vim_instance, model.layout, member.name)?;
    let signature =
        read_rtti_type(memory, descriptor, studio.base, studio.size).context("it has no RTTI")?;
    anyhow::ensure!(
        matches_bound_func_rtti(&signature, member.signature),
        "its signature changed to {signature}"
    );
    let table = memory.read_u64(descriptor)? as usize;
    let locator = memory.read_u64(table - 8)? as usize;
    anyhow::ensure!(
        memory.read_u32(locator + 4)? == 0
            && studio
                .base
                .checked_add(memory.read_u32(locator + 20)? as usize)
                == Some(locator),
        "it is not a complete reflection descriptor"
    );
    let (field, function) = properties::function_binding(memory, studio, layout, descriptor, table)
        .context("its dispatch binding could not be verified")?;
    Ok(ReflectedBinding {
        descriptor,
        table,
        field,
        function,
    })
}

fn invoke_reflected(
    memory: &ProcessMemory,
    session: &mut GamepadSession,
    member: Member,
    mut input: native_functions::FunctionInput,
    timeout_ms: u32,
) -> Result<()> {
    let binding = match &session.bindings[member.name] {
        Ok(binding) => *binding,
        Err(error) => bail!("{error:#}"),
    };
    input.bytes[..8].copy_from_slice(&(binding.descriptor as u64).to_le_bytes());
    input.bytes[8..16].copy_from_slice(&(binding.table as u64).to_le_bytes());
    input.bytes[16..20].copy_from_slice(&(binding.field as u32).to_le_bytes());
    input.bytes[24..32].copy_from_slice(&(binding.function as u64).to_le_bytes());
    put_u32(&mut session.parameters, 65916, input.bytes.len() as u32);
    session.parameters[properties::INPUT..properties::INPUT + input.bytes.len()]
        .copy_from_slice(&input.bytes);
    invoke_helper(
        memory,
        session.entrypoint,
        &mut session.parameters,
        9,
        timeout_ms,
    )
}

fn invoke_helper(
    memory: &ProcessMemory,
    entrypoint: usize,
    parameters: &mut [u8],
    operation: u32,
    timeout_ms: u32,
) -> Result<()> {
    put_u32(parameters, 80, timeout_ms);
    put_u32(parameters, 84, 0);
    put_u32(parameters, properties::EXCEPTION_CODE, 0);
    put_u32(parameters, 65912, operation);
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, parameters)?;
    let exit = remote.run(entrypoint, timeout_ms + 500)?;
    memory.read(remote.address, parameters)?;
    properties::task_result(exit, parameters)
}

fn is_data_model_pointer(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    expected_vtable: Option<usize>,
    outer: usize,
) -> bool {
    if let Some(expected) = expected_vtable
        && memory.read_u64(outer).ok().map(|value| value as usize) != Some(expected)
    {
        return false;
    }
    read_rtti_type(memory, outer, module.base, module.size).as_deref()
        == Some(".?AVDataModel@RBX@@")
}

fn find_play_client_data_model(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    layout: &PackageLayout,
    lookup: &PlayClientLookup<'_>,
) -> Result<ActiveDataModel> {
    let player_path = [
        "Players".to_string(),
        lookup.player_name.to_string(),
        "PlayerScripts".to_string(),
    ];
    let nonce_path = lookup
        .nonce
        .map(|nonce| ["VirtualInputManager".to_string(), nonce.to_string()]);
    let nonce_slice = nonce_path.as_ref().map(|path| path.as_slice());
    let expected_vtable = layout.data_model_vtable.map(|rva| module.base + rva);

    if let Some(outer) = lookup.hint_outer
        && likely_pointer(outer)
        && is_data_model_pointer(memory, module, expected_vtable, outer)
    {
        let mut hint_layout = None;
        if let Some(model) = inspect_data_model(
            memory,
            module,
            outer,
            &mut hint_layout,
            &player_path,
            nonce_slice,
        ) {
            return Ok(model);
        }
    }

    let data_base = module
        .base
        .checked_add(layout.data.virtual_address)
        .context("Studio data section address overflowed")?;
    let bytes = memory
        .read_vec(data_base, layout.data.virtual_size)
        .context("Could not read Studio's data section")?;
    let image_end = module.base.saturating_add(module.size);
    let mut shared_candidates = Vec::new();
    let mut other_candidates = Vec::new();
    let mut seen_outers = HashSet::new();
    for offset in (0..=bytes.len().saturating_sub(8)).step_by(8) {
        let outer = u64::from_le_bytes(
            bytes[offset..offset + 8]
                .try_into()
                .expect("data-section word is eight bytes"),
        ) as usize;
        if !likely_pointer(outer)
            || (module.base..image_end).contains(&outer)
            || !seen_outers.insert(outer)
        {
            continue;
        }
        let next_is_heap = bytes
            .get(offset + 8..offset + 16)
            .map(|word| {
                u64::from_le_bytes(
                    word.try_into()
                        .expect("data-section next word is eight bytes"),
                ) as usize
            })
            .is_some_and(|next| likely_pointer(next) && !(module.base..image_end).contains(&next));
        if next_is_heap {
            shared_candidates.push(outer);
        } else {
            other_candidates.push(outer);
        }
    }

    let scan = CandidateScan {
        memory,
        module,
        expected_vtable,
        player_path: &player_path,
        nonce_path: nonce_slice,
    };
    let mut known_layout = None;
    let mut matches = Vec::new();
    scan_data_candidates_with(&scan, &shared_candidates, &mut known_layout, &mut matches);
    if matches.is_empty() {
        scan_data_candidates_with(&scan, &other_candidates, &mut known_layout, &mut matches);
    }

    anyhow::ensure!(
        matches.len() == 1,
        "Play client DataModel lookup for '{}' matched {} live DataModels in Studio data (expected 1)",
        lookup.player_name,
        matches.len()
    );
    Ok(matches.remove(0))
}

struct CandidateScan<'a> {
    memory: &'a ProcessMemory,
    module: &'a ModuleEntry,
    expected_vtable: Option<usize>,
    player_path: &'a [String],
    nonce_path: Option<&'a [String]>,
}

fn scan_data_candidates_with(
    scan: &CandidateScan<'_>,
    candidates: &[usize],
    known_layout: &mut Option<InstanceLayout>,
    matches: &mut Vec<ActiveDataModel>,
) {
    for &outer in candidates {
        if !is_data_model_pointer(scan.memory, scan.module, scan.expected_vtable, outer) {
            continue;
        }
        if let Some(model) = inspect_data_model(
            scan.memory,
            scan.module,
            outer,
            known_layout,
            scan.player_path,
            scan.nonce_path,
        ) {
            matches.push(model);
        }
    }
}

fn inspect_data_model(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    outer: usize,
    known_layout: &mut Option<InstanceLayout>,
    player_path: &[String],
    nonce_path: Option<&[String]>,
) -> Option<ActiveDataModel> {
    let layouts: Vec<(InstanceLayout, Vec<SharedEntry>)> = if let Some(layout) = *known_layout {
        let instance = outer.checked_add(layout.data_model_instance)?;
        if memory
            .read_u64(instance + layout.self_pointer)
            .ok()
            .map(|value| value as usize)
            != Some(instance)
            || read_instance_class(memory, instance, layout).as_deref() != Some("DataModel")
        {
            return None;
        }
        let roots = read_children(memory, instance, layout)?;
        vec![(layout, roots)]
    } else {
        let discovered: Vec<(InstanceLayout, Vec<SharedEntry>)> =
            discover_instance_layout(memory, module, outer)
                .into_iter()
                .map(|(layout, _, roots)| (layout, roots))
                .collect();
        if let Some((layout, _)) = discovered.first() {
            *known_layout = Some(*layout);
        }
        discovered
    };

    for (layout, roots) in layouts {
        if roots.is_empty()
            || roots.len() > MAX_ROOTS
            || roots
                .iter()
                .any(|root| !valid_owner(memory, root.owner, module.base, module.size))
            || !has_required_data_model_roots(memory, &roots, layout)
        {
            continue;
        }
        let instance = outer.checked_add(layout.data_model_instance)?;
        let owner = memory.read_u64(instance + layout.self_pointer + 8).ok()? as usize;
        if !valid_owner(memory, owner, module.base, module.size) {
            continue;
        }
        let model = ActiveDataModel {
            outer,
            owner,
            roots,
            layout,
        };
        if properties::resolve_path(memory, &model, player_path, &[]).is_err() {
            continue;
        }
        if let Some(marker) = nonce_path
            && properties::resolve_path(memory, &model, marker, &[]).is_err()
        {
            continue;
        }
        return Some(model);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_closes_slot_and_pruning_evicts_inactive_runtimes() {
        let active_id = format!("test-active-{}", std::process::id());
        let stale_id = format!("test-stale-{}", std::process::id());
        let slot_active = slot_for_runtime(&active_id);
        let slot_stale = slot_for_runtime(&stale_id);
        assert!(matches!(
            *slot_active.lock_recover(),
            SessionSlot::Uninitialized
        ));
        assert!(matches!(
            *slot_stale.lock_recover(),
            SessionSlot::Uninitialized
        ));

        prune_gamepad_sessions(std::slice::from_ref(&active_id));
        {
            let map = sessions().lock_recover();
            assert!(map.contains_key(&active_id));
            assert!(!map.contains_key(&stale_id));
        }

        disconnect_gamepad_runtimes(std::slice::from_ref(&active_id));
        assert!(matches!(*slot_active.lock_recover(), SessionSlot::Closed));
        assert!(!sessions().lock_recover().contains_key(&active_id));
    }

    #[test]
    #[ignore = "set RENIUM_STUDIO_EXES to inspect installed Studio executables"]
    fn installed_studio_has_every_input_function_and_refusal() -> Result<()> {
        for path in std::env::var("RENIUM_STUDIO_EXES")?.split(';') {
            let mapped = ImageView::open(Path::new(path))?;
            let bytes = mapped.bytes();
            for member in MEMBERS {
                let prefix = &member.signature[..member.signature.rfind("$0").context("arity")?];
                assert!(
                    memmem::find_iter(bytes, prefix.as_bytes()).any(|start| {
                        let end = start + memmem::find(&bytes[start..], b"\0").unwrap_or(0);
                        std::str::from_utf8(&bytes[start..end])
                            .is_ok_and(|actual| matches_bound_func_rtti(actual, member.signature))
                    }),
                    "{path}: VirtualInputManager.{}",
                    member.name
                );
            }
            assert!(
                memmem::find(bytes, b"VirtualInput::SendKey: CoreGUI has keyboard focus.")
                    .is_some(),
                "{path}: the refusal of keys while CoreGui has keyboard focus"
            );
        }
        Ok(())
    }

    #[test]
    fn played_inputs_carry_the_helper_s_arguments() {
        let words = |input: native_functions::FunctionInput| {
            assert_eq!(input.bytes.len(), 56);
            [20, 32, 36, 40, 44, 48, 52]
                .map(|at| i32::from_le_bytes(input.bytes[at..at + 4].try_into().unwrap()))
        };
        assert_eq!(
            words(native_functions::key_input(49, true)),
            [12, 1, 49, 0, 0, 0, 0]
        );
        assert_eq!(
            words(native_functions::key_input(27, false)),
            [12, 0, 27, 0, 0, 0, 0]
        );
        assert_eq!(
            words(native_functions::mouse_button_input(1, 600, -4, true)),
            [13, 600, -4, 3, 0, 0, 0]
        );
        assert_eq!(
            words(native_functions::gamepad_button_input(12345, 1002, true)),
            [8, 12345, 1002, 1, 0, 0, 0]
        );
    }
}
