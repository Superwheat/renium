use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::system::LockRecover;
use crate::system::tools::{child_command, download_to_file};

const RELEASES: &str = "https://github.com/cloudflare/cloudflared/releases/latest/download";

pub(crate) struct Tunnel {
    child: Mutex<Option<Child>>,
    pub(crate) url: String,
    /// Cloudflare knows the tunnel no more, as after a long sleep.
    is_forgotten: Arc<AtomicBool>,
    // Windows ends cloudflared with this Renium, however that ends. Elsewhere
    // it ends with its next line, which nobody reads.
    #[cfg(windows)]
    _job: Option<crate::app::mcp::CommandJob>,
}

impl Tunnel {
    pub(crate) fn stop(&self) {
        if let Some(mut child) = self.child.lock_recover().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Whether nobody can come in through it any more.
    pub(crate) fn is_over(&self) -> bool {
        let mut child = self.child.lock_recover();
        self.is_forgotten.load(Ordering::Acquire)
            || (child.as_mut()).is_none_or(|child| !matches!(child.try_wait(), Ok(None)))
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

fn download_asset() -> Result<&'static str> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "cloudflared-windows-amd64.exe",
        ("windows", "x86") => "cloudflared-windows-386.exe",
        ("macos", "aarch64") => "cloudflared-darwin-arm64.tgz",
        ("macos", "x86_64") => "cloudflared-darwin-amd64.tgz",
        ("linux", "x86_64") => "cloudflared-linux-amd64",
        ("linux", "aarch64") => "cloudflared-linux-arm64",
        (os, arch) => bail!("No cloudflared build is published for {os}/{arch}"),
    })
}

pub(crate) fn binary_path() -> Result<PathBuf> {
    Ok(crate::app::update::user_data_dir()?
        .join("tools")
        .join(binary_name()))
}

pub(crate) fn ensure_binary() -> Result<PathBuf> {
    if let Ok(found) = which("cloudflared") {
        return Ok(found);
    }
    let path = binary_path()?;
    if path.is_file() {
        return Ok(path);
    }
    let asset = download_asset()?;
    let directory = path.parent().context("cloudflared path has no parent")?;
    std::fs::create_dir_all(directory)?;
    let url = format!("{RELEASES}/{asset}");
    // A download that is cut off is not taken for the program next time.
    let archive = directory.join(format!("{asset}.{}.part", std::process::id()));
    if let Err(error) = download_to_file(&url, &archive) {
        let _ = std::fs::remove_file(&archive);
        return Err(error).context(
            "Could not download cloudflared, which makes the tunnel. `rbx collab start --relay` or `--local` needs none",
        );
    }
    if asset.ends_with(".tgz") {
        let status = child_command("tar")
            .args(["-xzf"])
            .arg(&archive)
            .arg("-C")
            .arg(directory)
            .status()
            .context("Could not run tar to unpack cloudflared")?;
        let _ = std::fs::remove_file(&archive);
        if !status.success() || !path.is_file() {
            bail!("cloudflared archive did not contain the expected binary");
        }
    } else {
        std::fs::rename(&archive, &path)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

fn which(name: &str) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").context("PATH is not set")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        if cfg!(windows) {
            let candidate = directory.join(format!("{name}.exe"));
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    bail!("{name} is not on PATH")
}

pub(crate) fn open(port: u16, timeout: Duration) -> Result<Arc<Tunnel>> {
    let binary = ensure_binary()?;
    // The settings of somebody's own tunnels, which cloudflared would read
    // by itself, turn every guest away.
    let settings = binary_path()?.with_file_name("cloudflared-quick.yml");
    std::fs::create_dir_all(settings.parent().context("No folder for the tunnel")?)?;
    std::fs::write(&settings, "no-autoupdate: true\n")
        .with_context(|| format!("Could not write {}", settings.display()))?;
    let mut child = child_command(&binary)
        .arg("--config")
        .arg(&settings)
        .args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not start {}", binary.display()))?;
    #[cfg(windows)]
    let job = crate::app::mcp::CommandJob::new()
        .inspect(|job| job.adopt(&child))
        .ok();
    let stderr = child.stderr.take().context("cloudflared has no stderr")?;
    let found = Arc::new(Mutex::new(None::<String>));
    let reader_found = found.clone();
    let said = Arc::new(Mutex::new(String::new()));
    let reader_said = said.clone();
    let is_forgotten = Arc::new(AtomicBool::new(false));
    let reader_forgotten = is_forgotten.clone();
    let is_connected = Arc::new(AtomicBool::new(false));
    let reader_connected = is_connected.clone();
    thread::Builder::new()
        .name("renium-cloudflared".to_string())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(url) = find_tunnel_url(&line) {
                    *reader_found.lock_recover() = Some(url);
                }
                if line.contains("Registered tunnel connection") {
                    reader_connected.store(true, Ordering::Release);
                }
                if line.contains("Tunnel not found") {
                    reader_forgotten.store(true, Ordering::Release);
                }
                if line.contains(" ERR ") || line.contains("failed") {
                    *reader_said.lock_recover() = line;
                }
            }
        })
        .context("Could not read cloudflared output")?;
    let deadline = Instant::now() + timeout;
    loop {
        // The address is known seconds before it works, and whoever asks for it
        // that early is told for minutes that there is none.
        let is_connected = is_connected.load(Ordering::Acquire) || Instant::now() >= deadline;
        let url = found.lock_recover().clone().filter(|_| is_connected);
        if let Some(url) = url {
            wait_for_dns(&url, deadline);
            return Ok(Arc::new(Tunnel {
                child: Mutex::new(Some(child)),
                url,
                is_forgotten,
                #[cfg(windows)]
                _job: job,
            }));
        }
        if let Ok(Some(status)) = child.try_wait() {
            thread::sleep(Duration::from_millis(100));
            bail!(
                "cloudflared ended without a tunnel ({status}): {}",
                said.lock_recover()
            );
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "cloudflared made no tunnel within {} seconds. {}",
                timeout.as_secs(),
                said.lock_recover()
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_dns(url: &str, deadline: Instant) {
    use std::net::ToSocketAddrs;
    let Some(host) = url.strip_prefix("https://") else {
        return;
    };
    while Instant::now() < deadline {
        if (host, 443u16)
            .to_socket_addrs()
            .is_ok_and(|mut addresses| addresses.next().is_some())
        {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

pub(crate) fn find_tunnel_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let candidate = &line[start..];
    let end = candidate
        .find(|character: char| character.is_whitespace() || character == '|')
        .unwrap_or(candidate.len());
    let url = &candidate[..end];
    url.ends_with(".trycloudflare.com").then(|| url.to_string())
}
