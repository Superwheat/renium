//! Persistent warm worker pool for `rbx mcp`.
//!
//! Instead of spawning a fresh `rbx` process for every step in an MCP call,
//! `rbx mcp` keeps a small pool of long-lived `rbx mcp-worker` children and
//! streams step requests over each worker's stdin. Each step still gets its own
//! OS stdout/stderr pipes, working directory, stdin payload, timeout, and
//! kill-on-cancel isolation.
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use super::CommandJob;
use super::{COMMAND_TIMEOUT, OUTPUT_DRAIN, Step, step_subcommand};
use crate::system::LockRecover;

const WORKER_TOKEN_ENV: &str = "RENIUM_MCP_WORKER_TOKEN";
const CANCEL_POLL: Duration = Duration::from_millis(20);
const PIPE_CHUNK: usize = 8192;
const RETAINED_BUFFER_LIMIT: usize = 256 * 1024;
static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize, Deserialize)]
struct WorkerRequest {
    seq: u64,
    cwd: PathBuf,
    #[serde(flatten)]
    work: Work,
    stdin: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Work {
    Args(Vec<String>),
    Check(Vec<String>),
}

enum PipeMessage {
    Frame { text: String, meta: String },
    Closed { partial: String },
}

pub(super) enum WorkerRun {
    Completed(Step),
    BrokenBeforeStart,
}

pub(super) struct Worker {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout_rx: Receiver<PipeMessage>,
    stderr_rx: Receiver<PipeMessage>,
    /// What the command that runs has written to stderr.
    notes: Arc<Mutex<Vec<u8>>>,
    seq: u64,
    pub(super) version: Option<String>,
    alive: bool,
    program: PathBuf,
    installed: Option<SystemTime>,
}

fn installed_at(program: &Path) -> Option<SystemTime> {
    std::fs::metadata(program).ok()?.modified().ok()
}

impl Worker {
    pub(super) fn spawn(
        program: &Path,
        base: &Path,
        #[cfg(windows)] job: &CommandJob,
    ) -> Result<Self> {
        let token = fresh_token();
        let installed = installed_at(program);
        let mut command = Command::new(program);
        command
            .arg("mcp-worker")
            .current_dir(base)
            .env("RENIUM_AGENT_CLI", "1")
            .env("RENIUM_VIA_MCP", std::process::id().to_string())
            .env(WORKER_TOKEN_ENV, &token)
            .env("RENIUM_MCP_VERSION_FRAME", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
            // Windows would start a conhost.exe for a hidden console first,
            // which takes longer than the worker.
            command.creation_flags(DETACHED_PROCESS);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("Could not start worker {}", program.display()))?;
        #[cfg(windows)]
        job.adopt(&child);
        let stdin = child
            .stdin
            .take()
            .context("Worker stdin pipe was not created")?;
        let stdout = child
            .stdout
            .take()
            .context("Worker stdout pipe was not created")?;
        let stderr = child
            .stderr
            .take()
            .context("Worker stderr pipe was not created")?;
        let notes = Arc::default();
        let stdout_marker = stdout_marker(&token).into_bytes();
        let stdout_rx = spawn_pipe_reader(stdout, stdout_marker, Arc::default());
        let stderr_marker = stderr_marker(&token).into_bytes();
        let stderr_rx = spawn_pipe_reader(stderr, stderr_marker, Arc::clone(&notes));
        Ok(Self {
            child,
            stdin: Some(BufWriter::new(stdin)),
            stdout_rx,
            stderr_rx,
            notes,
            seq: 0,
            version: None,
            alive: true,
            program: program.to_path_buf(),
            installed,
        })
    }

    /// Whether the worker still runs and an update has not replaced its program.
    pub(super) fn is_alive(&self) -> bool {
        self.alive && installed_at(&self.program) == self.installed
    }

    /// Reads what the command that runs has written to stderr so far.
    pub(super) fn notes(&self) -> impl Fn() -> String + use<> {
        let notes = Arc::clone(&self.notes);
        move || String::from_utf8_lossy(&notes.lock_recover()).into_owned()
    }

    pub(super) fn run_step(
        &mut self,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        stops: &dyn Fn() -> bool,
        check: bool,
    ) -> WorkerRun {
        if !self.alive {
            return WorkerRun::BrokenBeforeStart;
        }
        let seq = self.seq + 1;
        let request = WorkerRequest {
            seq,
            cwd: cwd.to_path_buf(),
            work: if check {
                Work::Check(args.to_vec())
            } else {
                Work::Args(args.to_vec())
            },
            stdin: input.map(str::to_owned),
        };
        if !self.write_request(&request) {
            self.terminate();
            return WorkerRun::BrokenBeforeStart;
        }
        self.seq = seq;
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let stdout_frame = wait_for_pipe(&self.stdout_rx, deadline, stops);
        let stderr_frame = match &stdout_frame {
            PipeWait::Frame { .. } | PipeWait::Closed(_) => {
                wait_for_pipe(&self.stderr_rx, Instant::now() + OUTPUT_DRAIN, stops)
            }
            PipeWait::Cancelled => PipeWait::Cancelled,
            PipeWait::TimedOut => PipeWait::TimedOut,
        };
        WorkerRun::Completed(self.finish_step(seq, stdout_frame, stderr_frame))
    }

    fn write_request(&mut self, request: &WorkerRequest) -> bool {
        let Some(stdin) = self.stdin.as_mut() else {
            return false;
        };
        serde_json::to_writer(&mut *stdin, request).is_ok()
            && stdin.write_all(b"\n").is_ok()
            && stdin.flush().is_ok()
    }

    fn finish_step(&mut self, seq: u64, stdout_frame: PipeWait, stderr_frame: PipeWait) -> Step {
        match (stdout_frame, stderr_frame) {
            (
                PipeWait::Frame {
                    text: out_text,
                    meta: out_meta,
                },
                PipeWait::Frame {
                    text: err_text,
                    meta: err_meta,
                },
            ) => {
                let (meta, version) = out_meta
                    .split_once('@')
                    .map_or((out_meta.as_str(), None), |(m, v)| (m, Some(v.to_owned())));
                self.version = version;
                let Some(ok) = parse_stdout_meta(meta, seq) else {
                    self.terminate();
                    return Step {
                        text: join_output(&out_text, &err_text),
                        failed: true,
                        cancelled: false,
                    };
                };
                if err_meta.parse::<u64>().ok() != Some(seq) {
                    self.terminate();
                    return Step {
                        text: join_output(&out_text, &err_text),
                        failed: true,
                        cancelled: false,
                    };
                }
                Step {
                    text: join_output(&out_text, &err_text),
                    failed: !ok,
                    cancelled: false,
                }
            }
            (PipeWait::Cancelled, _) | (_, PipeWait::Cancelled) => {
                self.terminate();
                Step {
                    text: String::new(),
                    failed: true,
                    cancelled: true,
                }
            }
            (PipeWait::TimedOut, _) | (_, PipeWait::TimedOut) => {
                self.terminate();
                Step {
                    text: format!(
                        "rbx did not finish within {} minutes and was stopped",
                        COMMAND_TIMEOUT.as_secs() / 60
                    ),
                    failed: true,
                    cancelled: false,
                }
            }
            (out, err) => {
                let status = self.reap_exited();
                let mut text = join_output(out.text(), err.text());
                if status.is_some_and(|code| code.success()) {
                    return Step {
                        text,
                        failed: false,
                        cancelled: false,
                    };
                }
                if text.is_empty() {
                    text = match status.and_then(|s| s.code()) {
                        Some(code) => format!("rbx exited with code {code}"),
                        None => "rbx was stopped by a signal".to_string(),
                    };
                }
                Step {
                    text,
                    failed: true,
                    cancelled: false,
                }
            }
        }
    }

    fn reap_exited(&mut self) -> Option<std::process::ExitStatus> {
        self.alive = false;
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = self.child.kill();
                    return self.child.wait().ok();
                }
            }
        }
    }

    pub(super) fn shutdown(mut self) {
        self.alive = false;
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }

    fn terminate(&mut self) {
        self.alive = false;
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stdin.take();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

enum PipeWait {
    Frame { text: String, meta: String },
    Closed(String),
    Cancelled,
    TimedOut,
}

impl PipeWait {
    fn text(&self) -> &str {
        match self {
            Self::Frame { text, .. } | Self::Closed(text) => text,
            Self::Cancelled | Self::TimedOut => "",
        }
    }
}

fn wait_for_pipe(
    rx: &Receiver<PipeMessage>,
    deadline: Instant,
    stops: &dyn Fn() -> bool,
) -> PipeWait {
    loop {
        if stops() {
            return PipeWait::Cancelled;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return PipeWait::TimedOut;
        };
        match rx.recv_timeout(remaining.min(CANCEL_POLL)) {
            Ok(PipeMessage::Frame { text, meta }) => return PipeWait::Frame { text, meta },
            Ok(PipeMessage::Closed { partial }) => return PipeWait::Closed(partial),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return PipeWait::Closed(String::new()),
        }
    }
}

fn spawn_pipe_reader(
    mut pipe: impl Read + Send + 'static,
    marker: Vec<u8>,
    unfinished: Arc<Mutex<Vec<u8>>>,
) -> Receiver<PipeMessage> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut chunk = [0u8; PIPE_CHUNK];
        loop {
            let read = pipe.read(&mut chunk);
            let mut buf = unfinished.lock_recover();
            match read {
                Ok(0) | Err(_) => {
                    let _ = tx.send(PipeMessage::Closed {
                        partial: String::from_utf8_lossy(&buf).into_owned(),
                    });
                    return;
                }
                Ok(read) => {
                    buf.extend_from_slice(&chunk[..read]);
                    while let Some((text, meta)) = take_frame(&mut buf, &marker) {
                        if tx.send(PipeMessage::Frame { text, meta }).is_err() {
                            return;
                        }
                    }
                    if buf.is_empty() && buf.capacity() > RETAINED_BUFFER_LIMIT {
                        *buf = Vec::new();
                    }
                }
            }
        }
    });
    rx
}

fn take_frame(buf: &mut Vec<u8>, marker: &[u8]) -> Option<(String, String)> {
    let pos = find_subslice(buf, marker)?;
    let meta_start = pos + marker.len();
    let nl_rel = buf[meta_start..].iter().position(|&b| b == b'\n')?;
    let nl = meta_start + nl_rel;
    let text = String::from_utf8_lossy(&buf[..pos]).into_owned();
    let meta = String::from_utf8_lossy(&buf[meta_start..nl])
        .trim_end_matches('\r')
        .to_string();
    buf.drain(..=nl);
    Some((text, meta))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let rel = haystack[offset..haystack.len() - needle.len() + 1]
            .iter()
            .position(|&b| b == first)?;
        let candidate = offset + rel;
        if &haystack[candidate..candidate + needle.len()] == needle {
            return Some(candidate);
        }
        offset = candidate + 1;
    }
    None
}

fn parse_stdout_meta(meta: &str, expected_seq: u64) -> Option<bool> {
    let (seq_raw, code_raw) = meta.split_once(':')?;
    if seq_raw.parse::<u64>().ok()? != expected_seq {
        return None;
    }
    match code_raw {
        "0" => Some(true),
        "1" => Some(false),
        _ => None,
    }
}

fn join_output(stdout: &str, stderr: &str) -> String {
    [stdout, stderr]
        .iter()
        .map(|part| part.trim_end())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn stdout_marker(token: &str) -> String {
    format!("\x1eRENIUM_MCP_OUT_{token}:")
}

fn stderr_marker(token: &str) -> String {
    format!("\x1eRENIUM_MCP_ERR_{token}:")
}

fn fresh_token() -> String {
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let a = RandomState::new().hash_one((pid, seq, 1u8));
    let b = RandomState::new().hash_one((pid, seq, 2u8));
    format!("{a:016x}{b:016x}")
}

pub(super) fn uses_persistent_worker(args: &[String]) -> bool {
    !matches!(
        step_subcommand(args).map(|(_, command)| command),
        Some(
            "mcp"
                | "upd"
                | "update"
                | "update-helper"
                | "bridge-daemon"
                | "explorer-daemon"
                | "cursor-poll"
                | "audio-worker"
                | "audio-global-worker"
                | "fps-worker"
                | "fps-global-worker"
                | "performance-worker"
                | "performance-holder"
        )
    )
}

pub(super) fn is_update_command(args: &[String]) -> bool {
    matches!(
        step_subcommand(args).map(|(_, command)| command),
        Some("upd" | "update")
    )
}

/// Ends this worker with its server, also in the middle of a command. On
/// Windows the server's job does that. A request that arrives while macOS waits
/// makes it forget the pipe, so it is asked again every second.
#[cfg(unix)]
fn end_with_server() {
    let mut server = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLHUP,
        revents: 0,
    };
    // SAFETY: poll writes only `revents` of the one entry it is given.
    while unsafe { libc::poll(&raw mut server, 1, 1000) } < 1 {}
    // The staged copy that this worker keeps goes with it.
    crate::project::config::leave_staged_copies();
    crate::system::files::wait_for_discards();
    std::process::exit(1);
}

pub(crate) fn run_worker() -> Result<()> {
    #[cfg(windows)]
    crate::studio::audio::keep_standard_handles_private();
    #[cfg(unix)]
    thread::spawn(end_with_server);
    let token =
        std::env::var(WORKER_TOKEN_ENV).context("mcp-worker must be started by `rbx mcp`")?;
    let version = if std::env::var_os("RENIUM_MCP_VERSION_FRAME").is_some() {
        format!("@{}", crate::app::build::VERSION)
    } else {
        String::new()
    };
    let out_marker = stdout_marker(&token);
    let err_marker = stderr_marker(&token);
    let mut session = crate::WorkerSession::new();
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: WorkerRequest =
            serde_json::from_str(trimmed).context("Invalid mcp-worker request")?;
        let (args, check) = match &request.work {
            Work::Args(args) => (args, false),
            Work::Check(args) => (args, true),
        };
        let (ok, poisoned) = crate::run_worker_step(
            args,
            &request.cwd,
            request.stdin.as_deref(),
            check,
            &mut session,
        );
        let code = if ok { 0 } else { 1 };
        {
            let mut stdout = io::stdout().lock();
            let _ = stdout.flush();
            let _ = writeln!(stdout, "{out_marker}{}:{code}{version}", request.seq);
            let _ = stdout.flush();
        }
        {
            let mut stderr = io::stderr().lock();
            let _ = stderr.flush();
            let _ = writeln!(stderr, "{err_marker}{}", request.seq);
            let _ = stderr.flush();
        }
        if poisoned {
            break;
        }
        crate::refresh_maps_left(&mut session);
    }
    crate::project::workflows::finish_mapping();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::system::LockRecover;

    #[cfg(unix)]
    #[test]
    fn a_worker_ends_after_a_rest_and_with_the_program_it_runs() {
        let program = crate::tests::support::temp_dir("replaced-worker").join("renium");
        // A process of its own writes it: what other tests start meanwhile would
        // hold a file that is written here, and nothing could run it.
        let made = Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\ncat\n' > "$0" && chmod 755 "$0""#,
            ])
            .arg(&program)
            .status();
        assert!(made.unwrap().success());
        let rest = Duration::from_secs(60);
        let server = super::super::Server::with_workers(program.clone(), "/".into(), true).unwrap();
        for used in [Instant::now() - rest, Instant::now()] {
            let worker = Worker::spawn(&program, Path::new("/")).unwrap();
            server.workers.lock_recover().push((worker, used));
        }
        server.end_rested_workers(rest);
        assert_eq!(server.workers.lock_recover().len(), 1);
        let worker = server.take_worker().unwrap();
        assert!(worker.is_alive());
        let update = std::fs::File::options()
            .append(true)
            .open(&program)
            .unwrap();
        update.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert!(!worker.is_alive());
    }

    #[test]
    fn take_frame_handles_split_markers_no_trailing_newline_and_multiple_frames() {
        let marker = stdout_marker("deadbeef");
        let marker_bytes = marker.as_bytes();
        let mut buf = Vec::new();
        buf.extend_from_slice(b"first-without-newline");
        buf.extend_from_slice(&marker_bytes[..8]);
        assert!(take_frame(&mut buf, marker_bytes).is_none());

        buf.extend_from_slice(&marker_bytes[8..]);
        buf.extend_from_slice(b"1:0\nsecond\n");
        buf.extend_from_slice(marker_bytes);
        buf.extend_from_slice(b"2:1\r\n");

        let (text1, meta1) = take_frame(&mut buf, marker_bytes).unwrap();
        assert_eq!(text1, "first-without-newline");
        assert_eq!(meta1, "1:0");
        assert_eq!(parse_stdout_meta(&meta1, 1), Some(true));
        assert_eq!(parse_stdout_meta(&meta1, 2), None);

        let (text2, meta2) = take_frame(&mut buf, marker_bytes).unwrap();
        assert_eq!(text2, "second\n");
        assert_eq!(meta2, "2:1");
        assert_eq!(parse_stdout_meta(&meta2, 2), Some(false));
        assert!(buf.is_empty());
    }
}
