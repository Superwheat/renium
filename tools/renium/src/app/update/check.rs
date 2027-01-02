use std::fs;
use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use semver::Version;
use serde::{Deserialize, Serialize};

use super::{
    DEFAULT_UPDATE_MANIFEST, SignedUpdateManifest, fetch_manifest, install_bytes,
    lifecycle_lock_owner_is_alive, lifecycle_state_dir, newer_than_running,
    parse_lifecycle_lock_owner, parse_manifest, process_start_identity, signed_minimum_version,
    verify_manifest,
};
use crate::app::timing::current_millis;
use crate::system::tools::request_failure;

const CACHE_INTERVAL_MS: u128 = 5 * 60 * 1000;
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const REFRESH_RESERVATION_MS: u128 = 30_000;
const LATEST_RELEASE: &str = "https://github.com/Superwheat/renium/releases/latest";
const RELEASE_DOWNLOADS: &str = "https://github.com/Superwheat/renium/releases/download";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cache {
    schema_version: u32,
    checked_at_unix_ms: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<SignedUpdateManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct Lock {
    path: PathBuf,
    token: String,
}

// Admission happens before spawning, unlike the fetch lock in the child.
// The short expiry also recovers a launcher killed before it starts the child.
pub(super) fn reserve_agent_refresh() -> Result<Option<RefreshReservation>> {
    reserve_refresh_at(
        lifecycle_state_dir()?.join("update-refresh.pending"),
        current_millis(),
    )
}

pub(super) struct RefreshReservation {
    file: fs::File,
}

impl RefreshReservation {
    pub(super) fn cancel(self) {
        let _ = self.file.set_len(0);
    }
}

/// The lock is released here and not by the close: a child forked by another
/// thread keeps the open file, and its lock, until that child execs.
impl Drop for RefreshReservation {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn reserve_refresh_at(path: PathBuf, now: u128) -> Result<Option<RefreshReservation>> {
    let root = path
        .parent()
        .context("Refresh reservation has no directory")?;
    fs::create_dir_all(root)?;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let mut reservation = RefreshReservation { file };
    let mut previous = String::new();
    Read::by_ref(&mut reservation.file)
        .take(64)
        .read_to_string(&mut previous)?;
    if previous
        .parse::<u128>()
        .ok()
        .is_some_and(|started| now >= started && now - started < REFRESH_RESERVATION_MS)
    {
        return Ok(None);
    }
    reservation.file.rewind()?;
    reservation.file.set_len(0)?;
    write!(reservation.file, "{now}")?;
    Ok(Some(reservation))
}

impl Drop for Lock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|value| value.trim() == self.token) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The answer to a request, which follows no more than `redirects` redirects.
fn answer(url: &str, redirects: u32) -> Result<ureq::Response> {
    let agent = crate::system::tools::web()
        .redirects(redirects)
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(10))
        .timeout_write(Duration::from_secs(10))
        .build();
    let request = agent
        .get(url)
        .set("User-Agent", concat!("Renium/", env!("CARGO_PKG_VERSION")));
    match request.call() {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(status, _)) => {
            bail!("GitHub release check returned HTTP {status}")
        }
        Err(error) => Err(request_failure(error)).context("GitHub release check failed"),
    }
}

fn read_response(response: ureq::Response, label: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Failed to read {label}"))?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        bail!("{label} exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    Ok(bytes)
}

/// The version of the latest release. GitHub answers a request for the
/// latest release's page with a redirect to the page of its tag, so asking
/// downloads no release file.
fn latest_release() -> Result<String> {
    let response = answer(LATEST_RELEASE, 0)?;
    let version = response.header("Location").and_then(tagged_version);
    version.context("GitHub named no latest release")
}

fn tagged_version(location: &str) -> Option<String> {
    let version = location.rsplit_once("/releases/tag/v")?.1;
    Version::parse(version).ok()?;
    Some(version.to_string())
}

/// The manifest of the release `version`, which is a file of that release.
fn release_manifest(version: &str) -> Result<SignedUpdateManifest> {
    let url = format!("{RELEASE_DOWNLOADS}/v{version}/update-manifest.json");
    let manifest = parse_manifest(&read_response(answer(&url, 5)?, "update manifest")?)?;
    verify_manifest(&manifest)?;
    if manifest.payload.version != version {
        bail!(
            "The update manifest of release {version} names version {}",
            manifest.payload.version
        );
    }
    Ok(manifest)
}

fn cache_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("update-check.json"))
}

fn read_cache() -> Option<Cache> {
    let cache: Cache = serde_json::from_slice(&fs::read(cache_path().ok()?).ok()?).ok()?;
    if !matches!(cache.schema_version, 1 | 2)
        || cache
            .manifest
            .as_ref()
            .is_some_and(|manifest| verify_manifest(manifest).is_err())
        || cache.latest_version.is_none() && cache.manifest.is_none() && cache.error.is_none()
    {
        return None;
    }
    if let Some(version) = cache.version() {
        Version::parse(version).ok()?;
    }
    Some(cache)
}

impl Cache {
    /// The latest release's version: a cache written by a build that always
    /// fetched the manifest names it there alone.
    fn version(&self) -> Option<&str> {
        self.latest_version.as_deref().or(self
            .manifest
            .as_ref()
            .map(|manifest| manifest.payload.version.as_str()))
    }
}

fn is_fresh(cache: &Cache) -> bool {
    let now = current_millis();
    cache.checked_at_unix_ms <= now && now - cache.checked_at_unix_ms < CACHE_INTERVAL_MS
}

pub(super) fn cached_latest_version() -> (Option<String>, bool) {
    let Some(cache) = read_cache() else {
        return (None, false);
    };
    let fresh = is_fresh(&cache);
    if cache.error.is_some() {
        return (None, fresh);
    }
    (cache.version().map(str::to_string), fresh)
}

/// The oldest supported version the cached manifest names, however old the
/// cache is. A build before 0.6.18 that rewrites the cache drops it.
pub(super) fn cached_minimum_version() -> Option<Version> {
    read_cache()?
        .manifest
        .as_ref()
        .and_then(signed_minimum_version)
}

fn write_cache(cache: &Cache) -> Result<()> {
    install_bytes(&cache_path()?, &serde_json::to_vec(cache)?)
}

fn cached_manifest(cache: Cache) -> Result<SignedUpdateManifest> {
    if let Some(error) = cache.error {
        bail!("{error}");
    }
    cache
        .manifest
        .context("The last Renium update check failed")
}

fn cached_version(cache: Cache) -> Result<String> {
    if let Some(error) = cache.error {
        bail!("{error}");
    }
    let version = cache.version().map(str::to_string);
    version.context("The last Renium update check failed")
}

fn acquire_lock() -> Result<Lock> {
    let root = lifecycle_state_dir()?;
    fs::create_dir_all(&root)?;
    let path = root.join("update-check.lock");
    let start = process_start_identity(std::process::id())
        .context("Could not read this process's start identity")?;
    let token = format!("{}\t{}\t{}", std::process::id(), start, current_millis());
    let temporary = root.join(format!(
        ".update-check.lock.{}.{}.tmp",
        std::process::id(),
        current_millis()
    ));
    fs::write(&temporary, &token)?;
    let temporary_cleanup = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_file(&temporary);
    });
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match fs::hard_link(&temporary, &path) {
            Ok(()) => {
                drop(temporary_cleanup);
                return Ok(Lock { path, token });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let holder = fs::read_to_string(&path).ok();
                let alive = holder
                    .as_deref()
                    .and_then(parse_lifecycle_lock_owner)
                    .is_some_and(|owner| lifecycle_lock_owner_is_alive(&owner));
                if !alive
                    && holder.as_deref().map(str::trim)
                        == fs::read_to_string(&path).ok().as_deref().map(str::trim)
                {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                if Instant::now() >= deadline {
                    bail!("Another Renium update check is still running");
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to create {}", path.display()));
            }
        }
    }
}

/// The latest release's version. Asking reads a redirect; the release's
/// manifest is downloaded once, and only by a build older than that release,
/// which needs it to update and to learn the oldest supported version.
pub(super) fn latest_version() -> Result<String> {
    cached_version(checked(false)?)
}

/// The latest release's manifest, which `rbx upd` reads.
pub(super) fn manifest(source: &str) -> Result<SignedUpdateManifest> {
    if source != DEFAULT_UPDATE_MANIFEST {
        let manifest = fetch_manifest(source)?;
        verify_manifest(&manifest)?;
        return Ok(manifest);
    }
    cached_manifest(checked(true)?)
}

fn checked(with_manifest: bool) -> Result<Cache> {
    let answers = |cache: &Cache| {
        is_fresh(cache) && (!with_manifest || cache.error.is_none() && cache.manifest.is_some())
    };
    if let Some(cache) = read_cache().filter(answers) {
        return Ok(cache);
    }
    let _lock = acquire_lock()?;
    let previous = match read_cache() {
        Some(cache) if answers(&cache) => return Ok(cache),
        cache => cache,
    };
    let (known, mut held) = match previous {
        Some(cache) => (cache.version().map(str::to_string), cache.manifest),
        None => (None, None),
    };
    let latest = latest(&mut held, with_manifest);
    let cache = Cache {
        schema_version: 2,
        checked_at_unix_ms: current_millis(),
        latest_version: latest.as_ref().ok().cloned().or(known),
        manifest: held,
        error: latest.err().map(|error| format!("{error:#}")),
    };
    if let Err(error) = write_cache(&cache) {
        eprintln!("[renium] warning: failed to cache update check: {error:#}");
    }
    Ok(cache)
}

/// The latest release's version. `held` ends as that release's manifest when
/// it already was, `with_manifest` asks for it or the running build is older
/// than the release, and empty otherwise; a failure leaves it as it was.
fn latest(held: &mut Option<SignedUpdateManifest>, with_manifest: bool) -> Result<String> {
    let version = latest_release()?;
    if held
        .as_ref()
        .is_none_or(|held| held.payload.version != version)
    {
        *held = if with_manifest || newer_than_running(&version) {
            Some(release_manifest(&version)?)
        } else {
            None
        };
    }
    Ok(version)
}

#[cfg(test)]
mod reservation_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn latest_release_is_read_from_the_redirect_to_its_tag() {
        let page = "https://github.com/Superwheat/renium/releases/tag/v0.6.15";
        assert_eq!(tagged_version(page).as_deref(), Some("0.6.15"));
        assert_eq!(tagged_version("https://github.com/login"), None);
        assert_eq!(tagged_version("https://x/releases/tag/vnext"), None);
    }

    #[test]
    fn a_check_tells_the_newest_release_and_never_an_old_answer() {
        use crate::tests::support::{runs_for_a_new_user, signing_key};
        use crate::tests::web::{Answer, Web};
        use ed25519_dalek::Signer as _;
        use std::sync::{Arc, Mutex};
        if !runs_for_a_new_user(concat!(
            "app::update::check::reservation_tests::",
            "a_check_tells_the_newest_release_and_never_an_old_answer"
        )) {
            return;
        }
        let running = crate::app::build::VERSION;
        let manifest = |version: &str| {
            let payload = super::super::UpdatePayload {
                schema_version: 1,
                version: version.into(),
                components: Default::default(),
            };
            let signature = signing_key().sign(&serde_json::to_vec(&payload).unwrap());
            json!({ "payload": payload, "signature": base64::encode(signature.to_bytes()) })
        };
        // The release GitHub names, and the version and signature of its file.
        let github = Arc::new(Mutex::new((running, manifest(running))));
        let says = Arc::clone(&github);
        let web = Web::saying(move |asked| {
            let (latest, manifest) = &*says.lock().unwrap();
            if asked.address == "github.com/Superwheat/renium/releases/latest" {
                let tag = format!("https://github.com/Superwheat/renium/releases/tag/v{latest}");
                let status = if latest.is_empty() { 503 } else { 302 };
                return Some(Answer::from((status, json!({}))).with("Location", &tag));
            }
            let file = format!(
                "github.com/Superwheat/renium/releases/download/v{latest}/update-manifest.json"
            );
            (asked.address == file).then(|| manifest.clone().into())
        });
        // As if the last look were so long ago.
        let age = || {
            let mut cache = read_cache().unwrap();
            cache.checked_at_unix_ms -= CACHE_INTERVAL_MS;
            write_cache(&cache).unwrap();
        };
        let told = || {
            (
                crate::app::update::cached_available_update(),
                crate::app::update::take_mcp_update_notice(),
            )
        };

        assert_eq!(latest_version().unwrap(), running);
        assert_eq!(told(), (None, None), "nobody is told of what they have");
        assert_eq!(latest_version().unwrap(), running);
        assert_eq!(web.lines().len(), 1, "one look for five minutes");
        let looks = lifecycle_state_dir()
            .unwrap()
            .join("update-refresh.pending");
        crate::app::update::check_agent_update();
        assert!(!looks.exists(), "what is known is not looked up again");

        *github.lock().unwrap() = ("99.0.0", manifest("99.0.0"));
        // An agent's command looks again once the answer is old.
        age();
        assert_eq!(cached_latest_version(), (Some(running.into()), false));
        crate::app::update::check_agent_update();
        assert!(looks.exists(), "an old answer is looked up again");
        assert_eq!(latest_version().unwrap(), "99.0.0");
        assert_eq!(web.asked().len(), 2, "a newer one comes with its manifest");
        let (newer, notice) = told();
        assert_eq!(newer.as_deref(), Some("99.0.0"));
        let notice = notice.unwrap();
        for part in ["99.0.0 is available", running, "no Play session"] {
            assert!(notice.contains(part), "{notice}");
        }
        assert_eq!(told().1, None, "one notice an hour");

        age();
        assert_eq!(told(), (None, None), "an old answer is not told");
        *github.lock().unwrap() = ("", json!({}));
        assert!(latest_version().is_err());
        assert_eq!(cached_latest_version(), (None, true));
        let again = latest_version().unwrap_err().to_string();
        assert!(again.contains("HTTP 503"), "{again}");

        // Neither another release's manifest nor one that somebody changed.
        let mut changed = manifest("99.0.1");
        changed["payload"]["version"] = json!("99.0.2");
        // That holds for one in a file as well.
        let file = crate::tests::support::temp_dir("manifest").join("update.json");
        let named = file.display().to_string();
        std::fs::write(&file, manifest("99.0.1").to_string()).unwrap();
        assert!(super::manifest(&named).is_ok());
        std::fs::write(&file, changed.to_string()).unwrap();
        let refused = super::manifest(&named).err().unwrap().to_string();
        assert!(refused.contains("signature"), "{refused}");
        for (wrong, said) in [
            (manifest("99.0.0"), "names version 99.0.0"),
            (changed, "signature verification failed"),
        ] {
            age();
            *github.lock().unwrap() = ("99.0.2", wrong);
            let error = latest_version().unwrap_err().to_string();
            assert!(error.contains(said), "{error}");
        }
        assert_eq!(told(), (None, None));
    }

    #[test]
    fn admission_is_exclusive_recovers_and_cancels_failed_launches() {
        let root = crate::system::files::create_unique_directory(
            &std::env::temp_dir(),
            "renium-update-admission-",
        )
        .unwrap();
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let path = root.join("pending");
        let first = reserve_refresh_at(path.clone(), 100).unwrap().unwrap();
        let _inherited = first.file.try_clone().unwrap();
        assert!(reserve_refresh_at(path.clone(), 100).unwrap().is_none());
        drop(first);
        assert!(reserve_refresh_at(path.clone(), 200).unwrap().is_none());
        reserve_refresh_at(path.clone(), REFRESH_RESERVATION_MS + 100)
            .unwrap()
            .unwrap()
            .cancel();
        // Each leaves its own time alone, also after the clock went back.
        for now in [REFRESH_RESERVATION_MS + 101, 7, REFRESH_RESERVATION_MS + 7] {
            drop(reserve_refresh_at(path.clone(), now).unwrap().unwrap());
            assert_eq!(fs::read_to_string(&path).unwrap(), now.to_string());
        }
    }
}
