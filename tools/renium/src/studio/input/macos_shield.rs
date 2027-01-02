use anyhow::{Context, Result, bail};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-input-shield"));

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn GetFrontProcess(process: *mut [u32; 2]) -> i16;
    fn GetProcessPID(process: *const [u32; 2], pid: *mut i32) -> i32;
}

/// The shield keeps the user's own input out while Studio is the active app,
/// so only then an input has to wait until it is up.
fn may_be_active(pid: i32) -> bool {
    let (mut process, mut active) = ([0; 2], 0);
    // SAFETY: both calls only write to the places given.
    let known = unsafe {
        GetFrontProcess(&raw mut process) == 0
            && GetProcessPID(&raw const process, &raw mut active) == 0
    };
    !known || active == pid
}

fn helper_path() -> Result<std::path::PathBuf> {
    let mut hasher = DefaultHasher::new();
    HELPER.hash(&mut hasher);
    let path = std::env::temp_dir().join(format!(
        "renium-input-shield-macOS-{:016x}",
        hasher.finish()
    ));
    if !path.is_file() {
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temporary, HELPER)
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
    child: Option<Child>,
    started: mpsc::Receiver<io::Result<String>>,
}

impl Drop for InputShield {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            end(child);
        }
    }
}

/// Lets the helper take its event filter back. Killed while it starts, it can leave the filter
/// behind, and macOS then holds the user's next click for over a second.
fn end(mut child: Child) {
    // SAFETY: the child has not been waited for, so the id is still its own.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    std::thread::spawn(move || {
        for _ in 0..200 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    });
}

impl InputShield {
    /// Waits until the shield is up.
    fn ready(mut self) -> Result<Self> {
        // The helper is tiny, but a loaded machine can take seconds to start it.
        let outcome = self.started.recv_timeout(Duration::from_secs(5));
        if matches!(&outcome, Ok(Ok(line)) if line.trim() == "ready") {
            return Ok(self);
        }
        let mut said = String::new();
        if let Some(mut child) = self.child.take() {
            let stderr = child.stderr.take();
            end(child);
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_string(&mut said);
            }
        }
        if said.trim().is_empty() {
            said = match outcome {
                Ok(Ok(line)) => line,
                Ok(Err(error)) => error.to_string(),
                Err(_) => "startup timed out".to_string(),
            };
        }
        bail!("Could not create the macOS input shield: {}", said.trim())
    }
}

pub(super) fn input_shield(target_pid: i32, window_number: u32) -> Result<InputShield> {
    let mut child = Command::new(helper_path()?)
        .args([
            target_pid.to_string(),
            window_number.to_string(),
            std::process::id().to_string(),
            concat!("Renium ", env!("CARGO_PKG_VERSION")).to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start the macOS input shield")?;
    let stdout = child
        .stdout
        .take()
        .context("Could not read the macOS input shield status")?;
    let (sender, started) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });
    let shield = InputShield {
        child: Some(child),
        started,
    };
    match may_be_active(target_pid) {
        true => shield.ready(),
        false => Ok(shield),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_is_asked_to_end_and_takes_its_filter_back() {
        let folder = crate::tests::support::temp_dir("shield-ends");
        let script =
            "trap 'echo back > back; exit' TERM; echo ready > ready; while :; do sleep 0.05; done";
        let mut helper = Command::new("sh");
        let helper = helper.args(["-c", script]).current_dir(&folder);
        let comes = |name: &str| {
            (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(20));
                folder.join(name).is_file()
            })
        };
        let child = Some(helper.spawn().unwrap());
        assert!(comes("ready"));
        let (_, started) = mpsc::channel();
        drop(InputShield { child, started });
        assert!(comes("back"));
    }
}
