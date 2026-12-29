#[cfg(target_os = "macos")]
mod arm64_flow;
mod functions;
mod gamepad;
#[cfg(any(not(target_os = "linux"), test))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod history_rule;
pub(crate) use functions::{FunctionFailure, not_sent};
pub(crate) use gamepad::*;
#[cfg(windows)]
pub(crate) mod host;
#[cfg(any(windows, target_os = "macos", test))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod kept;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod macos_deadline;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), test))]
mod macos_identity_rows;
#[cfg(any(target_os = "macos", test))]
mod macos_patch;
#[cfg(any(target_os = "macos", test))]
mod macos_write;
#[cfg(not(target_os = "linux"))]
mod packages;
pub(crate) mod probes;
#[cfg(any(windows, target_os = "macos", test))]
mod save_requests;
#[cfg(not(target_os = "linux"))]
pub(crate) use super::test_copy::{scripts_tried, try_scripts};
mod texture_memory;
pub(crate) use texture_memory::with_texture_memory;
#[cfg(any(windows, target_os = "linux"))]
mod types;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use types::*;
mod weak_player;
pub(crate) use weak_player::Weaken;
#[cfg(windows)]
mod windows;

#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod wire;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod x64;

use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
pub(crate) struct TaskContextUnavailable;

#[cfg(any(target_os = "macos", test))]
impl std::fmt::Display for TaskContextUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "macOS DataModel queue context has no verified structural locator; use the plugin path",
        )
    }
}

#[cfg(any(target_os = "macos", test))]
impl std::error::Error for TaskContextUnavailable {}

/// A native operation this Studio cannot do: its locators do not resolve, or
/// it runs the helper of another Renium.
#[derive(Debug)]
pub(crate) struct NativeOperationUnavailable(pub(crate) String);

impl std::fmt::Display for NativeOperationUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NativeOperationUnavailable {}

/// Only a typed locator verdict permits the plugin path. Transport, identity,
/// decoding and mutation failures must retain their original errors.
pub(crate) fn optional_native<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        #[cfg(any(target_os = "macos", test))]
        Err(error) if error.is::<TaskContextUnavailable>() => Ok(None),
        Err(error) if error.is::<NativeOperationUnavailable>() => Ok(None),
        Err(error) => Err(error),
    }
}

#[test]
fn plugin_fallback_requires_the_typed_locator_verdict() {
    assert!(
        optional_native::<()>(Err(
            anyhow::Error::new(TaskContextUnavailable).context("descriptor probe")
        ))
        .unwrap()
        .is_none()
    );
    let unavailable = anyhow::Error::new(NativeOperationUnavailable(
        "Studio serializer wrapper resolved 0 implementations".into(),
    ))
    .context("Native DescriptorBinding unavailable");
    assert!(optional_native::<()>(Err(unavailable)).unwrap().is_none());
    for (error, plugin_alone) in [
        (NativeOperationUnavailable("no helper".into()).into(), true),
        (HistoryHookUnavailable("no hook".into()).into(), true),
        (anyhow::anyhow!("timed out"), false),
    ] {
        let registered = finish_register_history(u32::MAX, "token", false, Err(error));
        assert_eq!(registered.ok(), plugin_alone.then_some(false));
    }
    assert_eq!(optional_native(Ok(7)).unwrap(), Some(7));
    #[cfg(target_os = "linux")]
    assert_eq!(target_name(std::process::id(), "").unwrap(), "");
    for message in [
        "Studio reflection transport timed out",
        "Native identity capture context changed",
        "Native identity capture contains an invalid or duplicate identity",
        "Native DescriptorBinding unavailable: Studio serializer wrapper resolved 0 implementations",
        "macOS DataModel queue context has no verified structural locator; use the plugin path",
    ] {
        let error = optional_native::<()>(Err(anyhow::anyhow!(message))).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

#[test]
#[cfg(windows)]
fn native_batch_pacing_finishes_without_a_frame_producer() {
    assert!(
        crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-batch-pacer-test.exe")
        )
        .status()
        .expect("run native batch pacing regression")
        .success()
    );
}

#[test]
fn context_preparation_does_not_wait_for_the_property_queue() {
    let name = if cfg!(windows) {
        "renium-property-task-test.exe"
    } else {
        "renium-property-task-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run property dispatch regression")
            .success()
    );
}

#[test]
fn property_batch_matches_many_instances_only_where_all_still_stand() {
    let name = if cfg!(windows) {
        "renium-property-many-test.exe"
    } else {
        "renium-property-many-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run property batch regression")
            .success()
    );
}

#[test]
fn macos_task_context_requires_the_owned_model_and_tagged_callback_contract() {
    let name = if cfg!(windows) {
        "renium-macos-task-context-test.exe"
    } else {
        "renium-macos-task-context-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run macOS queue ABI regression")
            .success()
    );
}

#[test]
fn terrain_observation_retains_one_subscription_and_validates_model_ownership() {
    let name = if cfg!(windows) {
        "renium-terrain-observation-test.exe"
    } else {
        "renium-terrain-observation-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run native Terrain lifecycle regression")
            .success()
    );
}

#[test]
fn macos_attribute_observation_hears_the_services_and_ends_with_its_lease() {
    let name = if cfg!(windows) {
        "renium-macos-attribute-observation-test.exe"
    } else {
        "renium-macos-attribute-observation-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run macOS attribute observation regression")
            .success()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn studios_that_start_together_share_one_renewal() {
    assert!(
        crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-sign-in-test")
        )
        .status()
        .expect("run shared sign-in regression")
        .success()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn code_of_a_page_runs_all_along_while_an_instruction_of_it_changes() {
    assert!(
        crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-code-patch-test")
        )
        .status()
        .expect("run code patch regression")
        .success()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn panels_for_people_wait_until_somebody_uses_the_window() {
    for name in ["renium-panels-test", "renium-panels-studio-test"] {
        assert!(
            crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
                .status()
                .expect("run panels regression")
                .success(),
            "{name}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn players_that_started_with_their_server_are_handed_to_it() {
    assert!(
        crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-players-test")
        )
        .status()
        .expect("run early players regression")
        .success()
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn terrain_transactions_allow_physics_rebuilds_and_retain_rejected_commit_rollback() {
    let name = if cfg!(windows) {
        "renium-terrain-transaction-test.exe"
    } else {
        "renium-terrain-transaction-test"
    };
    assert!(
        crate::system::tools::hidden_command(std::path::Path::new(env!("OUT_DIR")).join(name))
            .status()
            .expect("run native Terrain transaction regression")
            .success()
    );
}

pub(crate) fn validate_function_arguments(
    class: &str,
    name: &str,
    arguments: &[serde_json::Value],
    items: &serde_json::Value,
) -> Result<()> {
    functions::input(class, name, arguments)?.validate_enums(items)
}

/// The most instances one capture takes.
pub(crate) const ROOTS_PER_CAPTURE: usize = 256;

/// An instance to capture by itself. Its debug ID tells it from another one
/// that took its place at the path.
pub(crate) struct NativeCaptureRoot<'a> {
    pub segments: &'a [String],
    pub ordinals: &'a [usize],
    pub expected_debug_id: &'a str,
}

/// The file Studio wrote of captured instances and what they hold, and the
/// UniqueId and debug id of each of them and then of what they hold.
pub(crate) struct NativeInstances {
    pub bytes: Vec<u8>,
    pub identities: Vec<(rbx_dom_weak::types::UniqueId, String)>,
}

// Windows binds native work to a document window; macOS discovers the DataModel
// by its internal name. Never substitute game.Name for a Windows window title.
#[cfg(windows)]
pub(crate) fn target_name(pid: u32, _place_name: &str) -> Result<String> {
    crate::studio::input::studio_window_title(pid)
}

/// Without a helper there is no title, and no native operation to need one:
/// each says so by itself, which leaves the way through the plugin.
#[cfg(target_os = "linux")]
pub(crate) fn target_name(pid: u32, _place_name: &str) -> Result<String> {
    Ok(optional_native(studio_window_title(pid))?.unwrap_or_default())
}

#[cfg(target_os = "macos")]
pub(crate) fn target_name(pid: u32, place_name: &str) -> Result<String> {
    if !place_name.is_empty() {
        return Ok(place_name.to_owned());
    }
    crate::studio::input::studio_window_title(pid).or_else(|_| macos::window_title(pid))
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum PackageAction {
    Desync,
    Restore,
    Publish,
    Update,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PackageTarget {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) expected_version: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageActionResult {
    pub(crate) action: String,
    pub(crate) changed: bool,
    pub(crate) path: String,
    pub(crate) status: String,
    pub(crate) version: i64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct StudioActionOutcome {
    pub(crate) window_title: String,
    pub(crate) found: u32,
}

/// "Save to File" in Studio's File menu.
pub(crate) const STUDIO_SAVE_ACTION: &str = "fileSaveAction";

/// Longer than Studio takes to write the largest places.
pub(crate) const STUDIO_SAVE_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(not(target_os = "linux"))]
pub(crate) const fn wine_stands(_pid: u32) -> Option<String> {
    None
}

/// Looked up, never run, to see whether Studio's actions can be found.
#[cfg(not(target_os = "linux"))]
const PROBED_ACTIONS: [&str; 2] = ["simulationPlayAction", STUDIO_SAVE_ACTION];

/// Runs one of Studio's own menu commands by its QAction object name on the
/// UI thread of the Studio window titled `studio_title`.
pub(crate) fn trigger_studio_action(
    pid: u32,
    studio_title: &str,
    action: &str,
) -> Result<StudioActionOutcome> {
    platform_trigger_studio_action(pid, studio_title, action)
}

/// Lists or uses the buttons, menus and questions of the plugins in the Studio
/// window titled `studio_title`, as `renium_studio_plugins.h` takes it.
pub(crate) fn studio_plugins(pid: u32, studio_title: &str, request: &str) -> Result<String> {
    platform_studio_plugins(pid, studio_title, request)
}

/// Hidden diagnostic: runs one package action against a Studio process from
/// this CLI process, without the daemon, naming the step that failed.
pub(crate) fn native_package_command(args: crate::cli::NativePackageArgs) -> anyhow::Result<()> {
    if args.action == "history-register" {
        let title = target_name(args.pid, "")?;
        let result = register_history_if_available(args.pid, &title, "renium-diagnostic", false);
        println!(
            "{}",
            match result {
                Ok(hooked) => serde_json::json!({ "ok": true, "hooked": hooked }),
                Err(error) => serde_json::json!({ "ok": false, "error": format!("{error:#}") }),
            }
        );
        return Ok(());
    }
    if args.action == "history" {
        let title = target_name(args.pid, "")?;
        match history_diagnostic(args.pid, &title) {
            Ok(result) => println!("{result}"),
            Err(error) => println!(
                "{}",
                serde_json::json!({ "ok": false, "error": format!("{error:#}") })
            ),
        }
        return Ok(());
    }
    let action = match args.action.as_str() {
        "status" | "desync" => PackageAction::Desync,
        "restore" => PackageAction::Restore,
        other => anyhow::bail!("unknown package action {other}"),
    };
    let title = target_name(args.pid, "")?;
    let target = PackageTarget {
        path_segments: args.path.split('.').map(str::to_owned).collect(),
        path_ordinals: Vec::new(),
        expected_version: args.version,
    };
    let result = if args.action == "status" {
        platform_package_status(args.pid, &title, &target)
    } else {
        run_package_action(
            args.pid,
            &title,
            &target,
            action,
            Duration::from_secs_f64(args.timeout_seconds),
        )
    };
    match result {
        Ok(result) => println!("{}", serde_json::to_string(&result)?),
        Err(error) => println!(
            "{}",
            serde_json::json!({ "ok": false, "error": format!("{error:#}") })
        ),
    }
    Ok(())
}

pub(crate) fn run_package_action(
    pid: u32,
    studio_title: &str,
    target: &PackageTarget,
    action: PackageAction,
    timeout: Duration,
) -> Result<PackageActionResult> {
    platform_package_action(pid, studio_title, target, action, timeout)
}

#[cfg(target_os = "macos")]
pub(crate) use macos::*;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(not(target_os = "linux"))]
fn terrain_payload(
    bindings: &[u8],
    token: &str,
    fingerprint: &[u8; 64],
    smooth: Option<&[u8]>,
    physics: Option<&[u8]>,
    extra_flags: u32,
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        bindings.len() == 176 && !token.is_empty() && token.len() <= 256,
        "Invalid Terrain transaction binding"
    );
    let flags = if extra_flags == 8 {
        8usize
    } else if smooth.is_none() && physics.is_none() {
        4usize
    } else {
        usize::from(smooth.is_some())
            | (usize::from(physics.is_some()) << 1)
            | (extra_flags as usize)
    };
    let smooth = smooth.unwrap_or_default();
    let physics = physics.unwrap_or_default();
    let size = bindings.len() + 80 + token.len() + smooth.len() + physics.len();
    anyhow::ensure!(size <= 1 << 30, "Terrain transfer exceeds 1 GiB");
    let mut payload = Vec::with_capacity(size);
    payload.extend_from_slice(bindings);
    payload.extend_from_slice(fingerprint);
    for size in [token.len(), smooth.len(), physics.len(), flags] {
        payload.extend_from_slice(&(size as u32).to_le_bytes());
    }
    payload.extend_from_slice(token.as_bytes());
    payload.extend_from_slice(smooth);
    payload.extend_from_slice(physics);
    Ok(payload)
}

#[derive(Debug)]
pub(crate) struct HistoryHookUnavailable(pub(crate) String);

impl std::fmt::Display for HistoryHookUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HistoryHookUnavailable {}

static HISTORY_HOOK_WARNED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(target_os = "macos"))]
pub(crate) fn native_capture_verified(pid: u32) -> bool {
    if probes::has_passed(pid, probes::NativeOperation::Capture) {
        return true;
    }
    target_name(pid, "")
        .and_then(|title| probes::run(pid, &title, probes::NativeOperation::Capture))
        .is_ok()
}

pub(crate) fn history_token_registered(pid: u32, token: &str) -> bool {
    let key = (pid, token.to_string());
    crate::system::LockRecover::lock_recover(&REGISTERED_HISTORY_TOKENS).contains(&key)
}

pub(crate) fn finish_register_history(
    pid: u32,
    token: &str,
    terrain: bool,
    result: anyhow::Result<()>,
) -> anyhow::Result<bool> {
    match result {
        Ok(()) => {
            let key = (pid, token.to_string());
            let mut registered =
                crate::system::LockRecover::lock_recover(&REGISTERED_HISTORY_TOKENS);
            if !registered.contains(&key) {
                if registered.len() >= 64 {
                    registered.remove(0);
                }
                registered.push(key);
            }
            Ok(true)
        }
        Err(error) => {
            let unavailable = format!("{error:#}");
            if !error.is::<HistoryHookUnavailable>() {
                optional_native::<()>(Err(error))?;
            }
            if terrain {
                anyhow::bail!(
                    "Terrain sync needs the Studio history hook; its structural probe failed: {unavailable}"
                );
            }
            let mut warned = crate::system::LockRecover::lock_recover(&HISTORY_HOOK_WARNED);
            let first = !warned.contains(&pid);
            if first {
                warned.push(pid);
                crate::app::output::log_global(
                    2,
                    format_args!(
                        "[renium] warning: Studio history hook unavailable; using explicit rollback where supported ({unavailable})"
                    ),
                );
            }
            Ok(false)
        }
    }
}

static REGISTERED_HISTORY_TOKENS: std::sync::Mutex<Vec<(u32, String)>> =
    std::sync::Mutex::new(Vec::new());

/// Registration is idempotent per recording token, and every native write of
/// one transaction shares the token, so Studio only runs its two history tasks
/// for the first write.
pub(crate) fn register_history_if_available(
    pid: u32,
    title: &str,
    token: &str,
    terrain: bool,
) -> anyhow::Result<bool> {
    let _profile = crate::app::profile::span("native transaction history registration");
    let key = (pid, token.to_string());
    if crate::system::LockRecover::lock_recover(&REGISTERED_HISTORY_TOKENS).contains(&key) {
        return Ok(true);
    }
    #[cfg(not(target_os = "macos"))]
    let result = register_history(pid, title, token);
    #[cfg(target_os = "macos")]
    let result = probes::run(pid, title, probes::NativeOperation::History)
        .map_err(|error| anyhow::Error::new(HistoryHookUnavailable(format!("{error:#}"))))
        .and_then(|_| register_history(pid, title, token));
    finish_register_history(pid, token, terrain, result)
}

/// The `title` of the Studio's window, which takes a while to read, is asked
/// for the first time alone.
pub(crate) fn ensure_history_suppression(
    pid: u32,
    title: impl FnOnce() -> anyhow::Result<String>,
) -> bool {
    const TOKEN: &str = "__ReniumInit";
    if history_token_registered(pid, TOKEN) {
        return true;
    }
    let Ok(title) = title() else {
        return false;
    };
    register_history_if_available(pid, &title, TOKEN, false).unwrap_or_else(|error| {
        crate::app::output::log_global(
            2,
            format_args!("[renium] Studio's undo history (pid {pid}) did not answer: {error:#}"),
        );
        false
    })
}
