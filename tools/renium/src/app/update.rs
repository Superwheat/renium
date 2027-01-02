use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Cursor, IsTerminal, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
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

use crate::app::timing::current_millis;
use crate::system::LockRecover;
use crate::system::files::{
    atomic_write_file, count_as, home_directory, read_file_if_present, resolved_current_executable,
    sha256_hex,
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
const PROGRAM: &str = if cfg!(windows) {
    "renium.exe"
} else {
    "renium"
};
const AGENT_INSTRUCTIONS_FILE: &str = "renium-agents.md";
const AGENT_GUIDES_DIRECTORY: &str = "renium-guides";
const UPDATE_NOTICE_INTERVAL_MS: u128 = 60 * 60 * 1000;
static UPDATE_NOTICE_PRINTED: AtomicBool = AtomicBool::new(false);

#[path = "update/auto.rs"]
mod auto;
#[path = "update/check.rs"]
mod check;
#[path = "update/swap.rs"]
mod swap;

pub(crate) use auto::{END_WHEN_SERVED, NO_STUDIO, install_when_idle, other_processes, subcommand};

#[derive(Args)]
pub struct UpdateArgs {
    #[command(subcommand)]
    pub command: Option<UpdateCommand>,
}

#[derive(Subcommand)]
pub enum UpdateCommand {
    /// Tell whether a newer release is out.
    Check(UpdateCheckArgs),
    /// Install the newest release, once no Play is running.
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

const MANIFEST_HELP: &str = "The signed file that describes the release, by address or path";

#[derive(Args)]
pub struct UpdateCheckArgs {
    #[arg(long, default_value = DEFAULT_UPDATE_MANIFEST, help = MANIFEST_HELP)]
    pub manifest: String,
    /// Print the answer as JSON.
    #[arg(long)]
    pub json: bool,
    /// Record the latest release's version for later notices and print nothing.
    #[arg(long, hide = true)]
    pub version_only: bool,
}

#[derive(Args)]
pub struct UpdateApplyArgs {
    #[arg(long, default_value = DEFAULT_UPDATE_MANIFEST, help = MANIFEST_HELP)]
    pub manifest: String,
    /// What to install: cli, plugin, extension or all; without it, what is installed here.
    #[arg(long, value_delimiter = ',')]
    pub component: Vec<String>,
    /// Only say what would be installed.
    #[arg(long)]
    pub dry_run: bool,
    /// Install the release even where it is older than this one.
    #[arg(long)]
    pub force: bool,
    /// Folder of the editor extension to update, with --editor-cli.
    #[arg(long, requires = "editor_cli")]
    pub extension_root: Option<PathBuf>,
    /// Command of the editor that has this extension.
    #[arg(long, requires = "extension_root")]
    pub editor_cli: Option<PathBuf>,
    /// What to do with a Studio that has a place file open, when the plugin is updated; `ask` stops there.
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
            _ => bail!("Unknown update component '{value}': cli, plugin, extension or all"),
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

/// What an update installs and does afterwards. On Windows Renium 0.7.9 and older
/// write it into a file for the program they update to (`run_update_helper`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePlan {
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

#[derive(Deserialize)]
struct DeferredExtensionInstall {
    source: PathBuf,
    editors: Vec<EditorExtensionInstall>,
}

#[derive(Deserialize)]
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

/// The new daemon starts its own. Everything else that runs from `root` goes on:
/// a command somebody has given, an agent's server.
#[cfg(windows)]
fn stop_audio_and_fps_workers_under(root: &Path) {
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
                let line = crate::studio::performance::process_command_line(pid);
                if !line.as_deref().is_some_and(auto::is_worker) {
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

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_process_is_known_by_the_start_that_the_installer_reads() {
    let pid = std::process::id();
    let told = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output();
    let told = String::from_utf8(told.unwrap().stdout).unwrap();
    let told = normalized_start_identity(&told);
    assert!(told.is_some());
    assert_eq!(process_start_identity(pid), told);
}

pub(crate) const INSTALL_RUNS: &str = "Another Renium install, update, or uninstall is running";
/// An install holds its lock for seconds, on a slow computer for longer.
const INSTALL_ENDS_WITHIN: Duration = Duration::from_secs(120);

/// Refuses what must not begin while an install, update or uninstall runs that
/// this process is no part of.
pub(crate) fn refuse_during_install() -> Result<()> {
    let ours = env::var("RENIUM_LIFECYCLE_LOCK_TOKEN").ok();
    if install_runs(&lifecycle_lock_dir()?, ours.as_deref()) || another_update_helper_runs()? {
        bail!(INSTALL_RUNS);
    }
    Ok(())
}

/// Returns once no install, update or uninstall runs that this process is no
/// part of, or fails when that takes too long.
pub(crate) fn wait_for_install() -> Result<()> {
    let started = Instant::now();
    let mut told = false;
    while let Err(error) = refuse_during_install() {
        let waited = started.elapsed();
        if waited > INSTALL_ENDS_WITHIN || !says_install_runs(&error) {
            return Err(error);
        }
        if !told && waited > Duration::from_secs(2) {
            eprintln!("[renium] waiting for a Renium install or update to finish");
            told = true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

pub(crate) fn says_install_runs(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains(INSTALL_RUNS)
}

fn install_runs(root: &Path, ours: Option<&str>) -> bool {
    fs::read_to_string(root.join("lifecycle.lock")).is_ok_and(|holder| {
        ours.map(str::trim) != Some(holder.trim())
            && parse_lifecycle_lock_owner(&holder)
                .is_some_and(|owner| lifecycle_lock_owner_is_alive(&owner))
    })
}

/// Held by an install, update or uninstall: no daemon starts meanwhile. Waits
/// for another one to end.
pub(crate) fn acquire_lifecycle_lock() -> Result<LifecycleLock> {
    loop {
        wait_for_install()?;
        match take_lifecycle_lock() {
            Err(error) if says_install_runs(&error) => {}
            taken => return taken,
        }
    }
}

fn take_lifecycle_lock() -> Result<LifecycleLock> {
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
                if another_update_helper_runs()? {
                    bail!(INSTALL_RUNS);
                }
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
                    bail!(INSTALL_RUNS);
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
                    bail!(INSTALL_RUNS);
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

/// The phase of a helper that has put the new version in place.
const HELPER_INSTALLED: &str = "installed";

fn update_helper_reservation_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("update-helper-reservation.json"))
}

fn read_update_helper_reservation() -> Result<Option<UpdateHelperReservation>> {
    helper_reservation_in(&update_helper_reservation_path()?)
}

/// The update, its helper and every other `rbx` read this file while one of
/// them writes it, so it is replaced in one step and a reader repairs nothing.
fn helper_reservation_in(path: &Path) -> Result<Option<UpdateHelperReservation>> {
    let Some(bytes) = read_file_if_present(path)? else {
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

fn another_update_helper_runs() -> Result<bool> {
    let reservation = read_update_helper_reservation()?;
    Ok(reservation.is_some_and(|reservation| installs_still(&reservation)))
}

/// Whether the update of an older Renium still waits for its helper, or the
/// helper, unless it is this process, has not put the new version in place yet.
fn installs_still(reservation: &UpdateHelperReservation) -> bool {
    let helper = reservation
        .helper_pid
        .zip(reservation.helper_start_identity.as_deref());
    match helper {
        Some((pid, start)) if reservation_process_is_alive(pid, start) => {
            pid != std::process::id() && reservation.phase != HELPER_INSTALLED
        }
        _ => {
            reservation_process_is_alive(reservation.parent_pid, &reservation.parent_start_identity)
        }
    }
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
            let checked = check::latest_version();
            crate::roblox::classes::renew(Duration::from_secs(120))?;
            checked.map(drop)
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
            let _turn = match take_update_turn(args.unattended)? {
                Some(turn) => turn,
                None => return Ok(()),
            };
            wait_for_install()?;
            // Renium 0.7.9 and older kept it to go on with an update that was cut off.
            let _ = fs::remove_file(lifecycle_state_dir()?.join("update-transaction.json"));
            discard_replaced_programs();
            cleanup_orphaned_update_stages()?;
            let manifest = check::manifest(&args.manifest)?;
            apply_update(manifest, &args)
        }
    }
}

/// Two updates never run at the same time. None once the one before has already
/// installed another version than this one is.
fn take_update_turn(unattended: bool) -> Result<Option<fs::File>> {
    let root = lifecycle_state_dir()?;
    fs::create_dir_all(&root)?;
    let path = root.join("update.lock");
    let turn = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    if turn.try_lock().is_ok() {
        return Ok(Some(turn));
    }
    if unattended {
        bail!("Another Renium update is running");
    }
    eprintln!("[renium] another update is running; this one waits for it");
    turn.lock()?;
    let installed = program_version(&resolved_current_executable()?)?;
    if installed == crate::app::build::VERSION {
        return Ok(Some(turn));
    }
    crate::app::output::emit_global_output(
        &json!({ "ok": true, "version": installed, "applied": [] }),
        &format!("Another update has just installed Renium {installed}"),
    )?;
    Ok(None)
}

fn program_version(program: &Path) -> Result<String> {
    let output = child_command(program)
        .arg("--version")
        .output()
        .with_context(|| format!("Failed to start {}", program.display()))?;
    let told = String::from_utf8_lossy(&output.stdout);
    match told.trim().strip_prefix("renium ") {
        Some(version) if output.status.success() => Ok(version.to_string()),
        _ => bail!(
            "{} does not run here ({}): {}",
            program.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

/// Removes the programs that updates have replaced and that have ended since.
pub(crate) fn discard_replaced_programs() {
    let program = resolved_current_executable().ok();
    let folder = program.as_deref().and_then(Path::parent);
    let plugins = crate::app::setup::roblox_plugins_dir().ok();
    let commands = home_directory().map(|home| home.join(".renium/bin"));
    for folder in [
        folder,
        folder.and_then(Path::parent),
        plugins.as_deref(),
        commands.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        swap::discard_left_behind(folder);
        swap::discard_left_in_and_below(&folder.join(AGENT_GUIDES_DIRECTORY));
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

pub(crate) fn local_places_need_a_choice(open: usize) -> String {
    format!(
        "{open} connected local Studio place(s) need a close choice before the plugin can be updated: add --local-places save-and-close, leave-open or terminate"
    )
}

/// Says before the download that the daemon will ask for that choice.
fn refuse_open_local_places() -> Result<()> {
    let request = crate::automation::Request {
        v: crate::automation::PROTOCOL_VERSION,
        id: current_millis().min(u128::from(u64::MAX)) as u64,
        op: crate::automation::op::STUDIOS,
        cx: None,
        p: json!({ "waitSeconds": 0 }),
    };
    let answer = crate::automation::client::try_send_request(&request);
    let Some(studios) = answer.ok().flatten().and_then(|response| response.r) else {
        return Ok(());
    };
    let published = |id: &serde_json::Value| id.as_i64().is_some_and(|id| id > 0);
    let open = studios["clients"].as_array().map_or(0, |clients| {
        let edited = clients.iter().filter(|client| client["role"] == "edit");
        edited
            .filter(|client| {
                client["localFile"].is_string()
                    || !published(&client["gameId"])
                    || !published(&client["placeId"])
            })
            .count()
    });
    if open > 0 {
        bail!(local_places_need_a_choice(open));
    }
    Ok(())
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
    let mut command = crate::system::tools::hidden_command(executable);
    command
        .args(["upd", "check", "--version-only"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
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

fn requested_components(
    manifest: &SignedUpdateManifest,
    args: &UpdateApplyArgs,
    components: &PlatformArtifacts,
    platform: &str,
) -> Result<Vec<UpdateComponent>> {
    let mut requested = if args.component.is_empty() {
        default_update_components(components)?
    } else if (args.component)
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
        (args.component)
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
    if release < current && !args.force {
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
    Ok(requested)
}

fn apply_update(manifest: SignedUpdateManifest, args: &UpdateApplyArgs) -> Result<()> {
    let UpdateApplyArgs {
        dry_run,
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
    let requested = requested_components(&manifest, args, components, &platform)?;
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
        let probe = swap::beside(&target, swap::NEXT);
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
    if update_plugin && !*unattended && matches!(local_places, LocalPlaceUpdateBehavior::Ask) {
        refuse_open_local_places()?;
    }
    let target =
        resolved_current_executable().context("Failed to locate the running Renium CLI")?;
    let stage = fresh_temp_dir(&format!("renium-update-{}", manifest.payload.version))?;
    let _stage = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&stage);
    });
    let mut plan = UpdatePlan {
        version: manifest.payload.version.clone(),
        target,
        stage: stage.clone(),
        core_stage: None,
        managed_studio_core_stage: None,
        plugin: plugin_target.map(|target| DeferredFileInstall {
            source: stage.join("Renium.rbxm"),
            target,
        }),
        extension_installs: Vec::new(),
        components: requested,
        studio_reopen_targets: Vec::new(),
        unattended: *unattended,
    };
    fetch_release(
        &manifest,
        &platform,
        managed_studio_platform.as_deref(),
        extension_groups,
        &mut plan,
    )?;
    let mut swap = prepare_swap(&plan)?;
    let owned_by_extension = cli_is_extension_owned(&plan.target);
    let mut told = ExtensionsInstalled::default();
    if owned_by_extension {
        told = install_extensions(&plan);
        if !told.failed.is_empty() {
            bail!(told.failed.join("; "));
        }
    }
    let studio_preparation = if *unattended {
        prepare_connected_studios_for_update(auto::NO_STUDIO)?
    } else if update_plugin {
        prepare_connected_studios_for_update(local_places.protocol_value())?
    } else {
        StudioUpdatePreparation::default()
    };
    plan.studio_reopen_targets = studio_preparation.reopen_targets;
    if owned_by_extension || update_plugin || !swap.is_empty() {
        let installed = acquire_lifecycle_lock().and_then(|lock| {
            if *unattended {
                auto::refuse_when_busy()?;
            }
            install(&plan, &mut swap, &lock)
        });
        if let Err(error) = installed {
            reopen_studios(&plan.studio_reopen_targets);
            return Err(error);
        }
    }
    let held = swap.held().iter().map(|guide| still_old(guide));
    let held = held.collect::<Vec<_>>();
    drop(swap);
    if owned_by_extension {
        reopen_studios(&plan.studio_reopen_targets);
    } else {
        told = finish_update(&plan);
    }
    told.notices.extend(held);
    if !told.failed.is_empty()
        && (extension_root.is_some() || plan.components == [UpdateComponent::Extension])
    {
        let applied = plan.components.len() > 1;
        let before = if applied {
            format!("Renium {} is installed, but: ", plan.version)
        } else {
            String::new()
        };
        bail!("{before}{}", told.failed.join("; "));
    }
    let notices = [told.failed, told.notices].concat();
    for notice in &notices {
        eprintln!("[renium] warning: {notice}");
    }
    // The schema an agent's program has read stays that of the version before.
    let reconnect = if env::var_os("RENIUM_VIA_MCP").is_some() {
        ". Reconnect MCP to refresh the tool schema"
    } else {
        ""
    };
    crate::app::output::emit_global_output(
        &json!({
            "ok": true,
            "version": plan.version,
            "platform": platform,
            "applied": plan.components,
            "localStudios": studio_preparation.local_places,
            "localStudiosLeftOpen": studio_preparation.left_open,
            "notices": notices,
        }),
        &format!(
            "Updated {} component(s) to {}{reconnect}",
            plan.components.len(),
            plan.version
        ),
    )
}

/// Downloads what `plan` installs, all of it at once, into its stage.
fn fetch_release(
    manifest: &SignedUpdateManifest,
    platform: &str,
    managed_studio_platform: Option<&str>,
    extension_groups: BTreeMap<String, Vec<EditorExtensionInstall>>,
    plan: &mut UpdatePlan,
) -> Result<()> {
    let _profile = crate::app::profile::span("the new version is fetched");
    let version = &manifest.payload.version;
    let stage = plan.stage.as_path();
    let artifacts = manifest.payload.artifacts(platform)?;
    let core_of = |platform: &str| {
        let target = manifest.payload.components.get(platform);
        let core = target.and_then(|target| target.cli.clone());
        core.with_context(|| format!("Release {version} has no core artifact for {platform}"))
    };
    let extension_of = |platform: &str| {
        let target = manifest.payload.components.get(platform);
        let extension = target.and_then(|target| target.extension.clone());
        extension
            .with_context(|| format!("Release {version} has no extension artifact for {platform}"))
    };
    let updates_core = plan.components.contains(&UpdateComponent::Cli);
    let needs_core = updates_core || managed_studio_platform == Some(platform);
    let fetches_plugin = plan.plugin.is_some();
    let extensions = extension_groups.into_iter().enumerate();
    let extensions = extensions
        .map(|(index, (platform, editors))| {
            let source = stage.join(format!("renium-{index}.vsix"));
            (platform, DeferredExtensionInstall { source, editors })
        })
        .collect::<Vec<_>>();
    let (core, studio_core) = thread::scope(|scope| -> Result<_> {
        let core = needs_core.then(|| {
            scope.spawn(|| -> Result<PathBuf> {
                let bytes = fetch_artifact(&core_of(platform)?, stage, "core.zip")?;
                let core = extract_core_bundle(&bytes, &stage.join("core"))?;
                // It also lets a virus scanner have its look while the old one still runs.
                if updates_core {
                    let brought = program_version(&core.join(PROGRAM))?;
                    if &brought != version {
                        bail!("The program of release {version} says that it is {brought}");
                    }
                }
                Ok(core)
            })
        });
        let studio_core = managed_studio_platform
            .filter(|studio| *studio != platform)
            .map(|studio| {
                scope.spawn(|| -> Result<PathBuf> {
                    let file = "managed-studio-core.zip";
                    let bytes = fetch_artifact(&core_of(studio)?, stage, file)?;
                    extract_core_bundle(&bytes, &stage.join("managed-studio-core"))
                })
            });
        let plugin = fetches_plugin.then(|| {
            scope.spawn(|| -> Result<()> {
                let plugin = artifacts.plugin.as_ref();
                let plugin = plugin.context("This release has no Studio plugin artifact")?;
                let bytes = fetch_artifact(plugin, stage, "Renium.rbxm")?;
                crate::app::setup::validate_rbxm_version(&bytes, version)
            })
        });
        let extensions = (extensions.iter())
            .map(|(platform, install)| {
                scope.spawn(|| -> Result<()> {
                    let name = install.source.file_name().and_then(OsStr::to_str);
                    let name = name.context("The extension has no file name")?;
                    fetch_artifact(&extension_of(platform)?, stage, name).map(|_| ())
                })
            })
            .collect::<Vec<_>>();
        for fetched in extensions.into_iter().chain(plugin) {
            joined(fetched)?;
        }
        Ok((
            core.map(joined).transpose()?,
            studio_core.map(joined).transpose()?,
        ))
    })?;
    plan.extension_installs = extensions.into_iter().map(|(_, install)| install).collect();
    plan.managed_studio_core_stage = managed_studio_platform
        .and(studio_core)
        .or_else(|| managed_studio_platform.and(core.clone()));
    plan.core_stage = core.filter(|_| updates_core);
    Ok(())
}

fn joined<T>(thread: thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    let ended = thread.join();
    ended.unwrap_or_else(|_| bail!("A part of the update ended unexpectedly"))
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
    let mut executables = Vec::new();
    for entry in walkdir::WalkDir::new(destination).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.file_name() == PROGRAM {
            executables.push(entry.into_path());
        }
    }
    executables.sort();
    if executables.len() != 1 {
        bail!(
            "Core archive must contain exactly one {PROGRAM}; found {}",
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

fn is_renium_launcher(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| {
        let text = text.to_ascii_lowercase();
        text.contains("renium_cli") && text.contains("renium")
    })
}

/// Writes what `plan` installs beside what it replaces.
fn prepare_swap(plan: &UpdatePlan) -> Result<swap::Swap> {
    let mut swap = swap::Swap::default();
    if let Some(core) = plan.core_stage.as_deref() {
        if let Some(root) = managed_core_root(&plan.target) {
            #[cfg(windows)]
            finish_windows_core(core)?;
            swap.add(core, &root)?;
            drop_old_guides(&mut swap, core, &root);
            #[cfg(windows)]
            add_windows_commands(&mut swap, core, &root)?;
        } else {
            add_shared_core_files(&mut swap, &plan.target, core)?;
        }
    }
    // On a Mac the setup of the new version installs it (`set_up_updated_studio`).
    if !cfg!(target_os = "macos")
        && let Some(plugin) = &plan.plugin
    {
        swap.add(&plugin.source, &plugin.target)?;
    }
    Ok(swap)
}

fn add_shared_core_files(swap: &mut swap::Swap, target: &Path, core: &Path) -> Result<()> {
    let root = target
        .parent()
        .context("The running Renium CLI has no installation directory")?;
    swap.add(&core.join(PROGRAM), target)?;
    for name in SHARED_CORE_LAUNCHERS {
        let (source, destination) = (core.join(name), root.join(name));
        if source.is_file() && destination.is_file() && is_renium_launcher(&destination) {
            swap.add(&source, &destination)?;
        }
    }
    for name in SHARED_CORE_FILES.iter().chain([&AGENT_GUIDES_DIRECTORY]) {
        let source = core.join(name);
        if source.exists() {
            swap.add(&source, &root.join(name))?;
        }
    }
    drop_old_guides(swap, core, root);
    Ok(())
}

fn drop_old_guides(swap: &mut swap::Swap, core: &Path, root: &Path) {
    let guides = core.join(AGENT_GUIDES_DIRECTORY);
    if guides.is_dir() {
        swap.drop_others(&guides, &root.join(AGENT_GUIDES_DIRECTORY));
    }
}

#[cfg(windows)]
fn finish_windows_core(core: &Path) -> Result<()> {
    let _ = fs::remove_file(core.join("rbx"));
    let (program, command) = (core.join(PROGRAM), core.join("rbx.exe"));
    fs::hard_link(&program, &command).or_else(|_| fs::copy(&program, &command).map(|_| ()))?;
    Ok(())
}

/// The folder of commands gets what people and agents use there. Git Bash
/// resolves `rbx` to rbx.exe by itself; the POSIX launcher only doubled the cost
/// of every call, so neither folder keeps one.
#[cfg(windows)]
fn add_windows_commands(swap: &mut swap::Swap, core: &Path, root: &Path) -> Result<()> {
    let commands = windows_commands()?;
    for name in [
        "rbx.cmd",
        AGENT_INSTRUCTIONS_FILE,
        AGENT_GUIDES_DIRECTORY,
        "rbx.exe",
    ] {
        if core.join(name).exists() {
            swap.add(&core.join(name), &commands.join(name))?;
        }
    }
    drop_old_guides(swap, core, &commands);
    for stale in ["rbx-run.ps1", "renium.exe"].map(|name| commands.join(name)) {
        if stale.is_file() {
            swap.drop_file(stale);
        }
    }
    for launcher in [root, &commands].map(|folder| folder.join("rbx")) {
        if is_renium_launcher(&launcher) {
            swap.drop_file(launcher);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn windows_commands() -> Result<PathBuf> {
    let home = env::var_os("USERPROFILE").context("USERPROFILE is unavailable")?;
    Ok(PathBuf::from(home).join(".renium").join("bin"))
}

/// The part of an update during which no daemon runs. What it replaced is back
/// in its place when it fails.
fn install(plan: &UpdatePlan, swap: &mut swap::Swap, lock: &LifecycleLock) -> Result<()> {
    let _profile = crate::app::profile::span("the new version is put in place");
    crate::project::workflows::stop_all_daemons_for_update()?;
    let installed = (|| -> Result<()> {
        #[cfg(windows)]
        if let Some(core) = managed_core_root(&plan.target).filter(|_| plan.core_stage.is_some()) {
            stop_audio_and_fps_workers_under(&core);
        }
        swap.put()?;
        #[cfg(target_os = "macos")]
        set_up_updated_studio(plan, lock)?;
        #[cfg(not(target_os = "macos"))]
        let _ = (plan, lock);
        Ok(())
    })();
    let Err(error) = installed else {
        return Ok(());
    };
    Err(error.context(match swap.go_back() {
        Ok(()) => "The update failed and the version before it is back in place".to_string(),
        Err(back) => format!("The update failed. {back:#}"),
    }))
}

#[cfg(target_os = "macos")]
fn set_up_updated_studio(plan: &UpdatePlan, lock: &LifecycleLock) -> Result<()> {
    use crate::studio::native::serializer;

    serializer::recover_studio_patch_install()?;
    let Some(plugin) = &plan.plugin else {
        serializer::keep_helper_of_update();
        return Ok(());
    };
    // The managed Studio can need the program of another processor than this one.
    let program = match &plan.managed_studio_core_stage {
        Some(core) if Some(core) != plan.core_stage.as_ref() => core.join(PROGRAM),
        _ => plan.target.clone(),
    };
    let before = fs::read(&plugin.target).ok();
    let mut command = Command::new(program);
    command
        .args(["setup", "--repair", "--file"])
        .arg(&plugin.source);
    // An older release only puts its own native helper back in a full setup.
    if Version::parse(&plan.version)? >= Version::parse(crate::app::build::VERSION)? {
        let folder = plugin.target.parent();
        let folder = folder.context("Studio plugin target has no parent")?;
        command.arg("--dir").arg(folder);
    }
    lock.apply_to_command(&mut command);
    let status = command
        .status()
        .context("Failed to start the updated Renium Studio setup")?;
    if !status.success() {
        let restored = match before {
            Some(before) => install_bytes(&plugin.target, &before),
            None => Ok(()),
        }
        .and_then(|()| serializer::setup_studio_patch(false));
        let error = anyhow::anyhow!("Updated Renium Studio setup exited with {status}");
        return Err(match restored {
            Ok(_) => error,
            Err(back) => error.context(format!("Roblox Studio was not put back: {back:#}")),
        });
    }
    serializer::keep_helper_of_update();
    Ok(())
}

fn still_old(guide: &Path) -> String {
    format!(
        "another program holds {}, so it is still the one of the version before; `rbx upd apply` replaces it once that has ended",
        guide.display()
    )
}

/// What needs no lock: other commands go on meanwhile.
fn finish_update(plan: &UpdatePlan) -> ExtensionsInstalled {
    thread::scope(|scope| {
        let extensions = scope.spawn(|| install_extensions(plan));
        reopen_studios(&plan.studio_reopen_targets);
        extensions.join().unwrap_or_default()
    })
}

#[derive(Default)]
struct ExtensionsInstalled {
    notices: Vec<String>,
    failed: Vec<String>,
}

fn install_extensions(plan: &UpdatePlan) -> ExtensionsInstalled {
    let retry = "`rbx upd apply --component extension`";
    let install = |extension: &Path, editor: &EditorExtensionInstall| {
        let output = child_command(&editor.cli)
            .arg("--extensions-dir")
            .arg(&editor.root)
            .arg("--install-extension")
            .arg(extension)
            .arg("--force")
            .output()
            .with_context(|| format!("Failed to start {}", editor.cli.display()))?;
        if output.status.success() {
            return Ok(None);
        }
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if editor_requires_restart(&text) {
            return Ok(Some(format!(
                "{} must be restarted before its Renium extension can update to {}; after restarting it, run {retry}",
                editor_display_name(&editor.cli),
                plan.version
            )));
        }
        let detail = text
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty() && !line.starts_with("at "))
            .unwrap_or("");
        bail!(
            "{} exited with {}: {detail}",
            editor.cli.display(),
            output.status
        )
    };
    let mut told = ExtensionsInstalled::default();
    thread::scope(|scope| {
        let installs = (plan.extension_installs.iter())
            .flat_map(|install| (install.editors.iter()).map(|editor| (&install.source, editor)))
            .map(|(extension, editor)| (editor, scope.spawn(|| install(extension, editor))))
            .collect::<Vec<_>>();
        for (editor, installed) in installs {
            match joined(installed) {
                Ok(notice) => told.notices.extend(notice),
                Err(error) => told.failed.push(format!(
                    "the Renium extension of {} was not updated to {}: {error:#}. {retry} tries it again",
                    editor_display_name(&editor.cli),
                    plan.version
                )),
            }
        }
    });
    told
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

/// The end of an update from Renium 0.7.9 or older on Windows: that one starts
/// the program it has downloaded and exits, for it to take its place.
pub fn run_update_helper(args: UpdateHelperArgs) -> Result<()> {
    let helper = env::current_exe().context("Failed to locate the update helper")?;
    let plan: UpdatePlan = serde_json::from_slice(
        &fs::read(&args.plan).with_context(|| format!("Failed to read {}", args.plan.display()))?,
    )
    .context("Invalid deferred update plan")?;
    // The background process it starts has to outlive this file.
    count_as(plan.target.clone());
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
        thread::sleep(Duration::from_millis(10));
    }
    let installed = acquire_lifecycle_lock().and_then(|lock| {
        let _ = fs::remove_file(lifecycle_state_dir()?.join("update-transaction.json"));
        if plan.unattended {
            auto::refuse_when_busy()?;
        }
        let mut swap = prepare_swap(&plan)?;
        install(&plan, &mut swap, &lock)?;
        reservation.phase = HELPER_INSTALLED.to_string();
        let _ = write_update_helper_reservation(&reservation);
        Ok(swap.held().iter().map(|guide| still_old(guide)).collect())
    });
    let (error, notices): (_, Vec<String>) = match installed {
        Ok(held) => {
            let told = finish_update(&plan);
            (None, [told.failed, told.notices, held].concat())
        }
        Err(error) => {
            reopen_studios(&plan.studio_reopen_targets);
            (Some(error), Vec::new())
        }
    };
    let _ = fs::remove_dir_all(&plan.stage);
    let record = DeferredUpdateResult {
        ok: error.is_none(),
        version: plan.version,
        target: plan.target,
        error: error.as_ref().map(|error| format!("{error:#}")),
        helper,
        notices,
    };
    // The reservation stays as the address of a result beside the helper.
    if write_deferred_update_result(&args.result, &record).is_ok() {
        clear_update_helper_reservation(&args.transaction_id)?;
    } else {
        write_deferred_update_result(&args.fallback_result, &record)?;
    }
    error.map_or(Ok(()), Err)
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
                r"VSCodium\bin",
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
    fn an_editor_that_has_to_restart_first_is_told_from_one_that_fails() {
        let restart = "Error: Please restart VS Code before reinstalling Renium.";
        assert!(editor_requires_restart(restart));
        assert!(!editor_requires_restart(
            "Error: EACCES, restart as administrator"
        ));
        assert!(!editor_requires_restart(
            "Extension 'renium.vsix' was installed."
        ));
        assert!(!editor_requires_restart(
            "Error: close every window of VS Code before reinstalling Renium."
        ));
    }

    /// A program called `name` below `root` that runs until its input ends.
    #[cfg(windows)]
    fn waiting(
        root: &Path,
        name: &str,
        word: &str,
    ) -> (std::process::ChildStdin, std::process::Child) {
        let program = root.join(name);
        fs::create_dir_all(root).unwrap();
        if !program.exists() {
            fs::copy(r"C:\Windows\System32\cmd.exe", &program).unwrap();
        }
        let mut child = crate::system::tools::hidden_command(program)
            .arg(word)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        (child.stdin.take().unwrap(), child)
    }

    #[cfg(windows)]
    #[test]
    fn what_plays_sounds_and_counts_frames_ends_before_its_folder_is_replaced() {
        // Wine tells no process the command line of another.
        if crate::tests::support::is_wine() {
            return;
        }
        let root = crate::tests::support::temp_dir("workers-under");
        let [core, beside] = ["core", "core-b"].map(|folder| root.join(folder));
        let mut others = [
            waiting(&beside, "rbx.exe", "fps-worker"),
            waiting(&core, "other.exe", "fps-worker"),
            waiting(&core, "rbx.exe", "mcp"),
        ];
        let mut workers = [
            waiting(&core, "rbx.exe", "fps-worker"),
            waiting(&core, "rbx.exe", "audio-global-worker"),
        ];
        stop_audio_and_fps_workers_under(&core);
        let since = Instant::now();
        for (_, worker) in &mut workers {
            while worker.try_wait().unwrap().is_none() {
                assert!(since.elapsed() < Duration::from_secs(20), "it still runs");
                thread::sleep(Duration::from_millis(5));
            }
        }
        thread::sleep(Duration::from_millis(200));
        for (_, other) in &mut others {
            assert!(other.try_wait().unwrap().is_none());
            other.kill().unwrap();
            other.wait().unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn each_other_renium_that_runs_is_told_with_its_program() {
        const ROLE: &str = "RENIUM_TEST_ROLE";
        let test =
            "app::update::result_tests::each_other_renium_that_runs_is_told_with_its_program";
        let root = crate::tests::support::temp_dir("running-renium");
        if std::env::var_os(ROLE).is_none() {
            let own = root.join("renium.exe");
            fs::copy(std::env::current_exe().unwrap(), &own).unwrap();
            let mut alone = crate::system::tools::hidden_command(own);
            let ran = alone.args(["--exact", test]).env(ROLE, "1").output();
            let said = String::from_utf8_lossy(&ran.unwrap().stdout).into_owned();
            assert!(said.contains(" 1 passed;"), "{said}");
            return;
        }
        let handles = || {
            let mut count = 0;
            // SAFETY: the handle always stands for this process.
            unsafe {
                use windows_sys::Win32::System::Threading::{
                    GetCurrentProcess, GetProcessHandleCount,
                };
                assert_ne!(GetProcessHandleCount(GetCurrentProcess(), &mut count), 0);
            }
            count
        };
        let (_input, mut other) = waiting(&root, "rbx.exe", "mcp");
        let (_held, mut stranger) = waiting(&root, "other.exe", "mcp");
        let told = renium_processes();
        let image = root.join("rbx.exe").to_string_lossy().into_owned();
        assert!(told.contains(&(other.id(), image)), "{told:?}");
        let strangers = [std::process::id(), stranger.id()];
        assert!(told.iter().all(|(pid, _)| !strangers.contains(pid)));
        let before = handles();
        for _ in 0..40 {
            renium_processes();
        }
        assert!(handles() < before + 40);
        for started in [&mut other, &mut stranger] {
            started.kill().unwrap();
            started.wait().unwrap();
        }
    }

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
    fn commands_go_on_once_the_helper_of_an_older_update_has_installed() {
        let mut other = crate::tests::support::sleeper();
        let start = process_start_identity(other.id());
        let reservation = |phase: &str, helper: bool, parent: &str| UpdateHelperReservation {
            transaction_id: "test".into(),
            helper: PathBuf::new(),
            parent_pid: other.id(),
            parent_start_identity: parent.into(),
            helper_pid: helper.then_some(other.id()),
            helper_start_identity: start.clone().filter(|_| helper),
            phase: phase.into(),
        };
        let started = start.clone().unwrap();
        let runs = [
            installs_still(&reservation("reserved", false, &started)),
            installs_still(&reservation("spawned", true, "ended")),
            installs_still(&reservation(HELPER_INSTALLED, true, "ended")),
            installs_still(&reservation("spawned", false, "ended")),
        ];
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(runs, [true, true, false, false]);
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_update_renews_the_commands_of_people_and_agents_too() {
        if !crate::tests::support::runs_for_a_new_user(
            "app::update::result_tests::a_windows_update_renews_the_commands_of_people_and_agents_too",
        ) {
            return;
        }
        let root = installer_core_root().unwrap();
        let commands = home_directory().unwrap().join(".renium/bin");
        let core = crate::tests::support::temp_dir("core");
        let launcher = "#!/bin/sh\nexec \"$RENIUM_CLI\" \"$@\"";
        let write = |folder: &Path, files: &[(&str, &str)]| {
            for (name, text) in files {
                let file = folder.join(name);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
        };
        let brought = [
            ("renium.exe", "new"),
            ("rbx.cmd", "new"),
            ("renium-agents.md", "new"),
            ("renium-guides/sync.md", "new"),
        ];
        write(&core, &[("rbx", launcher)]);
        write(&core, &brought);
        write(&root, &[("renium.exe", "old"), ("rbx", launcher)]);
        write(
            &commands,
            &[
                ("rbx", launcher),
                ("rbx.exe", "old"),
                ("rbx-run.ps1", "old"),
                ("renium.exe", "old"),
                ("renium-guides/sync.md", "old"),
                ("renium-guides/gone.md", "old"),
                ("own.cmd", "of the user"),
            ],
        );
        let plan = serde_json::from_value(json!({
            "version": "0.8.2", "target": root.join("renium.exe"), "stage": core,
            "coreStage": core, "extensionInstalls": [], "components": [],
        }));
        let mut swap = prepare_swap(&plan.unwrap()).unwrap();
        swap.put().unwrap();
        drop(swap);
        let files = |folder: &Path| {
            let found = walkdir::WalkDir::new(folder).into_iter().flatten();
            let found = found.filter(|entry| entry.file_type().is_file());
            let mut found = found
                .map(|entry| {
                    let name = entry.path().strip_prefix(folder).unwrap();
                    let name = name.to_str().unwrap().replace('\\', "/");
                    format!("{name}: {}", fs::read_to_string(entry.path()).unwrap())
                })
                .collect::<Vec<_>>();
            found.sort();
            found
        };
        assert_eq!(
            files(&root),
            [
                "rbx.cmd: new",
                "rbx.exe: new",
                "renium-agents.md: new",
                "renium-guides/sync.md: new",
                "renium.exe: new",
            ]
        );
        assert_eq!(
            files(&commands),
            [
                "own.cmd: of the user",
                "rbx.cmd: new",
                "rbx.exe: new",
                "renium-agents.md: new",
                "renium-guides/sync.md: new",
            ]
        );
    }

    #[test]
    fn the_plan_of_renium_0_7_9_is_read() {
        let backup = json!({ "target": "p", "backup": "b", "existed": true, "directory": false, "sha256": "0" });
        let plan = json!({
            "transactionId": "7-1", "phase": "prepared", "version": "0.7.10",
            "originals": { "file_backups": [backup], "extension_backups": [], "core_backups": [] },
            "target": "bin/renium.exe", "stage": "stage", "coreStage": "stage/core",
            "managedStudioCoreStage": null,
            "plugin": { "source": "stage/Renium.rbxm", "target": "Plugins/Renium.rbxm" },
            "extensionInstalls": [{ "source": "a.vsix", "editors": [{ "cli": "code", "root": "r" }] }],
            "components": ["cli", "plugin", "extension"],
            "studioReopenTargets": [], "localStudiosLeftOpen": 1, "unattended": true
        });
        let plan: UpdatePlan = serde_json::from_value(plan).unwrap();
        assert_eq!(plan.core_stage.as_deref(), Some(Path::new("stage/core")));
        assert_eq!(plan.extension_installs[0].editors.len(), 1);
        assert!(plan.unattended && plan.components.len() == 3);
    }

    #[test]
    fn the_end_of_an_older_update_goes_on_as_the_installed_program() {
        if !crate::tests::support::runs_for_a_new_user(
            "app::update::result_tests::the_end_of_an_older_update_goes_on_as_the_installed_program",
        ) {
            return;
        }
        let root = crate::tests::support::temp_dir("older-update");
        let [target, plan, result] = ["renium", "plan.json", "result.json"].map(|n| root.join(n));
        fs::write(&target, "").unwrap();
        let text = json!({
            "version": "0.7.10", "target": target, "stage": root.join("stage"),
            "plugin": null, "extensionInstalls": [], "components": ["cli"],
            "studioReopenTargets": [], "localStudiosLeftOpen": 0, "unattended": false,
        });
        fs::write(&plan, text.to_string()).unwrap();
        // Nobody has reserved the place of a helper, so it ends there.
        let ended = run_update_helper(UpdateHelperArgs {
            parent_pid: 0,
            plan,
            fallback_result: result.clone(),
            result,
            transaction_id: "7-1".into(),
        });
        let ended = ended.unwrap_err().to_string();
        assert!(ended.contains("reservation"), "{ended}");
        let goes_on_as = resolved_current_executable().unwrap();
        assert_eq!(goes_on_as, fs::canonicalize(target).unwrap());
    }

    /// A script stands in for `curl`, which downloads whatever is asked for as
    /// the address itself.
    #[cfg(unix)]
    #[test]
    fn a_file_of_a_release_is_taken_only_with_the_hash_the_release_signed() {
        use std::os::unix::fs::PermissionsExt as _;
        if !crate::tests::support::runs_for_a_new_user(concat!(
            "app::update::result_tests::",
            "a_file_of_a_release_is_taken_only_with_the_hash_the_release_signed"
        )) {
            return;
        }
        let stage = crate::tests::support::temp_dir("artifact");
        let programs = crate::tests::support::program_dir("artifact");
        let curl = programs.join("curl");
        let script = "#!/bin/sh\nwhile [ $# -gt 2 ]; do shift; done\nprintf %s \"$2\" > \"$1\"\n";
        fs::write(&curl, script).unwrap();
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", programs.display(), env::var("PATH").unwrap());
        // SAFETY: this process runs this test alone, and nothing else of it
        // reads its environment now.
        unsafe { env::set_var("PATH", path) };
        let url = "https://github.com/Superwheat/renium/releases/download/v9.9.9/Renium.rbxm";
        let artifact = |url: &str, sha256: String| UpdateArtifact {
            url: url.into(),
            sha256,
        };
        let signed = artifact(url, sha256_hex(url.as_bytes()).to_uppercase());
        let bytes = fetch_artifact(&signed, &stage, "Renium.rbxm").unwrap();
        assert_eq!(bytes, url.as_bytes());
        assert_eq!(fs::read(stage.join("Renium.rbxm")).unwrap(), bytes);

        let other = artifact(url, sha256_hex(b"what was signed"));
        let told = fetch_artifact(&other, &stage, "other").unwrap_err();
        let told = format!("{told:#}");
        for part in [&signed.sha256.to_lowercase(), &other.sha256] {
            assert!(told.contains(part.as_str()), "{told}");
        }
        let open = artifact("http://github.com/x", sha256_hex(b"http://github.com/x"));
        let told = fetch_artifact(&open, &stage, "other").unwrap_err();
        assert!(told.to_string().contains("HTTPS"), "{told}");
        assert!(!stage.join("other").exists());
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

#[cfg(all(test, unix))]
mod extension_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_update_has_its_own_program_set_studio_up() -> Result<()> {
        if !crate::tests::support::runs_for_a_new_user(
            "app::update::extension_tests::a_mac_update_has_its_own_program_set_studio_up",
        ) {
            return Ok(());
        }
        let folder = crate::tests::support::program_dir("mac-update");
        let [program, asked, source, target] =
            ["renium", "asked", "new.rbxm", "Plugins/Renium.rbxm"].map(|name| folder.join(name));
        let setup = |code: u32| -> Result<()> {
            let asked = asked.display();
            let script = format!(
                "#!/bin/sh\necho \"$RENIUM_LIFECYCLE_LOCK_TOKEN $@\" > '{asked}'\ncp \"$4\" \"${{6:-{0}}}/Renium.rbxm\"\nexit {code}\n",
                target.parent().unwrap().display()
            );
            fs::write(&program, script)?;
            Ok(fs::set_permissions(
                &program,
                fs::Permissions::from_mode(0o755),
            )?)
        };
        fs::create_dir(target.parent().unwrap())?;
        fs::write(&source, "new")?;
        fs::write(&target, "old")?;
        let mut plan = UpdatePlan {
            version: crate::app::build::VERSION.to_string(),
            target: program.clone(),
            stage: PathBuf::new(),
            core_stage: None,
            managed_studio_core_stage: None,
            plugin: Some(DeferredFileInstall {
                source: source.clone(),
                target: target.clone(),
            }),
            extension_installs: Vec::new(),
            components: Vec::new(),
            studio_reopen_targets: Vec::new(),
            unattended: false,
        };
        let lock = take_lifecycle_lock()?;
        let wanted = format!("{} setup --repair --file {}", lock.token, source.display());

        setup(3)?;
        let failed = format!("{:#}", set_up_updated_studio(&plan, &lock).unwrap_err());
        assert!(failed.contains("setup exited with"), "{failed}");
        assert_eq!(fs::read_to_string(&target)?, "old");

        setup(0)?;
        set_up_updated_studio(&plan, &lock)?;
        assert_eq!(fs::read_to_string(&target)?, "new");
        let plugins = target.parent().unwrap().display();
        assert_eq!(
            fs::read_to_string(&asked)?,
            format!("{wanted} --dir {plugins}\n")
        );
        plan.version = "0.7.6".to_string();
        set_up_updated_studio(&plan, &lock)?;
        assert_eq!(fs::read_to_string(&asked)?, format!("{wanted}\n"));
        Ok(())
    }

    #[test]
    fn an_editor_that_takes_no_extension_is_named_with_the_way_to_try_again() {
        let folder = crate::tests::support::program_dir("editors");
        let editor = |name: &str, script: &str| {
            let cli = folder.join(name);
            fs::write(&cli, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
            let root = folder.join(format!("{name} extensions"));
            EditorExtensionInstall { cli, root }
        };
        let asked = folder.join("asked");
        let editors = vec![
            editor("codium", &format!("echo \"$@\" > '{}'", asked.display())),
            editor(
                "cursor",
                "echo 'Error: no room left' >&2; echo '    at x.js:1' >&2; exit 1",
            ),
            editor(
                "code",
                "echo 'Please restart VS Code before reinstalling Renium.'; exit 1",
            ),
            EditorExtensionInstall {
                cli: folder.join("gone"),
                root: folder.clone(),
            },
        ];
        let plan = UpdatePlan {
            version: "9.8.7".to_string(),
            target: PathBuf::new(),
            stage: PathBuf::new(),
            core_stage: None,
            managed_studio_core_stage: None,
            plugin: None,
            extension_installs: vec![DeferredExtensionInstall {
                source: folder.join("renium.vsix"),
                editors,
            }],
            components: Vec::new(),
            studio_reopen_targets: Vec::new(),
            unattended: false,
        };
        let told = install_extensions(&plan);
        let asked = fs::read_to_string(asked).unwrap();
        let wanted = format!(
            "--extensions-dir {0}/codium extensions --install-extension {0}/renium.vsix --force\n",
            folder.display()
        );
        assert_eq!(asked, wanted);
        let retry = "`rbx upd apply --component extension`";
        let [notice] = &told.notices[..] else {
            panic!("{:?}", told.notices);
        };
        assert!(notice.starts_with("VS Code must be restarted"), "{notice}");
        assert!(
            notice.contains("9.8.7") && notice.contains(retry),
            "{notice}"
        );
        let [cursor, gone] = &told.failed[..] else {
            panic!("{:?}", told.failed);
        };
        assert!(cursor.contains("extension of Cursor was not updated to 9.8.7"));
        assert!(
            cursor.contains("Error: no room left") && cursor.contains(retry),
            "{cursor}"
        );
        assert!(
            gone.contains("Failed to start") && gone.contains(retry),
            "{gone}"
        );
    }
}
