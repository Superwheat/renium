//! Signed, per-Studio-version native patch bundles.
//!
//! Allows Renium to receive Studio-specific locator rules and updated native
//! helper DLLs independently of full CLI/extension releases, while keeping
//! cached patches indexed by Roblox Studio version so rolling back Studio works.
#[cfg(windows)]
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};
#[cfg(windows)]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::output::print_json_output;
use crate::app::update::{user_data_dir, verify_signed_bytes};
use crate::cli::{NativePatchArgs, NativePatchCommand};
#[cfg(windows)]
use crate::system::LockRecover;
use crate::system::files::{atomic_write_file, sha256_hex};

pub(crate) const DEFAULT_STUDIO_PATCH_MANIFEST: &str = "https://raw.githubusercontent.com/Superwheat/renium/studio-patches/tools/renium/studio-patches/manifest.json";

#[cfg(windows)]
const AUTO_FETCH_COOLDOWN: Duration = Duration::from_secs(600);
#[cfg(windows)]
const BACKGROUND_SYNC_INTERVAL_SECS: u64 = 1800;
#[cfg(windows)]
const MISSING_PATCH_RETRY_SECS: u64 = 300;
#[cfg(windows)]
const LAST_SYNC_FILE: &str = ".last-sync";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignedStudioPatchesManifest {
    pub(crate) payload: StudioPatchesPayload,
    pub(crate) signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StudioPatchesPayload {
    pub(crate) schema_version: u32,
    pub(crate) generated_at_unix: u64,
    pub(crate) patches: BTreeMap<String, StudioPatchEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StudioPatchEntry {
    pub(crate) studio_version: String,
    pub(crate) patch_revision: u32,
    pub(crate) release_tag: String,
    pub(crate) published_at: String,
    #[serde(default)]
    pub(crate) notes: String,
    #[serde(default)]
    pub(crate) windows_x64: Option<WindowsPatchPayload>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowsPatchPayload {
    #[serde(default)]
    pub(crate) image_sha256: Option<String>,
    #[serde(default)]
    pub(crate) locators: StudioLocatorsPatch,
    #[serde(default)]
    pub(crate) helpers: StudioHelperArtifacts,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StudioLocatorsPatch {
    #[serde(default)]
    pub(crate) submit_task_rva: Option<String>,
    #[serde(default)]
    pub(crate) submit_task_anchors: Vec<String>,
    #[serde(default)]
    pub(crate) submit_task_signature: Option<String>,
    #[serde(default)]
    pub(crate) serializer_signature: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StudioHelperArtifacts {
    #[serde(default)]
    pub(crate) studio_helper: Option<PatchArtifact>,
    #[serde(default)]
    pub(crate) audio: Option<PatchArtifact>,
    #[serde(default)]
    pub(crate) fps: Option<PatchArtifact>,
    #[serde(default)]
    pub(crate) launch: Option<PatchArtifact>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatchArtifact {
    pub(crate) url: String,
    pub(crate) sha256: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HelperKind {
    StudioHelper,
    Audio,
    Fps,
    Launch,
}

impl HelperKind {
    pub(crate) fn file_name(self) -> &'static str {
        match self {
            Self::StudioHelper => "renium-studio-helper.dll",
            Self::Audio => "renium-audio.dll",
            Self::Fps => "renium-fps.dll",
            Self::Launch => "renium-launch.dll",
        }
    }

    fn artifact(self, helpers: &StudioHelperArtifacts) -> Option<&PatchArtifact> {
        match self {
            Self::StudioHelper => helpers.studio_helper.as_ref(),
            Self::Audio => helpers.audio.as_ref(),
            Self::Fps => helpers.fps.as_ref(),
            Self::Launch => helpers.launch.as_ref(),
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn parse_hex_rva(value: &str) -> Option<usize> {
    let trimmed = value.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    usize::from_str_radix(hex, 16).ok()
}

pub(crate) fn is_valid_studio_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (2..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn patches_root() -> Result<PathBuf> {
    Ok(user_data_dir()?.join("studio-patches"))
}

fn verify_studio_manifest(manifest: &SignedStudioPatchesManifest) -> Result<()> {
    anyhow::ensure!(
        manifest.payload.schema_version == 1,
        "Unsupported studio-patches manifest schemaVersion {}",
        manifest.payload.schema_version
    );
    let payload = serde_json::to_vec(&manifest.payload)?;
    verify_signed_bytes(&payload, &manifest.signature)
        .context("Studio patches manifest signature verification failed")
}

#[cfg(test)]
fn verify_studio_manifest_with_key(
    manifest: &SignedStudioPatchesManifest,
    public_key_b64: &str,
) -> Result<()> {
    anyhow::ensure!(
        manifest.payload.schema_version == 1,
        "Unsupported studio-patches manifest schemaVersion {}",
        manifest.payload.schema_version
    );
    let payload = serde_json::to_vec(&manifest.payload)?;
    crate::app::update::verify_signed_bytes_with_key(&payload, &manifest.signature, public_key_b64)
        .context("Studio patches manifest signature verification failed")
}

fn load_bytes_from_source(source: &str) -> Result<Vec<u8>> {
    if source.starts_with("http://") || source.starts_with("https://") {
        return crate::system::tools::download(source);
    }
    let path = source.strip_prefix("file://").unwrap_or(source);
    fs::read(path).with_context(|| format!("Failed to read {path}"))
}

fn fetch_manifest(source: &str) -> Result<SignedStudioPatchesManifest> {
    let raw = load_bytes_from_source(source)?;
    let manifest: SignedStudioPatchesManifest = serde_json::from_slice(&raw)
        .with_context(|| format!("Invalid studio-patches manifest JSON from {source}"))?;
    verify_studio_manifest(&manifest)?;
    Ok(manifest)
}

fn install_patch_entry_in(
    root: &Path,
    entry: &StudioPatchEntry,
    fetch_artifact: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    anyhow::ensure!(
        is_valid_studio_version(&entry.studio_version),
        "Invalid Studio version label in patch entry: {}",
        entry.studio_version
    );
    let dir = root.join(&entry.studio_version);
    fs::create_dir_all(&dir)?;

    let mut helpers_changed = false;
    if let Some(win) = &entry.windows_x64 {
        for kind in [
            HelperKind::StudioHelper,
            HelperKind::Audio,
            HelperKind::Fps,
            HelperKind::Launch,
        ] {
            if let Some(artifact) = kind.artifact(&win.helpers) {
                let target_path = dir.join(kind.file_name());
                let already_valid = fs::read(&target_path).ok().is_some_and(|existing| {
                    sha256_hex(&existing).eq_ignore_ascii_case(artifact.sha256.trim())
                });
                if already_valid {
                    continue;
                }
                let bytes = fetch_artifact(&artifact.url).with_context(|| {
                    format!(
                        "Failed to download {} for Studio {}",
                        kind.file_name(),
                        entry.studio_version
                    )
                })?;
                let actual = sha256_hex(&bytes);
                anyhow::ensure!(
                    actual.eq_ignore_ascii_case(artifact.sha256.trim()),
                    "SHA-256 mismatch for {} (Studio {}): expected {}, got {}",
                    kind.file_name(),
                    entry.studio_version,
                    artifact.sha256,
                    actual
                );
                atomic_write_file(&target_path, &bytes)?;
                helpers_changed = true;
            }
        }
    }

    let metadata_matches =
        read_installed_patch_in(root, &entry.studio_version).as_ref() == Some(entry);
    if helpers_changed || !metadata_matches {
        let encoded = serde_json::to_vec_pretty(entry)?;
        atomic_write_file(&dir.join("patch.json"), &encoded)?;
    }
    Ok(dir)
}

fn read_installed_patch_in(root: &Path, studio_version: &str) -> Option<StudioPatchEntry> {
    if !is_valid_studio_version(studio_version) {
        return None;
    }
    let path = root.join(studio_version).join("patch.json");
    let raw = fs::read(path).ok()?;
    let entry: StudioPatchEntry = serde_json::from_slice(&raw).ok()?;
    (entry.studio_version == studio_version).then_some(entry)
}

#[cfg(test)]
fn read_helper_bytes_in(root: &Path, studio_version: &str, kind: HelperKind) -> Option<Vec<u8>> {
    let entry = read_installed_patch_in(root, studio_version)?;
    read_helper_bytes_for_entry(root, &entry, kind)
}

#[cfg(any(windows, test))]
fn read_helper_bytes_for_entry(
    root: &Path,
    entry: &StudioPatchEntry,
    kind: HelperKind,
) -> Option<Vec<u8>> {
    let artifact = kind.artifact(&entry.windows_x64.as_ref()?.helpers)?;
    let bytes = fs::read(root.join(&entry.studio_version).join(kind.file_name())).ok()?;
    sha256_hex(&bytes)
        .eq_ignore_ascii_case(artifact.sha256.trim())
        .then_some(bytes)
}

#[cfg(any(windows, test))]
fn parse_published_at_unix(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    let (date, time) = match trimmed.split_once('T') {
        Some((date, rest)) => (date, Some(rest.strip_suffix('Z').unwrap_or(rest))),
        None => (trimmed, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let (hour, minute, second) = if let Some(time) = time {
        let mut t = time.split(':');
        let h: i64 = t.next()?.parse().ok()?;
        let m: i64 = t.next()?.parse().ok()?;
        let s: i64 = t.next()?.split('.').next()?.parse().ok()?;
        if t.next().is_some()
            || !(0..24).contains(&h)
            || !(0..60).contains(&m)
            || !(0..60).contains(&s)
        {
            return None;
        }
        (h, m, s)
    } else {
        (0, 0, 0)
    };
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

#[cfg(any(windows, test))]
fn patch_helpers_newer_than_build(published_at: &str, build_unix: u64) -> bool {
    let Some(patch_unix) = parse_published_at_unix(published_at) else {
        return false;
    };
    patch_unix > build_unix
}

#[cfg(windows)]
fn build_timestamp_unix() -> u64 {
    crate::app::build::TIMESTAMP_UNIX
        .parse::<u64>()
        .unwrap_or(0)
}

/// The version of a Studio's program, read once for each program at its path:
/// Wine reads all of it for that.
#[cfg(windows)]
pub(crate) fn studio_file_version(path: &Path) -> Option<String> {
    type Known = HashMap<(PathBuf, u64, Option<SystemTime>), Option<String>>;
    static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();
    let file = fs::metadata(path).ok()?;
    let program = (path.to_owned(), file.len(), file.modified().ok());
    let mut known = KNOWN.get_or_init(Mutex::default).lock_recover();
    let version = known.entry(program);
    version
        .or_insert_with(|| read_studio_file_version(path))
        .clone()
}

#[cfg(windows)]
fn read_studio_file_version(path: &Path) -> Option<String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }

    // Prefer StringFileInfo\...\FileVersion because Roblox's 4th component
    // (e.g. 7491426) overflows VS_FIXEDFILEINFO's 16-bit word (20322).
    let trans_query: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
    let mut trans_ptr: *mut c_void = std::ptr::null_mut();
    let mut trans_len = 0u32;
    let mut lang_pairs = Vec::new();
    if unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            trans_query.as_ptr(),
            &mut trans_ptr,
            &mut trans_len,
        )
    } != 0
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let words = unsafe { std::slice::from_raw_parts(trans_ptr as *const u16, 2) };
        lang_pairs.push((words[0], words[1]));
    }
    lang_pairs.push((0x0409, 0x04B0));
    for (lang, codepage) in lang_pairs {
        let query: Vec<u16> = format!("\\StringFileInfo\\{lang:04X}{codepage:04X}\\FileVersion\0")
            .encode_utf16()
            .collect();
        let mut str_ptr: *mut c_void = std::ptr::null_mut();
        let mut str_len = 0u32;
        if unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                query.as_ptr(),
                &mut str_ptr,
                &mut str_len,
            )
        } != 0
            && !str_ptr.is_null()
            && str_len > 1
        {
            let units =
                unsafe { std::slice::from_raw_parts(str_ptr as *const u16, str_len as usize) };
            let trimmed_len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let normalized = String::from_utf16_lossy(&units[..trimmed_len])
                .split([',', '.'])
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(".");
            if is_valid_studio_version(&normalized) {
                return Some(normalized);
            }
        }
    }

    let root: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();
    let mut info: *mut c_void = std::ptr::null_mut();
    let mut length = 0u32;
    let found =
        unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut length) };
    if found == 0 || info.is_null() || (length as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let fixed = unsafe { std::ptr::read_unaligned(info as *const VS_FIXEDFILEINFO) };
    Some(format!(
        "{}.{}.{}.{}",
        fixed.dwFileVersionMS >> 16,
        fixed.dwFileVersionMS & 0xffff,
        fixed.dwFileVersionLS >> 16,
        fixed.dwFileVersionLS & 0xffff
    ))
}

#[cfg(windows)]
pub(crate) fn installed_studio_versions() -> Vec<(String, PathBuf)> {
    let Some(local_app_data) = env::var_os("LOCALAPPDATA") else {
        return Vec::new();
    };
    let versions_dir = PathBuf::from(local_app_data)
        .join("Roblox")
        .join("Versions");
    let Ok(entries) = fs::read_dir(versions_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let exe = entry.path().join("RobloxStudioBeta.exe");
        if exe.is_file()
            && let Some(version) = studio_file_version(&exe)
        {
            found.push((version, exe));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.dedup_by(|a, b| a.0 == b.0);
    found
}

#[cfg(not(windows))]
pub(crate) fn installed_studio_versions() -> Vec<(String, PathBuf)> {
    Vec::new()
}

#[cfg(windows)]
pub(crate) fn installed_patch_for_executable(path: &Path) -> Option<StudioPatchEntry> {
    let version = studio_file_version(path)?;
    let root = patches_root().ok()?;
    read_installed_patch_in(&root, &version)
}

/// The flags that Renium gives Studio.
pub(crate) const STUDIO_FLAGS: [(&str, &str); 3] = [
    // Studio warns of low resources, and with one more window refuses to open,
    // once the open ones reach a count it derives from the machine's memory. A
    // test with several clients beside other open places gets there. Both notes
    // depend on these two alone.
    ("FIntStudioMaxInstanceCount", "100000"),
    ("FIntStudioPerInstanceMemoryMB", "1"),
    // Each window of a test asks the one that started it for the arguments,
    // and runs without them when a busy computer needs more than 4 s for that.
    // One that nobody answers, as when a test of another Studio ends just then,
    // waits for all of this.
    (
        "FIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs",
        "10000",
    ),
];

/// Where Studio reads local flags: in the user's Roblox folder, and only
/// without that file beside its program.
pub(crate) const FLAG_FILE: &str = "ClientSettings/ClientAppSettings.json";

type Flags = serde_json::Map<String, serde_json::Value>;

pub(crate) fn leaves_studio_flags() -> bool {
    cfg!(test) || env::var_os("RENIUM_NO_STUDIO_PATCHES").is_some_and(|v| v == "1")
}

/// Sets them for every Studio that starts from now on.
#[cfg(not(target_os = "linux"))]
pub(crate) fn set_studio_flags(executable: &Path) {
    if !leaves_studio_flags()
        && let Some(settings) = crate::app::setup::studio_settings_file()
    {
        place_studio_flags(
            &settings.with_file_name(FLAG_FILE),
            &executable.with_file_name(FLAG_FILE),
            cfg!(target_os = "macos"),
        );
    }
}

/// A shared file hides the one beside a program, where users and Renium Studio
/// keep flags of their own. So Renium makes one only where a file beside the
/// program would break its signature (`sealed`), and gives way to such flags.
pub(crate) fn place_studio_flags(shared: &Path, beside: &Path, sealed: bool) {
    let is_ours = |(name, value): (&String, &serde_json::Value)| {
        STUDIO_FLAGS.contains(&(name.as_str(), value.as_str().unwrap_or_default()))
    };
    let (Ok(own), Ok(older)) = (flags_in(shared), flags_in(beside)) else {
        return;
    };
    match (own, older) {
        (Some(own), older) if older.is_none() || !own.iter().all(is_ours) => {
            add_studio_flags(shared, own);
        }
        (own, Some(older)) => {
            if own.is_some() {
                let _ = fs::remove_file(shared);
            }
            add_studio_flags(beside, older);
        }
        _ => add_studio_flags(if sealed { shared } else { beside }, Flags::new()),
    }
}

/// The flags in `file`, which may be missing.
fn flags_in(file: &Path) -> Result<Option<Flags>> {
    match fs::read(file) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Values the user set stay.
fn add_studio_flags(file: &Path, mut flags: Flags) {
    let known = flags.len();
    for (name, value) in STUDIO_FLAGS {
        flags.entry(name).or_insert_with(|| json!(value));
    }
    if flags.len() != known
        && let Ok(bytes) = serde_json::to_vec_pretty(&flags)
    {
        let _ = atomic_write_file(file, &bytes);
    }
}

#[cfg(windows)]
pub(crate) fn helper_bytes_for_executable(path: &Path, kind: HelperKind) -> Option<Vec<u8>> {
    if env::var_os("RENIUM_NO_STUDIO_PATCHES").is_some_and(|v| v == "1") {
        return None;
    }
    let root = patches_root().ok().filter(|root| root.is_dir())?;
    let version = studio_file_version(path)?;
    let entry = read_installed_patch_in(&root, &version)?;
    if !patch_helpers_newer_than_build(&entry.published_at, build_timestamp_unix()) {
        return None;
    }
    read_helper_bytes_for_entry(&root, &entry, kind)
}

#[cfg(windows)]
fn sync_check_due(last_check_unix: Option<u64>, now_unix: u64, has_unpatched_studio: bool) -> bool {
    let Some(last) = last_check_unix else {
        return true;
    };
    let elapsed = now_unix.saturating_sub(last);
    if has_unpatched_studio {
        elapsed >= MISSING_PATCH_RETRY_SECS
    } else {
        elapsed >= BACKGROUND_SYNC_INTERVAL_SECS
    }
}

#[cfg(windows)]
fn read_last_sync_unix_in(root: &Path) -> Option<u64> {
    fs::read_to_string(root.join(LAST_SYNC_FILE))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

#[cfg(windows)]
fn write_last_sync_unix_in(root: &Path, now_unix: u64) {
    let _ = fs::create_dir_all(root);
    let _ = atomic_write_file(&root.join(LAST_SYNC_FILE), now_unix.to_string().as_bytes());
}

#[cfg(windows)]
fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(windows)]
pub(crate) fn maybe_spawn_background_sync() {
    if let Some(mut command) = background_sync(now_unix_secs()) {
        let _ = command.spawn();
    }
}

/// What fetches the patches when that is due `now`, which is then noted.
#[cfg(windows)]
fn background_sync(now: u64) -> Option<Command> {
    if env::var_os("RENIUM_NO_STUDIO_PATCHES").is_some_and(|v| v == "1") {
        return None;
    }
    let root = patches_root().ok()?;
    let last_sync = read_last_sync_unix_in(&root);
    if !sync_check_due(last_sync, now, true) {
        return None;
    }
    let studios = installed_studio_versions();
    if studios.is_empty() {
        return None;
    }
    let has_unpatched = studios
        .iter()
        .any(|(version, _)| read_installed_patch_in(&root, version).is_none());
    if !sync_check_due(last_sync, now, has_unpatched) {
        return None;
    }
    let executable = env::current_exe().ok()?;
    write_last_sync_unix_in(&root, now);
    let mut command = Command::new(executable);
    command
        .args(["native-patch", "update"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Some(command)
}

#[cfg(windows)]
pub(crate) fn maybe_auto_fetch_for_executable(path: &Path) -> bool {
    if env::var_os("RENIUM_NO_STUDIO_PATCHES").is_some_and(|v| v == "1") {
        return false;
    }
    let Some(version) = studio_file_version(path) else {
        return false;
    };
    static ATTEMPTS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let attempts = ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut map) = attempts.lock() {
        if map
            .get(&version)
            .is_some_and(|last| last.elapsed() < AUTO_FETCH_COOLDOWN)
        {
            return false;
        }
        map.insert(version.clone(), Instant::now());
    }
    let source = env::var("RENIUM_STUDIO_PATCH_MANIFEST")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_STUDIO_PATCH_MANIFEST.to_string());
    let Ok(manifest) = fetch_manifest(&source) else {
        return false;
    };
    let Some(entry) = manifest.payload.patches.get(&version) else {
        return false;
    };
    let Ok(root) = patches_root() else {
        return false;
    };
    install_patch_entry_in(&root, entry, load_bytes_from_source).is_ok()
}

fn list_installed_patches_in(root: &Path) -> Vec<StudioPatchEntry> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(version) = name.to_str() else {
            continue;
        };
        if let Some(patch) = read_installed_patch_in(root, version) {
            out.push(patch);
        }
    }
    out.sort_by(|a, b| b.studio_version.cmp(&a.studio_version));
    out
}

fn resolve_manifest_source(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| {
            env::var("RENIUM_STUDIO_PATCH_MANIFEST")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_STUDIO_PATCH_MANIFEST.to_string())
}

pub(crate) fn command(args: NativePatchArgs) -> Result<()> {
    let root = patches_root()?;
    match args.command {
        NativePatchCommand::Status => {
            let local_studios: Vec<_> = installed_studio_versions()
                .into_iter()
                .map(|(version, path)| json!({ "studioVersion": version, "path": path }))
                .collect();
            let installed = list_installed_patches_in(&root);
            print_json_output(
                &json!({
                    "ok": true,
                    "patchesDir": root,
                    "manifest": resolve_manifest_source(None),
                    "localStudios": local_studios,
                    "installedPatches": installed,
                }),
                false,
            )?;
            Ok(())
        }
        NativePatchCommand::List(list_args) => {
            let source = resolve_manifest_source(list_args.manifest.as_deref());
            let manifest = fetch_manifest(&source)?;
            let patches: Vec<_> = manifest.payload.patches.values().collect();
            print_json_output(
                &json!({
                    "ok": true,
                    "manifest": source,
                    "generatedAtUnix": manifest.payload.generated_at_unix,
                    "patches": patches,
                }),
                false,
            )?;
            Ok(())
        }
        NativePatchCommand::Update(update_args) => {
            let source = resolve_manifest_source(update_args.manifest.as_deref());
            let manifest = fetch_manifest(&source)?;
            let targets: Vec<String> = if let Some(studio) = update_args.studio {
                vec![studio]
            } else {
                let local: Vec<String> = installed_studio_versions()
                    .into_iter()
                    .map(|(v, _)| v)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if local.is_empty() {
                    manifest.payload.patches.keys().cloned().collect()
                } else {
                    local
                }
            };
            let mut installed = Vec::new();
            let mut unavailable = Vec::new();
            for version in targets {
                if let Some(entry) = manifest.payload.patches.get(&version) {
                    let dir = install_patch_entry_in(&root, entry, load_bytes_from_source)?;
                    installed.push(json!({
                        "studioVersion": entry.studio_version,
                        "patchRevision": entry.patch_revision,
                        "releaseTag": entry.release_tag,
                        "installedDir": dir,
                    }));
                } else {
                    unavailable.push(version);
                }
            }
            #[cfg(windows)]
            write_last_sync_unix_in(&root, now_unix_secs());
            if installed.is_empty() && !unavailable.is_empty() {
                bail!(
                    "No signed Studio patch found in {source} for Studio version(s): {}",
                    unavailable.join(", ")
                );
            }
            print_json_output(
                &json!({
                    "ok": true,
                    "manifest": source,
                    "installed": installed,
                    "unavailable": unavailable,
                }),
                false,
            )?;
            Ok(())
        }
        NativePatchCommand::Clear(clear_args) => {
            let mut removed = Vec::new();
            if let Some(studio) = clear_args.studio {
                anyhow::ensure!(
                    is_valid_studio_version(&studio),
                    "Invalid Studio version: {studio}"
                );
                let dir = root.join(&studio);
                if dir.exists() {
                    fs::remove_dir_all(&dir)?;
                    removed.push(studio);
                }
            } else if root.exists() {
                for entry in list_installed_patches_in(&root) {
                    removed.push(entry.studio_version);
                }
                fs::remove_dir_all(&root)?;
            }
            print_json_output(
                &json!({
                    "ok": true,
                    "removed": removed,
                }),
                false,
            )?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn the_flags_are_where_studio_reads_them_and_hide_no_other_flag() {
        let root = crate::tests::support::temp_dir("studio-flags");
        let [shared, beside] = ["user", "program"].map(|folder| root.join(folder).join(FLAG_FILE));
        let raised = r#"{"FIntStudioMaxInstanceCount":"100000","FIntStudioPerInstanceMemoryMB":"1","FIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs":"10000"}"#;
        let other = r#"{"FFlagOther":"True"}"#;
        let with_other = r#"{"FFlagOther":"True","FIntStudioMaxInstanceCount":"100000","FIntStudioPerInstanceMemoryMB":"1","FIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs":"10000"}"#;
        let own = r#"{"FIntStudioMaxInstanceCount":"4"}"#;
        let with_own = r#"{"FIntStudioMaxInstanceCount":"4","FIntStudioPerInstanceMemoryMB":"1","FIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs":"10000"}"#;
        let broken = "{ not json";
        for (sealed, before, after) in [
            (false, [None, None], [None, Some(raised)]),
            (true, [None, None], [Some(raised), None]),
            (false, [None, Some(other)], [None, Some(with_other)]),
            (true, [Some(raised), None], [Some(raised), None]),
            (true, [Some(raised), Some(other)], [None, Some(with_other)]),
            (
                false,
                [Some(other), Some(other)],
                [Some(with_other), Some(other)],
            ),
            (
                true,
                [Some(own), Some(other)],
                [Some(with_own), Some(other)],
            ),
            (true, [Some(broken), None], [Some(broken), None]),
            (false, [None, Some(broken)], [None, Some(broken)]),
        ] {
            let files = [&shared, &beside];
            for (file, text) in files.into_iter().zip(before) {
                let _ = fs::remove_file(file);
                if let Some(text) = text {
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, text).unwrap();
                }
            }
            place_studio_flags(&shared, &beside, sealed);
            let value = |text: String| {
                serde_json::from_str::<serde_json::Value>(&text).unwrap_or(json!(text))
            };
            assert_eq!(
                files.map(|file| fs::read_to_string(file).ok().map(value)),
                after.map(|text| text.map(|text| value(text.to_owned()))),
                "{sealed} {before:?}"
            );
        }
        let _ = fs::remove_dir_all(root);
    }

    fn patch(version: &str, published_at: &str, helper: &[u8]) -> StudioPatchEntry {
        StudioPatchEntry {
            studio_version: version.to_string(),
            patch_revision: 1,
            release_tag: format!("studio-patch-{version}"),
            published_at: published_at.to_string(),
            notes: String::new(),
            windows_x64: Some(WindowsPatchPayload {
                helpers: StudioHelperArtifacts {
                    studio_helper: Some(PatchArtifact {
                        url: format!("https://github.com/{version}.dll"),
                        sha256: sha256_hex(helper),
                    }),
                    ..Default::default()
                },
                ..Default::default()
            }),
        }
    }

    /// An entry of a version resource with the entries in it.
    #[cfg(windows)]
    fn version_entry(key: &str, text: bool, value: &[u8], inner: &[Vec<u8>]) -> Vec<u8> {
        let words = |values: &[u16]| {
            let bytes = values.iter().flat_map(|value| value.to_le_bytes());
            bytes.collect::<Vec<_>>()
        };
        let units = if text { value.len() / 2 } else { value.len() };
        let mut entry = words(&[0, units as u16, text.into()]);
        entry.extend(words(&key.encode_utf16().chain([0]).collect::<Vec<_>>()));
        for part in std::iter::once(value).chain(inner.iter().map(Vec::as_slice)) {
            entry.resize(entry.len().next_multiple_of(4), 0);
            entry.extend(part);
        }
        let length = words(&[entry.len() as u16]);
        entry[..2].copy_from_slice(&length);
        entry
    }

    /// Gives a program the version 0.742.0.15474 as numbers, and `told` as the
    /// text for one language, which the program may name.
    #[cfg(windows)]
    fn set_version(program: &Path, (language, named): (&str, Option<[u16; 2]>), told: &str) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::{
            BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
        };
        let utf16 = |text: &str| {
            let units = text.encode_utf16().chain([0]);
            units.flat_map(u16::to_le_bytes).collect::<Vec<_>>()
        };
        let told = version_entry("FileVersion", true, &utf16(told), &[]);
        let table = version_entry(language, true, &[], &[told]);
        let mut parts = vec![version_entry("StringFileInfo", true, &[], &[table])];
        if let Some(named) = named {
            let named = named.map(u16::to_le_bytes).concat();
            let named = version_entry("Translation", false, &named, &[]);
            parts.push(version_entry("VarFileInfo", true, &[], &[named]));
        }
        let numbers = [742_u32, 15474, 742, 15474];
        let mut fixed = vec![0xFEEF_04BD_u32, 0x0001_0000];
        fixed.extend(numbers);
        fixed.extend([0x3F, 0, 0x0004_0004, 1, 0, 0, 0]);
        let fixed = fixed.iter().flat_map(|value| value.to_le_bytes());
        let fixed = fixed.collect::<Vec<_>>();
        let version = version_entry("VS_VERSION_INFO", false, &fixed, &parts);
        let path = program.as_os_str().encode_wide().chain([0]);
        let path = path.collect::<Vec<_>>();
        const VERSION: *const u16 = 16 as _;
        // SAFETY: the path ends with a zero, and the resource outlives the call.
        unsafe {
            let file = BeginUpdateResourceW(path.as_ptr(), 1);
            assert!(!file.is_null(), "{}", std::io::Error::last_os_error());
            let (data, length) = (version.as_ptr().cast(), version.len() as u32);
            assert_ne!(
                UpdateResourceW(file, VERSION, 1 as _, 0x0409, data, length),
                0
            );
            assert_ne!(EndUpdateResourceW(file, 0), 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_version_of_a_studio_is_the_one_it_tells_in_full() {
        if !crate::tests::support::runs_for_a_new_user(
            "studio::native::patches::tests::the_version_of_a_studio_is_the_one_it_tells_in_full",
        ) {
            return;
        }
        let versions = PathBuf::from(env::var_os("LOCALAPPDATA").unwrap());
        let versions = versions.join("Roblox").join("Versions");
        assert!(installed_studio_versions().is_empty());
        let studio = |folder: &str, language, told| {
            let program = versions.join(folder).join("RobloxStudioBeta.exe");
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            let system = PathBuf::from(env::var_os("SystemRoot").unwrap());
            fs::copy(system.join("System32").join("ping.exe"), &program).unwrap();
            set_version(&program, language, told);
            program
        };
        let german = ("040704B0", Some([0x0407, 0x04B0]));
        let english = ("040904B0", None);
        let told = "0, 742, 0, 7421042";
        let studios = [
            (studio("version-a", german, told), "0.742.0.7421042"),
            (
                studio("version-b", english, "0, 743, 0, 7431043"),
                "0.743.0.7431043",
            ),
            (studio("version-c", english, "of today"), "0.742.0.15474"),
            (studio("version-d", english, told), "0.742.0.7421042"),
        ];
        fs::create_dir_all(versions.join("version-e")).unwrap();
        for (program, version) in &studios {
            let read = studio_file_version(program);
            assert_eq!(read.as_deref(), Some(*version), "{}", program.display());
        }
        let installed = installed_studio_versions();
        let each = installed.iter().map(|(version, _)| version.as_str());
        let newest_first = ["0.743.0.7431043", "0.742.0.7421042", "0.742.0.15474"];
        assert_eq!(each.collect::<Vec<_>>(), newest_first);
        for (version, program) in &installed {
            assert!(studios.contains(&(program.clone(), version.as_str())));
        }
    }

    #[cfg(windows)]
    #[test]
    fn renium_remembers_when_it_last_looked_for_patches() {
        let root = crate::tests::support::temp_dir("patches-looked");
        assert_eq!(read_last_sync_unix_in(&root), None);
        let now = now_unix_secs();
        assert!(now > 1_700_000_000);
        write_last_sync_unix_in(&root, now);
        assert_eq!(read_last_sync_unix_in(&root), Some(now));
    }

    #[cfg(windows)]
    #[test]
    fn patches_are_looked_for_sooner_while_a_studio_lacks_one() {
        if !crate::tests::support::runs_for_a_new_user(
            "studio::native::patches::tests::patches_are_looked_for_sooner_while_a_studio_lacks_one",
        ) {
            return;
        }
        let first = 1_700_000_000;
        let root = patches_root().unwrap();
        assert!(background_sync(first).is_none(), "there is no Studio");
        assert_eq!(read_last_sync_unix_in(&root), None);
        let local = PathBuf::from(env::var_os("LOCALAPPDATA").unwrap());
        let studio = local.join("Roblox/Versions/version-a/RobloxStudioBeta.exe");
        fs::create_dir_all(studio.parent().unwrap()).unwrap();
        let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
        fs::copy(system.join("kernel32.dll"), &studio).unwrap();

        let looks = |now: u64| {
            let command = background_sync(now)?;
            assert_eq!(read_last_sync_unix_in(&root), Some(now));
            let said = command.get_args().map(|word| word.to_str().unwrap());
            assert_eq!(said.collect::<Vec<_>>(), ["native-patch", "update"]);
            Some(now)
        };
        assert!(looks(first).is_some());
        assert!(looks(first + 299).is_none());
        let second = looks(first + 300).unwrap();
        let version = studio_file_version(&studio).unwrap();
        let patch = patch(&version, "2099-01-01", b"the helper");
        install_patch_entry_in(&root, &patch, |_| Ok(b"the helper".to_vec())).unwrap();
        assert!(looks(second + 1799).is_none());
        let third = looks(second + 1800).unwrap();

        let switch = |to: &str| {
            // SAFETY: the test runs alone in its process.
            unsafe { env::set_var("RENIUM_NO_STUDIO_PATCHES", to) };
        };
        let helper = || helper_bytes_for_executable(&studio, HelperKind::StudioHelper);
        switch("1");
        assert!(looks(third + 1800).is_none());
        assert_eq!(helper(), None);
        switch("0");
        assert!(looks(third + 1800).is_some());
        assert_eq!(helper().as_deref(), Some(&b"the helper"[..]));
    }

    #[cfg(windows)]
    #[test]
    fn a_studio_that_needs_a_patch_gets_it_by_itself() {
        use crate::tests::support::{runs_for_a_new_user, signing_key};
        use crate::tests::web::{Answer, Web};
        if !runs_for_a_new_user(
            "studio::native::patches::tests::a_studio_that_needs_a_patch_gets_it_by_itself",
        ) {
            return;
        }
        let folder = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
        let studio = folder.join("kernel32.dll");
        let version = studio_file_version(&studio).unwrap();
        let helper = b"the helper";
        let signed = |published_at: &str| {
            let patch = patch(&version, published_at, helper);
            let signed = signed_fixture(&signing_key(), [(version.clone(), patch)].into());
            serde_json::to_vec(&signed).unwrap()
        };
        let manifest = signed("2099-01-01");
        let web = Web::saying(move |asked| {
            let is_manifest = asked.address.ends_with("/studio-patches/manifest.json");
            Some(Answer::from(if is_manifest {
                &manifest[..]
            } else {
                helper
            }))
        });
        assert!(installed_patch_for_executable(&studio).is_none());
        assert!(!maybe_auto_fetch_for_executable(
            &folder.join("no such file")
        ));
        assert!(maybe_auto_fetch_for_executable(&studio));
        assert_eq!(web.asked().len(), 2);
        let held = installed_patch_for_executable(&studio).unwrap();
        assert_eq!(held.studio_version, version);
        assert!(
            !maybe_auto_fetch_for_executable(&studio),
            "asked again at once"
        );
        assert!(web.asked().is_empty());

        let newer = |published_at: &str| {
            let root = patches_root().unwrap();
            let patch = patch(&version, published_at, helper);
            install_patch_entry_in(&root, &patch, |_| Ok(helper.to_vec())).unwrap();
            helper_bytes_for_executable(&studio, HelperKind::StudioHelper)
        };
        assert_eq!(newer("2099-01-01").as_deref(), Some(&helper[..]));
        assert_eq!(newer("2020-01-01"), None, "this Renium brings a newer one");
    }

    #[test]
    fn a_patch_is_taken_only_as_it_was_signed_and_once() {
        use crate::tests::support::{runs_for_a_new_user, signing_key};
        use crate::tests::web::{Answer, Web};
        use clap::Parser as _;
        use std::sync::{Arc, Mutex};

        if !runs_for_a_new_user(
            "studio::native::patches::tests::a_patch_is_taken_only_as_it_was_signed_and_once",
        ) {
            return;
        }
        let helper = b"the helper";
        let signed = |key: SigningKey| {
            let versions = ["0.749.0.1", "0.750.0.2"];
            let patches =
                versions.map(|version| (version.to_string(), patch(version, "2026-12-02", helper)));
            serde_json::to_vec(&signed_fixture(&key, patches.into())).unwrap()
        };
        let served = Arc::new(Mutex::new((signed(signing_key()), helper.to_vec())));
        let serves = Arc::clone(&served);
        let web = Web::saying(move |asked| {
            let (manifest, dll) = &*serves.lock().unwrap();
            let is_manifest = asked.address.ends_with("/studio-patches/manifest.json");
            Some(Answer::from(if is_manifest { &manifest[..] } else { dll }))
        });
        let run = |words: &[&str]| {
            let typed = [&["rbx", "native-patch"][..], words].concat();
            let typed = crate::cli::Cli::try_parse_from(typed).unwrap().command;
            let crate::cli::Commands::NativePatch(args) = typed else {
                unreachable!()
            };
            command(args).map_err(|error| format!("{error:#}"))
        };
        let update = || run(&["update", "--studio", "0.749.0.1"]);
        let held = |version: &str| {
            let root = patches_root().unwrap();
            read_helper_bytes_in(&root, version, HelperKind::StudioHelper)
        };

        served.lock().unwrap().0 = signed(SigningKey::from_bytes(&[8; 32]));
        let told = update().unwrap_err();
        assert!(told.contains("signature verification failed"), "{told}");
        *served.lock().unwrap() = (signed(signing_key()), b"another helper".to_vec());
        let told = update().unwrap_err();
        assert!(told.contains("SHA-256 mismatch"), "{told}");
        assert_eq!(held("0.749.0.1"), None);

        served.lock().unwrap().1 = helper.to_vec();
        update().unwrap();
        assert_eq!(held("0.749.0.1").as_deref(), Some(&helper[..]));
        assert_eq!(held("0.750.0.2"), None, "one nobody asked for");
        web.asked();
        update().unwrap();
        assert_eq!(web.asked().len(), 1, "what is there is not fetched again");
        let told = run(&["update", "--studio", "0.1.0.0"]).unwrap_err();
        assert!(told.contains("No signed Studio patch found"), "{told}");

        run(&["update", "--studio", "0.750.0.2"]).unwrap();
        run(&["clear", "--studio", "0.750.0.2"]).unwrap();
        assert_eq!(held("0.750.0.2"), None);
        assert!(held("0.749.0.1").is_some(), "a clear took the other patch");
        run(&["clear"]).unwrap();
        assert!(!patches_root().unwrap().exists());
    }

    fn signed_fixture(
        key: &SigningKey,
        patches: BTreeMap<String, StudioPatchEntry>,
    ) -> SignedStudioPatchesManifest {
        let payload = StudioPatchesPayload {
            schema_version: 1,
            generated_at_unix: 1_796_200_000,
            patches,
        };
        let bytes = serde_json::to_vec(&payload).unwrap();
        let sig = key.sign(&bytes);
        SignedStudioPatchesManifest {
            payload,
            signature: base64::encode(sig.to_bytes()),
        }
    }

    #[test]
    fn signed_manifest_verifies_and_rejects_tampering() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pub_b64 = base64::encode(key.verifying_key().to_bytes());
        let mut patches = BTreeMap::new();
        patches.insert(
            "0.749.0.7491426".to_string(),
            StudioPatchEntry {
                studio_version: "0.749.0.7491426".to_string(),
                patch_revision: 1,
                release_tag: "studio-patch-0.749.0.7491426".to_string(),
                published_at: "2026-12-02".to_string(),
                notes: "Studio 0.749 submitter".to_string(),
                windows_x64: Some(WindowsPatchPayload {
                    image_sha256: None,
                    locators: StudioLocatorsPatch {
                        submit_task_rva: Some("0x29b77f0".to_string()),
                        ..Default::default()
                    },
                    helpers: StudioHelperArtifacts::default(),
                }),
            },
        );
        let mut manifest = signed_fixture(&key, patches);
        verify_studio_manifest_with_key(&manifest, &pub_b64).unwrap();

        // Tampering with an RVA invalidates the Ed25519 signature.
        manifest
            .payload
            .patches
            .get_mut("0.749.0.7491426")
            .unwrap()
            .windows_x64
            .as_mut()
            .unwrap()
            .locators
            .submit_task_rva = Some("0x1111111".to_string());
        assert!(verify_studio_manifest_with_key(&manifest, &pub_b64).is_err());
    }

    #[test]
    fn store_keeps_multiple_studio_versions_for_rollback_and_verifies_helper_sha256() {
        let scratch = env::temp_dir().join(format!(
            "renium-studio-patch-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&scratch);
        });

        let dll_748 = b"MZ-helper-748";
        let dll_749 = b"MZ-helper-749";
        let entry_748 = StudioPatchEntry {
            studio_version: "0.748.0.7481526".to_string(),
            patch_revision: 1,
            release_tag: "studio-patch-0.748.0.7481526".to_string(),
            published_at: "2026-12-01".to_string(),
            notes: "Studio 0.748".to_string(),
            windows_x64: Some(WindowsPatchPayload {
                image_sha256: None,
                locators: StudioLocatorsPatch {
                    submit_task_rva: Some("0x28b1280".to_string()),
                    ..Default::default()
                },
                helpers: StudioHelperArtifacts {
                    studio_helper: Some(PatchArtifact {
                        url: "mem://748".to_string(),
                        sha256: sha256_hex(dll_748),
                    }),
                    ..Default::default()
                },
            }),
        };
        let entry_749 = StudioPatchEntry {
            studio_version: "0.749.0.7491426".to_string(),
            patch_revision: 1,
            release_tag: "studio-patch-0.749.0.7491426".to_string(),
            published_at: "2026-12-02".to_string(),
            notes: "Studio 0.749".to_string(),
            windows_x64: Some(WindowsPatchPayload {
                image_sha256: None,
                locators: StudioLocatorsPatch {
                    submit_task_rva: Some("0x29b77f0".to_string()),
                    ..Default::default()
                },
                helpers: StudioHelperArtifacts {
                    studio_helper: Some(PatchArtifact {
                        url: "mem://749".to_string(),
                        sha256: sha256_hex(dll_749),
                    }),
                    ..Default::default()
                },
            }),
        };

        install_patch_entry_in(&scratch, &entry_748, |_| Ok(dll_748.to_vec())).unwrap();
        install_patch_entry_in(&scratch, &entry_749, |_| Ok(dll_749.to_vec())).unwrap();

        // Both Studio versions stay isolated and retrievable independently (rollback works).
        assert_eq!(
            read_helper_bytes_in(&scratch, "0.748.0.7481526", HelperKind::StudioHelper).as_deref(),
            Some(dll_748.as_slice())
        );
        assert_eq!(
            read_helper_bytes_in(&scratch, "0.749.0.7491426", HelperKind::StudioHelper).as_deref(),
            Some(dll_749.as_slice())
        );
        assert_eq!(
            read_installed_patch_in(&scratch, "0.748.0.7481526")
                .and_then(|p| p.windows_x64)
                .and_then(|w| w.locators.submit_task_rva)
                .and_then(|v| parse_hex_rva(&v)),
            Some(0x28b1280)
        );

        // Corrupting the on-disk DLL is rejected by SHA-256 verification.
        fs::write(
            scratch
                .join("0.749.0.7491426")
                .join(HelperKind::StudioHelper.file_name()),
            b"tampered",
        )
        .unwrap();
        assert!(
            read_helper_bytes_in(&scratch, "0.749.0.7491426", HelperKind::StudioHelper).is_none()
        );

        // Downloading an artifact with a mismatched SHA-256 is refused at install time.
        assert!(install_patch_entry_in(&scratch, &entry_749, |_| Ok(b"wrong".to_vec())).is_err());

        // Path-traversal version labels are rejected.
        let mut bad = entry_749.clone();
        bad.studio_version = "../evil".to_string();
        assert!(install_patch_entry_in(&scratch, &bad, |_| Ok(dll_749.to_vec())).is_err());
    }

    #[test]
    fn patch_helpers_do_not_downgrade_newer_renium_builds() {
        let dec2_midnight = parse_published_at_unix("2026-12-02").unwrap();
        let dec2_noon = parse_published_at_unix("2026-12-02T12:00:00Z").unwrap();
        let dec9_midnight = parse_published_at_unix("2026-12-09").unwrap();
        assert_eq!(dec2_noon - dec2_midnight, 12 * 3_600);
        assert_eq!(dec9_midnight - dec2_midnight, 7 * 86_400);
        // Older patch does not override a newer renium binary.
        assert!(!patch_helpers_newer_than_build("2026-12-02", dec2_noon));
        assert!(!patch_helpers_newer_than_build(
            "2026-12-02T12:00:00Z",
            dec2_noon
        ));
        // Future hotfix patch overrides an older renium binary.
        assert!(patch_helpers_newer_than_build("2026-12-09", dec2_noon));
        assert!(patch_helpers_newer_than_build(
            "2026-12-02T18:00:00Z",
            dec2_noon
        ));
        assert!(!patch_helpers_newer_than_build("not-a-date", 0));
    }
}
