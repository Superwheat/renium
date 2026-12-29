use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Cursor, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::app::timing::current_millis;
use crate::system::LockRecover;
use crate::system::files::{
    atomic_write_file, hex, home_directory, read_file_if_present, resolved_current_executable,
    retry_denied, retry_while_denied, sha256_hex,
};
use crate::system::tools::child_command;

const DEFAULT_UPDATE_MANIFEST: &str =
    "https://github.com/Superwheat/renium/releases/latest/download/update-manifest.json";
const UPDATE_PUBLIC_KEY: &str = "rgtfzbsFaGc3ZiDXdBcZ4KMLhaKcuv1BSD7b8D1lt7I=";
const SHARED_CORE_FILES: &[&str] = if cfg!(target_os = "linux") {
    &[AGENT_INSTRUCTIONS_FILE, "renium.exe"]
} else {
    &[AGENT_INSTRUCTIONS_FILE]
};
const SHARED_CORE_LAUNCHERS: [&str; 2] = ["rbx", "rbx.cmd"];
const AGENT_INSTRUCTIONS_FILE: &str = "renium-agents.md";
const AGENT_GUIDES_DIRECTORY: &str = "renium-guides";
const UPDATE_NOTICE_INTERVAL_MS: u128 = 60 * 60 * 1000;
static UPDATE_NOTICE_PRINTED: AtomicBool = AtomicBool::new(false);

#[path = "update/auto.rs"]
mod auto;
#[path = "update/check.rs"]
mod check;

pub(crate) use auto::{NO_STUDIO, install_when_idle, other_processes, subcommand};

#[derive(Args)]
pub struct UpdateArgs {
    #[command(subcommand)]
    pub command: Option<UpdateCommand>,
}

#[derive(Subcommand)]
pub enum UpdateCommand {
    Check(UpdateCheckArgs),
    Apply(UpdateApplyArgs),
    /// Show, or turn `on` or `off`, the installing of new releases while Renium is idle.
    Auto(UpdateAutoArgs),
}

#[derive(Args)]
pub struct UpdateAutoArgs {
    #[arg(value_enum)]
    pub state: Option<UpdateAutoState>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateAutoState {
    On,
    Off,
}

#[derive(Args)]
pub struct UpdateCheckArgs {
    #[arg(long, default_value = DEFAULT_UPDATE_MANIFEST)]
    pub manifest: String,
    #[arg(long)]
    pub json: bool,
    /// Record the latest release's version for later notices and print nothing.
    #[arg(long, hide = true)]
    pub version_only: bool,
}

#[derive(Args)]
pub struct UpdateApplyArgs {
    #[arg(long, default_value = DEFAULT_UPDATE_MANIFEST)]
    pub manifest: String,
    #[arg(long, value_delimiter = ',')]
    pub component: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub force: bool,
    #[arg(long, requires = "editor_cli")]
    pub extension_root: Option<PathBuf>,
    #[arg(long, requires = "extension_root")]
    pub editor_cli: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "ask")]
    pub local_places: LocalPlaceUpdateBehavior,
    /// Give up when a Studio is connected or another Renium process runs.
    #[arg(long, hide = true)]
    pub unattended: bool,
}

impl Default for UpdateApplyArgs {
    fn default() -> Self {
        Self {
            manifest: DEFAULT_UPDATE_MANIFEST.to_string(),
            component: Vec::new(),
            dry_run: false,
            force: false,
            extension_root: None,
            editor_cli: None,
            local_places: LocalPlaceUpdateBehavior::Ask,
            unattended: false,
        }
    }
}

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum LocalPlaceUpdateBehavior {
    #[default]
    Ask,
    LeaveOpen,
    SaveAndClose,
    Terminate,
}

impl LocalPlaceUpdateBehavior {
    fn protocol_value(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::LeaveOpen => "leaveOpen",
            Self::SaveAndClose => "saveAndClose",
            Self::Terminate => "terminate",
        }
    }
}

#[derive(Args)]
pub struct UpdateHelperArgs {
    #[arg(long)]
    pub parent_pid: u32,
    #[arg(long)]
    pub plan: PathBuf,
    #[arg(long)]
    pub result: PathBuf,
    #[arg(long)]
    pub fallback_result: PathBuf,
    #[arg(long)]
    pub transaction_id: String,
}

#[derive(Serialize, Deserialize)]
struct SignedUpdateManifest {
    payload: UpdatePayload,
    signature: String,
    /// Builds before this version stop running commands until they are
    /// updated. It carries its own signature: builds before 0.6.18 verify the
    /// payload's over the fields they know, so the payload cannot grow.
    #[serde(
        default,
        rename = "minimumVersion",
        skip_serializing_if = "Option::is_none"
    )]
    minimum_version: Option<String>,
    #[serde(
        default,
        rename = "minimumVersionSignature",
        skip_serializing_if = "Option::is_none"
    )]
    minimum_version_signature: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePayload {
    schema_version: u32,
    version: String,
    components: BTreeMap<String, PlatformArtifacts>,
}

#[derive(Clone, Serialize, Deserialize)]
struct PlatformArtifacts {
    cli: Option<UpdateArtifact>,
    plugin: Option<UpdateArtifact>,
    extension: Option<UpdateArtifact>,
}

impl UpdatePayload {
    /// What a release has for one system. The Studio plugin is one file for all
    /// of them, and the Linux rows leave it out: Renium 0.7.6 fails where one
    /// names a plugin.
    fn artifacts(&self, platform: &str) -> Result<PlatformArtifacts> {
        let mut artifacts = self
            .components
            .get(platform)
            .with_context(|| format!("Release {} has no {platform} artifacts", self.version))?
            .clone();
        artifacts.plugin = self.components.values().find_map(|row| row.plugin.clone());
        Ok(artifacts)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum UpdateComponent {
    Cli,
    Plugin,
    Extension,
}

impl UpdateComponent {
    fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "cli" => Ok(Self::Cli),
            "plugin" => Ok(Self::Plugin),
            "extension" => Ok(Self::Extension),
            _ => bail!("Unknown update component '{value}'"),
        }
    }

    fn available(self, artifacts: &PlatformArtifacts) -> bool {
        match self {
            Self::Cli => artifacts.cli.is_some(),
            Self::Plugin => artifacts.plugin.is_some(),
            Self::Extension => artifacts.extension.is_some(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Plugin => "plugin",
            Self::Extension => "extension",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct UpdateArtifact {
    url: String,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct DeferredUpdateResult {
    ok: bool,
    version: String,
    target: PathBuf,
    error: Option<String>,
    helper: PathBuf,
    #[serde(default)]
    notices: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeferredUpdatePlan {
    transaction_id: String,
    phase: String,
    originals: Option<DeferredUpdateOriginals>,
    version: String,
    target: PathBuf,
    stage: PathBuf,
    core_stage: Option<PathBuf>,
    managed_studio_core_stage: Option<PathBuf>,
    plugin: Option<DeferredFileInstall>,
    extension_installs: Vec<DeferredExtensionInstall>,
    components: Vec<UpdateComponent>,
    #[serde(default)]
    studio_reopen_targets: Vec<crate::automation::OpenStudio>,
    #[serde(default)]
    local_studios_left_open: usize,
    #[serde(default)]
    unattended: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StudioUpdatePreparation {
    reopen_targets: Vec<crate::automation::OpenStudio>,
    local_places: usize,
    left_open: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct EditorExtensionInstall {
    cli: PathBuf,
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct DeferredExtensionInstall {
    source: PathBuf,
    editors: Vec<EditorExtensionInstall>,
}

#[derive(Serialize, Deserialize)]
struct DeferredFileInstall {
    source: PathBuf,
    target: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateHelperReservation {
    transaction_id: String,
    helper: PathBuf,
    parent_pid: u32,
    parent_start_identity: String,
    helper_pid: Option<u32>,
    helper_start_identity: Option<String>,
    phase: String,
}

#[derive(Serialize, Deserialize)]
struct DeferredUpdateOriginals {
    file_backups: Vec<PathBackup>,
    extension_backups: Vec<ExtensionRootBackup>,
    core_backups: Vec<PathBackup>,
}

#[derive(Serialize, Deserialize)]
struct PathBackup {
    target: PathBuf,
    backup: PathBuf,
    existed: bool,
    directory: bool,
    sha256: Option<String>,
}

pub(crate) struct LifecycleLock {
    path: PathBuf,
    token: String,
    owned: bool,
}

impl Drop for LifecycleLock {
    fn drop(&mut self) {
        if self.owned
            && fs::read_to_string(&self.path).is_ok_and(|value| value.trim() == self.token)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl LifecycleLock {
    #[cfg(target_os = "macos")]
    fn apply_to_command(&self, command: &mut Command) {
        command.env("RENIUM_LIFECYCLE_LOCK_TOKEN", &self.token);
    }
}

struct LifecycleLockOwner {
    pid: u32,
    start: Option<String>,
}

fn parse_lifecycle_lock_owner(value: &str) -> Option<LifecycleLockOwner> {
    let value = value.trim();
    let mut fields = value.split('\t');
    if let (Some(pid), Some(start), Some(token), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
        && !start.is_empty()
        && !token.is_empty()
        && let Ok(pid) = pid.parse::<u32>()
    {
        return Some(LifecycleLockOwner {
            pid,
            start: Some(start.to_string()),
        });
    }
    let pid = value
        .split_once(':')
        .and_then(|(pid, token)| (!token.is_empty()).then_some(pid))
        .and_then(|pid| pid.parse::<u32>().ok())?;
    Some(LifecycleLockOwner { pid, start: None })
}

fn lifecycle_lock_owner_is_alive(owner: &LifecycleLockOwner) -> bool {
    crate::daemon::is_process_alive(owner.pid)
        && owner
            .start
            .as_ref()
            .is_none_or(|expected| process_start_identity(owner.pid).as_ref() == Some(expected))
}

/// Calls `visit` for every running `rbx.exe` and `renium.exe` but this one,
/// with its image path (empty when Windows does not tell it) and a handle
/// opened with `access`, null when Windows gives none.
#[cfg(windows)]
fn each_renium_process(
    access: u32,
    mut visit: impl FnMut(u32, &str, windows_sys::Win32::Foundation::HANDLE),
) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW};

    let current = std::process::id();
    let is_renium = |name: &str| ["rbx.exe", "renium.exe"].contains(&&*name.to_ascii_lowercase());
    for process in crate::system::processes::running().unwrap_or_default() {
        let pid = process.pid;
        if pid == current || !is_renium(&process.name) {
            continue;
        }
        // SAFETY: OpenProcess returns a new handle or null; it is closed below.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        let mut image = String::new();
        if !handle.is_null() {
            let mut buffer = vec![0u16; 32768];
            let mut size = buffer.len() as u32;
            // SAFETY: the buffer and size describe a valid writable UTF-16 buffer.
            let queried =
                unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
            if queried != 0 {
                image = String::from_utf16_lossy(&buffer[..size as usize]);
            }
        }
        visit(pid, &image, handle);
        if !handle.is_null() {
            // SAFETY: the handle came from OpenProcess above.
            unsafe { CloseHandle(handle) };
        }
    }
}

/// Every running `rbx.exe` and `renium.exe` but this one, with its image path.
#[cfg(windows)]
fn renium_processes() -> Vec<(u32, String)> {
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;

    let mut processes = Vec::new();
    each_renium_process(PROCESS_QUERY_LIMITED_INFORMATION, |pid, image, _| {
        processes.push((pid, image.to_string()));
    });
    processes
}

#[cfg(windows)]
fn stop_renium_processes_under(root: &Path) {
    use windows_sys::Win32::System::Threading::{
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };

    let root = root.to_string_lossy();
    let root = root.strip_prefix(r"\\?\").unwrap_or(&root);
    let prefix = format!("{}\\", root.trim_end_matches('\\')).to_ascii_lowercase();
    each_renium_process(
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
        |pid, image, handle| {
            if image.to_ascii_lowercase().starts_with(&prefix) {
                // The client owns this stdio connection. Its next worker
                // starts from the replacement executable at the same path.
                let line = crate::studio::performance::process_command_line(pid);
                if line.as_deref().and_then(auto::subcommand) == Some("mcp") {
                    return;
                }
                // SAFETY: the handle is the one whose image was read, opened with PROCESS_TERMINATE.
                unsafe { TerminateProcess(handle, 1) };
            }
        },
    );
}

pub(crate) fn process_start_identity(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0;
        CloseHandle(handle);
        // A process that exited stays openable while any handle to it is held;
        // it is not running, so it has no identity.
        if !ok || exit.dwLowDateTime != 0 || exit.dwHighDateTime != 0 {
            return None;
        }
        Some(
            ((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
                .to_string(),
        )
    }
    #[cfg(target_os = "linux")]
    {
        crate::daemon::linux_stat(pid).map(|mut stat| stat.swap_remove(19))
    }
    #[cfg(target_os = "macos")]
    {
        // The installer scripts read the same time with `ps -o lstart=`, which
        // writes it as the user's language does.
        static LANGUAGE: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
            // SAFETY: an empty name asks for the language of the environment.
            unsafe {
                libc::newlocale(libc::LC_ALL_MASK, c"".as_ptr(), std::ptr::null_mut()) as usize
            }
        });
        let started = crate::daemon::process_info(pid)?.pbi_start_tvsec as libc::time_t;
        let mut text = [0u8; 200];
        // SAFETY: the buffer holds what strftime_l reports to have written.
        let length = unsafe {
            let mut time = std::mem::zeroed();
            libc::localtime_r(&started, &mut time);
            let out = text.as_mut_ptr().cast();
            let language = *LANGUAGE as libc::locale_t;
            libc::strftime_l(out, text.len(), c"%c".as_ptr(), &time, language)
        };
        normalized_start_identity(std::str::from_utf8(&text[..length]).ok()?)
    }
}

/// `ps -o lstart=` pads single-digit days with a second space ("Nov  6");
/// the installer scripts collapse that spacing when they record their own
/// identity, so the comparison uses the collapsed form on both sides.
#[cfg_attr(not(all(unix, not(target_os = "linux"))), allow(dead_code))]
fn normalized_start_identity(text: &str) -> Option<String> {
    let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!value.is_empty()).then_some(value)
}

/// Refuses what must not begin while an install, update or uninstall runs that
/// this process is no part of.
pub(crate) fn refuse_during_install() -> Result<()> {
    let ours = env::var("RENIUM_LIFECYCLE_LOCK_TOKEN").ok();
    if install_runs(&lifecycle_lock_dir()?, ours.as_deref()) {
        bail!("Another Renium install, update, or uninstall is running");
    }
    validate_update_helper_reservation_for_current_process()
}

fn install_runs(root: &Path, ours: Option<&str>) -> bool {
    fs::read_to_string(root.join("lifecycle.lock")).is_ok_and(|holder| {
        ours.map(str::trim) != Some(holder.trim())
            && parse_lifecycle_lock_owner(&holder)
                .is_some_and(|owner| lifecycle_lock_owner_is_alive(&owner))
    })
}

/// Held by an install, update or uninstall: no daemon starts meanwhile.
pub(crate) fn acquire_lifecycle_lock() -> Result<LifecycleLock> {
    let root = lifecycle_lock_dir()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let path = root.join("lifecycle.lock");
    if let Ok(token) = env::var("RENIUM_LIFECYCLE_LOCK_TOKEN") {
        let owner = fs::read_to_string(&path)
            .with_context(|| "The inherited Renium lifecycle lock no longer exists")?;
        if owner.trim() != token.trim() {
            bail!("The inherited Renium lifecycle lock is no longer owned by its parent");
        }
        let parsed = parse_lifecycle_lock_owner(&owner)
            .context("The inherited Renium lifecycle lock is malformed")?;
        if !lifecycle_lock_owner_is_alive(&parsed) {
            bail!("The inherited Renium lifecycle lock owner is no longer running");
        }
        return Ok(LifecycleLock {
            path,
            token: owner.trim().to_string(),
            owned: false,
        });
    }
    let cleanup_path = root.join("lifecycle.lock.cleanup");
    let deadline = Instant::now() + Duration::from_secs(1);
    let start = process_start_identity(std::process::id())
        .context("Could not read this process's start identity")?;
    let token = format!("{}\t{}\t{}", std::process::id(), start, current_millis());
    let temporary = root.join(format!(
        ".lifecycle.lock.{}.{}.tmp",
        std::process::id(),
        current_millis()
    ));
    let _temporary = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_file(&temporary);
    });
    fs::File::create_new(&temporary)
        .and_then(|mut file| {
            file.write_all(token.as_bytes())?;
            file.sync_all()
        })
        .with_context(|| format!("Could not write in {}", root.display()))?;
    loop {
        if cleanup_path.exists() {
            if Instant::now() >= deadline {
                bail!("Another Renium lifecycle lock operation is still finishing");
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        match fs::hard_link(&temporary, &path) {
            Ok(()) => {
                let lifecycle_lock = LifecycleLock {
                    path,
                    token,
                    owned: true,
                };
                validate_update_helper_reservation_for_current_process()?;
                crate::daemon::wait_for_starting_daemons();
                return Ok(lifecycle_lock);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let holder = if path.is_dir() {
                    fs::read_to_string(path.join("owner")).ok()
                } else {
                    fs::read_to_string(&path).ok()
                };
                let Some(holder) = holder else {
                    if Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    bail!(
                        "The Renium lifecycle lock is incomplete and could not be safely recovered"
                    );
                };
                let Some(owner) = parse_lifecycle_lock_owner(&holder) else {
                    if Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    bail!("The Renium lifecycle lock is malformed");
                };
                if lifecycle_lock_owner_is_alive(&owner) {
                    bail!("Another Renium install, update, or uninstall is running");
                }
                match fs::create_dir(&cleanup_path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if Instant::now() >= deadline {
                            bail!("Another Renium lifecycle lock operation is still finishing");
                        }
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    Err(error) => {
                        return Err(error)
                            .context("Failed to reserve stale lifecycle lock cleanup");
                    }
                }
                let cleanup = crate::system::files::OnDrop::new(|| {
                    let _ = fs::remove_dir(&cleanup_path);
                });
                let current = if path.is_dir() {
                    fs::read_to_string(path.join("owner")).ok()
                } else {
                    fs::read_to_string(&path).ok()
                };
                if current.as_deref().map(str::trim) != Some(holder.trim()) {
                    drop(cleanup);
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if lifecycle_lock_owner_is_alive(&owner) {
                    drop(cleanup);
                    bail!("Another Renium install, update, or uninstall is running");
                }
                if path.is_dir() {
                    fs::remove_dir_all(&path)
                        .with_context(|| format!("Failed to clear stale {}", path.display()))?;
                } else {
                    fs::remove_file(&path)
                        .with_context(|| format!("Failed to clear stale {}", path.display()))?;
                }
                drop(cleanup);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to create {}", path.display()));
            }
        }
    }
}

fn update_helper_reservation_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("update-helper-reservation.json"))
}

fn read_update_helper_reservation() -> Result<Option<UpdateHelperReservation>> {
    helper_reservation_in(&update_helper_reservation_path()?)
}

/// The update, its helper and every other `rbx` read this file while one of
/// them writes it, so it is replaced in one step and a reader repairs nothing.
fn helper_reservation_in(path: &Path) -> Result<Option<UpdateHelperReservation>> {
    let Some(bytes) = retry_denied(|| read_file_if_present(path))
        .with_context(|| format!("Failed to read {}", path.display()))?
    else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("Invalid update helper reservation {}", path.display()))
}

fn write_update_helper_reservation(reservation: &UpdateHelperReservation) -> Result<()> {
    write_helper_reservation(&update_helper_reservation_path()?, reservation)
}

fn write_helper_reservation(path: &Path, reservation: &UpdateHelperReservation) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(reservation)?;
    bytes.push(b'\n');
    atomic_write_file(path, &bytes)
}

fn clear_update_helper_reservation(transaction_id: &str) -> Result<()> {
    let path = update_helper_reservation_path()?;
    let Some(reservation) = helper_reservation_in(&path)? else {
        return Ok(());
    };
    if reservation.transaction_id != transaction_id {
        bail!("A different Renium update helper reservation is active");
    }
    fs::remove_file(&path).with_context(|| format!("Failed to remove {}", path.display()))
}

fn reservation_process_is_alive(pid: u32, expected_start: &str) -> bool {
    crate::daemon::is_process_alive(pid)
        && process_start_identity(pid).as_deref() == Some(expected_start)
}

fn validate_update_helper_reservation_for_current_process() -> Result<()> {
    let Some(reservation) = read_update_helper_reservation()? else {
        return Ok(());
    };
    let current_pid = std::process::id();
    let current_start = process_start_identity(current_pid);
    if let (Some(helper_pid), Some(helper_start)) = (
        reservation.helper_pid,
        reservation.helper_start_identity.as_deref(),
    ) && reservation_process_is_alive(helper_pid, helper_start)
    {
        if helper_pid == current_pid && current_start.as_deref() == Some(helper_start) {
            return Ok(());
        }
        bail!("A Renium update helper is still running");
    }
    if reservation_process_is_alive(reservation.parent_pid, &reservation.parent_start_identity) {
        bail!("A Renium update is waiting for its helper to take ownership");
    }
    Ok(())
}

pub fn run_update(args: UpdateArgs) -> Result<()> {
    match args
        .command
        .unwrap_or_else(|| UpdateCommand::Apply(UpdateApplyArgs::default()))
    {
        UpdateCommand::Auto(args) => {
            if let Some(state) = args.state {
                auto::set_enabled(state == UpdateAutoState::On)?;
            }
            let enabled = auto::enabled();
            crate::app::output::emit_global_output(
                &json!({ "ok": true, "automaticUpdates": enabled }),
                if enabled {
                    "Automatic updates are on: a new release is installed once no Studio is connected and no other Renium process runs"
                } else {
                    "Automatic updates are off"
                },
            )
        }
        UpdateCommand::Check(args) if args.version_only => {
            check::latest_version()?;
            Ok(())
        }
        UpdateCommand::Check(args) => {
            let manifest = check::manifest(&args.manifest)?;
            let current = Version::parse(crate::app::build::VERSION).with_context(|| {
                format!("Invalid current version {}", crate::app::build::VERSION)
            })?;
            let latest = Version::parse(&manifest.payload.version)
                .with_context(|| format!("Invalid release version {}", manifest.payload.version))?;
            let platform = platform_key();
            let components = manifest.payload.artifacts(&platform).ok();
            let response = json!({
                "ok": true,
                "currentVersion": crate::app::build::VERSION,
                "latestVersion": manifest.payload.version,
                "updateAvailable": latest > current,
                "downgrade": latest < current,
                "platform": platform,
                "components": components,
                "signature": "verified",
                "signatureError": Option::<String>::None,
            });
            let text = match latest.cmp(&current) {
                std::cmp::Ordering::Greater => format!(
                    "Renium {} is available; installed version is {}",
                    manifest.payload.version,
                    crate::app::build::VERSION
                ),
                std::cmp::Ordering::Equal => {
                    format!("Renium {} is up to date", crate::app::build::VERSION)
                }
                std::cmp::Ordering::Less => format!(
                    "Installed Renium {} is newer than release {}",
                    crate::app::build::VERSION,
                    manifest.payload.version
                ),
            };
            if args.json {
                crate::app::output::print_json_output(&response, false)
            } else {
                crate::app::output::emit_global_output(&response, &text)
            }
        }
        UpdateCommand::Apply(args) => {
            if delegate_extension_owned_update(&args)? {
                return Ok(());
            }
            let lifecycle_lock = acquire_lifecycle_lock()?;
            recover_running_core_install()?;
            // Finishing an interrupted update stops daemons and reopens the
            // Studios it had closed, which nobody asked an unattended one for.
            if args.unattended && pending_update_transaction_path()?.is_file() {
                bail!("An interrupted update waits to be finished: run `rbx upd apply`");
            }
            if let Some(version) =
                recover_pending_update_transaction(&lifecycle_lock, &args.manifest)?
            {
                return crate::app::output::emit_global_output(
                    &json!({
                        "ok": true,
                        "version": version,
                        "recoveryScheduled": true,
                        "restartRequired": true,
                    }),
                    &format!(
                        "Rescheduled the interrupted Renium {version} update; it will finish after this process exits"
                    ),
                );
            }
            cleanup_orphaned_update_stages()?;
            let manifest = check::manifest(&args.manifest)?;
            apply_update(manifest, &args, &lifecycle_lock)
        }
    }
}

fn delegate_extension_owned_update(args: &UpdateApplyArgs) -> Result<bool> {
    let current =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    if !cli_is_extension_owned(&current) {
        return Ok(false);
    }
    let Some(cli) = find_user_wide_cli(&current) else {
        return Ok(false);
    };
    let mut command = child_command(&cli);
    command
        .args(["update", "apply", "--manifest"])
        .arg(&args.manifest);
    for component in &args.component {
        command.args(["--component", component]);
    }
    if args.dry_run {
        command.arg("--dry-run");
    }
    if args.force {
        command.arg("--force");
    }
    if args.unattended {
        command.arg("--unattended");
    }
    if let Some(root) = args.extension_root.as_deref() {
        command.arg("--extension-root").arg(root);
    }
    if let Some(cli) = args.editor_cli.as_deref() {
        command.arg("--editor-cli").arg(cli);
    }
    command.arg("--local-places").arg(
        args.local_places
            .to_possible_value()
            .expect("value enum")
            .get_name(),
    );
    let status = command
        .status()
        .with_context(|| format!("Failed to start {}", cli.display()))?;
    if !status.success() {
        bail!("User-wide Renium update exited with {status}");
    }
    Ok(true)
}

fn find_user_wide_cli(current: &Path) -> Option<PathBuf> {
    let executable = if cfg!(windows) {
        "renium.exe"
    } else {
        "renium"
    };
    let mut candidates = Vec::new();
    if let Ok(root) = user_data_dir() {
        candidates.push(root.join(executable));
        candidates.push(root.join("bin").join(executable));
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".local/share/renium").join(executable));
    }
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(env::split_paths(&path).map(|root| root.join(executable)));
    }
    let current = fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    candidates.into_iter().find(|candidate| {
        candidate.is_file()
            && fs::canonicalize(candidate).ok().is_some_and(|candidate| {
                !paths_equal(&candidate, &current) && !cli_is_extension_owned(&candidate)
            })
    })
}

fn prepare_connected_studios_for_update(local_action: &str) -> Result<StudioUpdatePreparation> {
    let request = crate::automation::Request {
        v: crate::automation::PROTOCOL_VERSION,
        id: current_millis().min(u128::from(u64::MAX)) as u64,
        op: crate::automation::op::UPDATE_STUDIOS,
        cx: None,
        p: json!({ "localAction": local_action }),
    };
    let Some(response) = crate::automation::client::try_send_request(&request)? else {
        return Ok(StudioUpdatePreparation::default());
    };
    if response.ok == 0 {
        let error = response
            .e
            .map(|error| error.m)
            .unwrap_or_else(|| "The Renium daemon could not prepare Studio for update".to_string());
        bail!("{error}");
    }
    serde_json::from_value(
        response
            .r
            .context("The Renium daemon returned no Studio update result")?,
    )
    .context("The Renium daemon returned an invalid Studio update result")
}

fn reopen_studios(closed: &[crate::automation::OpenStudio]) {
    for studio in closed {
        if let Err(error) =
            crate::project::workflows::launch_exact_studio(&studio.target, studio.studio)
        {
            eprintln!("[renium] warning: could not reopen Studio after update: {error:#}");
        }
    }
}

fn fetch_manifest(source: &str) -> Result<SignedUpdateManifest> {
    let bytes = if source.starts_with("https://") {
        download(source, "update-manifest.json")?
    } else if source.starts_with("http://") {
        bail!("Update manifests must use HTTPS or a local file");
    } else {
        fs::read(source).with_context(|| format!("Failed to read {source}"))?
    };
    parse_manifest(&bytes)
}

fn parse_manifest(bytes: &[u8]) -> Result<SignedUpdateManifest> {
    let manifest: SignedUpdateManifest =
        serde_json::from_slice(bytes).context("Invalid update manifest")?;
    if manifest.payload.schema_version != 1 {
        bail!(
            "Unsupported update manifest schema {}",
            manifest.payload.schema_version
        );
    }
    Ok(manifest)
}

pub(crate) fn latest_release_version() -> Result<String> {
    check::latest_version()
}

pub(crate) fn available_release_version() -> Result<Option<String>> {
    let current = Version::parse(crate::app::build::VERSION)
        .with_context(|| format!("Invalid current version {}", crate::app::build::VERSION))?;
    let latest = latest_release_version()?;
    let parsed =
        Version::parse(&latest).with_context(|| format!("Invalid release version {latest}"))?;
    Ok((parsed > current).then_some(latest))
}

fn newer_than_running(version: &str) -> bool {
    matches!(
        (Version::parse(crate::app::build::VERSION), Version::parse(version)),
        (Ok(current), Ok(latest)) if latest > current
    )
}

pub(crate) fn advice_silenced() -> bool {
    env_truthy(env::var_os("RENIUM_NO_ADVICE").as_deref())
}

fn env_truthy(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let trimmed = value.to_string_lossy();
    let trimmed = trimmed.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

pub(crate) fn can_emit_stderr_advice() -> bool {
    !advice_silenced()
        && !crate::app::output::global_json_output()
        && std::io::stderr().is_terminal()
}

pub(crate) fn format_update_notice(version: &str) -> String {
    format!(
        "[renium] {version} is available (installed {}): {} when no Play session is running",
        crate::app::build::VERSION,
        how_to_update()
    )
}

fn newest_update_version<'a>(candidate: &'a str, cached: Option<&'a str>) -> Option<&'a str> {
    let best = match (
        Version::parse(candidate).ok(),
        cached.and_then(|version| Version::parse(version).ok()),
    ) {
        (Some(candidate_v), Some(cached_v)) if cached_v > candidate_v => cached?,
        _ => candidate,
    };
    newer_than_running(best).then_some(best)
}

pub(crate) fn check_agent_update() {
    let (version, fresh) = check::cached_latest_version();
    if fresh
        && let Some(version) = version
        && newer_than_running(&version)
    {
        report_update_notice(&version);
    }
    if !fresh {
        spawn_agent_update_check();
    }
}

pub(crate) fn cached_available_update() -> Option<String> {
    let (version, fresh) = check::cached_latest_version();
    if !fresh {
        return None;
    }
    version.filter(|version| newer_than_running(version))
}

fn spawn_agent_update_check() {
    let Ok(executable) = resolved_current_executable() else {
        return;
    };
    let Ok(Some(reservation)) = check::reserve_agent_refresh() else {
        return;
    };
    let mut command = Command::new(executable);
    command
        .args(["upd", "check", "--version-only"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    if command.spawn().is_err() {
        reservation.cancel();
    }
}

fn claim_update_notice_slot() -> bool {
    let Ok(root) = lifecycle_state_dir() else {
        return false;
    };
    let stamp = root.join("update-notice.stamp");
    let now = current_millis();
    let last = fs::read_to_string(&stamp)
        .ok()
        .and_then(|text| text.trim().parse::<u128>().ok());
    if !update_notice_due(last, now) {
        return false;
    }
    let _ = fs::create_dir_all(&root).and_then(|()| fs::write(&stamp, now.to_string()));
    true
}

pub(crate) fn report_update_notice(version: &str) {
    if !can_emit_stderr_advice() {
        return;
    }
    let cached = cached_available_update();
    let Some(version) = newest_update_version(version, cached.as_deref()) else {
        return;
    };
    if UPDATE_NOTICE_PRINTED.swap(true, Ordering::Relaxed) || !claim_update_notice_slot() {
        return;
    }
    eprintln!("{}", format_update_notice(version));
}

pub(crate) fn take_mcp_update_notice() -> Option<String> {
    if advice_silenced() {
        return None;
    }
    let (version, fresh) = check::cached_latest_version();
    if !fresh {
        spawn_agent_update_check();
        return None;
    }
    let version = version?;
    if !newer_than_running(&version) || !claim_update_notice_slot() {
        return None;
    }
    Some(format_update_notice(&version))
}

fn update_notice_due(last: Option<u128>, now: u128) -> bool {
    last.is_none_or(|last| now < last || now - last >= UPDATE_NOTICE_INTERVAL_MS)
}

pub(crate) fn verify_signed_bytes_with_key(
    payload: &[u8],
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<()> {
    let key_bytes =
        base64::decode(public_key_b64.trim()).context("Invalid update public key base64")?;
    let key_bytes: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("Update public key must be 32 bytes"))?;
    let signature_bytes =
        base64::decode(signature_b64.trim()).context("Invalid manifest signature base64")?;
    let signature = Signature::from_slice(&signature_bytes)
        .map_err(|error| anyhow::anyhow!("Invalid manifest signature: {error}"))?;
    let key = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|error| anyhow::anyhow!("Invalid update public key: {error}"))?;
    key.verify(payload, &signature)
        .context("Manifest signature verification failed")
}

pub(crate) fn verify_signed_bytes(payload: &[u8], signature_b64: &str) -> Result<()> {
    let raw_key = env::var("RENIUM_UPDATE_PUBLIC_KEY")
        .ok()
        .or_else(|| option_env!("RENIUM_UPDATE_PUBLIC_KEY").map(str::to_string))
        .unwrap_or_else(|| UPDATE_PUBLIC_KEY.to_string());
    verify_signed_bytes_with_key(payload, signature_b64, &raw_key)
}

const MINIMUM_VERSION_DOMAIN: &str = "renium-minimum-version:";

/// The oldest supported version a manifest names, when it is signed and not
/// above the release that carries it.
fn signed_minimum_version(manifest: &SignedUpdateManifest) -> Option<Version> {
    minimum_version_verified(manifest, verify_signed_bytes)
}

fn minimum_version_verified(
    manifest: &SignedUpdateManifest,
    verify: impl Fn(&[u8], &str) -> Result<()>,
) -> Option<Version> {
    let version = manifest.minimum_version.as_deref()?;
    let signature = manifest.minimum_version_signature.as_deref()?;
    verify(
        format!("{MINIMUM_VERSION_DOMAIN}{version}").as_bytes(),
        signature,
    )
    .ok()?;
    let minimum = Version::parse(version).ok()?;
    let release = Version::parse(&manifest.payload.version).ok()?;
    (minimum <= release).then_some(minimum)
}

/// The oldest supported version when the running build is older than it.
pub(crate) fn unsupported_below() -> Option<String> {
    let minimum = check::cached_minimum_version()?;
    let current = Version::parse(crate::app::build::VERSION).ok()?;
    (current < minimum).then(|| minimum.to_string())
}

fn verify_manifest(manifest: &SignedUpdateManifest) -> Result<()> {
    let payload = serde_json::to_vec(&manifest.payload)?;
    verify_signed_bytes(&payload, &manifest.signature)
        .context("Update manifest signature verification failed")
}

fn apply_update(
    manifest: SignedUpdateManifest,
    args: &UpdateApplyArgs,
    _lifecycle_lock: &LifecycleLock,
) -> Result<()> {
    let UpdateApplyArgs {
        component: requested,
        dry_run,
        force,
        extension_root,
        editor_cli,
        local_places,
        unattended,
        ..
    } = args;
    if *unattended {
        auto::refuse_when_busy()?;
    }
    if tool_manager().is_some() {
        bail!("{}", how_to_update());
    }
    let platform = platform_key();
    let components = &manifest.payload.artifacts(&platform)?;
    let mut requested = if requested.is_empty() {
        default_update_components(components)?
    } else if requested
        .iter()
        .any(|name| name.eq_ignore_ascii_case("all"))
    {
        [
            UpdateComponent::Cli,
            UpdateComponent::Plugin,
            UpdateComponent::Extension,
        ]
        .into_iter()
        .filter(|component| component.available(components))
        .collect()
    } else {
        requested
            .iter()
            .map(|name| UpdateComponent::parse(name))
            .collect::<Result<Vec<_>>>()?
    };
    requested.sort();
    requested.dedup();
    if requested.contains(&UpdateComponent::Cli)
        && resolved_current_executable()
            .ok()
            .is_some_and(|path| cli_is_extension_owned(&path))
    {
        if components.extension.is_none() {
            bail!(
                "This CLI is owned by the editor extension, but release {} has no extension artifact",
                manifest.payload.version
            );
        }
        requested.retain(|component| *component != UpdateComponent::Cli);
        if !requested.contains(&UpdateComponent::Extension) {
            requested.push(UpdateComponent::Extension);
            requested.sort();
        }
    }
    let current = Version::parse(crate::app::build::VERSION)
        .with_context(|| format!("Invalid current version {}", crate::app::build::VERSION))?;
    let release = Version::parse(&manifest.payload.version)
        .with_context(|| format!("Invalid release version {}", manifest.payload.version))?;
    if release < current && !force {
        bail!(
            "Release {} is older than installed version {}; pass --force to downgrade",
            manifest.payload.version,
            crate::app::build::VERSION
        );
    }
    if release != current {
        for component in default_update_components(components)? {
            if !requested.contains(&component) {
                requested.push(component);
            }
        }
        requested.sort();
    }
    for component in &requested {
        if !component.available(components) {
            bail!(
                "Release {} has no {} artifact for {platform}",
                manifest.payload.version,
                component.name()
            );
        }
    }
    let apply_cli = requested.contains(&UpdateComponent::Cli);
    let update_plugin = requested.contains(&UpdateComponent::Plugin);
    let repair_core = cfg!(target_os = "macos") && update_plugin;
    if repair_core && components.cli.is_none() {
        bail!(
            "Release {} has no core artifact required to update managed Studio",
            manifest.payload.version
        );
    }
    let plugin_target = update_plugin
        .then(|| {
            crate::app::setup::roblox_plugins_dir()
                .map(|dir| dir.join(crate::app::setup::PLUGIN_ASSET_NAME))
        })
        .transpose()?;
    let editor_installs = if requested.contains(&UpdateComponent::Extension) {
        match (extension_root, editor_cli) {
            (Some(root), Some(cli)) => vec![selected_extension_editor(root, cli)?],
            (None, None) => find_installed_extension_editors()?,
            _ => unreachable!("clap requires extension update arguments together"),
        }
    } else {
        Vec::new()
    };
    let extension_groups = group_editor_installs_by_platform(&editor_installs)?;
    for target_platform in extension_groups.keys() {
        if manifest
            .payload
            .components
            .get(target_platform)
            .and_then(|target| target.extension.as_ref())
            .is_none()
        {
            bail!(
                "Release {} has no extension artifact for {target_platform}",
                manifest.payload.version
            );
        }
    }
    if apply_cli {
        let target =
            resolved_current_executable().context("Failed to locate the running Renium CLI")?;
        let folder = target
            .parent()
            .context("The running Renium CLI has no installation directory")?;
        let probe = folder.join(format!(".renium.{}.new", std::process::id()));
        fs::File::create(&probe)
            .and_then(|_| fs::remove_file(&probe))
            .with_context(|| {
                format!(
                    "Renium is installed in {}, where you cannot write; update it as the user who installed it",
                    folder.display()
                )
            })?;
    }
    #[cfg(target_os = "macos")]
    let managed_studio_platform = update_plugin
        .then(crate::studio::native::serializer::source_studio_platform_key)
        .transpose()?;
    #[cfg(not(target_os = "macos"))]
    let managed_studio_platform: Option<String> = None;
    #[cfg(target_os = "macos")]
    if let Some(target_platform) = managed_studio_platform.as_deref() {
        crate::studio::native::serializer::patched_studio_path()?;
        if manifest
            .payload
            .components
            .get(target_platform)
            .and_then(|target| target.cli.as_ref())
            .is_none()
        {
            bail!(
                "Release {} has no core artifact for managed Studio on {target_platform}",
                manifest.payload.version
            );
        }
    }
    if *dry_run {
        return crate::app::output::emit_global_output(
            &json!({
                "ok": true,
                "version": manifest.payload.version,
                "platform": platform,
                "extensionPlatforms": extension_groups.keys().collect::<Vec<_>>(),
                "managedStudioPlatform": managed_studio_platform,
                "components": requested,
                "dryRun": true,
            }),
            &format!(
                "Would update {} component(s) to {}",
                requested.len(),
                manifest.payload.version
            ),
        );
    }
    let stage = fresh_temp_dir(&format!("renium-update-{}", manifest.payload.version))?;
    let staged: Result<_> = (|| {
        let plugin = if requested.contains(&UpdateComponent::Plugin) {
            Some(fetch_artifact(
                components
                    .plugin
                    .as_ref()
                    .context("This release has no Studio plugin artifact")?,
                &stage,
                "Renium.rbxm",
            )?)
        } else {
            None
        };
        let mut staged_extensions = Vec::new();
        for (index, (target_platform, editors)) in extension_groups.iter().enumerate() {
            let file_name = format!("renium-{index}.vsix");
            fetch_artifact(
                manifest
                    .payload
                    .components
                    .get(target_platform)
                    .and_then(|target| target.extension.as_ref())
                    .with_context(|| {
                        format!(
                            "Release {} has no extension artifact for {target_platform}",
                            manifest.payload.version
                        )
                    })?,
                &stage,
                &file_name,
            )?;
            staged_extensions.push(DeferredExtensionInstall {
                source: stage.join(file_name),
                editors: editors.clone(),
            });
        }
        let core = if apply_cli || managed_studio_platform.as_deref() == Some(platform.as_str()) {
            let bytes = fetch_artifact(
                components
                    .cli
                    .as_ref()
                    .context("This release has no core artifact")?,
                &stage,
                "core.zip",
            )?;
            Some(extract_core_bundle(&bytes, &stage.join("core"))?)
        } else {
            None
        };
        let managed_studio_core = if let Some(target_platform) = managed_studio_platform.as_deref()
        {
            if target_platform == platform {
                core.clone()
            } else {
                let bytes = fetch_artifact(
                    manifest
                        .payload
                        .components
                        .get(target_platform)
                        .and_then(|target| target.cli.as_ref())
                        .with_context(|| {
                            format!(
                                "Release {} has no core artifact for managed Studio on {target_platform}",
                                manifest.payload.version
                            )
                        })?,
                    &stage,
                    "managed-studio-core.zip",
                )?;
                Some(extract_core_bundle(
                    &bytes,
                    &stage.join("managed-studio-core"),
                )?)
            }
        } else {
            None
        };
        Ok((plugin, staged_extensions, core, managed_studio_core))
    })();
    let (plugin_bytes, staged_extensions, core_root, managed_studio_core_root) = match staged {
        Ok(artifacts) => artifacts,
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
    };
    if let Some(bytes) = plugin_bytes.as_deref() {
        crate::app::setup::validate_rbxm_version(bytes, &manifest.payload.version)?;
    }
    let target =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    let mut plan = DeferredUpdatePlan {
        transaction_id: format!("{}-{}", std::process::id(), current_millis()),
        phase: "staged".to_string(),
        originals: None,
        version: manifest.payload.version.clone(),
        target,
        stage: stage.clone(),
        core_stage: if apply_cli { core_root } else { None },
        managed_studio_core_stage: managed_studio_core_root,
        plugin: plugin_target.as_ref().map(|target| DeferredFileInstall {
            source: stage.join("Renium.rbxm"),
            target: target.clone(),
        }),
        extension_installs: staged_extensions,
        components: requested.clone(),
        studio_reopen_targets: Vec::new(),
        local_studios_left_open: 0,
        unattended: *unattended,
    };
    plan.originals = match prepare_update_originals(&plan) {
        Ok(originals) => Some(originals),
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
    };
    let studio_preparation = if *unattended {
        prepare_connected_studios_for_update(auto::NO_STUDIO)
            .and_then(|preparation| auto::refuse_when_busy().map(|()| preparation))
    } else if update_plugin {
        prepare_connected_studios_for_update(local_places.protocol_value())
    } else {
        Ok(StudioUpdatePreparation::default())
    };
    let studio_preparation = match studio_preparation {
        Ok(preparation) => preparation,
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
    };
    plan.studio_reopen_targets = studio_preparation.reopen_targets;
    plan.local_studios_left_open = studio_preparation.left_open;
    if let Err(error) = crate::project::workflows::stop_all_daemons_for_update() {
        reopen_studios(&plan.studio_reopen_targets);
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    plan.phase = "prepared".to_string();
    #[cfg(windows)]
    {
        if let Err(error) = schedule_windows_update(&plan, plan.core_stage.as_deref()) {
            reopen_studios(&plan.studio_reopen_targets);
            return Err(error);
        }
        let result_path = deferred_update_result_path()?;
        crate::app::output::emit_global_output(
            &json!({
                "ok": true,
                "version": manifest.payload.version,
                "platform": platform,
                "applied": [],
                "scheduled": requested,
                "restartRequired": true,
                "resultPath": result_path,
                "localStudios": studio_preparation.local_places,
                "localStudiosLeftOpen": plan.local_studios_left_open,
            }),
            &format!(
                "Scheduled the Renium {} update; it will finish after this process exits",
                manifest.payload.version
            ),
        )
    }
    #[cfg(not(windows))]
    {
        write_pending_update_transaction(&plan)?;
        plan.phase = "applying".to_string();
        write_pending_update_transaction(&plan)?;
        let result = (|| -> Result<(Vec<UpdateComponent>, Vec<UpdateComponent>)> {
            for notice in apply_staged_update_plan(&plan, _lifecycle_lock)? {
                eprintln!("[renium] warning: {notice}");
            }
            Ok((plan.components.clone(), Vec::new()))
        })();
        let (applied, scheduled) = match result {
            Ok(value) => {
                reopen_studios(&plan.studio_reopen_targets);
                value
            }
            Err(error) => {
                let rollback = plan
                    .originals
                    .as_ref()
                    .context("The update transaction has no original-state baseline")
                    .and_then(restore_update_originals);
                if let Err(rollback_error) = rollback {
                    reopen_studios(&plan.studio_reopen_targets);
                    return Err(error).context(format!(
                        "Update rollback was incomplete: {rollback_error:#}"
                    ));
                }
                reopen_studios(&plan.studio_reopen_targets);
                clear_pending_update_transaction()?;
                let _ = fs::remove_dir_all(&stage);
                return Err(error);
            }
        };
        plan.phase = "applied".to_string();
        write_pending_update_transaction(&plan)?;
        clear_pending_update_transaction()?;
        if scheduled.is_empty()
            && let Err(error) = fs::remove_dir_all(&stage)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "[renium] warning: failed to remove update stage {}: {error}",
                stage.display()
            );
        }
        let restart_required = !scheduled.is_empty();
        let text = if scheduled.is_empty() {
            format!(
                "Updated {} component(s) to {}",
                applied.len(),
                manifest.payload.version
            )
        } else {
            format!(
                "Scheduled the Renium CLI replacement for {}; it will finish after this process exits",
                manifest.payload.version
            )
        };
        crate::app::output::emit_global_output(
            &json!({
                "ok": true,
                "version": manifest.payload.version,
                "platform": platform,
                "applied": applied,
                "scheduled": scheduled,
                "restartRequired": restart_required,
                "localStudios": studio_preparation.local_places,
                "localStudiosLeftOpen": plan.local_studios_left_open,
            }),
            &text,
        )
    }
}

#[derive(Serialize, Deserialize)]
struct ExtensionRootBackup {
    root: PathBuf,
    backup: PathBuf,
    names: Vec<String>,
    hashes: BTreeMap<String, String>,
    obsolete: Option<Vec<u8>>,
    existed: bool,
}

fn extension_roots() -> Vec<PathBuf> {
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from);
    let mut roots = home
        .iter()
        .flat_map(|home| EDITORS.map(|(_, folder)| home.join(folder)))
        .collect::<Vec<_>>();
    if let Some(root) = env::var_os("RENIUM_EXTENSION_ROOT") {
        roots.push(PathBuf::from(root));
    }
    if let Ok(executable) = resolved_current_executable() {
        for ancestor in executable.ancestors() {
            if ancestor
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("extensions"))
            {
                roots.push(ancestor.to_path_buf());
                break;
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

fn default_update_components(components: &PlatformArtifacts) -> Result<Vec<UpdateComponent>> {
    let current =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    let extension_owned = cli_is_extension_owned(&current);
    let mut requested = Vec::new();
    if extension_owned {
        if components.extension.is_some() {
            requested.push(UpdateComponent::Extension);
        }
    } else if components.cli.is_some() {
        requested.push(UpdateComponent::Cli);
    }
    if components.extension.is_some() && renium_extension_is_installed() {
        requested.push(UpdateComponent::Extension);
    }
    if components.plugin.is_some()
        && crate::app::setup::roblox_plugins_dir()
            .ok()
            .is_some_and(|dir| dir.join(crate::app::setup::PLUGIN_ASSET_NAME).is_file())
    {
        requested.push(UpdateComponent::Plugin);
    }
    requested.sort();
    requested.dedup();
    if requested.is_empty() {
        bail!("No installed Renium components match this release");
    }
    Ok(requested)
}

fn renium_extension_is_installed() -> bool {
    extension_roots()
        .into_iter()
        .any(|root| has_renium_extension(&root))
}

fn fresh_temp_dir(prefix: &str) -> Result<PathBuf> {
    crate::system::files::create_unique_directory(
        &lifecycle_state_dir()?.join("update-stages"),
        &format!("{prefix}-"),
    )
}

fn cleanup_orphaned_update_stages() -> Result<()> {
    let root = lifecycle_state_dir()?.join("update-stages");
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
        if age > Duration::from_secs(24 * 60 * 60) {
            fs::remove_dir_all(entry.path()).with_context(|| {
                format!(
                    "Failed to remove stale update stage {}",
                    entry.path().display()
                )
            })?;
        }
    }
    Ok(())
}

fn is_renium_extension_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name == "local.renium" || name.starts_with("local.renium-")
        })
}

fn has_renium_extension(root: &Path) -> bool {
    fs::read_dir(root).is_ok_and(|entries| {
        entries.filter_map(std::result::Result::ok).any(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && is_renium_extension_dir(&entry.path())
        })
    })
}

fn plan_editor_installs(plan: &DeferredUpdatePlan) -> Vec<EditorExtensionInstall> {
    let mut editors = plan
        .extension_installs
        .iter()
        .flat_map(|install| install.editors.iter().cloned())
        .collect::<Vec<_>>();
    editors.sort_by(|left, right| left.root.cmp(&right.root));
    editors.dedup_by(|left, right| paths_equal(&left.root, &right.root));
    editors
}

fn snapshot_extension_installation(
    stage: &Path,
    editors: &[EditorExtensionInstall],
) -> Result<Vec<ExtensionRootBackup>> {
    let mut snapshots = Vec::new();
    let mut roots = editors
        .iter()
        .map(|editor| editor.root.clone())
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    for (index, root) in roots.into_iter().enumerate() {
        let backup = stage.join("extension-backup").join(index.to_string());
        let mut names = Vec::new();
        let mut hashes = BTreeMap::new();
        let existed = root.is_dir();
        if existed {
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() || !is_renium_extension_dir(&entry.path()) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let destination = backup.join(&name);
                copy_directory(&entry.path(), &destination)?;
                hashes.insert(name.clone(), directory_sha256(&destination)?);
                names.push(name);
            }
        }
        let obsolete = fs::read(root.join(".obsolete")).ok();
        snapshots.push(ExtensionRootBackup {
            root,
            backup,
            names,
            hashes,
            obsolete,
            existed,
        });
    }
    Ok(snapshots)
}

fn restore_extension_installation(snapshots: &[ExtensionRootBackup]) -> Result<()> {
    let mut errors = Vec::new();
    for snapshot in snapshots {
        let result = (|| -> Result<()> {
            if !snapshot.root.is_dir() && snapshot.existed {
                fs::create_dir_all(&snapshot.root)?;
            }
            if !snapshot.root.is_dir() {
                return Ok(());
            }
            for entry in fs::read_dir(&snapshot.root)? {
                let entry = entry?;
                let kept = (snapshot.names.iter()).any(|name| entry.file_name() == **name);
                if !kept && entry.file_type()?.is_dir() && is_renium_extension_dir(&entry.path()) {
                    fs::remove_dir_all(entry.path())?;
                }
            }
            for name in &snapshot.names {
                restore_path_backup(&PathBackup {
                    target: snapshot.root.join(name),
                    backup: snapshot.backup.join(name),
                    existed: true,
                    directory: true,
                    sha256: snapshot.hashes.get(name).cloned(),
                })?;
            }
            let obsolete = snapshot.root.join(".obsolete");
            if let Some(bytes) = snapshot.obsolete.as_deref() {
                install_bytes(&obsolete, bytes)?;
            } else if obsolete.is_file() {
                fs::remove_file(obsolete)?;
            }
            if !snapshot.existed {
                let _ = fs::remove_dir(&snapshot.root);
            }
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(format!("{}: {error}", snapshot.root.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("Extension rollback was incomplete: {}", errors.join("; "))
    }
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source = entry.path();
        let destination = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_directory(&source, &destination)?;
        } else {
            copy_file(&source, &destination)?;
        }
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path) -> Result<()> {
    fs::copy(source, destination)
        .with_context(|| format!("Failed to write {}", destination.display()))?;
    Ok(())
}

fn directory_sha256(path: &Path) -> Result<String> {
    let mut entries = walkdir::WalkDir::new(path)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by(|left, right| left.path().cmp(right.path()));
    let mut digest = Sha256::new();
    for entry in entries {
        let relative = entry.path().strip_prefix(path)?;
        digest.update(relative.to_string_lossy().replace('\\', "/").as_bytes());
        digest.update([0]);
        if entry.file_type().is_dir() {
            digest.update(b"d");
        } else {
            digest.update(b"f");
            digest.update(fs::read(entry.path())?);
        }
        digest.update([0]);
    }
    Ok(hex(&digest.finalize()))
}

fn path_sha256(path: &Path, directory: bool) -> Result<String> {
    if directory {
        directory_sha256(path)
    } else {
        crate::system::files::file_sha256_hex(path)
    }
}

fn snapshot_path(target: &Path, backup: &Path) -> Result<PathBackup> {
    let existed = target.exists();
    let directory = target.is_dir();
    if directory {
        copy_directory(target, backup)?;
    } else if existed {
        if let Some(parent) = backup.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_file(target, backup)?;
    }
    Ok(PathBackup {
        target: target.to_path_buf(),
        backup: backup.to_path_buf(),
        existed,
        directory,
        sha256: existed
            .then(|| path_sha256(backup, directory))
            .transpose()?,
    })
}

fn verify_path_backup(backup: &PathBackup) -> Result<()> {
    if !backup.existed {
        return Ok(());
    }
    let expected = backup
        .sha256
        .as_deref()
        .context("A transaction backup hash is missing")?;
    if path_sha256(&backup.backup, backup.directory)? != expected {
        bail!(
            "Transaction backup {} no longer matches its recorded hash",
            backup.backup.display()
        );
    }
    Ok(())
}

/// Puts back what an update replaced. What it had not come to yet stays: the
/// disk may have no room for a copy, or the user no right to write there.
fn restore_path_backup(backup: &PathBackup) -> Result<()> {
    verify_path_backup(backup)?;
    if !backup.existed {
        if backup.target.is_dir() {
            fs::remove_dir_all(&backup.target)?;
        } else if backup.target.exists() {
            fs::remove_file(&backup.target)?;
        }
        return Ok(());
    }
    if path_sha256(&backup.target, backup.directory).ok() == backup.sha256 {
        return Ok(());
    }
    if backup.directory {
        install_directory(&backup.backup, &backup.target)
    } else {
        install_bytes(&backup.target, &fs::read(&backup.backup)?)
    }
}

fn shared_core_install_paths(target: &Path, core_root: &Path) -> Result<Vec<PathBuf>> {
    let root = target
        .parent()
        .context("The running Renium CLI has no installation directory")?;
    let mut paths = vec![target.to_path_buf()];
    for name in SHARED_CORE_LAUNCHERS {
        let source = core_root.join(name);
        let destination = root.join(name);
        if source.is_file() && destination.is_file() && is_renium_launcher(&destination) {
            paths.push(destination);
        }
    }
    if core_root.join(AGENT_INSTRUCTIONS_FILE).is_file() {
        paths.push(root.join(AGENT_INSTRUCTIONS_FILE));
    }
    if core_root.join(AGENT_GUIDES_DIRECTORY).is_dir() {
        paths.push(root.join(AGENT_GUIDES_DIRECTORY));
    }
    Ok(paths)
}

fn prepare_update_originals(plan: &DeferredUpdatePlan) -> Result<DeferredUpdateOriginals> {
    let root = plan.stage.join("originals");
    fs::create_dir(&root).with_context(|| format!("Failed to create {}", root.display()))?;
    let file_targets = plan
        .plugin
        .as_ref()
        .into_iter()
        .map(|install| install.target.clone())
        .collect::<Vec<_>>();
    let mut file_backups = Vec::new();
    for (index, target) in file_targets.iter().enumerate() {
        file_backups.push(snapshot_path(
            target,
            &root.join("files").join(index.to_string()),
        )?);
    }
    let editors = plan_editor_installs(plan);
    let extension_backups = if editors.is_empty() {
        Vec::new()
    } else {
        snapshot_extension_installation(&root.join("extensions"), &editors)?
    };
    let mut core_backups = Vec::new();
    if plan.components.contains(&UpdateComponent::Cli)
        && let Some(core_root) = plan.core_stage.as_deref()
    {
        if let Some(target_root) = managed_core_root(&plan.target) {
            core_backups.push(snapshot_path(
                &target_root,
                &root.join("core").join("directory"),
            )?);
        } else {
            for (index, target) in shared_core_install_paths(&plan.target, core_root)?
                .into_iter()
                .enumerate()
            {
                core_backups.push(snapshot_path(
                    &target,
                    &root.join("core").join(index.to_string()),
                )?);
            }
        }
    }
    Ok(DeferredUpdateOriginals {
        file_backups,
        extension_backups,
        core_backups,
    })
}

fn verify_update_originals(originals: &DeferredUpdateOriginals) -> Result<()> {
    for backup in originals.file_backups.iter().chain(&originals.core_backups) {
        verify_path_backup(backup)?;
    }
    for snapshot in &originals.extension_backups {
        for name in &snapshot.names {
            let expected = snapshot
                .hashes
                .get(name)
                .with_context(|| format!("Missing extension backup hash for {name}"))?;
            let actual = directory_sha256(&snapshot.backup.join(name))?;
            if !actual.eq_ignore_ascii_case(expected) {
                bail!("Extension backup {name} no longer matches its recorded hash");
            }
        }
    }
    Ok(())
}

fn restore_update_originals(originals: &DeferredUpdateOriginals) -> Result<()> {
    let mut errors = Vec::new();
    #[cfg(windows)]
    for backup in &originals.core_backups {
        if backup.directory {
            stop_renium_processes_under(&backup.target);
        }
    }
    for backup in originals.core_backups.iter().rev() {
        if let Err(error) = restore_path_backup(backup) {
            errors.push(format!("{}: {error:#}", backup.target.display()));
        }
    }
    if let Err(error) = restore_extension_installation(&originals.extension_backups) {
        errors.push(format!("{error:#}"));
    }
    for backup in originals.file_backups.iter().rev() {
        if let Err(error) = restore_path_backup(backup) {
            errors.push(format!("{}: {error:#}", backup.target.display()));
        }
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = crate::studio::native::serializer::setup_studio_patch(false) {
        errors.push(format!("Roblox Studio patch: {error:#}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("Update rollback was incomplete: {}", errors.join("; "))
    }
}

fn extract_core_bundle(bytes: &[u8], destination: &Path) -> Result<PathBuf> {
    fs::create_dir(destination)
        .with_context(|| format!("Failed to create {}", destination.display()))?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("Invalid core archive")?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry
            .enclosed_name()
            .context("Core archive contains an unsafe path")?;
        let target = destination.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::File::create(&target)
            .and_then(|mut file| {
                std::io::copy(&mut entry, &mut file)?;
                file.sync_all()
            })
            .with_context(|| format!("Failed to write {}", target.display()))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
        }
    }
    let executable_name = if cfg!(windows) {
        "renium.exe"
    } else {
        "renium"
    };
    let mut executables = Vec::new();
    for entry in walkdir::WalkDir::new(destination).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.file_name() == executable_name {
            executables.push(entry.into_path());
        }
    }
    executables.sort();
    if executables.len() != 1 {
        bail!(
            "Core archive must contain exactly one {executable_name}; found {}",
            executables.len()
        );
    }
    let root = executables[0]
        .parent()
        .context("Core executable has no parent")?
        .to_path_buf();
    #[cfg(unix)]
    ensure_core_permissions(&root)?;
    Ok(root)
}

#[cfg(unix)]
fn ensure_core_permissions(root: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    for name in ["renium", "rbx", "install.sh"] {
        let path = root.join(name);
        if path.is_file() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

fn managed_core_root(target: &Path) -> Option<PathBuf> {
    let root = target.parent()?.to_path_buf();
    let expected = installer_core_root()?;
    paths_equal(&root, &expected).then_some(root)
}

fn recover_running_core_install() -> Result<()> {
    let current =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    if let Some(target_root) = managed_core_root(&current) {
        recover_core_install(&target_root)?;
    }
    #[cfg(target_os = "macos")]
    crate::studio::native::serializer::recover_studio_patch_install()?;
    Ok(())
}

fn recover_core_install(target_root: &Path) -> Result<()> {
    let parent = target_root
        .parent()
        .context("Core installation directory has no parent")?;
    if !parent.is_dir() {
        return Ok(());
    }
    let executable = if cfg!(windows) {
        "renium.exe"
    } else {
        "renium"
    };
    let mut reserved = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let reserved_name = entry.file_name().to_str().is_some_and(|name| {
            name.starts_with(".renium-previous-")
                || name.starts_with(".renium-core-previous-")
                || name.starts_with(".renium-install-")
                || name.starts_with(".renium-core-next-")
        });
        if reserved_name {
            reserved.push(entry.path());
        }
    }
    reserved.sort();
    let backups = reserved
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    name.starts_with(".renium-previous-")
                        || name.starts_with(".renium-core-previous-")
                })
                && path.join(executable).is_file()
        })
        .cloned()
        .collect::<Vec<_>>();
    let stages = reserved
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    name.starts_with(".renium-install-") || name.starts_with(".renium-core-next-")
                })
                && path.join(executable).is_file()
        })
        .cloned()
        .collect::<Vec<_>>();
    if !target_root.is_dir() {
        let recovery = if backups.len() > 1 {
            bail!(
                "Multiple interrupted Renium core backups need manual cleanup in {}",
                parent.display()
            );
        } else if let Some(backup) = backups.first() {
            Some(backup)
        } else {
            if stages.len() > 1 {
                bail!(
                    "Multiple interrupted Renium core stages need manual cleanup in {}",
                    parent.display()
                );
            }
            stages.first()
        };
        if let Some(recovery) = recovery {
            move_folder(recovery, target_root).with_context(|| {
                format!(
                    "Failed to restore Renium core from {} to {}",
                    recovery.display(),
                    target_root.display()
                )
            })?;
        }
    }
    if target_root.is_dir() {
        for path in reserved {
            if path.exists() {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("Failed to remove {}", path.display()))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn installer_core_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|root| root.join("Renium/bin"))
    }
    #[cfg(not(windows))]
    {
        if let Some(root) = env::var_os("XDG_DATA_HOME") {
            return Some(PathBuf::from(root).join("renium"));
        }
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|root| root.join(".local/share/renium"))
    }
}

/// Whether this is the installed Renium and not a copy that runs from somewhere
/// else. An installer or update may run the new one before it is in its place;
/// it hands its lock on.
pub(crate) fn is_installed() -> bool {
    let commands = home_directory().map(|home| home.join(".renium/bin"));
    env::var_os("RENIUM_LIFECYCLE_LOCK_TOKEN").is_some()
        || resolved_current_executable()
            .is_ok_and(|program| is_installed_program(&program, [installer_core_root(), commands]))
}

/// The one in an editor's extension counts where `folders` hold none.
fn is_installed_program(program: &Path, folders: [Option<PathBuf>; 2]) -> bool {
    let mut installed = folders
        .iter()
        .flatten()
        .flat_map(|folder| ["renium", "rbx"].map(|name| folder.join(name)))
        .map(|path| path.with_extension(env::consts::EXE_EXTENSION))
        .filter(|path| path.exists())
        .peekable();
    if installed.peek().is_none() {
        return program.ancestors().any(is_renium_extension_dir);
    }
    installed.any(|path| paths_equal(program, &path))
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .replace('\\', "/")
            .eq_ignore_ascii_case(&right.to_string_lossy().replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

#[cfg(windows)]
fn path_is_within(path: &Path, root: &Path) -> bool {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path = path.to_string_lossy().replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    path.eq_ignore_ascii_case(&root)
        || path
            .get(root.len()..)
            .is_some_and(|suffix| suffix.starts_with('/'))
            && path[..root.len()].eq_ignore_ascii_case(&root)
}

#[cfg(windows)]
fn plan_mutates_running_executable(plan: &DeferredUpdatePlan) -> Result<bool> {
    let current =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    if plan.components.contains(&UpdateComponent::Cli) && paths_equal(&current, &plan.target) {
        return Ok(true);
    }
    Ok(plan_editor_installs(plan)
        .iter()
        .any(|editor| path_is_within(&current, &editor.root)))
}

fn prepare_core_directory(source: &Path, target_root: &Path) -> Result<PathBuf> {
    let parent = target_root
        .parent()
        .context("Core installation directory has no parent")?;
    for attempt in 0..1_000_u32 {
        let candidate = parent.join(format!(
            ".renium-core-next-{}-{}-{attempt}",
            std::process::id(),
            current_millis()
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                let result = copy_directory(source, &candidate);
                #[cfg(unix)]
                let result = result.and_then(|()| ensure_core_permissions(&candidate));
                if let Err(error) = result {
                    let _ = fs::remove_dir_all(&candidate);
                    return Err(error);
                }
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    bail!("Could not allocate a fresh core installation stage")
}

// Windows permits renaming a running image, but won't delete its last
// hard link. Retire only that file, outside the rollback tree, and reclaim
// it on the next update after the host disconnects.
#[cfg(windows)]
fn remove_old_image(file: &Path, parent: &Path) -> std::io::Result<()> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let name = crate::app::output::automation_token(".renium-mapped");
            fs::rename(file, parent.join(format!("{name}.exe")))
        }
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn remove_retired_images(parent: &Path) {
    if let Ok(files) = fs::read_dir(parent) {
        for entry in files.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".renium-mapped_") && name.ends_with(".exe"))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Moves a folder of programs once Windows no longer denies it: a virus scanner
/// holds a new program while it asks its server, Defender for up to 10 s.
fn move_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_while_denied(300, || fs::rename(from, to))
}

/// Puts a copy of the folder `source` in place of `target` once all of it is
/// written.
fn install_directory(source: &Path, target: &Path) -> Result<()> {
    let prepared = prepare_core_directory(source, target)?;
    let installed = if target.is_dir() {
        replace_core_directory(target, &prepared)
    } else {
        move_folder(&prepared, target)
            .with_context(|| format!("Failed to install {}", target.display()))
    };
    if installed.is_err() {
        let _ = fs::remove_dir_all(&prepared);
    }
    installed
}

fn replace_core_directory(target_root: &Path, prepared: &Path) -> Result<()> {
    #[cfg(windows)]
    stop_renium_processes_under(target_root);
    let parent = target_root
        .parent()
        .context("Core installation directory has no parent")?;
    let backup = parent.join(format!(
        ".renium-core-previous-{}-{}",
        std::process::id(),
        current_millis()
    ));
    move_folder(target_root, &backup)
        .with_context(|| format!("Failed to stage {}", target_root.display()))?;
    if let Err(error) = move_folder(prepared, target_root) {
        let restore = move_folder(&backup, target_root);
        return Err(error)
            .with_context(|| format!("Failed to install {}", target_root.display()))
            .context(restore.err().map_or_else(
                || "The previous core was restored".to_string(),
                |error| format!("Core rollback failed: {error}"),
            ));
    }
    #[cfg(windows)]
    {
        remove_retired_images(parent);
        for exe in ["rbx.exe", "renium.exe"] {
            let _ = remove_old_image(&backup.join(exe), parent);
        }
    }
    if let Err(error) = fs::remove_dir_all(&backup) {
        eprintln!(
            "[renium] warning: failed to remove core backup {}: {error}",
            backup.display()
        );
    }
    Ok(())
}

#[cfg(windows)]
fn install_windows_rbx_aliases(target_root: &Path) -> Result<()> {
    let cli = target_root.join("renium.exe");
    let home = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .context("USERPROFILE is unavailable")?;
    let stable_root = home.join(".renium").join("bin");
    fs::create_dir_all(&stable_root)?;
    remove_retired_images(&stable_root);
    for alias in [target_root.join("rbx.exe"), stable_root.join("rbx.exe")] {
        remove_old_image(&alias, alias.parent().unwrap())?;
        if fs::hard_link(&cli, &alias).is_err() {
            fs::copy(&cli, &alias)?;
        }
    }
    for stale in [
        target_root.join("rbx-run.ps1"),
        stable_root.join("rbx-run.ps1"),
        stable_root.join("renium.exe"),
    ] {
        if stale.is_file() {
            fs::remove_file(stale)?;
        }
    }
    // Git Bash resolves `rbx` to rbx.exe by itself; the POSIX launcher only
    // doubled the cost of every call, so neither root keeps one.
    for stale in [target_root.join("rbx"), stable_root.join("rbx")] {
        if stale.is_file() && is_renium_launcher(&stale) {
            fs::remove_file(stale)?;
        }
    }
    for launcher in SHARED_CORE_LAUNCHERS {
        let source = target_root.join(launcher);
        if launcher != "rbx" && source.is_file() {
            fs::copy(source, stable_root.join(launcher))?;
        }
    }
    let agent_instructions = target_root.join(AGENT_INSTRUCTIONS_FILE);
    if agent_instructions.is_file() {
        fs::copy(
            agent_instructions,
            stable_root.join(AGENT_INSTRUCTIONS_FILE),
        )?;
    }
    let agent_guides = target_root.join(AGENT_GUIDES_DIRECTORY);
    if agent_guides.is_dir() {
        let destination = stable_root.join(AGENT_GUIDES_DIRECTORY);
        if destination.is_dir() {
            fs::remove_dir_all(&destination)?;
        } else if destination.exists() {
            fs::remove_file(&destination)?;
        }
        copy_directory(&agent_guides, &destination)?;
    }
    Ok(())
}

fn is_renium_launcher(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| {
        let text = text.to_ascii_lowercase();
        text.contains("renium_cli") && text.contains("renium")
    })
}

fn install_shared_core_files(target: &Path, core_root: &Path) -> Result<()> {
    let root = target
        .parent()
        .context("The running Renium CLI has no installation directory")?;
    let executable = if cfg!(windows) {
        "renium.exe"
    } else {
        "renium"
    };
    let mut installs = vec![(core_root.join(executable), target.to_path_buf())];
    for name in SHARED_CORE_LAUNCHERS {
        let source = core_root.join(name);
        let destination = root.join(name);
        if source.is_file() && destination.is_file() && is_renium_launcher(&destination) {
            installs.push((source, destination));
        }
    }
    for name in SHARED_CORE_FILES {
        let source = core_root.join(name);
        if source.is_file() {
            installs.push((source, root.join(name)));
        }
    }
    for (source, destination) in installs {
        install_bytes(&destination, &fs::read(source)?)?;
    }
    let agent_guides = core_root.join(AGENT_GUIDES_DIRECTORY);
    if agent_guides.is_dir() {
        install_directory(&agent_guides, &root.join(AGENT_GUIDES_DIRECTORY))?;
    }
    Ok(())
}

fn apply_staged_update_plan(
    plan: &DeferredUpdatePlan,
    _lifecycle_lock: &LifecycleLock,
) -> Result<Vec<String>> {
    let mut notices = Vec::new();
    if let Some(plugin) = plan.plugin.as_ref() {
        let bytes = fs::read(&plugin.source)
            .with_context(|| format!("Failed to read {}", plugin.source.display()))?;
        crate::app::setup::validate_rbxm_version(&bytes, &plan.version)?;
        #[cfg(target_os = "macos")]
        let installed_by_setup = if let Some(core_root) = plan
            .managed_studio_core_stage
            .as_deref()
            .or(plan.core_stage.as_deref())
        {
            let target_dir = plugin
                .target
                .parent()
                .context("Studio plugin target has no parent")?;
            let mut command = Command::new(core_root.join("renium"));
            command
                .arg("setup")
                .arg("--repair")
                .arg("--file")
                .arg(&plugin.source);
            // An older release only puts its own native helper back in a full setup.
            if Version::parse(&plan.version)? >= Version::parse(crate::app::build::VERSION)? {
                command.arg("--dir").arg(target_dir);
            }
            _lifecycle_lock.apply_to_command(&mut command);
            let status = command
                .status()
                .context("Failed to start the updated Renium Studio setup")?;
            if !status.success() {
                bail!("Updated Renium Studio setup exited with {status}");
            }
            true
        } else {
            false
        };
        #[cfg(not(target_os = "macos"))]
        let installed_by_setup = false;
        if !installed_by_setup {
            install_bytes(&plugin.target, &bytes)?;
        }
    }
    for install in &plan.extension_installs {
        for editor in &install.editors {
            let output = child_command(&editor.cli)
                .arg("--extensions-dir")
                .arg(&editor.root)
                .arg("--install-extension")
                .arg(&install.source)
                .arg("--force")
                .output()
                .with_context(|| format!("Failed to start {}", editor.cli.display()))?;
            if output.status.success() {
                continue;
            }
            let text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            if editor_requires_restart(&text) {
                notices.push(format!(
                    "{} must be restarted before its Renium extension can update to {}; after restarting it, run `rbx upd apply --component extension`",
                    editor_display_name(&editor.cli),
                    plan.version
                ));
                continue;
            }
            let detail = text
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty() && !line.starts_with("at "))
                .unwrap_or("");
            bail!(
                "Extension installer {} exited with {}: {detail}",
                editor.cli.display(),
                output.status
            );
        }
    }
    if plan.components.contains(&UpdateComponent::Cli)
        && let Some(core_root) = plan.core_stage.as_deref()
    {
        #[cfg(windows)]
        if let Some(target_root) = managed_core_root(&plan.target) {
            install_directory(core_root, &target_root)?;
            install_windows_rbx_aliases(&target_root)?;
        } else {
            install_shared_core_files(&plan.target, core_root)?;
        }
        #[cfg(not(windows))]
        install_cli_update(&plan.target, core_root)?;
    }
    #[cfg(target_os = "macos")]
    crate::studio::native::serializer::keep_helper_of_update();
    Ok(notices)
}

fn editor_requires_restart(installer_output: &str) -> bool {
    let text = installer_output.to_ascii_lowercase();
    text.contains("restart") && text.contains("before reinstalling")
}

fn editor_display_name(cli: &Path) -> String {
    let lowered = cli.to_string_lossy().to_ascii_lowercase();
    if lowered.contains("cursor") {
        "Cursor".to_string()
    } else if lowered.contains("code") {
        "VS Code".to_string()
    } else {
        cli.display().to_string()
    }
}

fn pending_update_transaction_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("update-transaction.json"))
}

fn write_pending_update_transaction(plan: &DeferredUpdatePlan) -> Result<()> {
    let path = pending_update_transaction_path()?;
    let mut bytes = serde_json::to_vec_pretty(plan)?;
    bytes.push(b'\n');
    install_bytes(&path, &bytes)
}

fn clear_pending_update_transaction() -> Result<()> {
    let path = pending_update_transaction_path()?;
    recover_file_install(&path)?;
    if path.is_file() {
        fs::remove_file(&path).with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(())
}

fn prepared_plan_is_superseded(
    phase: &str,
    plan_version: &str,
    current_version: &str,
    latest_version: Option<&str>,
) -> bool {
    if phase != "prepared" {
        return false;
    }
    let Ok(staged) = Version::parse(plan_version) else {
        return false;
    };
    if Version::parse(current_version).is_ok_and(|current| staged <= current) {
        return true;
    }
    latest_version
        .and_then(|latest| Version::parse(latest).ok())
        .is_some_and(|latest| latest > staged)
}

fn recover_pending_update_transaction(
    lifecycle_lock: &LifecycleLock,
    manifest_source: &str,
) -> Result<Option<String>> {
    let path = pending_update_transaction_path()?;
    recover_file_install(&path)?;
    if !path.is_file() {
        return Ok(None);
    }
    let mut plan: DeferredUpdatePlan = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?,
    )
    .with_context(|| format!("Invalid update transaction journal {}", path.display()))?;
    let originals = plan
        .originals
        .as_ref()
        .context("The interrupted update has no durable original-state baseline")?;
    verify_update_originals(originals)?;
    if plan.phase == "applied" {
        clear_pending_update_transaction()?;
        if let Err(error) = fs::remove_dir_all(&plan.stage)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "[renium] warning: failed to remove completed update stage {}: {error}",
                plan.stage.display()
            );
        }
        return Ok(None);
    }
    if plan.phase == "prepared" {
        let latest = fetch_manifest(manifest_source)
            .ok()
            .filter(|manifest| verify_manifest(manifest).is_ok())
            .map(|manifest| manifest.payload.version);
        if prepared_plan_is_superseded(
            &plan.phase,
            &plan.version,
            crate::app::build::VERSION,
            latest.as_deref(),
        ) {
            clear_pending_update_transaction()?;
            if let Err(error) = fs::remove_dir_all(&plan.stage)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "[renium] warning: failed to remove superseded update stage {}: {error}",
                    plan.stage.display()
                );
            }
            return Ok(None);
        }
    }
    crate::project::workflows::stop_all_daemons_for_update()?;
    #[cfg(windows)]
    if plan_mutates_running_executable(&plan)? {
        schedule_windows_update(&plan, plan.core_stage.as_deref())?;
        return Ok(Some(plan.version));
    }
    plan.phase = "applying".to_string();
    write_pending_update_transaction(&plan)?;
    let notices = match apply_staged_update_plan(&plan, lifecycle_lock) {
        Ok(notices) => notices,
        Err(error) => {
            if let Err(rollback_error) = restore_update_originals(
                plan.originals
                    .as_ref()
                    .context("The interrupted update has no original-state baseline")?,
            ) {
                reopen_studios(&plan.studio_reopen_targets);
                return Err(error).context(format!(
                    "Interrupted update rollback was incomplete: {rollback_error:#}"
                ));
            }
            reopen_studios(&plan.studio_reopen_targets);
            clear_pending_update_transaction()?;
            return Err(error).context(format!(
                "Could not finish the interrupted Renium {} update; the original installation was restored",
                plan.version
            ));
        }
    };
    for notice in &notices {
        eprintln!("[renium] warning: {notice}");
    }
    reopen_studios(&plan.studio_reopen_targets);
    plan.phase = "applied".to_string();
    write_pending_update_transaction(&plan)?;
    clear_pending_update_transaction()?;
    if let Err(error) = fs::remove_dir_all(&plan.stage)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "[renium] warning: failed to remove recovered update stage {}: {error}",
            plan.stage.display()
        );
    }
    Ok(None)
}

#[cfg(windows)]
fn schedule_windows_update(plan: &DeferredUpdatePlan, core_root: Option<&Path>) -> Result<()> {
    use std::os::windows::process::CommandExt;

    let plan_path = plan.stage.join("update-plan.json");
    fs::write(&plan_path, serde_json::to_vec(plan)?)
        .with_context(|| format!("Failed to write {}", plan_path.display()))?;
    let helper_source = core_root.map_or(resolved_current_executable()?, |root| {
        root.join("renium.exe")
    });
    let helper = env::temp_dir().join(format!(
        "renium-update-helper-{}-{}.exe",
        std::process::id(),
        current_millis()
    ));
    fs::copy(&helper_source, &helper)
        .with_context(|| format!("Failed to create update helper {}", helper.display()))?;
    let result = deferred_update_result_path()?;
    let result_parent = result
        .parent()
        .context("Deferred update result has no parent directory")?;
    fs::create_dir_all(result_parent)?;
    let result_probe = result_parent.join(format!(
        ".update-result-probe-{}-{}",
        std::process::id(),
        current_millis()
    ));
    fs::write(&result_probe, b"probe")?;
    fs::remove_file(&result_probe)?;
    if result.is_file() {
        fs::remove_file(&result)?;
    }
    let fallback_result = helper.with_extension("result.json");
    let mut command = Command::new(&helper);
    command
        .arg("update-helper")
        .arg("--parent-pid")
        .arg(std::process::id().to_string())
        .arg("--plan")
        .arg(&plan_path)
        .arg("--result")
        .arg(&result)
        .arg("--fallback-result")
        .arg(&fallback_result)
        .arg("--transaction-id")
        .arg(&plan.transaction_id)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x08000000);
    write_pending_update_transaction(plan)?;
    let parent_start_identity = process_start_identity(std::process::id())
        .context("Could not read the update parent process start identity")?;
    let mut reservation = UpdateHelperReservation {
        transaction_id: plan.transaction_id.clone(),
        helper: helper.clone(),
        parent_pid: std::process::id(),
        parent_start_identity,
        helper_pid: None,
        helper_start_identity: None,
        phase: "reserved".to_string(),
    };
    write_update_helper_reservation(&reservation)?;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = clear_update_helper_reservation(&plan.transaction_id);
            let _ = fs::remove_file(&helper);
            return Err(error).context("Failed to schedule the Renium CLI replacement");
        }
    };
    let helper_pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(1);
    let helper_start_identity = loop {
        if let Some(identity) = process_start_identity(helper_pid) {
            break identity;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = clear_update_helper_reservation(&plan.transaction_id);
            let _ = fs::remove_file(&helper);
            bail!("Could not read the update helper process start identity");
        }
        thread::sleep(Duration::from_millis(10));
    };
    reservation.helper_pid = Some(helper_pid);
    reservation.helper_start_identity = Some(helper_start_identity);
    reservation.phase = "spawned".to_string();
    if let Err(error) = write_update_helper_reservation(&reservation) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = clear_update_helper_reservation(&plan.transaction_id);
        let _ = fs::remove_file(&helper);
        return Err(error).context("Failed to publish update helper ownership");
    }
    // Send the receipt before exiting. The helper can claim and remove
    // its reservation before the MCP host gets scheduled again.
    if env::var_os("RENIUM_MCP_UPDATE_RECEIPT").is_some() {
        println!("{}{}", MCP_RECEIPT, serde_json::to_string(&reservation)?);
    }
    Ok(())
}

#[cfg(not(windows))]
fn install_cli_update(target: &Path, core_root: &Path) -> Result<()> {
    if let Some(target_root) = managed_core_root(target) {
        install_directory(core_root, &target_root)
    } else {
        install_shared_core_files(target, core_root)
    }
}

pub fn run_update_helper(args: UpdateHelperArgs) -> Result<()> {
    let helper = env::current_exe().context("Failed to locate the update helper")?;
    let mut plan: DeferredUpdatePlan = serde_json::from_slice(
        &fs::read(&args.plan).with_context(|| format!("Failed to read {}", args.plan.display()))?,
    )
    .context("Invalid deferred update plan")?;
    if plan.transaction_id != args.transaction_id {
        bail!("The deferred update plan does not match this helper reservation");
    }
    let helper_start_identity = process_start_identity(std::process::id())
        .context("Could not read the update helper process start identity")?;
    let reservation_deadline = Instant::now() + Duration::from_secs(1);
    let mut reservation = loop {
        if let Some(reservation) = read_update_helper_reservation()? {
            if reservation.transaction_id != args.transaction_id
                || reservation.parent_pid != args.parent_pid
                || !paths_equal(&reservation.helper, &helper)
            {
                bail!("The update helper reservation belongs to a different transaction");
            }
            if reservation.helper_pid == Some(std::process::id())
                && reservation.helper_start_identity.as_ref() == Some(&helper_start_identity)
                && reservation.phase == "spawned"
            {
                break reservation;
            }
        }
        if Instant::now() >= reservation_deadline {
            bail!("The update helper reservation was not published completely");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let parent_deadline = Instant::now() + Duration::from_secs(30);
    while reservation_process_is_alive(args.parent_pid, &reservation.parent_start_identity) {
        if Instant::now() >= parent_deadline {
            bail!("The previous Renium process did not exit within 30 seconds");
        }
        thread::sleep(Duration::from_millis(50));
    }
    let lifecycle_lock = acquire_lifecycle_lock()?;
    reservation.phase = "claimed".to_string();
    write_update_helper_reservation(&reservation)?;
    let outcome = (|| -> Result<Vec<String>> {
        #[cfg(windows)]
        if plan.unattended
            && let Err(error) = auto::refuse_when_anything_runs()
        {
            let _ = clear_pending_update_transaction();
            let _ = fs::remove_dir_all(&plan.stage);
            return Err(error);
        }
        crate::project::workflows::stop_all_daemons_for_update()?;
        if let Some(target_root) = managed_core_root(&plan.target) {
            recover_core_install(&target_root)?;
        }
        #[cfg(target_os = "macos")]
        crate::studio::native::serializer::recover_studio_patch_install()?;
        verify_update_originals(
            plan.originals
                .as_ref()
                .context("The deferred update has no original-state baseline")?,
        )?;
        plan.phase = "applying".to_string();
        write_pending_update_transaction(&plan)?;
        let notices = match apply_staged_update_plan(&plan, &lifecycle_lock) {
            Ok(notices) => notices,
            Err(error) => {
                if let Err(rollback_error) = restore_update_originals(
                    plan.originals
                        .as_ref()
                        .context("The deferred update has no original-state baseline")?,
                ) {
                    reopen_studios(&plan.studio_reopen_targets);
                    return Err(error).context(format!(
                        "Deferred update rollback was incomplete: {rollback_error:#}"
                    ));
                }
                reopen_studios(&plan.studio_reopen_targets);
                return Err(error);
            }
        };
        reopen_studios(&plan.studio_reopen_targets);
        plan.phase = "applied".to_string();
        write_pending_update_transaction(&plan)?;
        clear_pending_update_transaction()?;
        Ok(notices)
    })();
    let errors = outcome
        .as_ref()
        .err()
        .map(|error| vec![format!("{error:#}")])
        .unwrap_or_default();
    let notices = outcome.as_ref().ok().cloned().unwrap_or_default();
    if outcome.is_ok()
        && let Err(error) = fs::remove_dir_all(&plan.stage)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "[renium] warning: failed to remove update stage {}: {error}",
            plan.stage.display()
        );
    }
    let record = DeferredUpdateResult {
        ok: errors.is_empty(),
        version: plan.version,
        target: plan.target,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
        helper,
        notices,
    };
    let primary_written = match write_deferred_update_result(&args.result, &record) {
        Ok(()) => true,
        Err(error) => match write_deferred_update_result(&args.fallback_result, &record) {
            // Keep the reservation as the exact address of the fallback result.
            Ok(()) => false,
            Err(fallback_error) => {
                eprintln!(
                    "[renium] warning: update completed but neither result file could be written: {error:#}; fallback: {fallback_error:#}"
                );
                false
            }
        },
    };
    if primary_written && let Err(error) = clear_update_helper_reservation(&plan.transaction_id) {
        eprintln!(
            "[renium] warning: failed to clear the completed update helper reservation: {error:#}"
        );
    }
    drop(lifecycle_lock);
    if record.ok {
        Ok(())
    } else {
        bail!(
            "{}",
            record.error.as_deref().unwrap_or("Deferred update failed")
        )
    }
}

fn fetch_artifact(artifact: &UpdateArtifact, stage: &Path, file_name: &str) -> Result<Vec<u8>> {
    let bytes = if artifact.url.starts_with("https://") {
        download(&artifact.url, file_name)?
    } else {
        bail!("Update artifacts must use HTTPS");
    };
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(&artifact.sha256) {
        bail!(
            "{} has SHA-256 {}, expected {}",
            artifact.url,
            actual,
            artifact.sha256
        );
    }
    let file = stage.join(file_name);
    fs::write(&file, &bytes).with_context(|| format!("Failed to write {}", file.display()))?;
    Ok(bytes)
}

fn download(url: &str, file_name: &str) -> Result<Vec<u8>> {
    let path = env::temp_dir().join(format!("renium-{}-{}", std::process::id(), file_name));
    let result = crate::system::tools::download_to_file(url, &path).and_then(|_| {
        fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))
    });
    let _ = fs::remove_file(path);
    result
}

pub(crate) fn install_bytes(target: &Path, bytes: &[u8]) -> Result<()> {
    recover_file_install(target)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = target
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("renium");
    let temporary = target.with_file_name(format!(".{name}.{}.new", std::process::id()));
    let backup = target.with_file_name(format!(".{name}.previous"));
    let written = fs::File::create(&temporary).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("Failed to write {}", target.display()));
    }
    #[cfg(unix)]
    preserve_executable_permissions(target, &temporary)?;
    let had_target = target.exists();
    if had_target {
        if backup.exists() {
            fs::remove_file(&backup)?;
        }
        fs::rename(target, &backup)
            .with_context(|| format!("Failed to stage {}", target.display()))?;
    }
    if let Err(error) = fs::rename(&temporary, target) {
        let rollback = had_target.then(|| {
            fs::rename(&backup, target).with_context(|| {
                format!(
                    "Failed to restore {} from {}",
                    target.display(),
                    backup.display()
                )
            })
        });
        let _ = fs::remove_file(&temporary);
        return Err(error)
            .with_context(|| format!("Failed to install {}", target.display()))
            .context(rollback.and_then(Result::err).map_or_else(
                || "The previous file was restored".to_string(),
                |error| format!("Rollback failed: {error:#}"),
            ));
    }
    if backup.exists()
        && let Err(error) = fs::remove_file(&backup)
    {
        eprintln!(
            "[renium] warning: failed to remove update backup {}: {error}",
            backup.display()
        );
    }
    Ok(())
}

fn recover_file_install(target: &Path) -> Result<()> {
    let Some(parent) = target.parent() else {
        return Ok(());
    };
    let name = target
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("renium");
    let backup = target.with_file_name(format!(".{name}.previous"));
    if target.exists() {
        if backup.is_file() {
            fs::remove_file(&backup)
                .with_context(|| format!("Failed to remove {}", backup.display()))?;
        }
    } else if backup.is_file() {
        fs::rename(&backup, target).with_context(|| {
            format!(
                "Failed to restore {} from {}",
                target.display(),
                backup.display()
            )
        })?;
    }
    if parent.is_dir() {
        let prefix = format!(".{name}.");
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry.file_name().to_str().is_some_and(|entry_name| {
                    entry_name.starts_with(&prefix) && entry_name.ends_with(".new")
                })
            {
                fs::remove_file(entry.path())
                    .with_context(|| format!("Failed to remove {}", entry.path().display()))?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn preserve_executable_permissions(target: &Path, temporary: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(target)
        .map(|metadata| metadata.permissions().mode())
        .unwrap_or(0o755);
    fs::set_permissions(temporary, fs::Permissions::from_mode(mode))
        .with_context(|| format!("Failed to set permissions on {}", temporary.display()))
}

fn platform_key() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}

/// Whether the running CLI is the copy an editor extension carries: an update
/// installs a new copy beside it, which the editor runs after a restart.
fn runs_from_an_editor_extension() -> bool {
    resolved_current_executable().is_ok_and(|path| cli_is_extension_owned(&path))
}

/// The tool manager that installed the program at `path`, with the file in which
/// a project names the version of its tools.
fn tool_manager_of(path: &Path) -> Option<(&'static str, &'static str)> {
    // `ROKIT_ROOT` and `AFTMAN_ROOT` put this folder anywhere; only Aftman
    // lists in it what it installed.
    let storage = path
        .ancestors()
        .find(|folder| folder.file_name() == Some(OsStr::new("tool-storage")));
    if let Some(storage) = storage {
        return Some(if storage.join("installed.txt").is_file() {
            ("Aftman", "aftman.toml")
        } else {
            ("Rokit", "rokit.toml")
        });
    }
    let path = path.to_string_lossy().replace('\\', "/");
    [
        ("/.foreman/tools/", "Foreman", "foreman.toml"),
        ("/mise/installs/", "mise", "mise.toml"),
    ]
    .into_iter()
    .find(|(folder, ..)| path.contains(folder))
    .map(|(_, manager, file)| (manager, file))
}

/// The tool manager that installed the running Renium, as `tool_manager_of`
/// tells it.
pub(crate) fn tool_manager() -> Option<(&'static str, &'static str)> {
    tool_manager_of(&resolved_current_executable().ok()?)
}

/// How the running Renium is brought to another version.
pub(crate) fn how_to_update() -> String {
    match tool_manager() {
        Some((manager, file)) => {
            format!("{manager} installed this Renium: name the new version in {file}")
        }
        None if runs_from_an_editor_extension() => {
            "run `rbx upd apply`, restart the editor whose Renium extension this is".to_string()
        }
        None => "run `rbx upd apply`".to_string(),
    }
}

fn cli_is_extension_owned(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    normalized.split("/extensions/").skip(1).any(|suffix| {
        suffix.split_once('/').is_some_and(|(extension, path)| {
            (extension == "local.renium" || extension.starts_with("local.renium-"))
                && path.starts_with("bin/")
        })
    })
}

pub(crate) fn user_data_dir() -> Result<PathBuf> {
    if cfg!(windows) {
        return Ok(
            PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
                .join("Renium"),
        );
    }
    if cfg!(target_os = "macos") {
        return Ok(
            PathBuf::from(env::var_os("HOME").context("HOME is not set")?)
                .join("Library/Application Support/Renium"),
        );
    }
    if let Some(base) = env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(base).join("renium"));
    }
    Ok(PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".local/share/renium"))
}

fn physical_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(value) => normalized.push(value),
        }
    }
    let mut existing = normalized.as_path();
    let mut suffix = Vec::<OsString>::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .with_context(|| format!("Could not resolve {}", path.display()))?;
        suffix.push(name.to_os_string());
        existing = existing
            .parent()
            .with_context(|| format!("Could not resolve {}", path.display()))?;
    }
    let mut resolved = fs::canonicalize(existing)
        .with_context(|| format!("Could not resolve {}", existing.display()))?;
    for component in suffix.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn paths_overlap_physically(left: &Path, right: &Path) -> Result<bool> {
    let left = physical_path(left)?;
    let right = physical_path(right)?;
    Ok(paths_equal(&left, &right) || left.starts_with(&right) || right.starts_with(&left))
}

/// Where stands what has to outlive updates: on Linux the data folder is the
/// install, which an update replaces.
pub(crate) fn lifecycle_state_dir() -> Result<PathBuf> {
    if cfg!(windows) || cfg!(target_os = "macos") {
        return user_data_dir();
    }
    let state = if let Some(base) = env::var_os("XDG_STATE_HOME") {
        PathBuf::from(base).join("renium")
    } else {
        PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".local/state/renium")
    };
    static FOUND: Mutex<Option<[PathBuf; 3]>> = Mutex::new(None);
    let data = user_data_dir()?;
    let mut found = FOUND.lock_recover();
    if let Some([for_state, for_data, place]) = &*found
        && (for_state, for_data) == (&state, &data)
    {
        return Ok(place.clone());
    }
    let place = if paths_overlap_physically(&state, &data)? {
        let name = data.file_name().and_then(OsStr::to_str).unwrap_or("renium");
        data.with_file_name(format!("{name}.lifecycle"))
    } else {
        state.clone()
    };
    *found = Some([state, data, place.clone()]);
    Ok(place)
}

fn lifecycle_lock_dir() -> Result<PathBuf> {
    if cfg!(windows) || cfg!(target_os = "macos") {
        return user_data_dir();
    }
    let lock = if let Some(base) = env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(base).join("renium")
    } else {
        PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".config/renium")
    };
    let data = user_data_dir()?;
    if paths_overlap_physically(&lock, &data)? {
        return lifecycle_state_dir();
    }
    Ok(lock)
}

fn deferred_update_result_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("update-result.json"))
}

fn write_deferred_update_result(path: &Path, result: &DeferredUpdateResult) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(result)?;
    bytes.push(b'\n');
    install_bytes(path, &bytes)
}

#[cfg(windows)]
const MCP_RECEIPT: &str = "\x1eRENIUM_MCP_UPDATE:";

/// The CLI must exit before its helper can swap the installation. Keep
/// the MCP call open until its own helper has finished, so the next step
/// starts a fresh worker and can never fall into the middle of the swap.
#[cfg(windows)]
pub(super) fn finish_mcp_update(parent_pid: u32, text: &mut String) -> Result<()> {
    let Some(receipt) = text.lines().find_map(|line| line.strip_prefix(MCP_RECEIPT)) else {
        return Ok(());
    };
    let reservation: UpdateHelperReservation = serde_json::from_str(receipt)?;
    anyhow::ensure!(
        reservation.parent_pid == parent_pid,
        "Unexpected update receipt"
    );
    *text = text
        .lines()
        .filter(|line| !line.starts_with(MCP_RECEIPT))
        .collect::<Vec<_>>()
        .join("\n");
    if let (Some(pid), Some(identity)) =
        (reservation.helper_pid, &reservation.helper_start_identity)
    {
        let started = Instant::now();
        while reservation_process_is_alive(pid, identity) {
            anyhow::ensure!(
                started.elapsed() < Duration::from_secs(900),
                "Update helper is still running. Let it finish before using Renium."
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
    let bytes = fs::read(deferred_update_result_path()?)
        .or_else(|_| fs::read(reservation.helper.with_extension("result.json")))
        .context("No update result. Run rbx upd check before retrying")?;
    let result: DeferredUpdateResult = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        result.helper == reservation.helper,
        "Update result belongs to another installation. Run rbx upd check."
    );
    anyhow::ensure!(
        result.ok,
        "Update failed: {}",
        result.error.as_deref().unwrap_or("run rbx upd check")
    );
    if let Ok(serde_json::Value::Object(mut object)) = serde_json::from_str(text) {
        if let Some(applied) = object.remove("scheduled") {
            object.insert("applied".into(), applied);
        }
        object.remove("recoveryScheduled");
        object.insert("restartRequired".into(), json!(false));
        object.insert("notices".into(), json!(result.notices));
        *text = serde_json::to_string(&object)?;
    } else {
        *text = format!(
            "Updated to {}. New commands use the installed CLI. Reconnect MCP to refresh the tool schema.",
            result.version
        );
        for notice in result.notices {
            text.push('\n');
            text.push_str(&notice);
        }
    }
    Ok(())
}

pub(crate) fn report_pending_update_result() {
    let Ok(primary) = deferred_update_result_path() else {
        return;
    };
    let Ok(current) = resolved_current_executable() else {
        return;
    };
    let reservation = read_update_helper_reservation().ok().flatten();
    let temp = env::temp_dir();
    let Some((path, result)) =
        pending_update_result(&primary, &current, &temp, reservation.as_ref())
    else {
        return;
    };
    let _ = fs::remove_file(&path);
    if let Some(reservation) =
        reservation.filter(|reservation| paths_equal(&reservation.helper, &result.helper))
    {
        let _ = clear_update_helper_reservation(&reservation.transaction_id);
    }
    if owned_update_helper(&result.helper, &temp)
        && let Err(error) = fs::remove_file(&result.helper)
        && can_emit_stderr_advice()
    {
        eprintln!(
            "[renium] warning: failed to remove update helper {}: {error}",
            result.helper.display()
        );
    }
    if can_emit_stderr_advice() {
        if result.ok {
            eprintln!(
                "[renium] Renium {} finished updating {}",
                result.version,
                result.target.display()
            );
            for notice in &result.notices {
                eprintln!("[renium] warning: {notice}");
            }
        } else {
            eprintln!(
                "[renium] Renium {} update failed for {}: {}",
                result.version,
                result.target.display(),
                result.error.as_deref().unwrap_or("unknown error")
            );
        }
    }
}

fn owned_update_helper(helper: &Path, temp: &Path) -> bool {
    helper
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with("renium-update-helper-") && name.ends_with(".exe"))
        && fs::canonicalize(helper)
            .ok()
            .zip(fs::canonicalize(temp).ok())
            .is_some_and(|(helper, temp)| {
                helper
                    .parent()
                    .is_some_and(|parent| paths_equal(parent, &temp))
            })
}

fn pending_update_result(
    primary: &Path,
    current: &Path,
    temp: &Path,
    reservation: Option<&UpdateHelperReservation>,
) -> Option<(PathBuf, DeferredUpdateResult)> {
    let current = fs::canonicalize(current).ok()?;
    let read = |path: &Path| {
        let result: DeferredUpdateResult = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        paths_equal(&fs::canonicalize(&result.target).ok()?, &current)
            .then(|| (path.to_path_buf(), result))
    };
    if let Some(result) = read(primary) {
        return Some(result);
    }
    if let Some(reservation) = reservation {
        return read(&reservation.helper.with_extension("result.json"));
    }
    // Older helpers removed their reservation even when only the temp result was
    // written. Recover those once, never enumerate user TEMP on each CLI command.
    let migrated = primary.with_file_name("legacy-update-results-indexed");
    if migrated.is_file() {
        return None;
    }
    let mut fallbacks = fs::read_dir(temp)
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    name.starts_with("renium-update-helper-") && name.ends_with(".result.json")
                })
        })
        .collect::<Vec<_>>();
    fallbacks.sort_by_key(|path| {
        std::cmp::Reverse(
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok(),
        )
    });
    for path in fallbacks {
        if let Some(result) = read(&path) {
            return Some(result);
        }
        if fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(7 * 24 * 60 * 60))
        {
            let _ = fs::remove_file(path);
        }
    }
    let _ = fs::write(migrated, b"");
    None
}

/// The command of each editor and the folder in the home folder that holds its
/// extensions.
const EDITORS: [(&str, &str); 6] = [
    ("cursor", ".cursor/extensions"),
    ("code", ".vscode/extensions"),
    ("code-insiders", ".vscode-insiders/extensions"),
    ("windsurf", ".windsurf/extensions"),
    ("codium", ".vscode-oss/extensions"),
    ("code-server", ".local/share/code-server/extensions"),
];

fn editor_kind_from_extension_root(root: &Path) -> Option<&'static str> {
    let normalized = root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    EDITORS
        .iter()
        .find(|(_, folder)| normalized.ends_with(&format!("/{folder}")))
        .map(|(kind, _)| *kind)
}

fn editor_kind_from_cli(path: &Path) -> Option<&'static str> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)?
        .trim_end_matches(".cmd")
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    EDITORS
        .iter()
        .find(|(kind, _)| *kind == name)
        .map(|(kind, _)| *kind)
}

/// False only where both are known and belong to different editors: every
/// editor installs into the folder it is given.
fn editor_manages(root: &Path, cli: &Path) -> bool {
    editor_kind_from_extension_root(root)
        .zip(editor_kind_from_cli(cli))
        .is_none_or(|(root, cli)| root == cli)
}

/// Where the installers find the command of an editor that is not on PATH.
fn editor_folders() -> Vec<PathBuf> {
    let (roots, folders): (_, &[&str]) = if cfg!(windows) {
        let root = |name| env::var_os(name).map(PathBuf::from);
        let programs = root("LOCALAPPDATA").map(|root| root.join("Programs"));
        (
            [programs, root("ProgramFiles"), root("ProgramFiles(x86)")],
            &[
                r"cursor\resources\app\bin",
                r"Microsoft VS Code\bin",
                r"Microsoft VS Code Insiders\bin",
                r"Windsurf\bin",
            ],
        )
    } else if cfg!(target_os = "macos") {
        let own = home_directory().map(|home| home.join("Applications"));
        (
            [Some("/Applications".into()), own, None],
            &[
                "Cursor.app/Contents/Resources/app/bin",
                "Visual Studio Code.app/Contents/Resources/app/bin",
                "Visual Studio Code - Insiders.app/Contents/Resources/app/bin",
                "Windsurf.app/Contents/Resources/app/bin",
                "VSCodium.app/Contents/Resources/app/bin",
            ],
        )
    } else {
        return Vec::new();
    };
    let roots = roots.into_iter().flatten();
    roots
        .flat_map(|root| folders.iter().map(move |folder| root.join(folder)))
        .collect()
}

fn find_editor_clis() -> Vec<PathBuf> {
    let suffixes: &[&str] = if cfg!(windows) {
        &[".cmd", ".exe"]
    } else {
        &[""]
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    // Of two commands of one editor the later counts.
    for directory in editor_folders().into_iter().chain(env::split_paths(&path)) {
        for suffix in suffixes {
            for (kind, _) in EDITORS {
                let candidate = directory.join(format!("{kind}{suffix}"));
                if candidate.is_file() {
                    let key = fs::canonicalize(&candidate)
                        .unwrap_or_else(|_| candidate.clone())
                        .to_string_lossy()
                        .replace('\\', "/")
                        .to_ascii_lowercase();
                    if seen.insert(key) {
                        result.push(candidate);
                    }
                }
            }
        }
    }
    result
}

fn find_installed_extension_editors() -> Result<Vec<EditorExtensionInstall>> {
    let installed = extension_roots()
        .into_iter()
        .filter(|root| has_renium_extension(root))
        .collect::<Vec<_>>();
    if installed.is_empty() {
        bail!("No installed Renium editor extension was found");
    }
    let available = find_editor_clis()
        .into_iter()
        .filter_map(|path| editor_kind_from_cli(&path).map(|kind| (kind, path)))
        .collect::<BTreeMap<_, _>>();
    let explicit_cli = env::var_os("RENIUM_EDITOR_CLI")
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let mut result = Vec::new();
    for root in installed {
        let cli = editor_kind_from_extension_root(&root)
            .and_then(|kind| available.get(kind))
            .or_else(|| {
                explicit_cli
                    .as_ref()
                    .filter(|cli| editor_manages(&root, cli))
            })
            .cloned()
            .with_context(|| {
                format!(
                    "No editor command was found that can update the Renium extension in {}. Run `Renium: Check for Updates` in that editor, or set RENIUM_EDITOR_CLI to its command",
                    root.display()
                )
            })?;
        result.push(EditorExtensionInstall { cli, root });
    }
    Ok(result)
}

fn selected_extension_editor(root: &Path, cli: &Path) -> Result<EditorExtensionInstall> {
    if !has_renium_extension(root) {
        bail!(
            "No installed Renium editor extension was found in {}",
            root.display()
        );
    }
    if !cli.is_file() {
        bail!("Editor CLI does not exist: {}", cli.display());
    }
    if !editor_manages(root, cli) {
        bail!(
            "Editor CLI {} does not manage {}",
            cli.display(),
            root.display()
        );
    }
    Ok(EditorExtensionInstall {
        cli: cli.to_path_buf(),
        root: root.to_path_buf(),
    })
}

fn editor_platform(editor: &EditorExtensionInstall) -> Result<String> {
    let output = child_command(&editor.cli)
        .arg("--version")
        .output()
        .with_context(|| format!("Failed to inspect {}", editor.cli.display()))?;
    if !output.status.success() {
        bail!(
            "{} --version exited with {}",
            editor.cli.display(),
            output.status
        );
    }
    let mut architecture = None;
    for text in [
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    ] {
        for token in
            text.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        {
            let found = if ["x64", "x86_64", "amd64"]
                .iter()
                .any(|value| token.eq_ignore_ascii_case(value))
            {
                Some("x86_64")
            } else if ["arm64", "aarch64"]
                .iter()
                .any(|value| token.eq_ignore_ascii_case(value))
            {
                Some("aarch64")
            } else {
                None
            };
            if let Some(found) = found {
                if architecture.is_some_and(|current| current != found) {
                    bail!(
                        "{} reported multiple supported architectures from --version",
                        editor.cli.display()
                    );
                }
                architecture = Some(found);
            }
        }
    }
    // code-server names none; it runs on this system's own.
    let architecture = architecture.unwrap_or(env::consts::ARCH);
    Ok(format!("{}-{architecture}", env::consts::OS))
}

fn group_editor_installs_by_platform(
    editors: &[EditorExtensionInstall],
) -> Result<BTreeMap<String, Vec<EditorExtensionInstall>>> {
    let mut groups = BTreeMap::<String, Vec<EditorExtensionInstall>>::new();
    let mut platforms = HashMap::<PathBuf, String>::new();
    for editor in editors {
        let platform = if let Some(platform) = platforms.get(&editor.cli) {
            platform.clone()
        } else {
            let platform = editor_platform(editor)?;
            platforms.insert(editor.cli.clone(), platform.clone());
            platform
        };
        groups.entry(platform).or_default().push(editor.clone());
    }
    Ok(groups)
}

#[cfg(test)]
mod result_tests {
    use super::*;

    #[test]
    fn a_tool_managers_program_is_known_wherever_its_folder_lies() {
        let root = crate::tests::support::temp_dir("tool-managers");
        let program = |home: &str, folder: &str| root.join(home).join(folder).join("renium");
        let rokit = "tool-storage/superwheat/renium/0.7.9";
        let aftman = "tool-storage/Superwheat/renium/0.7.9";
        for home in [".aftman", "tools-a"] {
            let folder = root.join(home).join("tool-storage");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("installed.txt"), "").unwrap();
        }
        for (path, file) in [
            (program(".rokit", rokit), Some("rokit.toml")),
            (program("tools-r", rokit), Some("rokit.toml")),
            (program(".aftman", aftman), Some("aftman.toml")),
            (program("tools-a", aftman), Some("aftman.toml")),
            (
                program(".local/share/mise/installs", "renium/0.7.9"),
                Some("mise.toml"),
            ),
            (program(".local/share", "renium"), None),
        ] {
            let found = tool_manager_of(&path).map(|(_, file)| file);
            assert_eq!(found, file, "{}", path.display());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_program_in_its_place_is_the_installed_one() {
        let root = crate::tests::support::temp_dir("installed-program");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let program = |folder: &str| {
            root.join(folder)
                .join("renium")
                .with_extension(env::consts::EXE_EXTENSION)
        };
        let commands = program("home/.renium/bin");
        let command = commands
            .with_file_name("rbx")
            .with_extension(env::consts::EXE_EXTENSION);
        for path in [
            &program("core"),
            &program("unpacked"),
            &commands,
            &program("path"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        for path in [program("core"), program("unpacked")] {
            fs::write(path, "the same bytes").unwrap();
        }
        #[cfg(unix)]
        let places = {
            for link in [&commands, &program("path")] {
                std::os::unix::fs::symlink(program("core"), link).unwrap();
            }
            [program("core"), commands.clone(), program("path")]
        };
        #[cfg(windows)]
        let places = {
            fs::hard_link(program("core"), &command).unwrap();
            [program("core"), command.clone()]
        };
        let folders = |core: &str| [root.join(core), commands.parent().unwrap().into()].map(Some);
        for place in places {
            assert!(
                is_installed_program(&place, folders("core")),
                "{}",
                place.display()
            );
        }
        #[cfg(unix)]
        assert!(
            is_installed_program(&program("core"), folders("moved")),
            "XDG_DATA_HOME differs from the one it was installed with"
        );
        for copy in [program("unpacked"), command.with_file_name("rbx.old")] {
            assert!(
                !is_installed_program(&copy, folders("core")),
                "{}",
                copy.display()
            );
        }
        assert!(!is_installed_program(&program("core"), [None, None]));
        let extension = program("extensions/local.renium-0.8.0/bin/linux-x64");
        assert!(is_installed_program(
            &extension,
            [Some(root.join("gone")), None]
        ));
        assert!(!is_installed_program(&extension, folders("core")));
    }

    #[test]
    fn a_new_program_folder_waits_for_a_program_that_reads_it() {
        let root = crate::tests::support::temp_dir("held-program");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let [installed, new] = ["installed", "new"].map(|name| {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("program"), name).unwrap();
            root.join(name)
        });
        let held = fs::File::open(new.join("program")).unwrap();
        let reader = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        let replaced = replace_core_directory(&installed, &new);
        reader.join().unwrap();
        replaced.unwrap();
        assert_eq!(
            fs::read_to_string(installed.join("program")).unwrap(),
            "new"
        );
    }

    #[test]
    fn update_results_use_exact_paths_and_recover_legacy_helpers_once() {
        let root = crate::tests::support::temp_dir("update-results");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let state = root.join("state");
        let temp = root.join("temp");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&temp).unwrap();
        let current = root.join("rbx.exe");
        fs::write(&current, b"test").unwrap();
        let primary = state.join("update-result.json");
        let record = DeferredUpdateResult {
            ok: true,
            version: "test".into(),
            target: current.clone(),
            error: None,
            helper: temp.join("renium-update-helper-1-2.exe"),
            notices: Vec::new(),
        };
        fs::write(&record.helper, b"helper").unwrap();
        assert!(owned_update_helper(&record.helper, &temp));
        assert!(!owned_update_helper(&current, &temp));
        let outside = root.join("renium-update-helper-outside.exe");
        fs::write(&outside, b"keep").unwrap();
        assert!(!owned_update_helper(&outside, &temp));
        write_deferred_update_result(&primary, &record).unwrap();
        assert_eq!(
            pending_update_result(&primary, &current, &root.join("unreadable-temp"), None)
                .unwrap()
                .0,
            primary
        );
        fs::remove_file(&primary).unwrap();
        let fallback = record.helper.with_extension("result.json");
        write_deferred_update_result(&fallback, &record).unwrap();
        assert_eq!(
            pending_update_result(&primary, &current, &temp, None)
                .unwrap()
                .0,
            fallback
        );
        fs::remove_file(&fallback).unwrap();
        assert!(pending_update_result(&primary, &current, &temp, None).is_none());
        assert!(state.join("legacy-update-results-indexed").is_file());
        write_deferred_update_result(&fallback, &record).unwrap();
        assert!(pending_update_result(&primary, &current, &temp, None).is_none());
        let reservation = UpdateHelperReservation {
            transaction_id: "test".into(),
            helper: record.helper.clone(),
            parent_pid: 1,
            parent_start_identity: "test".into(),
            helper_pid: None,
            helper_start_identity: None,
            phase: "claimed".into(),
        };
        assert_eq!(
            pending_update_result(&primary, &current, &temp, Some(&reservation))
                .unwrap()
                .0,
            fallback
        );
        let foreign = root.join("foreign.exe");
        fs::write(&foreign, b"other").unwrap();
        assert!(pending_update_result(&primary, &foreign, &temp, Some(&reservation)).is_none());
    }

    #[test]
    fn a_daemon_starts_beside_no_install_but_its_own() {
        let root = crate::tests::support::temp_dir("lifecycle-lock");
        assert!(!install_runs(&root, None));
        let own = std::process::id();
        let holder = |start: &str| format!("{own}\t{start}\t1");
        let install = holder(&process_start_identity(own).unwrap());
        for (held, ours, runs) in [
            (&install, None, true),
            (&install, Some("7\tx\t1"), true),
            (&install, Some(install.as_str()), false),
            (&holder("ended"), None, false),
        ] {
            fs::write(root.join("lifecycle.lock"), held).unwrap();
            assert_eq!(install_runs(&root, ours), runs, "{held} {ours:?}");
        }
    }

    #[test]
    fn a_helper_reads_its_reservation_while_the_update_writes_it() {
        let root = crate::tests::support::temp_dir("update-reservation");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let path = root.join("update-helper-reservation.json");
        let mut reservation = UpdateHelperReservation {
            transaction_id: "test".into(),
            helper: root.join("helper"),
            parent_pid: 1,
            parent_start_identity: "test".into(),
            helper_pid: None,
            helper_start_identity: None,
            phase: "reserved".into(),
        };
        write_helper_reservation(&path, &reservation).unwrap();
        let written = AtomicBool::new(false);
        thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while !written.load(Ordering::Relaxed) {
                        helper_reservation_in(&path).unwrap();
                        thread::sleep(Duration::from_millis(1));
                    }
                });
            }
            let wrote = (0..30).try_for_each(|pid| {
                reservation.helper_pid = Some(pid);
                write_helper_reservation(&path, &reservation)
            });
            written.store(true, Ordering::Relaxed);
            wrote.unwrap();
        });
        let left = helper_reservation_in(&path).unwrap().unwrap();
        assert_eq!(left.helper_pid, Some(29));
    }

    /// Without room for a copy, what is removed first is gone.
    #[test]
    fn going_back_leaves_alone_what_the_update_had_not_replaced() {
        let root = crate::tests::support::temp_dir("update-restore");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let (program, guides) = (root.join("bin/renium"), root.join("bin/guides"));
        fs::create_dir_all(&guides).unwrap();
        fs::write(&program, "old").unwrap();
        fs::write(guides.join("sync.md"), "old").unwrap();
        let backups = [&program, &guides]
            .map(|path| {
                snapshot_path(
                    path,
                    &root.join("originals").join(path.file_name().unwrap()),
                )
            })
            .map(Result::unwrap);
        let made = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let before = [made(&program), made(&guides.join("sync.md"))];
        backups
            .iter()
            .for_each(|backup| restore_path_backup(backup).unwrap());
        assert_eq!([made(&program), made(&guides.join("sync.md"))], before);

        fs::write(&program, "new").unwrap();
        fs::write(guides.join("new.md"), "new").unwrap();
        backups
            .iter()
            .for_each(|backup| restore_path_backup(backup).unwrap());
        assert_eq!(fs::read(&program).unwrap(), b"old");
        assert!(guides.join("sync.md").is_file() && !guides.join("new.md").exists());
        assert_eq!(fs::read_dir(root.join("bin")).unwrap().count(), 2);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn an_update_finds_an_editor_where_the_installer_does() {
        let folders = editor_folders();
        let named: Vec<&str> = if cfg!(windows) {
            let installer = include_str!("../../package/install.ps1").lines();
            installer
                .filter_map(|line| line.split_once('}')?.1.rsplit_once('\\'))
                .filter(|(folder, file)| folder.ends_with(r"\bin") && file.ends_with(".cmd\""))
                .map(|(folder, _)| {
                    folder
                        .trim_start_matches(r"\Programs")
                        .trim_start_matches('\\')
                })
                .collect()
        } else {
            let installer = include_str!("../../package/install.sh").split("app_name=\"");
            installer
                .skip(1)
                .filter_map(|rest| Some(rest.split_once('"')?.0))
                .collect()
        };
        assert!(named.len() >= 5, "{named:?}");
        for name in named {
            let known = folders
                .iter()
                .any(|folder| folder.to_string_lossy().contains(name));
            assert!(known, "{name}: {folders:?}");
        }
    }

    #[test]
    fn an_extension_folder_takes_its_own_editor_or_one_nobody_knows() {
        for (folder, cli, manages) in [
            (".vscode/extensions", "code", true),
            (".vscode/extensions", "cursor.cmd", false),
            (".vscode-oss/extensions", "codium", true),
            (".vscode-oss/extensions", "code-oss", true),
            (".vscode-server/extensions", "code-server", true),
            (".local/share/code-server/extensions", "code-server", true),
        ] {
            let root = Path::new("/home/user").join(folder);
            assert_eq!(editor_manages(&root, Path::new(cli)), manages, "{folder}");
        }
    }

    #[test]
    fn prepared_update_plan_is_superseded_by_newer_or_current_version() {
        assert!(prepared_plan_is_superseded(
            "prepared",
            "0.6.12",
            "0.6.11",
            Some("0.6.14")
        ));
        assert!(prepared_plan_is_superseded(
            "prepared", "0.6.12", "0.6.12", None
        ));
        assert!(prepared_plan_is_superseded(
            "prepared", "0.6.12", "0.6.14", None
        ));
        assert!(!prepared_plan_is_superseded(
            "applying",
            "0.6.12",
            "0.6.11",
            Some("0.6.14")
        ));
        assert!(!prepared_plan_is_superseded(
            "prepared",
            "0.6.14",
            "0.6.12",
            Some("0.6.14")
        ));
        assert!(!prepared_plan_is_superseded(
            "prepared", "0.6.14", "0.6.12", None
        ));
    }

    #[test]
    fn start_identities_collapse_the_padding_ps_adds_to_single_digit_days() {
        assert_eq!(
            normalized_start_identity(
                "Fri Nov  6 21:03:25 2026
"
            )
            .as_deref(),
            Some("Fri Nov 6 21:03:25 2026")
        );
        assert_eq!(
            normalized_start_identity("Wed Nov 12 09:00:00 2026").as_deref(),
            Some("Wed Nov 12 09:00:00 2026")
        );
        assert_eq!(
            normalized_start_identity(
                " 
"
            ),
            None
        );
    }
}

#[cfg(test)]
mod minimum_version_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn manifest(
        release: &str,
        minimum: &str,
        signed: &str,
        key: &SigningKey,
    ) -> SignedUpdateManifest {
        SignedUpdateManifest {
            payload: UpdatePayload {
                schema_version: 1,
                version: release.to_string(),
                components: BTreeMap::new(),
            },
            signature: String::new(),
            minimum_version: Some(minimum.to_string()),
            minimum_version_signature: Some(base64::encode(
                key.sign(format!("{MINIMUM_VERSION_DOMAIN}{signed}").as_bytes())
                    .to_bytes(),
            )),
        }
    }

    #[test]
    fn a_minimum_version_counts_only_when_signed_and_not_above_its_release() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = base64::encode(key.verifying_key().to_bytes());
        let read = |manifest: &SignedUpdateManifest| {
            minimum_version_verified(manifest, |bytes, signature| {
                verify_signed_bytes_with_key(bytes, signature, &public)
            })
            .map(|version| version.to_string())
        };
        assert_eq!(
            read(&manifest("1.4.0", "1.3.2", "1.3.2", &key)).as_deref(),
            Some("1.3.2")
        );
        assert_eq!(
            read(&manifest("1.4.0", "1.4.0", "1.4.0", &key)).as_deref(),
            Some("1.4.0")
        );
        assert_eq!(read(&manifest("1.4.0", "1.4.1", "1.4.1", &key)), None);
        assert_eq!(read(&manifest("1.4.0", "1.3.9", "1.3.2", &key)), None);
        let foreign = SigningKey::from_bytes(&[8; 32]);
        assert_eq!(read(&manifest("1.4.0", "1.3.2", "1.3.2", &foreign)), None);
        let mut unsigned = manifest("1.4.0", "1.3.2", "1.3.2", &key);
        unsigned.minimum_version_signature = None;
        assert_eq!(read(&unsigned), None);
    }

    #[test]
    fn a_manifest_without_a_minimum_version_reads_and_writes_as_before() {
        let text =
            r#"{"payload":{"schemaVersion":1,"version":"1.4.0","components":{}},"signature":"s"}"#;
        let manifest: SignedUpdateManifest = serde_json::from_str(text).unwrap();
        assert!(manifest.minimum_version.is_none());
        assert_eq!(serde_json::to_string(&manifest).unwrap(), text);
        let rows: UpdatePayload = serde_json::from_str(
            r#"{"schemaVersion":1,"version":"1.4.0","components":{"linux-x86_64":{"cli":null,"plugin":null,"extension":null},"windows-x86_64":{"cli":null,"plugin":{"url":"u","sha256":"h"},"extension":null}}}"#,
        )
        .unwrap();
        let plugin = rows.artifacts("linux-x86_64").unwrap().plugin;
        assert_eq!(plugin.map(|plugin| plugin.url).as_deref(), Some("u"));
        assert!(rows.artifacts("linux-riscv64").is_err());
        let with: SignedUpdateManifest = serde_json::from_str(
            r#"{"payload":{"schemaVersion":1,"version":"1.4.0","components":{}},"signature":"s","minimumVersion":"1.3.2","minimumVersionSignature":"m"}"#,
        )
        .unwrap();
        assert_eq!(with.minimum_version.as_deref(), Some("1.3.2"));
        assert_eq!(
            serde_json::to_string(&with.payload).unwrap(),
            serde_json::to_string(&manifest.payload).unwrap()
        );
    }
}
