use anyhow::{Context, Result, bail};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

fn helper_path(helper: &[u8], platform: &str) -> Result<std::path::PathBuf> {
    let mut hasher = DefaultHasher::new();
    helper.hash(&mut hasher);
    let path = std::env::temp_dir().join(format!(
        "renium-input-shield-{platform}-{:016x}",
        hasher.finish()
    ));
    if !path.is_file() {
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temporary, helper)
            .with_context(|| format!("Could not write {}", temporary.display()))?;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("Could not make {} executable", temporary.display()))?;
        if let Err(error) = std::fs::rename(&temporary, &path)
            && !path.is_file()
        {
            return Err(error).with_context(|| format!("Could not install {}", path.display()));
        }
        let _ = std::fs::remove_file(temporary);
    }
    Ok(path)
}

pub(super) struct InputShield {
    child: Child,
    platform: &'static str,
    started: mpsc::Receiver<io::Result<String>>,
}

impl Drop for InputShield {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl InputShield {
    /// Waits until the shield is up.
    pub(super) fn ready(mut self) -> Result<Self> {
        // The helper is tiny, but a loaded machine can take seconds to start it.
        let outcome = self.started.recv_timeout(std::time::Duration::from_secs(5));
        if matches!(&outcome, Ok(Ok(line)) if line.trim() == "ready") {
            return Ok(self);
        }
        let _ = self.child.kill();
        let mut said = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = stderr.read_to_string(&mut said);
        }
        if said.trim().is_empty() {
            said = match outcome {
                Ok(Ok(line)) => line,
                Ok(Err(error)) => error.to_string(),
                Err(_) => "startup timed out".to_string(),
            };
        }
        let platform = self.platform;
        bail!(
            "Could not create the {platform} input shield: {}",
            said.trim()
        )
    }
}

pub(super) fn start(
    helper: &[u8],
    platform: &'static str,
    arguments: impl IntoIterator<Item = String>,
) -> Result<InputShield> {
    let mut child = Command::new(helper_path(helper, platform)?)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not start the {platform} input shield"))?;
    let stdout = child
        .stdout
        .take()
        .with_context(|| format!("Could not read the {platform} input shield status"))?;
    let (sender, started) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });
    Ok(InputShield {
        child,
        platform,
        started,
    })
}
