//! The program under test in a home of its own.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The program under test, which cargo names here too when it was compiled on
/// another machine.
pub fn renium() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_renium")
        .map_or_else(|| env!("CARGO_BIN_EXE_renium").into(), PathBuf::from)
}

/// A scratch folder that is also the home of every process started in it,
/// so the agent configs of the real home are never touched, the user's
/// Renium settings are not read, and no Studio audio helper starts.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("renium-mcp-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// Leaves the record of a fresh update check, so that no command starts one.
    pub fn checked_for_updates(&self) {
        let checked = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let record = serde_json::json!({
            "schemaVersion": 2, "checkedAtUnixMs": checked, "error": "not checked in tests",
        });
        fs::create_dir_all(self.state()).unwrap();
        fs::write(self.state().join("update-check.json"), record.to_string()).unwrap();
    }

    /// Where the programs started here keep what lasts from one to the next.
    pub fn state(&self) -> PathBuf {
        self.0.join(match std::env::consts::OS {
            "windows" => "Renium",
            "macos" => "Library/Application Support/Renium",
            _ => ".local/state/renium",
        })
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(renium());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("LOCALAPPDATA", &self.0)
            .env("APPDATA", &self.0)
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env("RENIUM_NO_AUDIO_HELPERS", "1")
            .env_remove("RENIUM_AGENT_CLI");
        command
    }

    /// Runs a command to its end in a folder, with `input` to read.
    #[allow(dead_code, reason = "not every test program runs one to its end")]
    pub fn run(&self, folder: &Path, args: &[&str], input: &str) -> Told {
        let mut child = self
            .command(args)
            .current_dir(folder)
            .env("RENIUM_DAEMON_NAME", "program-test")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // One that reads nothing may be gone already.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let done = child.wait_with_output().unwrap();
        Told {
            ok: done.status.success(),
            out: String::from_utf8(done.stdout).unwrap(),
            err: String::from_utf8(done.stderr).unwrap(),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a command printed and how it ended.
#[allow(dead_code, reason = "not every test program runs one to its end")]
pub struct Told {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

#[allow(dead_code, reason = "not every test program asks for both")]
impl Told {
    #[track_caller]
    pub fn success(&self) {
        assert!(self.ok, "{}{}", self.out, self.err);
    }

    #[track_caller]
    pub fn json(&self) -> serde_json::Value {
        self.success();
        serde_json::from_str(&self.out).unwrap_or_else(|_| panic!("no JSON: {}", self.out))
    }
}
