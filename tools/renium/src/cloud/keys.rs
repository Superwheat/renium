//! Open Cloud API keys stored once per user, outside every project and
//! shell profile. At rest they are DPAPI-protected on Windows, kept in the
//! login Keychain on macOS, and in a 0600 file on Linux.
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::system::LockRecover;
use crate::system::files::read_if_there;

#[cfg(target_os = "macos")]
const SERVICE: &str = "renium.open-cloud";
static SELECTED: Mutex<Option<String>> = Mutex::new(None);

/// The `--key NAME` choice for this process; read wherever an API key is needed.
pub(crate) fn select(name: Option<String>) {
    *SELECTED.lock_recover() = name.filter(|value| !value.trim().is_empty());
}

pub(crate) fn selected() -> Option<String> {
    SELECTED.lock_recover().clone()
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Store {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<String>,
    #[serde(default)]
    keys: BTreeMap<String, StoredKey>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredKey {
    added_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protected: Option<String>,
}

pub(crate) const KEYS_FILE: &str = "private/api-keys.json";

fn storage_kind() -> &'static str {
    if cfg!(windows) {
        "dpapi"
    } else if cfg!(target_os = "macos") {
        "keychain"
    } else {
        "file"
    }
}

fn store_path() -> Result<PathBuf> {
    Ok(crate::app::update::lifecycle_state_dir()?.join(KEYS_FILE))
}

fn read_store(path: &Path) -> Result<Store> {
    read_if_there(path)?.map_or_else(
        || Ok(Store::default()),
        |text| {
            serde_json::from_str(&text)
                .with_context(|| format!("{} is not a valid key store", path.display()))
        },
    )
}

fn write_store(path: &Path, store: &Store) -> Result<()> {
    let parent = path.parent().context("Key store has no parent directory")?;
    create_private_dir(parent)?;
    let bytes = serde_json::to_vec_pretty(store)?;
    let temporary = parent.join(format!(".api-keys-{}.tmp", std::process::id()));
    write_private_file(&temporary, &bytes)?;
    fs::rename(&temporary, path).with_context(|| format!("Failed to write {}", path.display()))
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if !dir.is_dir() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("Failed to create {}", path.display()))?;
    file.write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("Failed to create {}", path.display()))
}

fn validate_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!("Key names use 1–64 letters, digits, '-', '_' or '.'");
    }
    Ok(name)
}

pub(crate) fn clean_secret(secret: &str) -> &str {
    secret.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

fn validate_secret(secret: &str) -> Result<&str> {
    let secret = clean_secret(secret);
    if secret.is_empty()
        || secret.len() > 4096
        || !secret.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        bail!("The API key is empty or contains invalid characters");
    }
    Ok(secret)
}

#[cfg(windows)]
fn protect(secret: &str) -> Result<Option<String>> {
    let blob = crate::automation::authorization::crypt(secret.as_bytes(), true)?;
    Ok(Some(base64::encode_config(blob, base64::STANDARD)))
}

#[cfg(windows)]
fn unprotect(entry: &StoredKey, _name: &str) -> Result<String> {
    let encoded = entry
        .protected
        .as_deref()
        .context("Stored key has no protected value")?;
    let blob = base64::decode_config(encoded, base64::STANDARD)
        .context("Stored key is not valid base64")?;
    let bytes = crate::automation::authorization::crypt(&blob, false)
        .context("Stored key belongs to another Windows user or is damaged")?;
    String::from_utf8(bytes).context("Stored key is not UTF-8")
}

#[cfg(windows)]
fn forget(_name: &str) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn security(input: &str, args: &[&str]) -> Result<std::process::Output> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new("security")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to start the macOS security tool")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes())?;
    }
    Ok(child.wait_with_output()?)
}

#[cfg(target_os = "macos")]
fn protect_named(name: &str, secret: &str) -> Result<Option<String>> {
    // The secret travels over stdin in interactive mode, never in argv.
    let command = format!(
        "add-generic-password -U -a {name} -s {SERVICE} -l \"Renium Open Cloud key {name}\" -w {secret}\n"
    );
    let output = security(&command, &["-i"])?;
    if !output.status.success() {
        bail!(
            "Keychain refused the key: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
fn unprotect(_entry: &StoredKey, name: &str) -> Result<String> {
    let output = security(
        "",
        &["find-generic-password", "-a", name, "-s", SERVICE, "-w"],
    )?;
    if !output.status.success() {
        bail!("Keychain has no Renium key named {name}");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(target_os = "macos")]
fn forget(name: &str) -> Result<()> {
    let _ = security("", &["delete-generic-password", "-a", name, "-s", SERVICE]);
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn protect(secret: &str) -> Result<Option<String>> {
    Ok(Some(base64::encode_config(
        secret.as_bytes(),
        base64::STANDARD,
    )))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unprotect(entry: &StoredKey, _name: &str) -> Result<String> {
    let encoded = entry
        .protected
        .as_deref()
        .context("Stored key has no value")?;
    let bytes = base64::decode_config(encoded, base64::STANDARD)
        .context("Stored key is not valid base64")?;
    String::from_utf8(bytes).context("Stored key is not UTF-8")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn forget(_name: &str) -> Result<()> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn protect_named(_name: &str, secret: &str) -> Result<Option<String>> {
    protect(secret)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default()
}

pub(crate) fn add_in(path: &Path, name: &str, secret: &str) -> Result<Value> {
    let name = validate_name(name)?;
    let secret = validate_secret(secret)?;
    let mut store = read_store(path)?;
    let replaced = store.keys.contains_key(name);
    let protected = protect_named(name, secret)?;
    store.keys.insert(
        name.to_string(),
        StoredKey {
            added_unix: now_unix(),
            protected,
        },
    );
    let became_default = store.default.is_none();
    if became_default {
        store.default = Some(name.to_string());
    }
    write_store(path, &store)?;
    Ok(json!({
        "ok": true,
        "action": "add",
        "name": name,
        "replaced": replaced,
        "default": store.default,
        "storage": storage_kind(),
        "path": path,
    }))
}

pub(crate) fn add(name: &str, secret: &str) -> Result<Value> {
    add_in(&store_path()?, name, secret)
}

pub(crate) fn remove_in(path: &Path, name: &str) -> Result<Value> {
    let name = validate_name(name)?;
    let mut store = read_store(path)?;
    if store.keys.remove(name).is_none() {
        bail!("No stored key named {name}");
    }
    forget(name)?;
    if store.default.as_deref() == Some(name) {
        store.default = store.keys.keys().next().cloned();
    }
    write_store(path, &store)?;
    Ok(json!({"ok": true, "action": "remove", "name": name, "default": store.default}))
}

pub(crate) fn remove(name: &str) -> Result<Value> {
    remove_in(&store_path()?, name)
}

pub(crate) fn set_default_in(path: &Path, name: &str) -> Result<Value> {
    let name = validate_name(name)?;
    let mut store = read_store(path)?;
    if !store.keys.contains_key(name) {
        bail!("No stored key named {name}");
    }
    store.default = Some(name.to_string());
    write_store(path, &store)?;
    Ok(json!({"ok": true, "action": "use", "default": name}))
}

pub(crate) fn set_default(name: &str) -> Result<Value> {
    set_default_in(&store_path()?, name)
}

pub(crate) fn list_in(path: &Path) -> Result<Value> {
    let store = read_store(path)?;
    Ok(json!({
        "default": store.default,
        "keys": store.keys.iter().map(|(name, entry)| json!({
            "name": name,
            "addedUnix": entry.added_unix,
        })).collect::<Vec<_>>(),
        "storage": storage_kind(),
        "path": path,
    }))
}

pub(crate) fn list() -> Result<Value> {
    list_in(&store_path()?)
}

/// The name and the secret of a stored key, or of the default key when no
/// name is given.
pub(crate) fn secret_in(path: &Path, name: Option<&str>) -> Result<Option<(String, String)>> {
    let store = read_store(path)?;
    let name = match name {
        Some(name) => validate_name(name)?.to_string(),
        None => match store.default.clone() {
            Some(name) => name,
            None => return Ok(None),
        },
    };
    let Some(entry) = store.keys.get(&name) else {
        bail!("No stored key named {name}; `rbx oc key list` shows the stored keys");
    };
    let secret = unprotect(entry, &name)?;
    Ok(Some((name, clean_secret(&secret).to_string())))
}

pub(crate) fn secret(name: Option<&str>) -> Result<Option<(String, String)>> {
    secret_in(&store_path()?, name)
}

/// Whether the store names a default key, or cannot be read to say: either
/// way a request without a key of its own was meant to go with a stored one.
pub(crate) fn default_stored_in(path: &Path) -> bool {
    read_store(path).map_or(true, |store| store.default.is_some())
}

pub(crate) fn default_stored() -> bool {
    store_path().map_or(true, |path| default_stored_in(&path))
}

/// Reads one line from stdin without echoing it on a terminal, so the key
/// never appears in a command line, a shell history or a transcript.
pub(crate) fn read_secret_from_stdin() -> Result<String> {
    let interactive = crate::app::context::stdin_is_terminal();
    if interactive {
        eprint!("Paste the Open Cloud API key and press Enter (input hidden): ");
        io::stderr().flush()?;
    }
    let _echo = interactive.then(EchoOff::new);
    let mut line = String::new();
    crate::app::context::with_stdin_reader(|reader| reader.read_line(&mut line))?;
    if interactive {
        io::stderr().write_all(
            b"
",
        )?;
    }
    Ok(clean_secret(&line).to_string())
}

struct EchoOff {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    mode: u32,
}

impl EchoOff {
    #[cfg(windows)]
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode = 0;
        if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
            return None;
        }
        if unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) } == 0 {
            return None;
        }
        Some(Self { handle, mode })
    }

    #[cfg(not(windows))]
    fn new() -> Option<Self> {
        std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .status()
            .ok()
            .filter(|status| status.success())
            .map(|_| Self {})
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleMode(self.handle, self.mode);
        }
        #[cfg(not(windows))]
        {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store for `test`. On a Mac it has to run in a home with a keychain of
    /// its own: without one macOS asks the person at the screen.
    fn scratch_store(test: &str) -> Option<PathBuf> {
        if cfg!(target_os = "macos") {
            let test = format!("cloud::keys::tests::{test}");
            if !crate::tests::support::runs_for_a_new_user(&test) {
                return None;
            }
            let home = crate::system::files::home_directory().unwrap();
            let chains = home.join("Library/Keychains");
            fs::create_dir_all(&chains).unwrap();
            let made = std::process::Command::new("security")
                .args(["create-keychain", "-p", "scratch"])
                .arg(chains.join("login.keychain-db"))
                .status();
            assert!(made.unwrap().success());
            return Some(home.join("keys/api-keys.json"));
        }
        Some(crate::tests::support::temp_dir("keys").join("api-keys.json"))
    }

    #[cfg(windows)]
    #[test]
    fn the_console_shows_nothing_of_a_key_that_is_pasted() {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, STD_INPUT_HANDLE, SetStdHandle,
        };
        let test = "cloud::keys::tests::the_console_shows_nothing_of_a_key_that_is_pasted";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let console = fs::File::options().read(true).write(true).open("CONIN$");
        let console = console.unwrap();
        // SAFETY: the console stays open to the end of the test.
        unsafe { SetStdHandle(STD_INPUT_HANDLE, console.as_raw_handle()) };
        let shows = || {
            let mut mode = 0;
            // SAFETY: as above.
            assert_ne!(
                unsafe { GetConsoleMode(console.as_raw_handle(), &mut mode) },
                0
            );
            mode & ENABLE_ECHO_INPUT != 0
        };
        assert!(shows());
        let hidden = EchoOff::new();
        assert!(hidden.is_some() && !shows());
        drop(hidden);
        assert!(shows());
    }

    #[test]
    fn keys_round_trip_without_the_secret_in_the_listing() -> Result<()> {
        let test = "keys_round_trip_without_the_secret_in_the_listing";
        let Some(path) = scratch_store(test) else {
            return Ok(());
        };
        let key = |name: &str, secret: &str| Some((name.to_string(), secret.to_string()));
        assert!(secret_in(&path, None)?.is_none());
        let added = add_in(&path, "studio", "rbx-secret-1")?;
        assert_eq!(added["default"], "studio");
        add_in(&path, "backup", "rbx-secret-2")?;
        assert_eq!(secret_in(&path, None)?, key("studio", "rbx-secret-1"));
        assert_eq!(
            secret_in(&path, Some("backup"))?,
            key("backup", "rbx-secret-2")
        );
        let listing = list_in(&path)?;
        assert!(!serde_json::to_string(&listing)?.contains("rbx-secret"));
        assert_eq!(listing["keys"].as_array().map(Vec::len), Some(2));
        let storage = match std::env::consts::OS {
            "windows" => "dpapi",
            "macos" => "keychain",
            _ => "file",
        };
        assert_eq!(listing["storage"], storage);
        let hour_ago = std::time::UNIX_EPOCH.elapsed()?.as_secs() - 3600;
        assert!(listing["keys"][0]["addedUnix"].as_u64() > Some(hour_ago));
        let raw = fs::read_to_string(&path)?;
        if cfg!(not(target_os = "linux")) {
            assert!(!raw.contains("rbx-secret"));
        }
        set_default_in(&path, "backup")?;
        assert_eq!(secret_in(&path, None)?, key("backup", "rbx-secret-2"));
        remove_in(&path, "backup")?;
        assert_eq!(secret_in(&path, None)?, key("studio", "rbx-secret-1"));
        assert!(secret_in(&path, Some("backup")).is_err());
        #[cfg(target_os = "macos")]
        for (name, stays) in [("studio", true), ("backup", false)] {
            let found = security("", &["find-generic-password", "-a", name, "-s", SERVICE])?;
            assert_eq!(found.status.success(), stays, "{name} in the keychain");
        }
        assert!(add_in(&path, "bad name", "x").is_err());
        assert!(add_in(&path, "ok", " ").is_err());
        Ok(())
    }

    #[test]
    fn keys_strip_leading_utf8_bom_and_reject_non_ascii_header_bytes() -> Result<()> {
        let test = "keys_strip_leading_utf8_bom_and_reject_non_ascii_header_bytes";
        let Some(path) = scratch_store(test) else {
            return Ok(());
        };
        add_in(&path, "bom", "\u{feff}rbx-secret-bom\r\n")?;
        assert_eq!(
            secret_in(&path, Some("bom"))?,
            Some(("bom".to_string(), "rbx-secret-bom".to_string()))
        );
        let invalid = add_in(&path, "nonascii", "rbx-secret-\u{00e9}")
            .expect_err("non-ASCII secret should be rejected");
        assert!(!format!("{invalid:#}").contains("rbx-secret"));
        Ok(())
    }
}
