use std::ffi::c_void;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::probes::{NativeOperation, Unjudged};
use crate::app::build::VERSION;
use crate::app::timing::current_millis;
use crate::studio::input::Place;
use crate::studio::native::snapshot::{
    NativeSnapshot, NativeSnapshotRoots, finalize_native_snapshot, temporary_output_path,
};
use crate::system::files::{atomic_write_file, file_sha256_hex, sha256_hex};

pub(crate) fn studio_view(pid: u32, search: bool) -> Result<Option<Place>> {
    properties::studio_action::NativeMacStudioAction::view(pid, search)
}

pub(super) fn window_title(pid: u32) -> Result<String> {
    properties::studio_action::NativeMacStudioAction::window_title(pid)
}

pub(super) fn probe_operation(
    pid: u32,
    title: &str,
    operation: NativeOperation,
) -> Result<serde_json::Value> {
    use serde_json::json;
    match operation {
        NativeOperation::Gamepad if crate::studio::headless::of(pid).is_some() => {
            Ok(json!({"contract": "requests to Rodium"}))
        }
        NativeOperation::TaskQueue
        | NativeOperation::Snapshot
        | NativeOperation::Capture
        | NativeOperation::DescriptorBinding
        | NativeOperation::FunctionCalls
        | NativeOperation::PublishAs
        | NativeOperation::PackageActions
        | NativeOperation::History
        | NativeOperation::Terrain
        | NativeOperation::TerrainObservation
        | NativeOperation::AttributeObservation
        | NativeOperation::TextureMemory
        | NativeOperation::FpsUnlock
        | NativeOperation::Gamepad => {
            let resolved = match title {
                "" => super::target_name(pid, title).unwrap_or_default(),
                title => title.to_owned(),
            };
            properties::probe_operation(pid, &resolved, operation, Duration::from_secs(10))
        }
        // The executable alone tells. A Studio that still opens its place takes
        // long to name it, and connects only after the first two.
        NativeOperation::UndoSelection
        | NativeOperation::PackageNotices
        | NativeOperation::SeparateSaves => probe_file(&process_executable_path(pid)?, operation),
        NativeOperation::AudioGate => {
            let status = studio_audio(pid, crate::studio::audio::Action::Status)?;
            if let Some(error) = status.error {
                bail!("{error}");
            }
            Ok(json!({"contract":"process-local Core Audio interface","sessions":status.sessions}))
        }
        NativeOperation::BackgroundLaunch
        | NativeOperation::SignIn
        | NativeOperation::TestPanels
        | NativeOperation::MeshWait
        | NativeOperation::SettingsWait
        | NativeOperation::TestCopy
        | NativeOperation::ViewportCapture
        | NativeOperation::StudioActions
            if crate::studio::headless::of(pid).is_some() =>
        {
            Err(Unjudged::Unsupported("This is about Studio's own window").into())
        }
        NativeOperation::ViewportCapture => {
            let executable = process_executable_path(pid)?;
            anyhow::ensure!(
                crate::studio::is_studio(&executable),
                "Target is not Roblox Studio"
            );
            let view = studio_view(pid, true)?;
            let film = film::probe(pid)?;
            Ok(json!({"executable":executable,"view":view,"contract":film["contract"]}))
        }
        NativeOperation::StudioActions => {
            properties::studio_action::NativeMacStudioAction::probe(pid)
        }
        NativeOperation::Recording => film::probe(pid),
        NativeOperation::Pace => pace::probe(pid),
        NativeOperation::WeakPlayer => weak::probe(pid),
        NativeOperation::BackgroundLaunch => {
            launch_guard(pid, LaunchGuard::Check)?;
            Ok(json!({"contract":"process-local AppKit activation methods"}))
        }
        NativeOperation::SignIn => {
            sign_in_names(&process_executable_path(pid)?)?;
            launch_guard(pid, LaunchGuard::SignIn)?;
            Ok(json!({"contract":"process-local cookie store methods and Studio's lock files"}))
        }
        NativeOperation::TestPanels
        | NativeOperation::MeshWait
        | NativeOperation::SettingsWait
        | NativeOperation::TestCopy
        | NativeOperation::PlayerInput => {
            find_panels(pid)?;
            probe_file(&process_executable_path(pid)?, operation)
        }
        NativeOperation::InstanceLimit => instance_limit(&process_executable_path(pid)?),
        _ => Err(unsupported(operation).into()),
    }
}

/// What Studio runs as when it is started by `executable`: once Renium is set up,
/// that is a launcher, and the engine lies beside it.
fn engine_behind(executable: &Path) -> PathBuf {
    let engine = executable.with_extension("bin");
    if engine.is_file() {
        engine
    } else {
        executable.to_owned()
    }
}

/// The same lookups in an executable that is not running.
pub(super) fn probe_file(path: &Path, operation: NativeOperation) -> Result<serde_json::Value> {
    let path = &*engine_behind(path);
    match operation {
        NativeOperation::AudioGate => {
            Err(Unjudged::RunningOnly("whether its sound can be muted").into())
        }
        NativeOperation::ViewportCapture => Err(Unjudged::RunningOnly("its windows").into()),
        NativeOperation::Recording => {
            let build = lookup::Build::of(path)?;
            let limit = build.frame_limit()? - build.image.base;
            Ok(serde_json::json!({"limitRva": limit, "runningOnly": "what it draws with"}))
        }
        NativeOperation::Pace => Err(Unjudged::RunningOnly("how it reads its clock").into()),
        NativeOperation::WeakPlayer => {
            Err(Unjudged::RunningOnly("how its players and its server talk").into())
        }
        NativeOperation::BackgroundLaunch => {
            Err(Unjudged::RunningOnly("whether it stays in the background").into())
        }
        NativeOperation::SignIn => {
            sign_in_names(path)?;
            Ok(serde_json::json!({"runningOnly": "whether it shares its sign-in at once"}))
        }
        NativeOperation::InstanceLimit => instance_limit(path),
        NativeOperation::StudioActions => studio_symbols(path),
        NativeOperation::TaskQueue
        | NativeOperation::Snapshot
        | NativeOperation::Capture
        | NativeOperation::DescriptorBinding
        | NativeOperation::FunctionCalls
        | NativeOperation::PublishAs
        | NativeOperation::PackageActions
        | NativeOperation::History
        | NativeOperation::Terrain
        | NativeOperation::TerrainObservation
        | NativeOperation::AttributeObservation
        | NativeOperation::UndoSelection
        | NativeOperation::TextureMemory
        | NativeOperation::FpsUnlock
        | NativeOperation::Gamepad
        | NativeOperation::PackageNotices
        | NativeOperation::SeparateSaves
        | NativeOperation::TestPanels
        | NativeOperation::MeshWait
        | NativeOperation::SettingsWait
        | NativeOperation::TestCopy
        | NativeOperation::PlayerInput => {
            let build = lookup::Build::of(path)?;
            let (mut readings, _) =
                build.examine(operation, &mut |class, name| build.member(class, name))?;
            if !matches!(
                operation,
                NativeOperation::UndoSelection
                    | NativeOperation::PackageNotices
                    | NativeOperation::SeparateSaves
                    | NativeOperation::TestPanels
                    | NativeOperation::MeshWait
                    | NativeOperation::SettingsWait
                    | NativeOperation::TestCopy
                    | NativeOperation::PlayerInput
            ) {
                readings["runningOnly"] = "its open place".into();
            }
            Ok(readings)
        }
        _ => Err(unsupported(operation).into()),
    }
}

fn instance_limit(path: &Path) -> Result<serde_json::Value> {
    let build = lookup::Build::of(path)?;
    super::probes::instance_limit(|name| !build.image.strings(name).is_empty())
}

fn sign_in_names(path: &Path) -> Result<()> {
    let build = lookup::Build::of(path)?;
    for name in super::probes::SIGN_IN_NAMES {
        anyhow::ensure!(
            !build.image.strings(name).is_empty(),
            "This Studio build no longer uses {name} for its sign-in"
        );
    }
    Ok(())
}

/// The Qt functions the helper calls by name, in the libraries this Studio
/// brings, and the action it finds with them.
fn studio_symbols(path: &Path) -> Result<serde_json::Value> {
    let libraries = path
        .ancestors()
        .nth(2)
        .map(|contents| contents.join("Frameworks"))
        .context("The Studio executable is outside its bundle")?;
    let mut exports = std::collections::HashSet::new();
    for library in ["QtCore", "QtWidgets"] {
        let versions = libraries.join(format!("{library}.framework/Versions"));
        let file = fs::read_dir(&versions)
            .with_context(|| format!("Could not read {}", versions.display()))?
            .filter_map(|version| Some(version.ok()?.path().join(library)))
            .find(|file| file.is_file())
            .with_context(|| format!("This Studio brings no {library}"))?;
        exports.extend(image::exports(&file)?);
    }
    let called = [
        include_str!("../../../../native/renium_studio_window_macos.mm"),
        include_str!("../../../../native/renium_studio_helper_macos.cpp"),
    ]
    .into_iter()
    .flat_map(|source| source.split("dlsym(RTLD_DEFAULT, \"").skip(1))
    .filter_map(|rest| rest.split('"').next())
    .collect::<std::collections::BTreeSet<_>>();
    let missing = called
        .iter()
        .filter(|name| !exports.contains(**name))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        missing.is_empty(),
        "Studio's Qt libraries do not export {missing:?}"
    );
    let build = lookup::Build::of(path)?;
    for action in super::PROBED_ACTIONS {
        anyhow::ensure!(
            !build.image.strings(action).is_empty(),
            "This Studio does not name an action {action}"
        );
    }
    Ok(serde_json::json!({
        "functions": called.len(), "actions": super::PROBED_ACTIONS, "runningOnly": "the actions of its window",
    }))
}

fn unsupported(operation: NativeOperation) -> Unjudged {
    Unjudged::Unsupported(match operation {
        NativeOperation::Input => {
            "Native PID-scoped input is not implemented on macOS; use Studio bridge input"
        }
        NativeOperation::ServiceReader => {
            "Native service deserialization is not implemented on macOS; use plugin binary import"
        }
        NativeOperation::LayoutSaving => {
            "Saving the window layout as it changes is only supported on Windows"
        }
        _ => "This operation has no macOS probe",
    })
}

#[path = "macos_film.rs"]
mod film;
#[path = "macos_fps.rs"]
mod fps;
#[path = "macos_gamepad.rs"]
mod gamepad;
#[path = "macos_image.rs"]
mod image;
#[path = "macos_lookup.rs"]
mod lookup;
#[path = "macos_pace.rs"]
mod pace;
#[path = "macos_panels.rs"]
mod panels;
#[path = "macos_player_input.rs"]
mod player_input;
#[path = "macos_properties.rs"]
mod properties;
#[path = "macos_requests.rs"]
mod requests;
#[path = "macos_saves.rs"]
mod saves;
#[path = "macos_settings_wait.rs"]
mod settings_wait;
#[path = "macos_test_copy.rs"]
mod test_copy;
#[path = "macos_undo_selection.rs"]
mod undo_selection;
#[path = "macos_weak.rs"]
mod weak;
pub(crate) use film::FilmHook;
pub(crate) use fps::FpsControl;
pub(crate) use gamepad::{
    connect_gamepad_session, disconnect_gamepad_runtimes, execute_gamepad_actions, live_gamepad,
    open_native_input, prune_gamepad_sessions, release_gamepad_inputs, release_native_inputs,
    send_native_input, set_gamepad_connected, set_gamepad_slot,
};
pub(crate) use pace::skip_waits;
pub(crate) use panels::{find_panels, hold_panels};
#[cfg(target_arch = "aarch64")]
pub(crate) use properties::capture_identities;
pub(crate) use properties::{
    AttributeGuard, NativePropertyBatch, NativeTerrain, begin_attribute_relay,
    capture_live_instances, observe_terrain, prepare_context, prepare_property, prepare_publish_as,
    prepare_terrain, register_history, set_permission, studio_post,
};
pub(super) use properties::{platform_package_action, platform_studio_drawn};
pub(crate) use saves::{restore_saves, separate_saves, separate_saves_port};
pub(crate) use undo_selection::keep_selection_across_undo;
pub(crate) use weak::weaken;

const HELPER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-studio-helper.dylib"));
const LAUNCHER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-studio-launcher"));
const REQUEST_MAGIC: u32 = 0x4d4e4552;
// Fence property-operation additions as well as the outer serializer header.
// An already-open Studio can still have an older helper mapped after an update.
const REQUEST_VERSION: u32 = 12;
const PLAYTEST_REQUEST_VERSION: u32 = 23;
/// Studio's window and its actions, with which an open place is saved after an
/// update: these requests are as Renium 0.6.2 made them.
const WINDOW_REQUEST_VERSION: u32 = 21;

const OTHER_HELPER: &str =
    "This Studio still runs the native helper of another Renium: restart Studio";

fn is_of_another_helper(error: &str) -> bool {
    error.contains("invalid serializer request")
        || error.contains("Invalid protected-property request")
        || error.contains("incompatible native helper protocol")
}

fn native_helper_error(error: &str) -> String {
    if is_of_another_helper(error) {
        OTHER_HELPER.to_string()
    } else {
        error.to_string()
    }
}
const RESPONSE_SIZE: usize = 536;
const SET_BYTE_REQUEST: u32 = 5;

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

/// Removes the sockets of helpers whose Studio was killed or crashed.
fn forget_dead_helpers(folder: &Path) {
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = file.file_name();
        let pid = (name.to_str())
            .and_then(|name| name.strip_prefix("renium-studio-")?.strip_suffix(".sock"))
            .and_then(|pid| pid.parse().ok());
        if pid.is_some_and(|pid| !crate::daemon::is_process_alive(pid)) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// Searches the program file for what the first commands need of it, while its
/// Studio still starts.
pub(crate) fn search_ahead(pid: u32) -> Result<()> {
    forget_dead_helpers(Path::new("/tmp"));
    let mut engine = process_executable_path(pid)?;
    if engine.ends_with("RobloxStudio") {
        engine.set_extension("bin");
    }
    let build = lookup::Build::of(&engine)?;
    build.package_flag()?;
    build.undo_selection()?;
    build.observation()?;
    build.serializer()?;
    build.history_rule()?;
    build.panels().map(drop)
}

// Disable Studio's package-modification popup for the connected process
// lifetime, like the Windows serializer does. Links and contents are untouched.
pub(crate) fn suppress_package_notices(pid: u32) -> Result<()> {
    super::probes::run(pid, "", NativeOperation::PackageNotices)?;
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    set_byte(pid, &build, build.package_flag()?, 0)
}

/// Changes one byte of Studio's own data. `change` holds the new value below
/// the one it replaces; 0 stands for a flag that is raised.
fn set_byte(pid: u32, build: &lookup::Build, address: u64, change: u32) -> Result<()> {
    let numbers = [0, address - build.image.base];
    let uuid = &build.image.uuid;
    ask_helper(pid, SET_BYTE_REQUEST, change, numbers, uuid, &[]).map(drop)
}

/// The only folder that a Studio without a window may write into.
fn folder_of(pid: u32) -> Option<PathBuf> {
    crate::studio::headless::of(pid)?.native_folder()
}

fn connect_helper(pid: u32) -> std::io::Result<UnixStream> {
    let folder = folder_of(pid).unwrap_or_else(|| "/tmp".into());
    UnixStream::connect(folder.join(format!("renium-studio-{pid}.sock")))
}

fn ask_helper(
    pid: u32,
    command: u32,
    detail: u32,
    numbers: [u64; 2],
    uuid: &[u8; 16],
    payload: &[u8],
) -> Result<[u64; 2]> {
    let mut socket = connect_helper(pid).with_context(|| {
        format!(
            "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
        )
    })?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::with_capacity(56 + payload.len());
    for value in [
        REQUEST_MAGIC,
        REQUEST_VERSION,
        command,
        payload.len() as u32,
        0,
        detail,
    ] {
        request.extend_from_slice(&value.to_le_bytes());
    }
    for number in numbers {
        request.extend_from_slice(&number.to_le_bytes());
    }
    request.extend_from_slice(uuid);
    request.extend_from_slice(payload);
    socket
        .write_all(&request)
        .context("Could not send Studio's native helper a request")?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket
        .read_exact(&mut response)
        .context("Studio's native helper closed without an answer")?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
        bail!("Studio's native helper gave an invalid answer");
    }
    if read_u32(&response, 4).unwrap_or(u32::MAX) != 0 {
        let text_bytes = &response[24..];
        let end = text_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(text_bytes.len());
        bail!(
            "Studio's native helper refused: {}",
            native_helper_error(&String::from_utf8_lossy(&text_bytes[..end]))
        );
    }
    Ok([8, 16].map(|at| read_u64(&response, at).unwrap_or(0)))
}

#[link(name = "proc")]
unsafe extern "C" {
    fn proc_pidpath(pid: i32, buffer: *mut c_void, buffer_size: u32) -> i32;
}

pub(crate) fn process_executable_path(pid: u32) -> Result<PathBuf> {
    let mut bytes = vec![0u8; 4096];
    let length = unsafe { proc_pidpath(pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if length <= 0 {
        bail!(
            "Could not locate Studio process {pid}: {}",
            std::io::Error::last_os_error()
        );
    }
    bytes.truncate(length as usize);
    Ok(PathBuf::from(
        String::from_utf8(bytes).context("Studio executable path is not valid UTF-8")?,
    ))
}

pub(crate) fn studio_audio(
    pid: u32,
    action: crate::studio::audio::Action,
) -> Result<crate::studio::audio::Status> {
    use crate::studio::audio::{Action, Status};
    if action != Action::Status {
        super::probes::run(pid, "", NativeOperation::AudioGate)?;
    }
    let mut socket = connect_helper(pid)
        .context("Audio control needs the current Renium helper; restart Studio")?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = [0u8; 56];
    request[..4].copy_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request[4..8].copy_from_slice(&REQUEST_VERSION.to_le_bytes());
    request[8..12].copy_from_slice(&7u32.to_le_bytes());
    let action: u32 = match action {
        Action::Status => 0,
        Action::Off => 1,
        Action::Mute => 2,
        Action::Unmute => 3,
        Action::Auto => 4,
    };
    request[20..24].copy_from_slice(&action.to_le_bytes());
    socket.write_all(&request)?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket.read_exact(&mut response)?;
    anyhow::ensure!(
        read_u32(&response, 0) == Some(REQUEST_MAGIC),
        "Invalid Studio audio response"
    );
    let error = if read_u32(&response, 4) == Some(0) {
        None
    } else {
        let bytes = &response[24..];
        let length = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        Some(native_helper_error(&String::from_utf8_lossy(
            &bytes[..length],
        )))
    };
    Ok(Status {
        sessions: read_u32(&response, 12).unwrap_or(0) as usize,
        muted_sessions: read_u32(&response, 8).unwrap_or(0) as usize,
        focused: read_u32(&response, 16) == Some(1),
        pending_restores: read_u32(&response, 20).unwrap_or(0) as usize,
        error,
        ..Status::default()
    })
}

#[derive(Clone, Copy)]
enum LaunchGuard {
    Arm = 0,
    Check = 1,
    SignIn = 2,
    FindPanels = 3,
    HoldPanels = 4,
    FindPlayerInput = 5,
    TestStarts = 6,
    TestRuns = 7,
}

/// Protect an existing Edit process before it starts or closes Play children.
pub(crate) fn protect_studio_launch(pid: u32) -> Result<()> {
    launch_guard(pid, LaunchGuard::Arm).map(drop)
}

/// While the result lives, the game of a test in Studio `pid` gets the user's
/// mouse only once they click into it. Each test that starts begins anew.
pub(crate) fn hold_mouse(pid: u32, starts: bool) -> Result<crate::studio::game_mouse::Held> {
    let action = match starts {
        true => LaunchGuard::TestStarts,
        false => LaunchGuard::TestRuns,
    };
    let _by = Box::new(launch_guard(pid, action)?);
    Ok(crate::studio::game_mouse::Held { told: true, _by })
}

fn launch_guard(pid: u32, action: LaunchGuard) -> Result<UnixStream> {
    let mut socket = connect_helper(pid).context(
        "Studio needs the current Renium native helper; update Renium and restart Studio",
    )?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let version = match action {
        LaunchGuard::Arm => REQUEST_VERSION,
        _ => PLAYTEST_REQUEST_VERSION,
    };
    let mut request = [0u8; 56];
    request[..4].copy_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request[4..8].copy_from_slice(&version.to_le_bytes());
    request[8..12].copy_from_slice(&4u32.to_le_bytes());
    request[20..24].copy_from_slice(&(action as u32).to_le_bytes());
    socket.write_all(&request)?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket.read_exact(&mut response)?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) || read_u32(&response, 4) != Some(0) {
        bail!(
            "Studio could not {}; update Renium and restart Studio",
            match action {
                LaunchGuard::Arm | LaunchGuard::Check => "protect background launching",
                LaunchGuard::SignIn => "share its sign-in with other Studios at once",
                LaunchGuard::FindPanels | LaunchGuard::HoldPanels =>
                    "leave out of a test what it can do without",
                LaunchGuard::FindPlayerInput => "keep a simulated device to its own input",
                LaunchGuard::TestStarts | LaunchGuard::TestRuns => "keep the mouse from a test",
            }
        );
    }
    Ok(socket)
}

fn invoke_helper(
    pid: u32,
    build: &lookup::Build,
    serializer: lookup::Serializer,
    output: &Path,
    studio_title: &str,
) -> Result<(u64, f64)> {
    let path = output
        .to_str()
        .context("Native snapshot path is not valid UTF-8")?;
    if !output.is_absolute() {
        bail!("Native snapshot path must be absolute");
    }
    let path_bytes = path.as_bytes();
    let path_length =
        u32::try_from(path_bytes.len()).context("Native snapshot path is too long")?;
    let title_bytes = studio_title.as_bytes();
    let title_length =
        u32::try_from(title_bytes.len()).context("Roblox Studio title is too long")?;
    let mut socket = connect_helper(pid).with_context(|| {
        format!(
            "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
        )
    })?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::with_capacity(56 + path_bytes.len() + title_bytes.len());
    request.extend_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    request.extend_from_slice(&1u32.to_le_bytes());
    request.extend_from_slice(&path_length.to_le_bytes());
    request.extend_from_slice(&title_length.to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    for function in [serializer.factory, serializer.execute] {
        request.extend_from_slice(&(function - build.image.base).to_le_bytes());
    }
    request.extend_from_slice(&build.image.uuid);
    request.extend_from_slice(path_bytes);
    request.extend_from_slice(title_bytes);
    socket
        .write_all(&request)
        .context("Could not send the native snapshot request to Studio")?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket
        .read_exact(&mut response)
        .context("Studio native serializer closed without a complete response")?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
        bail!("Studio native serializer returned an invalid response");
    }
    let status = read_u32(&response, 4).unwrap_or(u32::MAX);
    let output_size = read_u64(&response, 8).unwrap_or(0);
    let elapsed_ms = read_u64(&response, 16).unwrap_or(0) as f64 / 1000.0;
    if status != 0 {
        let error_bytes = &response[24..];
        let end = error_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(error_bytes.len());
        let error = String::from_utf8_lossy(&error_bytes[..end]);
        bail!(
            "Studio native serializer failed with status {status}: {}",
            native_helper_error(&error)
        );
    }
    Ok((output_size, elapsed_ms))
}

pub(super) fn platform_trigger_studio_action(
    pid: u32,
    _studio_title: &str,
    action: &str,
) -> Result<super::StudioActionOutcome> {
    properties::studio_action::NativeMacStudioAction::trigger_action(pid, action)
}

pub(super) fn platform_studio_plugins(pid: u32, request: &str) -> Result<String> {
    properties::studio_action::studio_plugins(pid, request)
}

/// Roblox Studio's build number (742 for 0.742.x) from the running bundle.
pub(crate) fn studio_build_number(pid: u32) -> Result<u32> {
    file_build_number(&process_executable_path(pid)?)
}

pub(super) fn file_build_number(executable: &Path) -> Result<u32> {
    let bundle = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .context("The Studio executable is outside its bundle")?;
    let version = studio_bundle_version(bundle)?;
    u32::try_from(version / 10_000).context("Studio bundle version is out of range")
}

fn write_live_snapshot(
    pid: u32,
    studio_title: &str,
    output: &Path,
    service: Option<&str>,
) -> Result<NativeSnapshot> {
    super::probes::run(pid, studio_title, NativeOperation::Snapshot)?;
    if output.exists() {
        bail!(
            "Refusing to overwrite existing native snapshot {}",
            output.display()
        );
    }
    let started = Instant::now();
    let executable = process_executable_path(pid)?;
    let trace_started = Instant::now();
    let build = lookup::Build::of(&executable)?;
    let serializer = build.serializer()?;
    let trace_ms = trace_started.elapsed().as_secs_f64() * 1000.0;
    let temporary = temporary_output_path(output, pid)?;
    let result = (|| -> Result<NativeSnapshot> {
        let invoke_started = Instant::now();
        let written = match (folder_of(pid), temporary.file_name()) {
            (Some(folder), Some(name)) => folder.join(name),
            _ => temporary.clone(),
        };
        let invoked = invoke_helper(pid, &build, serializer, &written, studio_title);
        if written != temporary {
            let copied = invoked.is_ok().then(|| fs::copy(&written, &temporary));
            let _ = fs::remove_file(&written);
            copied.transpose()?;
        }
        let (reported_size, serialize_ms) = invoked?;
        let invoke_ms = invoke_started.elapsed().as_secs_f64() * 1000.0;
        let expected_roots = NativeSnapshotRoots {
            exact_service: None,
            containing_service: service,
        };
        let (instance_count, validate_ms) =
            finalize_native_snapshot(&temporary, output, reported_size, expected_roots)?;
        Ok(NativeSnapshot {
            instance_count,
            output_size: reported_size,
            trace_ms,
            discover_ms: 0.0,
            helper_ms: 0.0,
            invoke_ms,
            validate_ms,
            context_ms: 0.0,
            collect_ms: 0.0,
            serialize_ms,
            write_ms: 0.0,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn write_live_place(pid: u32, studio_title: &str, output: &Path) -> Result<NativeSnapshot> {
    write_live_snapshot(pid, studio_title, output, None)
}

pub fn write_live_service(
    pid: u32,
    studio_title: &str,
    service: &str,
    output: &Path,
) -> Result<NativeSnapshot> {
    write_live_snapshot(pid, studio_title, output, Some(service))
}

fn command_output(command: &mut Command, label: &str) -> Result<Output> {
    command
        .output()
        .with_context(|| format!("Failed to run {label}"))
}

fn run_command(command: &mut Command, label: &str) -> Result<()> {
    let output = command_output(command, label)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{label} failed: {}", error.trim());
    }
    Ok(())
}

fn studio_bundle_version(studio: &Path) -> Result<u64> {
    let info = studio.join("Contents/Info.plist");
    let output = command_output(
        Command::new("plutil")
            .args(["-extract", "CFBundleVersion", "raw", "-o", "-"])
            .arg(&info),
        "Roblox Studio version check",
    )?;
    if !output.status.success() {
        bail!(
            "Could not read the Roblox Studio version from {}: {}",
            info.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .with_context(|| format!("Invalid Roblox Studio version in {}", info.display()))
}

fn installed_studio_paths() -> Result<[PathBuf; 2]> {
    let home = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
    // No test comes near the Studio of the person whose Mac runs it.
    let shared = if cfg!(test) {
        home.join("shared")
    } else {
        PathBuf::from("/")
    };
    Ok([shared, home].map(|folder| folder.join("Applications/RobloxStudio.app")))
}

fn studio_engine_executable(studio: &Path) -> PathBuf {
    let patched = studio.join("Contents/MacOS/RobloxStudio.bin");
    if patched.is_file() {
        patched
    } else {
        studio.join("Contents/MacOS/RobloxStudio")
    }
}

pub(crate) fn source_studio_path() -> Result<PathBuf> {
    let candidates = installed_studio_paths()?
        .into_iter()
        .filter(|path| {
            let macos = path.join("Contents/MacOS");
            macos.join("RobloxStudio").is_file() || macos.join("RobloxStudio.bin").is_file()
        })
        .map(|path| studio_bundle_version(&path).map(|version| (version, path)))
        .collect::<Result<Vec<_>>>()?;
    candidates
        .into_iter()
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
        .context("RobloxStudio.app was not found in /Applications or ~/Applications")
}

pub fn source_studio_platform_key() -> Result<String> {
    let executable = studio_engine_executable(&source_studio_path()?);
    let output = Command::new("lipo")
        .arg("-archs")
        .arg(&executable)
        .output()
        .context("Failed to inspect the Roblox Studio architecture")?;
    if !output.status.success() {
        bail!("lipo could not inspect {}", executable.display());
    }
    let architectures = String::from_utf8_lossy(&output.stdout);
    let has_architecture = |wanted| {
        architectures
            .split_whitespace()
            .any(|value| value == wanted)
    };
    let has_arm64 = has_architecture("arm64");
    let has_x86_64 = has_architecture("x86_64");
    let current = std::env::consts::ARCH;
    let architecture = if (current == "aarch64" && has_arm64) || (current == "x86_64" && has_x86_64)
    {
        current
    } else if has_arm64 && !has_x86_64 {
        "aarch64"
    } else if has_x86_64 && !has_arm64 {
        "x86_64"
    } else {
        bail!(
            "{} does not contain the {current} architecture required by this Renium build",
            executable.display()
        );
    };
    Ok(format!("macos-{architecture}"))
}

fn legacy_managed_studio_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Applications/Renium Studio.app"))
}

pub fn patched_studio_path() -> Result<PathBuf> {
    source_studio_path()
}

const PATCH_FORMAT: u32 = 3;
/// macOS keeps the user's answers, such as the one about the Documents folder,
/// for the program that meets this requirement. An app signed without a
/// certificate has its own hash as one otherwise, so each update is asked anew.
const STUDIO_REQUIREMENT: &str = "-r=designated => identifier \"com.Roblox.RobloxStudio\"";
const PATCH_MARKER_NAME: &str = "ReniumStudioPatch.version";
const PATCH_HELPER_NAME: &str = "ReniumStudioHelper.dylib";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StudioPatchState {
    format: u32,
    studio: PathBuf,
    bundle_version: u64,
    original_sha256: String,
    #[serde(default)]
    patched_launcher_sha256: String,
    #[serde(default)]
    patched_engine_sha256: String,
}

fn studio_patch_root() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/Renium")
        .join("studio-patch"))
}

fn studio_patch_baseline() -> Result<PathBuf> {
    Ok(studio_patch_root()?.join("baseline"))
}

fn studio_patch_journal() -> Result<PathBuf> {
    Ok(studio_patch_root()?.join("journal.json"))
}

fn studio_patch_state_path() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("state.json"))
}

fn studio_native_root() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/Renium")
        .join("native"))
}

pub(crate) fn studio_external_helper() -> Result<PathBuf> {
    Ok(studio_native_root()?.join(PATCH_HELPER_NAME))
}

fn studio_external_helper_state() -> Result<PathBuf> {
    Ok(studio_native_root()?.join("helper.version"))
}

fn studio_original_backup() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("RobloxStudio"))
}

fn studio_signature_backup() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("_CodeSignature"))
}

fn studio_launcher(studio: &Path) -> PathBuf {
    studio.join("Contents/MacOS/RobloxStudio")
}

fn studio_patched_engine(studio: &Path) -> PathBuf {
    studio.join("Contents/MacOS/RobloxStudio.bin")
}

fn studio_legacy_patch_helper(studio: &Path) -> PathBuf {
    studio.join("Contents/Frameworks").join(PATCH_HELPER_NAME)
}

fn studio_patch_marker(studio: &Path) -> PathBuf {
    studio.join("Contents/Resources").join(PATCH_MARKER_NAME)
}

fn expected_patch_signature(state: &StudioPatchState) -> String {
    format!(
        "{}:{}:{}:{}",
        state.format,
        state.bundle_version,
        state.original_sha256,
        sha256_hex(LAUNCHER_BYTES)
    )
}

/// The helper for a Studio that starts now.
pub(crate) fn current_helper() -> Result<PathBuf> {
    if !HELPER_OF_UPDATE.load(Ordering::Relaxed) {
        install_external_helper()?;
    }
    studio_external_helper()
}

/// Set once an update has installed the helper of the release it brings: the
/// program that reopens Studio is still the one it replaced.
static HELPER_OF_UPDATE: AtomicBool = AtomicBool::new(false);

pub(crate) fn keep_helper_of_update() {
    HELPER_OF_UPDATE.store(true, Ordering::Relaxed);
}

/// Renium 0.7.6 leaves its own helper behind when it updates itself, and a
/// Studio opened from the Dock loads whichever is installed.
pub(crate) fn replace_older_helper() -> Result<()> {
    match fs::read_to_string(studio_external_helper_state()?) {
        Ok(state) if super::macos_patch::helper_is_older(&state, VERSION) => {
            install_external_helper()
        }
        _ => Ok(()),
    }
}

fn install_external_helper() -> Result<()> {
    let root = studio_native_root()?;
    let helper = studio_external_helper()?;
    let state_path = studio_external_helper_state()?;
    let source = sha256_hex(HELPER_BYTES);
    let recorded = fs::read_to_string(&state_path).unwrap_or_default();
    let state_of = |installed: &str| format!("{source}:{installed}:{VERSION}\n");
    if let Ok(installed) = file_sha256_hex(&helper)
        && recorded
            .trim_end()
            .starts_with(&format!("{source}:{installed}"))
    {
        let state = state_of(&installed);
        return if recorded == state {
            Ok(())
        } else {
            atomic_write_file(&state_path, state.as_bytes())
        };
    }
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let next = root.join(format!(
        ".{PATCH_HELPER_NAME}.next-{}-{}",
        std::process::id(),
        current_millis()
    ));
    let result = (|| -> Result<()> {
        atomic_write_file(&next, HELPER_BYTES)?;
        fs::set_permissions(&next, fs::Permissions::from_mode(0o755))?;
        run_command(
            Command::new("codesign")
                .args(["--force", "--sign", "-", "--timestamp=none"])
                .arg(&next),
            "Renium Studio helper signing",
        )?;
        run_command(
            Command::new("codesign")
                .args(["--verify", "--strict"])
                .arg(&next),
            "Renium Studio helper signature verification",
        )?;
        fs::rename(&next, &helper)
            .with_context(|| format!("Could not install {}", helper.display()))?;
        atomic_write_file(&state_path, state_of(&file_sha256_hex(&helper)?).as_bytes())
    })();
    if result.is_err() {
        let _ = remove_file_if_present(&next);
    }
    result
}

fn read_patch_state() -> Result<Option<StudioPatchState>> {
    let path = studio_patch_state_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?;
    let state = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid Renium Studio patch state at {}", path.display()))?;
    Ok(Some(state))
}

fn write_patch_state(path: &Path, state: &StudioPatchState) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(state)?;
    bytes.push(b'\n');
    atomic_write_file(path, &bytes)
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not remove {}", path.display())),
    }
}

fn remove_directory_if_present(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not remove {}", path.display())),
    }
}

fn copy_directory(source: &Path, destination: &Path, label: &str) -> Result<()> {
    run_command(Command::new("ditto").arg(source).arg(destination), label)
}

fn studio_bundle_identifier(studio: &Path) -> Result<String> {
    let info = studio.join("Contents/Info.plist");
    let output = command_output(
        Command::new("plutil")
            .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
            .arg(&info),
        "Roblox Studio identifier check",
    )?;
    if !output.status.success() {
        bail!(
            "Could not read the Roblox Studio identifier from {}: {}",
            info.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn verify_unmodified_studio(studio: &Path) -> Result<()> {
    if studio_bundle_identifier(studio)? != "com.Roblox.RobloxStudio" {
        bail!(
            "{} is not an official Roblox Studio bundle",
            studio.display()
        );
    }
    run_command(
        Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(studio),
        "Roblox Studio signature verification",
    )
}

fn patch_artifacts_present(studio: &Path) -> bool {
    studio_patched_engine(studio).exists()
        || studio_legacy_patch_helper(studio).exists()
        || studio_patch_marker(studio).exists()
        || starts_with_renium_launcher(studio)
}

/// Whether Studio starts with the launcher of any Renium release, a small
/// program that names the engine it starts.
fn starts_with_renium_launcher(studio: &Path) -> bool {
    let launcher = studio_launcher(studio);
    fs::metadata(&launcher).is_ok_and(|file| file.len() < 4 * 1024 * 1024)
        && fs::read(&launcher)
            .is_ok_and(|bytes| memchr::memmem::find(&bytes, b"/RobloxStudio.bin").is_some())
}

/// Renium 0.3.2 to 0.7.6 could remove the engine of a Studio that another
/// home or macOS account had patched, and left its launcher behind.
fn engine_is_missing(studio: &Path) -> bool {
    !studio_patched_engine(studio).is_file() && starts_with_renium_launcher(studio)
}

/// Whether Studio starts with the executable Roblox signed. A patch signs the
/// app again without a certificate, whoever installed it.
fn starts_with_signed_original(studio: &Path) -> Result<bool> {
    Ok(command_output(
        Command::new("codesign")
            .args(["--verify", "--ignore-resources", "-R=anchor apple generic"])
            .arg(studio),
        "Roblox Studio executable signature check",
    )?
    .status
    .success())
}

/// Whether the backup of `state` is the original of what is installed: after
/// an update, another home or macOS account may have patched the same Studio.
fn backs_up(state: &StudioPatchState, studio: &Path) -> bool {
    state.studio == studio
        && studio_bundle_version(studio).ok() == Some(state.bundle_version)
        && match fs::read_to_string(studio_patch_marker(studio)) {
            Ok(marker) => marker.split(':').nth(2) == Some(state.original_sha256.as_str()),
            // An interrupted installation has not signed the original yet.
            Err(_) => [studio_patched_engine(studio), studio_launcher(studio)]
                .iter()
                .any(|file| file_sha256_hex(file).is_ok_and(|hash| hash == state.original_sha256)),
        }
}

fn patch_is_current(studio: &Path, state: &StudioPatchState) -> bool {
    state.format == PATCH_FORMAT
        && state.studio == studio
        && studio_bundle_version(studio).ok() == Some(state.bundle_version)
        && fs::read(studio_patch_marker(studio))
            .ok()
            .is_some_and(|bytes| bytes == expected_patch_signature(state).as_bytes())
        && !state.patched_launcher_sha256.is_empty()
        && file_sha256_hex(&studio_launcher(studio)).ok().as_deref()
            == Some(state.patched_launcher_sha256.as_str())
        && !state.patched_engine_sha256.is_empty()
        && file_sha256_hex(&studio_patched_engine(studio))
            .ok()
            .as_deref()
            == Some(state.patched_engine_sha256.as_str())
}

// A different HOME (or a second Studio installation) may not own the rollback
// baseline. That does not make a fully signed Renium bundle a partial patch.
// Never capture such a launcher as an original executable or invent a backup.
fn complete_owned_patch(studio: &Path) -> Result<bool> {
    let Ok(marker) = fs::read_to_string(studio_patch_marker(studio)) else {
        return Ok(false);
    };
    let fields: Vec<_> = marker.split(':').collect();
    if fields.len() != 4
        || fields[0].parse::<u32>().ok() != Some(PATCH_FORMAT)
        || fields[1].parse::<u64>().ok() != Some(studio_bundle_version(studio)?)
        || fields[2].len() != 64
        || !fields[2].bytes().all(|b| b.is_ascii_hexdigit())
        || fields[3] != sha256_hex(LAUNCHER_BYTES)
        || !studio_patched_engine(studio).is_file()
    {
        return Ok(false);
    }
    let expected = super::macos_patch::launcher_payload(LAUNCHER_BYTES)
        .context("The bundled Renium launcher has an invalid Mach-O signature layout")?;
    if super::macos_patch::launcher_payload(&fs::read(studio_launcher(studio))?) != Some(expected) {
        return Ok(false);
    }
    verify_unmodified_studio(studio)?; // verify the complete signed bundle, including .bin
    Ok(true)
}

pub(crate) fn studio_patch_status() -> Result<Vec<serde_json::Value>> {
    let baseline = read_patch_state()?;
    let mut statuses = Vec::new();
    for studio in installed_studio_paths()? {
        if !patch_artifacts_present(&studio) {
            continue;
        }
        let recorded = baseline.as_ref().filter(|state| backs_up(state, &studio));
        let complete = if let Some(state) = recorded {
            patch_is_current(&studio, state)
        } else {
            complete_owned_patch(&studio)?
        };
        let rollback = recorded.is_some_and(|state| {
            studio_original_backup()
                .and_then(|path| file_sha256_hex(&path))
                .ok()
                .as_deref()
                == Some(state.original_sha256.as_str())
        });
        statuses.push(serde_json::json!({
            "studio": studio,
            "state": if complete {
                "complete"
            } else if engine_is_missing(&studio) {
                "engine missing"
            } else {
                "unrecognized"
            },
            "rollbackAvailable": rollback,
        }));
    }
    Ok(statuses)
}

fn ensure_studio_closed(studio: &Path) -> Result<()> {
    let output = command_output(
        Command::new("ps").args(["-axo", "command="]),
        "Roblox Studio process check",
    )?;
    if !output.status.success() {
        bail!("Could not inspect running Roblox Studio processes");
    }
    let executables = [
        studio_launcher(studio),
        studio_patched_engine(studio),
        studio.join("Contents/MacOS/ReniumStudio"),
        studio.join("Contents/MacOS/RobloxStudio.app/Contents/MacOS/RobloxStudio"),
        studio
            .join("Contents/MacOS/RobloxStudioInstaller.app/Contents/MacOS/RobloxStudioInstaller"),
    ];
    if String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        let line = line.trim_start();
        executables
            .iter()
            .any(|executable| line.starts_with(executable.to_string_lossy().as_ref()))
    }) {
        bail!("Close Roblox Studio before Renium updates its native helper");
    }
    Ok(())
}

fn capture_studio_baseline(studio: &Path) -> Result<StudioPatchState> {
    if engine_is_missing(studio) {
        bail!(
            "Roblox Studio cannot start: its engine file {} is missing. Install Roblox Studio again from https://create.roblox.com; that repairs it",
            studio_patched_engine(studio).display()
        );
    }
    if patch_artifacts_present(studio) {
        bail!(
            "{} has a damaged Renium patch, or one of another macOS account, and this account has no backup of the original. Nothing was changed; install Roblox Studio again from https://create.roblox.com, then run `rbx setup`",
            studio.display()
        );
    }
    verify_unmodified_studio(studio).context(
        "Nothing was changed; install Roblox Studio again from https://create.roblox.com, then run `rbx setup`",
    )?;
    let root = studio_patch_root()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let next = root.join(format!(
        "baseline.next-{}-{}",
        std::process::id(),
        current_millis()
    ));
    fs::create_dir(&next).with_context(|| format!("Could not create {}", next.display()))?;
    let state = StudioPatchState {
        format: PATCH_FORMAT,
        studio: studio.to_path_buf(),
        bundle_version: studio_bundle_version(studio)?,
        original_sha256: file_sha256_hex(&studio_launcher(studio))?,
        patched_launcher_sha256: String::new(),
        patched_engine_sha256: String::new(),
    };
    let result = (|| -> Result<()> {
        fs::copy(studio_launcher(studio), next.join("RobloxStudio"))
            .with_context(|| "Could not back up the Roblox Studio executable")?;
        copy_directory(
            &studio.join("Contents/_CodeSignature"),
            &next.join("_CodeSignature"),
            "Roblox Studio signature backup",
        )?;
        write_patch_state(&next.join("state.json"), &state)?;
        if file_sha256_hex(&next.join("RobloxStudio"))? != state.original_sha256 {
            bail!("Roblox Studio executable backup verification failed");
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&next);
        return Err(error);
    }
    let baseline = studio_patch_baseline()?;
    let previous = root.join("baseline.previous");
    remove_directory_if_present(&previous)?;
    if baseline.exists() {
        fs::rename(&baseline, &previous).with_context(|| {
            format!(
                "Could not move {} to {}",
                baseline.display(),
                previous.display()
            )
        })?;
    }
    if let Err(error) = fs::rename(&next, &baseline) {
        if previous.exists() {
            let _ = fs::rename(&previous, &baseline);
        }
        return Err(error).with_context(|| format!("Could not publish {}", baseline.display()));
    }
    remove_directory_if_present(&previous)?;
    Ok(state)
}

fn extracted_entitlements(executable: &Path) -> Result<String> {
    let output = command_output(
        Command::new("codesign")
            .args(["-d", "--entitlements", ":-"])
            .arg(executable),
        "codesign entitlement extraction",
    )?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("codesign entitlement extraction failed: {}", error.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stdout.as_ref(), stderr.as_ref()]
        .into_iter()
        .find_map(|text| {
            let start = text.find("<?xml").or_else(|| text.find("<plist"))?;
            let relative_end = text[start..].find("</plist>")?;
            let end = start + relative_end + "</plist>".len();
            Some(text[start..end].to_string())
        })
        .context("codesign did not return a readable entitlement property list")
}

fn add_entitlement(mut plist: String, key: &str) -> Result<String> {
    let marker = format!("<key>{key}</key>");
    if let Some(key_start) = plist.find(&marker) {
        let value_start = key_start + marker.len();
        if let Some(relative) = plist[value_start..].find("<false/>") {
            let start = value_start + relative;
            plist.replace_range(start..start + "<false/>".len(), "<true/>");
        }
        return Ok(plist);
    }
    let insert = plist
        .rfind("</dict>")
        .context("Extracted Studio entitlements are not a property-list dictionary")?;
    plist.insert_str(insert, &format!("<key>{key}</key><true/>\n"));
    Ok(plist)
}

fn restore_unmodified_studio(state: &StudioPatchState) -> Result<()> {
    let studio = &state.studio;
    if !studio.is_dir() {
        bail!(
            "Roblox Studio is no longer installed at {}",
            studio.display()
        );
    }
    if !backs_up(state, studio) {
        bail!(
            "The backup here is not of the Roblox Studio at {}; nothing was changed",
            studio.display()
        );
    }
    let original = studio_original_backup()?;
    let signed = studio_signature_backup()?;
    if file_sha256_hex(&original)? != state.original_sha256
        || !signed.join("CodeResources").is_file()
    {
        bail!("The backup of the original Roblox Studio is damaged; nothing was changed");
    }
    ensure_studio_closed(studio)?;
    let launcher = studio_launcher(studio);
    let temporary = launcher.with_extension("renium-restore");
    remove_file_if_present(&temporary)?;
    fs::copy(&original, &temporary)
        .with_context(|| format!("Could not restore {}", launcher.display()))?;
    fs::set_permissions(&temporary, fs::metadata(&original)?.permissions())?;
    remove_file_if_present(&launcher)?;
    fs::rename(&temporary, &launcher)
        .with_context(|| format!("Could not restore {}", launcher.display()))?;
    remove_file_if_present(&studio_patched_engine(studio))?;
    remove_file_if_present(&studio_legacy_patch_helper(studio))?;
    remove_file_if_present(&studio_patch_marker(studio))?;
    let signature = studio.join("Contents/_CodeSignature");
    remove_directory_if_present(&signature)?;
    copy_directory(&signed, &signature, "Roblox Studio signature restore")?;
    verify_unmodified_studio(studio)
}

fn remove_stale_patch_from_updated_studio(state: &StudioPatchState) -> Result<bool> {
    let studio = &state.studio;
    if !studio.is_dir()
        || studio_bundle_version(studio)
            .ok()
            .is_none_or(|installed| installed == state.bundle_version)
        || !starts_with_signed_original(studio)?
    {
        return Ok(false);
    }
    ensure_studio_closed(studio)?;
    remove_file_if_present(&studio_patched_engine(studio))?;
    remove_file_if_present(&studio_legacy_patch_helper(studio))?;
    remove_file_if_present(&studio_patch_marker(studio))?;
    verify_unmodified_studio(studio)?;
    remove_directory_if_present(&studio_patch_baseline()?)?;
    remove_file_if_present(&studio_patch_journal()?)?;
    Ok(true)
}

pub fn recover_studio_patch_install() -> Result<()> {
    let journal = studio_patch_journal()?;
    if !journal.is_file() {
        return Ok(());
    }
    let Some(state) = read_patch_state()? else {
        bail!("Renium Studio patch recovery is missing its rollback baseline");
    };
    if remove_stale_patch_from_updated_studio(&state)? {
        return Ok(());
    }
    if backs_up(&state, &state.studio) && !patch_is_current(&state.studio, &state) {
        restore_unmodified_studio(&state)?;
    }
    remove_file_if_present(&journal)
}

fn install_studio_patch(studio: &Path, state: &StudioPatchState) -> Result<()> {
    ensure_studio_closed(studio)?;
    let root = studio_patch_root()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    write_patch_state(&studio_patch_journal()?, state)?;
    let entitlements = root.join("entitlements.plist");
    let result = (|| -> Result<()> {
        let mut entitlement_text = extracted_entitlements(&studio_original_backup()?)?;
        for key in [
            "com.apple.security.cs.allow-dyld-environment-variables",
            "com.apple.security.cs.disable-library-validation",
            "com.apple.security.cs.allow-unsigned-executable-memory",
            "com.apple.security.cs.disable-executable-page-protection",
        ] {
            entitlement_text = add_entitlement(entitlement_text, key)?;
        }
        atomic_write_file(&entitlements, entitlement_text.as_bytes())?;
        fs::rename(studio_launcher(studio), studio_patched_engine(studio))
            .with_context(|| format!("Could not prepare {} for Renium", studio.display()))?;
        atomic_write_file(&studio_launcher(studio), LAUNCHER_BYTES)?;
        remove_file_if_present(&studio_legacy_patch_helper(studio))?;
        fs::set_permissions(studio_launcher(studio), fs::Permissions::from_mode(0o755))?;
        atomic_write_file(
            &studio_patch_marker(studio),
            expected_patch_signature(state).as_bytes(),
        )?;
        run_command(
            Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(studio_launcher(studio)),
            "Renium Studio launcher signing",
        )?;
        run_command(
            Command::new("codesign")
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--options",
                    "runtime",
                    "--entitlements",
                ])
                .arg(&entitlements)
                .arg(studio_patched_engine(studio)),
            "Roblox Studio executable signing",
        )?;
        sign_studio_app(studio, &entitlements)?;
        run_command(
            Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(studio),
            "Patched Roblox Studio signature verification",
        )?;
        let mut installed_state = state.clone();
        installed_state.patched_launcher_sha256 = file_sha256_hex(&studio_launcher(studio))?;
        installed_state.patched_engine_sha256 = file_sha256_hex(&studio_patched_engine(studio))?;
        write_patch_state(&studio_patch_state_path()?, &installed_state)?;
        Ok(())
    })();
    let _ = remove_file_if_present(&entitlements);
    if let Err(error) = result {
        if !patch_artifacts_present(studio) {
            remove_file_if_present(&studio_patch_journal()?)?;
            return Err(error);
        }
        return match restore_unmodified_studio(state) {
            Ok(()) => Err(error).context("The original Roblox Studio app was restored"),
            Err(rollback) => {
                Err(error).context(format!("Roblox Studio patch rollback failed: {rollback:#}"))
            }
        };
    }
    remove_file_if_present(&studio_patch_journal()?)
}

fn remove_legacy_managed_studio() -> Result<()> {
    let legacy = legacy_managed_studio_path()?;
    if legacy.join("Contents/MacOS/ReniumStudio").is_file()
        && legacy
            .join("Contents/Resources/ReniumStudio.version")
            .is_file()
    {
        ensure_studio_closed(&legacy)?;
        remove_directory_if_present(&legacy)?;
    }
    let parent = legacy
        .parent()
        .context("Legacy Renium Studio path has no parent")?;
    if parent.is_dir() {
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".Renium Studio.transaction-"))
            {
                remove_directory_if_present(&entry.path())?;
            }
        }
    }
    Ok(())
}

fn clear_studio_patch_state() -> Result<()> {
    let patch_root = studio_patch_root()?;
    remove_directory_if_present(&patch_root)?;
    if let Some(renium_root) = patch_root.parent() {
        let _ = fs::remove_dir(renium_root);
    }
    Ok(())
}

fn remove_external_helper() -> Result<()> {
    let native_root = studio_native_root()?;
    remove_directory_if_present(&native_root)?;
    if let Some(renium_root) = native_root.parent() {
        let _ = fs::remove_dir(renium_root);
    }
    Ok(())
}

pub struct StudioPatchRemoval {
    active: bool,
}

impl StudioPatchRemoval {
    pub fn rollback(self) -> Result<()> {
        if self.active {
            setup_studio_patch(false)?;
        }
        Ok(())
    }

    pub fn commit(self) -> Result<()> {
        if self.active {
            clear_studio_patch_state()?;
        }
        remove_external_helper()?;
        remove_legacy_managed_studio()
    }
}

pub fn begin_studio_patch_removal() -> Result<StudioPatchRemoval> {
    recover_studio_patch_install()?;
    let mut state = read_patch_state()?;
    if let Some(stale) = &state
        && remove_stale_patch_from_updated_studio(stale)?
    {
        state = None;
    }
    for studio in installed_studio_paths()? {
        if patch_artifacts_present(&studio)
            && !state.as_ref().is_some_and(|state| backs_up(state, &studio))
        {
            bail!(
                "Cannot restore {}: its original rollback baseline is missing. Reinstall that Studio app before uninstalling the native helper",
                studio.display()
            );
        }
    }
    if let Some(state) = state
        .as_ref()
        .filter(|state| backs_up(state, &state.studio) && patch_artifacts_present(&state.studio))
    {
        write_patch_state(&studio_patch_journal()?, state)?;
        restore_unmodified_studio(state)?;
        remove_file_if_present(&studio_patch_journal()?)?;
    }
    Ok(StudioPatchRemoval {
        active: state.is_some(),
    })
}

/// Since version 13 macOS lets an app change another one only with a permission
/// that the user gives.
fn name_missing_permission(error: anyhow::Error) -> anyhow::Error {
    let refused = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| cause.raw_os_error() == Some(libc::EPERM));
    if !refused {
        return error;
    }
    error.context(
        "macOS does not let the app that runs Renium change Roblox Studio. The user has to allow it in System Settings > Privacy & Security > App Management and restart that app; then run `rbx setup`",
    )
}

fn sign_studio_app(studio: &Path, entitlements: &Path) -> Result<()> {
    run_command(
        Command::new("codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--options",
                "runtime",
                STUDIO_REQUIREMENT,
                "--entitlements",
            ])
            .arg(entitlements)
            .arg(studio),
        "Roblox Studio app signing",
    )
}

pub fn setup_studio_patch(dry_run: bool) -> Result<PathBuf> {
    install_current_patch(dry_run).map_err(name_missing_permission)
}

fn install_current_patch(dry_run: bool) -> Result<PathBuf> {
    if HELPER_BYTES.is_empty() || LAUNCHER_BYTES.is_empty() {
        bail!("This Renium build does not contain macOS Studio helper artifacts");
    }
    let studio = source_studio_path()?;
    if dry_run {
        return Ok(studio);
    }
    recover_studio_patch_install()?;
    current_helper()?;
    let state = read_patch_state()?;
    if state
        .as_ref()
        .is_some_and(|state| patch_is_current(&studio, state))
    {
        return Ok(studio);
    }
    if !state.as_ref().is_some_and(|state| backs_up(state, &studio))
        && complete_owned_patch(&studio)?
    {
        return Ok(studio);
    }
    if let Some(state) = state
        && !remove_stale_patch_from_updated_studio(&state)?
        && backs_up(&state, &state.studio)
        && patch_artifacts_present(&state.studio)
    {
        write_patch_state(&studio_patch_journal()?, &state)?;
        restore_unmodified_studio(&state)?;
        if state.studio != studio {
            clear_studio_patch_state()?;
        }
    }
    let state = capture_studio_baseline(&studio)?;
    install_studio_patch(&studio, &state)?;
    remove_legacy_managed_studio()?;
    Ok(studio)
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    #[test]
    fn only_the_sockets_of_studios_that_are_gone_are_removed() {
        let folder = crate::tests::support::temp_dir("dead-helpers");
        let mut ended = Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let socket = |pid: u32| format!("renium-studio-{pid}.sock");
        let kept = [
            &*socket(std::process::id()),
            "renium-studio-x.sock",
            "other",
        ];
        for name in kept.iter().copied().chain([&*socket(ended.id())]) {
            fs::write(folder.join(name), "").unwrap();
        }
        forget_dead_helpers(&folder);
        let mut left = (fs::read_dir(&folder).unwrap().flatten())
            .map(|file| file.file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        fs::remove_dir_all(folder).unwrap();
        let mut kept = kept.map(str::to_owned);
        kept.sort();
        assert_eq!(left, kept);
    }

    #[test]
    fn saves_go_to_roblox_again_unless_the_helper_is_of_another_renium() {
        if !crate::tests::support::runs_in_its_own_process(
            "studio::native::serializer::macos::patch_tests::saves_go_to_roblox_again_unless_the_helper_is_of_another_renium",
        ) {
            return;
        }
        let pid = std::process::id();
        let socket = format!("/tmp/renium-studio-{pid}.sock");
        let _ = fs::remove_file(&socket);
        let server = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let answers = std::thread::spawn(move || {
            ["", "invalid serializer request", "no such test"].map(|refused| {
                let (mut client, _) = server.accept().unwrap();
                let mut asked = [0; 56];
                client.read_exact(&mut asked).unwrap();
                let mut answer = vec![0; RESPONSE_SIZE];
                answer[..4].copy_from_slice(&REQUEST_MAGIC.to_le_bytes());
                answer[4] = u8::from(!refused.is_empty());
                answer[24..24 + refused.len()].copy_from_slice(refused.as_bytes());
                client.write_all(&answer).unwrap();
                [8, 20].map(|at| read_u32(&asked, at).unwrap())
            })
        });
        restore_saves(pid).unwrap();
        let refused = || restore_saves(pid).unwrap_err().to_string();
        let told = refused();
        assert!(told.ends_with(OTHER_HELPER), "{told}");
        assert!(refused().ends_with("refused: no such test"));
        let asked = answers.join().unwrap();
        fs::remove_file(socket).unwrap();
        assert_eq!(asked, [[saves::SAVES_REQUEST, 2]; 3]);
    }

    #[test]
    fn what_is_about_a_window_says_so_of_a_studio_without_one() {
        if !crate::tests::support::runs_for_a_new_user(
            "studio::native::serializer::macos::patch_tests::what_is_about_a_window_says_so_of_a_studio_without_one",
        ) {
            return;
        }
        let pid = std::process::id();
        let sessions = crate::app::update::user_data_dir()
            .unwrap()
            .join("headless");
        fs::create_dir_all(&sessions).unwrap();
        let session = serde_json::json!({ "port": 1, "token": "t", "pid": pid });
        fs::write(sessions.join("own.json"), session.to_string()).unwrap();
        for operation in [
            NativeOperation::ViewportCapture,
            NativeOperation::StudioActions,
            NativeOperation::TestPanels,
        ] {
            let told = probe_operation(pid, "", operation).unwrap_err();
            let told = told.downcast_ref::<Unjudged>();
            assert!(matches!(told, Some(Unjudged::Unsupported(_))), "{told:?}");
        }

        // It may write into one folder alone, so its helper listens there.
        // The path of a socket has to be short.
        let folder = PathBuf::from(format!("/tmp/renium-own-{pid}"));
        fs::create_dir_all(&folder).unwrap();
        let socket = folder.join(format!("renium-studio-{pid}.sock"));
        let _listens = std::os::unix::net::UnixListener::bind(socket).unwrap();
        assert!(connect_helper(pid).is_err());
        let session = serde_json::json!({
            "port": 1, "token": "t", "pid": pid, "native_dir": folder
        });
        fs::write(sessions.join("own.json"), session.to_string()).unwrap();
        connect_helper(pid).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_studio_macos_keeps_from_being_changed_names_the_permission() {
        let told = |code: i32| {
            let refused = std::io::Error::from_raw_os_error(code);
            let error = anyhow::Error::new(refused).context("Could not replace the launcher");
            format!("{:#}", name_missing_permission(error))
        };
        assert!(told(libc::EPERM).contains("Privacy & Security > App Management"));
        assert!(!told(libc::EACCES).contains("App Management"));
    }

    /// An app that macOS takes for Roblox Studio.
    fn make_studio(studio: &Path, version: u32) -> Result<()> {
        for folder in ["MacOS", "Resources"] {
            fs::create_dir_all(studio.join("Contents").join(folder))?;
        }
        fs::write(
            studio.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.Roblox.RobloxStudio</string>
<key>CFBundleExecutable</key><string>RobloxStudio</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>{version}</string></dict></plist>"#
            ),
        )?;
        fs::copy("/usr/bin/true", studio_launcher(studio))?;
        Ok(())
    }

    fn sign_with(studio: &Path, entitlements: &str) -> Result<()> {
        let file = studio.with_extension("plist");
        let head = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>"#;
        fs::write(&file, format!("{head}{entitlements}</dict></plist>"))?;
        sign_studio_app(studio, &file)
    }

    #[test]
    fn studio_gets_the_helper_and_its_own_files_back() -> Result<()> {
        use std::os::unix::process::CommandExt;

        if !crate::tests::support::runs_for_a_new_user(
            "studio::native::serializer::macos::patch_tests::studio_gets_the_helper_and_its_own_files_back",
        ) {
            return Ok(());
        }
        let [older, studio] = installed_studio_paths()?;
        make_studio(&older, 7_470_000)?;
        make_studio(&studio, 7_480_000)?;
        let dyld = "com.apple.security.cs.allow-dyld-environment-variables";
        let camera = "com.apple.security.device.camera";
        sign_with(
            &studio,
            &format!("<key>{dyld}</key><false/><key>{camera}</key><true/>"),
        )?;
        let (launcher, engine) = (studio_launcher(&studio), studio_patched_engine(&studio));
        let original = file_sha256_hex(&launcher)?;
        let is_original = || -> Result<()> {
            assert_eq!(file_sha256_hex(&launcher)?, original);
            assert!(studio_patch_status()?.is_empty() && !engine.exists());
            verify_unmodified_studio(&studio)
        };
        let is_patched = || -> Result<()> {
            assert_eq!(
                studio_patch_status()?,
                [serde_json::json!({
                    "studio": studio, "state": "complete", "rollbackAvailable": true,
                })]
            );
            verify_unmodified_studio(&studio)
        };
        let legacy = legacy_managed_studio_path()?;
        let unfinished = legacy.with_file_name(".Renium Studio.transaction-1");
        for file in [
            legacy.join("Contents/MacOS/ReniumStudio"),
            legacy.join("Contents/Resources/ReniumStudio.version"),
            unfinished.join("part"),
        ] {
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, "")?;
        }

        assert_eq!(setup_studio_patch(true)?, studio);
        is_original()?;
        assert_eq!(engine_behind(&launcher), launcher);
        let mut open = Command::new("/bin/sleep")
            .arg0(&launcher)
            .arg("60")
            .spawn()?;
        let refused = setup_studio_patch(false);
        open.kill()?;
        open.wait()?;
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.contains("Close Roblox Studio"), "{refused}");
        is_original()?;

        assert_eq!(setup_studio_patch(false)?, studio);
        is_patched()?;
        assert_eq!(engine_behind(&launcher), engine);
        assert!(!legacy.exists() && !unfinished.exists());
        assert!(studio_external_helper()?.is_file());
        let allowed = extracted_entitlements(&engine)?.replace(char::is_whitespace, "");
        for key in [
            dyld,
            camera,
            "com.apple.security.cs.disable-library-validation",
            "com.apple.security.cs.allow-unsigned-executable-memory",
            "com.apple.security.cs.disable-executable-page-protection",
        ] {
            let allows = format!("<key>{key}</key><true/>");
            assert!(allowed.contains(&allows), "{key}: {allowed}");
        }
        let installed = fs::metadata(&launcher)?.modified()?;
        setup_studio_patch(false)?;
        assert_eq!(fs::metadata(&launcher)?.modified()?, installed);

        // An installation that was cut off is taken back.
        let state = read_patch_state()?.context("no state")?;
        write_patch_state(&studio_patch_journal()?, &state)?;
        fs::write(&launcher, "half")?;
        recover_studio_patch_install()?;
        is_original()?;
        assert!(!studio_patch_journal()?.exists());

        setup_studio_patch(false)?;
        let removal = begin_studio_patch_removal()?;
        is_original()?;
        removal.rollback()?;
        is_patched()?;
        begin_studio_patch_removal()?.commit()?;
        is_original()?;
        assert!(!studio_patch_root()?.exists() && !studio_native_root()?.exists());
        Ok(())
    }

    #[test]
    fn a_patch_of_another_home_is_no_leftover_of_an_update() -> Result<()> {
        let root = crate::tests::support::temp_dir("studio-patch");
        let studio = root.join("RobloxStudio.app");
        make_studio(&studio, 2)?;
        let (launcher, engine) = (studio_launcher(&studio), studio_patched_engine(&studio));
        let state = |bundle_version, original_sha256| StudioPatchState {
            format: PATCH_FORMAT,
            studio: studio.clone(),
            bundle_version,
            original_sha256,
            patched_launcher_sha256: String::new(),
            patched_engine_sha256: String::new(),
        };
        let (before_update, other_home) = (
            state(1, "0".repeat(64)),
            state(2, file_sha256_hex(&launcher)?),
        );
        assert!(starts_with_signed_original(&studio)?);

        fs::rename(&launcher, &engine)?;
        assert!(
            backs_up(&other_home, &studio),
            "an interrupted installation can go back"
        );
        fs::write(&launcher, LAUNCHER_BYTES)?;
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755))?;
        let marker = studio_patch_marker(&studio);
        fs::write(&marker, expected_patch_signature(&other_home))?;
        run_command(
            Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&engine),
            "test signing",
        )?;
        sign_with(&studio, "")?;
        let signed = Command::new("codesign")
            .args(["--display", "-r-"])
            .arg(&studio)
            .output()?;
        let signed = String::from_utf8_lossy(&signed.stdout);
        // The same for every version, so macOS keeps what the user allowed it.
        assert!(
            signed.contains("designated => identifier \"com.Roblox.RobloxStudio\"\n"),
            "{signed}"
        );

        assert!(!starts_with_signed_original(&studio)?);
        assert!(!remove_stale_patch_from_updated_studio(&before_update)?);
        assert!(restore_unmodified_studio(&before_update).is_err());
        assert!(engine.is_file() && marker.is_file());
        assert!(complete_owned_patch(&studio)?);
        assert!(backs_up(&other_home, &studio) && !backs_up(&before_update, &studio));

        assert!(!engine_is_missing(&studio));
        fs::remove_file(&engine)?;
        fs::remove_file(&marker)?;
        let error = capture_studio_baseline(&studio)
            .err()
            .context("a damaged Studio was taken")?;
        assert!(error.to_string().contains("engine file"), "{error:#}");
        Ok(())
    }
}
