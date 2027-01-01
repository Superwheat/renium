use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::system::LockRecover;
use crate::system::tools::{child_command, download_to_file, which};

const RELEASES: &str = "https://github.com/cloudflare/cloudflared/releases/latest/download";

pub(crate) struct Tunnel {
    child: Mutex<Option<Child>>,
    pub(crate) url: String,
    heard: Arc<Mutex<Heard>>,
    // Windows ends cloudflared with this Renium, however that ends. Elsewhere
    // it ends with its next line, which nobody reads.
    #[cfg(windows)]
    _job: Option<crate::app::mcp::CommandJob>,
}

/// What cloudflared said so far.
#[derive(Default)]
struct Heard {
    url: Option<String>,
    is_connected: bool,
    /// Cloudflare knows the tunnel no more, as after a long sleep.
    is_forgotten: bool,
    trouble: String,
}

impl Heard {
    fn take(&mut self, line: String) {
        self.url = find_tunnel_url(&line).or(self.url.take());
        self.is_connected |= line.contains("Registered tunnel connection");
        self.is_forgotten |= line.contains("Tunnel not found");
        if line.contains(" ERR ") || line.contains("failed") {
            self.trouble = line;
        }
    }

    /// The address is known seconds before it works, and whoever asks for it
    /// that early is told for minutes that there is none.
    fn usable_url(&self, is_late: bool) -> Option<String> {
        (self.url.clone()).filter(|_| self.is_connected || is_late)
    }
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
        self.heard.lock_recover().is_forgotten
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
    let heard = Arc::new(Mutex::new(Heard::default()));
    let reader_heard = heard.clone();
    thread::Builder::new()
        .name("renium-cloudflared".to_string())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                reader_heard.lock_recover().take(line);
            }
        })
        .context("Could not read cloudflared output")?;
    let deadline = Instant::now() + timeout;
    loop {
        let url = (heard.lock_recover()).usable_url(Instant::now() >= deadline);
        if let Some(url) = url {
            wait_for_dns(&url, deadline);
            return Ok(Arc::new(Tunnel {
                child: Mutex::new(Some(child)),
                url,
                heard,
                #[cfg(windows)]
                _job: job,
            }));
        }
        if let Ok(Some(status)) = child.try_wait() {
            thread::sleep(Duration::from_millis(100));
            bail!(
                "cloudflared ended without a tunnel ({status}): {}",
                heard.lock_recover().trouble
            );
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "cloudflared made no tunnel within {} seconds. {}",
                timeout.as_secs(),
                heard.lock_recover().trouble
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_given_out_once_the_tunnel_stands() {
        let mut heard = Heard::default();
        let mut told = |line: &str| {
            heard.take(line.to_string());
            (heard.usable_url(false), heard.usable_url(true))
        };
        let url = Some("https://one-two.trycloudflare.com".to_string());
        let other = "INF Thank you: https://developers.cloudflare.com/tunnel";
        assert_eq!(told(other), (None, None));
        let named = "INF |  https://one-two.trycloudflare.com  |";
        assert_eq!(told(named), (None, url.clone()));
        assert_eq!(told(other), (None, url.clone()));
        let stands = "INF Registered tunnel connection connIndex=0";
        assert_eq!(told(stands), (url.clone(), url));
    }

    #[cfg(unix)]
    #[test]
    fn a_tunnel_has_settings_of_its_own_and_tells_its_end() {
        use std::os::unix::fs::PermissionsExt;

        let test = "collab::tunnel::tests::a_tunnel_has_settings_of_its_own_and_tells_its_end";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let (folder, _removed) = crate::tests::support::folder_for_programs("tunnel");
        for name in ["HOME", "XDG_DATA_HOME", "PATH"] {
            let value = match name {
                "PATH" => format!("{}:/usr/bin:/bin", folder.display()),
                _ => folder.display().to_string(),
            };
            // SAFETY: this test is alone in its process.
            unsafe { std::env::set_var(name, value) };
        }
        let program = folder.join("cloudflared");
        let says = |script: &str| {
            std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let wait = Duration::from_secs(1);

        says("echo '2027 ERR no such host' >&2; exit 3");
        let told = open(1, wait).err().unwrap().to_string();
        assert!(told.contains("ended without a tunnel"), "{told}");
        assert!(told.contains("3): 2027 ERR no such host"), "{told}");

        let ready = "echo 'https://a.trycloudflare.com Registered tunnel connection' >&2";
        let asked = folder.join("asked");
        let gone = folder.join("gone");
        says(&format!(
            "echo \"$@\" > '{}'; cat \"$2\" >> '{0}'; {ready}
            while [ ! -e '{}' ]; do sleep 0.05; done; echo 'ERR Tunnel not found' >&2; sleep 60",
            asked.display(),
            gone.display()
        ));
        let tunnel = open(4321, wait).unwrap();
        let asked = std::fs::read_to_string(&asked).unwrap();
        assert!(asked.starts_with("--config "), "{asked}");
        assert!(asked.contains("--url http://127.0.0.1:4321\nno-autoupdate: true\n"));
        assert!(!tunnel.is_over());
        std::fs::write(&gone, "").unwrap();
        let started = Instant::now();
        while !tunnel.is_over() {
            assert!(started.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(20));
        }
        tunnel.stop();

        says(&format!("{ready}; sleep 0.1"));
        let tunnel = open(1, wait).unwrap();
        let started = Instant::now();
        while !tunnel.is_over() {
            assert!(started.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(20));
        }
    }
}
