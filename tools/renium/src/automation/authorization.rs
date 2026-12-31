//! Authentication for privileged operations, not an isolation boundary against
//! arbitrary code already running as the OS user. Keys never enter Studio.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use super::{Request, op};
use crate::daemon::transport::{DAEMON_CONTROL_CONNECT_TIMEOUT, connect_here};
use crate::system::LockRecover;

const PROOF_FIELD: &str = "_authorization";
const PROOF_LIFETIME: Duration = Duration::from_secs(60);
const MAX_PROOFS: usize = 65536;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    time: u128,
    nonce: String,
    signature: String,
}

pub(crate) fn required(operation: u16) -> bool {
    // A file-reading or review operation must not become a side door into the
    // privileged boundary. Only the public, stateless capability handshake is exempt.
    operation != op::CAP
}

fn key_path(port: u16) -> Result<PathBuf> {
    Ok(crate::app::update::user_data_dir()?
        .join("private")
        .join(format!("control-{port}.key")))
}

pub(crate) fn has_key(port: u16) -> bool {
    key_path(port).is_ok_and(|path| path.is_file())
}

pub(crate) fn random_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("OS random source failed: {e}"))?;
    Ok(base64::encode_config(bytes, base64::URL_SAFE_NO_PAD))
}

fn message(request: &Request, proof: &Proof) -> Result<Vec<u8>> {
    let mut bytes = b"renium/privileged-request/v1\0".to_vec();
    bytes.extend(proof.time.to_le_bytes());
    bytes.extend(proof.nonce.as_bytes());
    bytes.push(0);
    serde_json::to_writer(&mut bytes, request)?;
    Ok(bytes)
}

/// The request as the daemon reads it from the wire. A float that needs
/// seventeen digits can come back one digit off, and the daemon verifies the
/// signature over what it read, so that reading is what is signed while the
/// request itself is sent unchanged. Some floats never settle under repeated
/// readings, so the one reading the daemon makes is the only one that counts.
fn as_read_back(request: &Request) -> Result<Request> {
    Ok(serde_json::from_str(&serde_json::to_string(request)?)?)
}

fn sign(request: &Request, key: &SigningKey) -> Result<serde_json::Value> {
    let mut proof = Proof {
        time: crate::app::timing::current_millis(),
        nonce: random_id()?,
        signature: String::new(),
    };
    let read = as_read_back(request)?;
    proof.signature = base64::encode(key.sign(&message(&read, &proof)?).to_bytes());
    let mut wire = serde_json::to_value(request)?;
    wire["p"][PROOF_FIELD] = serde_json::to_value(proof)?;
    Ok(wire)
}

pub(crate) fn encode_request(request: &Request, port: u16) -> Result<String> {
    if !required(request.op) {
        return Ok(serde_json::to_string(request)?);
    }
    // The proof travels inside `p`; the daemon refuses any other shape too.
    if !request.p.is_object() {
        bail!("p must be an object");
    }
    if request.p.get(PROOF_FIELD).is_some() {
        bail!("Authorization is supplied by the local Renium CLI, not request parameters");
    }
    let stored = fs::read(key_path(port)?)
        .context("Privileged authentication unavailable; restart the Renium daemon")?;
    let seed: [u8; 32] = unprotect(&stored)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid private Renium credential"))?;
    Ok(serde_json::to_string(&sign(
        request,
        &SigningKey::from_bytes(&seed),
    )?)?)
}

fn make_private(directory: &Path) -> Result<()> {
    fs::create_dir_all(directory)
        .with_context(|| format!("Could not create {}", directory.display()))?;
    if fs::symlink_metadata(directory)?.file_type().is_symlink() {
        bail!("Renium private credential directory must not be a symbolic link");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The key of the notes that this user's Renium leaves in projects.
fn note_key(path: &Path) -> Result<SigningKey> {
    let seed = unprotect(&fs::read(path)?)?;
    let seed = <[u8; 32]>::try_from(seed).map_err(|_| anyhow::anyhow!("Invalid key"))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn note_key_path() -> Result<PathBuf> {
    #[cfg(test)]
    return Ok(std::env::temp_dir()
        .join(format!("renium-notes-{}", std::process::id()))
        .join("notes.key"));
    #[cfg(not(test))]
    Ok(crate::app::update::user_data_dir()?
        .join("private")
        .join("notes.key"))
}

fn note_message(project: &Path, note: &[u8]) -> Vec<u8> {
    let project = project.as_os_str().as_encoded_bytes();
    let mut bytes = b"renium/project-note/v1\0".to_vec();
    bytes.extend((project.len() as u64).to_le_bytes());
    bytes.extend(project);
    bytes.extend(note);
    bytes
}

/// Signs a `note` that Renium leaves in the folder of `project`, so that one
/// which came with a downloaded project is not taken for its own.
pub(crate) fn sign_note(project: &Path, note: &[u8]) -> Result<[u8; Signature::BYTE_SIZE]> {
    let path = note_key_path()?;
    let key = match note_key(&path) {
        Ok(key) => key,
        Err(_) => {
            make_private(path.parent().context("Missing private directory")?)?;
            let mut seed = [0; 32];
            getrandom::fill(&mut seed)
                .map_err(|e| anyhow::anyhow!("OS random source failed: {e}"))?;
            let new = path.with_file_name(format!("notes-{}.new", random_id()?));
            fs::write(&new, protect(&seed)?)?;
            // Of two commands that make the first key, both use the one that
            // came first. A damaged one is replaced.
            if fs::symlink_metadata(&path).is_ok() && note_key(&path).is_err() {
                let _ = fs::remove_file(&path);
            }
            let placed = crate::system::files::move_no_replace(&new, &path);
            let _ = fs::remove_file(&new);
            note_key(&path).or_else(|error| placed.map_err(Into::into).and(Err(error)))?
        }
    };
    Ok(key.sign(&note_message(project, note)).to_bytes())
}

/// Whether this user's Renium signed the `note` for this `project`.
pub(crate) fn is_own_note(project: &Path, note: &[u8], signature: &[u8]) -> bool {
    let key = note_key_path().and_then(|path| note_key(&path));
    let (Ok(key), Ok(signature)) = (key, Signature::from_slice(signature)) else {
        return false;
    };
    (key.verifying_key())
        .verify_strict(&note_message(project, note), &signature)
        .is_ok()
}

pub(crate) struct Authority {
    key: VerifyingKey,
    seen: Mutex<HashMap<[u8; 64], Instant>>,
}

#[cfg(test)]
pub(crate) fn signed_fixture_request(state: &super::State, value: serde_json::Value) -> String {
    let key = SigningKey::from_bytes(&[19; 32]);
    state
        .authority
        .get_or_init(|| Authority::new(key.verifying_key()));
    let request = serde_json::from_value(value).unwrap();
    serde_json::to_string(&sign(&request, &key).unwrap()).unwrap()
}

impl Authority {
    pub(crate) fn initialize(port: u16) -> Result<Self> {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(|e| anyhow::anyhow!("OS random source failed: {e}"))?;
        let path = key_path(port)?;
        let directory = path
            .parent()
            .context("Missing private credential directory")?;
        Self::written(&seed, &path, directory, port)
            .with_context(|| format!("Could not keep a key in {}", directory.display()))
    }

    fn written(seed: &[u8; 32], path: &Path, directory: &Path, port: u16) -> Result<Self> {
        make_private(directory)?;
        let kept = protect(seed)?;
        // A daemon that starts beside this one must not take the key written
        // here for the one the port had before.
        let mut turn = fs::File::options();
        let turn = turn.create(true).truncate(false).write(true);
        let turn = turn.open(directory.join("keys.lock"))?;
        let _ = turn.lock_shared();
        crate::system::files::atomic_write_note(path, &kept)?;
        let _ = turn.unlock();
        if turn.try_lock().is_ok() {
            prune_stale_keys(directory, port);
        }
        Ok(Self::new(SigningKey::from_bytes(seed).verifying_key()))
    }

    fn new(key: VerifyingKey) -> Self {
        Self {
            key,
            seen: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn verify(&self, request: &mut Request) -> Result<()> {
        let value = request
            .p
            .as_object_mut()
            .and_then(|p| p.remove(PROOF_FIELD))
            .context("Authenticated local Renium access is required")?;
        let proof: Proof = serde_json::from_value(value)
            .map_err(|_| anyhow::anyhow!("Invalid Renium authorization"))?;
        let now = crate::app::timing::current_millis();
        if proof.time > now.saturating_add(5000)
            || now.saturating_sub(proof.time) > PROOF_LIFETIME.as_millis()
            || proof.nonce.len() != 22
        {
            bail!("Renium authorization expired or is invalid");
        }
        let signature = base64::decode(&proof.signature)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
            .context("Invalid Renium authorization")?;
        self.key
            .verify_strict(&message(request, &proof)?, &signature)
            .map_err(|_| {
                anyhow::anyhow!(
                    "The Renium daemon that answers belongs to another user or home folder of this computer, and only one can run. End it there with `rbx dm stop`, then run this again"
                )
            })?;
        let mut seen = self.seen.lock_recover();
        seen.retain(|_, time| time.elapsed() < PROOF_LIFETIME + Duration::from_secs(5));
        if seen.contains_key(&signature.to_bytes()) {
            bail!(
                "Renium authorization was already used; inspect the operation result before retrying"
            );
        }
        if seen.len() >= MAX_PROOFS {
            bail!("Too many privileged requests; wait for current authorizations to expire");
        }
        seen.insert(signature.to_bytes(), Instant::now());
        Ok(())
    }
}

// DPAPI ties the stored key to this Windows user, even if another account can
// read the file. Unix uses a private (0700) directory outside all project roots.
#[cfg(windows)]
pub(crate) fn crypt(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len())?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // No prompt/UI and no machine-wide protection: only this user's DPAPI key.
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error())
            .context("Private Renium credential protection failed");
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

/// Removes the keys of daemons that no longer listen on their control port.
/// A daemon binds its port before writing its key, so a key whose port
/// refuses connections belongs to a daemon that has exited.
fn prune_stale_keys(directory: &std::path::Path, keep_port: u16) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(port) = name
            .to_str()
            .and_then(|name| name.strip_prefix("control-"))
            .and_then(|rest| rest.strip_suffix(".key"))
            .and_then(|port| port.parse::<u16>().ok())
        else {
            continue;
        };
        if port != keep_port && !control_port_listens(port) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn control_port_listens(port: u16) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ]
    .into_iter()
    .any(|ip| connect_here(&SocketAddr::new(ip, port), DAEMON_CONTROL_CONNECT_TIMEOUT).is_ok())
}

fn protect(bytes: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        crypt(bytes, true)
    }
    #[cfg(not(windows))]
    {
        Ok(bytes.to_vec())
    }
}

fn unprotect(bytes: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        crypt(bytes, false)
    }
    #[cfg(not(windows))]
    {
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> Request {
        Request {
            v: super::super::PROTOCOL_VERSION,
            id: 42,
            op: op::PROPERTY_ACCESS,
            cx: Some(7),
            p: json!({"action":"mode","mode":"read-write"}),
        }
    }

    #[test]
    fn parameters_that_are_no_object_are_refused_before_signing() {
        for parameters in [
            json!(null),
            json!([1]),
            json!("text"),
            json!(5),
            json!(true),
        ] {
            let mut request = request();
            request.p = parameters;
            let error = encode_request(&request, 1).unwrap_err().to_string();
            assert_eq!(error, "p must be an object");
        }
    }

    #[test]
    fn authorization_binds_all_parameters_and_rejects_unsigned_forged_and_replayed_requests() {
        let key = SigningKey::from_bytes(&[17; 32]);
        let authority = Authority::new(key.verifying_key());
        assert!(authority.verify(&mut request()).is_err());
        let wire = sign(&request(), &key).unwrap();
        for field in ["id", "op", "cx", "v"] {
            let mut altered = wire.clone();
            altered[field] = json!(99);
            assert!(
                authority
                    .verify(&mut serde_json::from_value(altered).unwrap())
                    .is_err()
            );
        }
        let mut altered = wire.clone();
        altered["p"]["mode"] = json!("read-only");
        assert!(
            authority
                .verify(&mut serde_json::from_value(altered).unwrap())
                .is_err()
        );
        let foreign = sign(&request(), &SigningKey::from_bytes(&[18; 32])).unwrap();
        assert!(
            authority
                .verify(&mut serde_json::from_value(foreign).unwrap())
                .is_err()
        );
        authority
            .verify(&mut serde_json::from_value(wire.clone()).unwrap())
            .unwrap();
        assert!(
            authority
                .verify(&mut serde_json::from_value(wire).unwrap())
                .is_err()
        );
    }

    #[test]
    fn stale_control_keys_are_pruned_while_live_and_own_keys_stay() {
        let directory = std::env::temp_dir().join(format!(
            "renium-control-keys-{}-{}",
            std::process::id(),
            crate::app::timing::current_millis()
        ));
        fs::create_dir_all(&directory).unwrap();
        let live = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = live.local_addr().unwrap().port();
        let dead_port = 1;
        let own_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        for name in [
            format!("control-{live_port}.key"),
            format!("control-{dead_port}.key"),
            format!("control-{own_port}.key"),
            "api-keys.json".to_string(),
            "control-x.key".to_string(),
        ] {
            fs::write(directory.join(name), b"k").unwrap();
        }
        prune_stale_keys(&directory, own_port);
        let mut names = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        let mut expected = vec![
            "api-keys.json".to_string(),
            "control-x.key".to_string(),
            format!("control-{live_port}.key"),
            format!("control-{own_port}.key"),
        ];
        expected.sort();
        drop(live);
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(names, expected);
    }
}
