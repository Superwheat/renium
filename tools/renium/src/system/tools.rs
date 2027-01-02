use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::files::{atomic_write_file, sha256_hex};

const MOST_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const ONLY_REPOSITORIES: [&str; 2] = ["-c", "safe.bareRepository=explicit"];

pub(crate) fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    // A program keeps the choice of the process that starts it.
    #[cfg(target_os = "linux")]
    crate::use_huge_pages(true);
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x0800_0000);
        command
    };
    command
}

/// Git, which takes no folder for a repository that only looks like one: the
/// files of another repository can hold such a folder, with commands in its config.
pub(crate) fn git_command(git: &str) -> Command {
    let mut command = hidden_command(git);
    command.args(ONLY_REPOSITORIES);
    command
}

/// A child with the console of this program or, without one as in the worker of
/// `rbx mcp`, a hidden one of its own: Windows would open a window for it.
pub(crate) fn child_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(windows)]
    // SAFETY: GetConsoleCP only asks, and answers 0 without a console.
    if unsafe { windows_sys::Win32::System::Console::GetConsoleCP() } == 0 {
        return hidden_command(program);
    }
    #[cfg(target_os = "linux")]
    crate::use_huge_pages(true);
    Command::new(program)
}

/// The program that a shell would run by this name.
pub(crate) fn which(name: &str) -> Result<PathBuf> {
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

pub(crate) fn request_failure(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::Transport(error) => anyhow::Error::msg(unreachable(&error)),
        error => error.into(),
    }
}

/// Why a request got no answer, without the address and the cause that ureq
/// repeats.
pub(crate) fn unreachable(error: &ureq::Transport) -> String {
    let host = error.url().and_then(|url| url.host_str());
    let mut cause: &dyn std::error::Error = error;
    while let Some(deeper) = cause.source() {
        cause = deeper;
    }
    format!(
        "{} cannot be reached: {cause}",
        host.unwrap_or("the server")
    )
}

pub(crate) fn download(url: &str) -> Result<Vec<u8>> {
    download_within(url, Duration::from_secs(120))
}

/// Whatever asks for something on the web begins with this.
pub(crate) fn web() -> ureq::AgentBuilder {
    let web = ureq::AgentBuilder::new();
    #[cfg(test)]
    let web = crate::tests::web::instead_of(web);
    web
}

pub(crate) fn download_within(url: &str, limit: Duration) -> Result<Vec<u8>> {
    let agent = web().timeout(limit).build();
    let response = agent
        .get(url)
        .set("User-Agent", "Renium")
        .call()
        .map_err(request_failure)
        .with_context(|| format!("Could not download {url}"))?;
    let mut bytes = Vec::new();
    let mut body = response.into_reader().take(MOST_BYTES);
    body.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The bytes with this SHA-256 that `file` keeps, downloaded where it does
/// not: what is at `url`, or what the zip file there has `within` it.
pub(crate) fn fetched(
    file: &Path,
    url: &str,
    within: Option<&str>,
    digest: &str,
) -> Result<Vec<u8>> {
    if let Ok(kept) = fs::read(file)
        && sha256_hex(&kept) == digest
    {
        return Ok(kept);
    }
    let mut bytes = download(url)
        .context("This needs a download the first time, and works without internet from then on")?;
    if let Some(within) = within {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
        bytes = Vec::new();
        let mut unpacked = archive.by_name(within)?.take(MOST_BYTES);
        unpacked.read_to_end(&mut bytes)?;
    }
    if sha256_hex(&bytes) != digest {
        bail!("{url} is not what this release of Renium knows; nothing of it was used");
    }
    atomic_write_file(file, &bytes)?;
    Ok(bytes)
}

/// A program Renium runs and does not hold, from the zip file at `url`; the
/// digest is that of the program.
pub(crate) fn fetched_program(
    name: &str,
    version: &str,
    url: &str,
    digest: &str,
) -> Result<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let folder = crate::app::update::user_data_dir()?
        .join("cache")
        .join(name);
    fs::create_dir_all(&folder)?;
    let program = folder.join(format!("{version}-{file}"));
    fetched(&program, url, Some(&file), digest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    }
    Ok(program)
}

pub(crate) fn download_to_file(url: &str, destination: &Path) -> Result<()> {
    let status = hidden_command("curl")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "--speed-time",
            "30",
            "--speed-limit",
            "1",
            "--max-time",
            "600",
            "--retry-max-time",
            "600",
            "-o",
        ])
        .arg(destination)
        .arg(url)
        .status()
        .context("Failed to run curl")?;
    if !status.success() {
        bail!("Downloading {url} failed with {status}");
    }
    Ok(())
}

pub(crate) fn run_git_checked(git_path: &str, args: &[String], cwd: &Path) -> Result<String> {
    let stdout = run_git_bytes(git_path, args, cwd)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// What `run` gives, asked again while Git did nothing because another one
/// writes the same file: `config` ends with 255 then, others name the lock of
/// the index. On Windows none can read a config that is just being replaced.
pub(crate) fn after_other_gits(mut run: impl FnMut() -> io::Result<Output>) -> io::Result<Output> {
    let asked = Instant::now();
    loop {
        let output = run()?;
        let is_held = output.status.code() == Some(255)
            || [
                "index.lock",
                "/config': Permission denied",
                "/config: Permission denied",
            ]
            .iter()
            .any(|sign| String::from_utf8_lossy(&output.stderr).contains(sign));
        if !is_held || asked.elapsed() > Duration::from_secs(5) {
            return Ok(output);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn run_git_bytes(git_path: &str, args: &[String], cwd: &Path) -> Result<Vec<u8>> {
    let told = ONLY_REPOSITORIES.map(str::to_string);
    let all = [&told, args].concat();
    let run = || run_external_tool_output(git_path, &all, cwd).map(|(_, output)| output);
    let output = after_other_gits(run)
        .with_context(|| format!("Failed to launch git using command {git_path:?}"))?;
    if !output.status.success() {
        bail!(
            "git {} failed with exit code {}.\n{}",
            args.join(" "),
            output
                .status
                .code()
                .map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            tail_text(&String::from_utf8_lossy(&output.stderr), 2000)
        );
    }
    Ok(output.stdout)
}

pub(crate) fn run_checked_external_tool(
    label: &str,
    tool: &str,
    args: &[&str],
    cwd: &Path,
) -> Result<Value> {
    let args = args
        .iter()
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    run_checked_external_tool_strings(label, tool, &args, cwd)
}

fn run_checked_external_tool_strings(
    label: &str,
    tool: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Value> {
    let (command, output) = run_external_tool_output(tool, args, cwd)
        .with_context(|| format!("Failed to launch {label} using command {tool:?}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let status = output.status.code();
    if !output.status.success() {
        let told = [&stdout, &stderr].map(|text| tail_text(&plain_text(text), 4000));
        bail!(
            "{label} failed with exit code {}:\n{}",
            status.map_or_else(|| "unknown".to_string(), |value| value.to_string()),
            told.join("\n").trim(),
        );
    }
    let mut result = json!({
        "skipped": false,
        "command": command,
        "args": args,
        "status": status,
    });
    for (key, value) in [
        ("stdoutTail", tail_text(&stdout, 2000)),
        ("stderrTail", tail_text(&stderr, 2000)),
    ] {
        if !value.is_empty() {
            result[key] = value.into();
        }
    }
    Ok(result)
}

fn run_external_tool_output(
    tool: &str,
    args: &[String],
    cwd: &Path,
) -> io::Result<(String, Output)> {
    let mut last_error = None;
    for candidate in external_tool_candidates(tool) {
        match run_external_tool_candidate(&candidate, args, cwd) {
            Ok(output) => return Ok((candidate, output)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                last_error = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Could not find command {tool}"),
        )
    }))
}

fn external_tool_candidates(tool: &str) -> Vec<String> {
    #[cfg(not(windows))]
    {
        vec![tool.to_string()]
    }
    #[cfg(windows)]
    {
        let mut candidates = vec![tool.to_string()];
        let path = Path::new(tool);
        let has_separator = tool.contains('/') || tool.contains('\\');
        if !has_separator && path.extension().is_none() {
            for suffix in [".exe", ".cmd", ".bat"] {
                candidates.push(format!("{tool}{suffix}"));
            }
        }
        candidates
    }
}

fn run_external_tool_candidate(command: &str, args: &[String], cwd: &Path) -> io::Result<Output> {
    #[cfg(windows)]
    {
        let lower = command.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let script = batch_script(command, cwd).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("Could not find {command}"))
            })?;
            return hidden_command(script).args(args).current_dir(cwd).output();
        }
    }
    hidden_command(command).args(args).current_dir(cwd).output()
}

/// Where the script is: a path as given (relative to `cwd`), or a bare name on
/// PATH. One that only lies in `cwd` came with the project.
#[cfg(windows)]
fn batch_script(command: &str, cwd: &Path) -> Option<PathBuf> {
    if command.contains(['/', '\\', ':']) {
        return Some(cwd.join(command)).filter(|script| script.is_file());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(command))
        .find(|script| script.is_file())
}

/// What a tool printed, without its colors.
pub(crate) fn plain_text(text: &str) -> String {
    let mut parts = text.split("\u{1b}[");
    let mut plain = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let end = part.find(|letter: char| letter.is_ascii_alphabetic());
        plain.push_str(end.map_or("", |end| &part[end + 1..]));
    }
    plain
}

pub(crate) fn tail_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    trimmed
        .chars()
        .skip(count.saturating_sub(max_chars))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_is_asked_again_while_another_one_writes_the_same_file() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let held = [
            "fatal: Unable to create '/game/.git/index.lock': File exists.",
            "error: could not open '/game/.git/config': Permission denied",
            "fatal: unable to access '/game/.git/config': Permission denied",
            "warning: unable to access /game/.git/config: Permission denied",
        ];
        let others = ["fatal: '/game/.git/hooks': Permission denied"];
        let asked = |says: &str| {
            let mut asked = 0;
            let answer = after_other_gits(|| {
                asked += 1;
                let stderr = if asked == 1 { says } else { "" };
                Ok(Output {
                    status: ExitStatusExt::from_raw(128 << if cfg!(unix) { 8 } else { 0 }),
                    stdout: Vec::new(),
                    stderr: stderr.into(),
                })
            });
            assert!(answer.is_ok());
            asked
        };
        assert_eq!(held.map(asked), [2; 4]);
        assert_eq!(others.map(asked), [1]);
    }

    #[cfg(windows)]
    #[test]
    fn hidden_children_have_no_console() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
        const MARK: &str = "RENIUM_TEST_NO_CONSOLE";
        let passes = |mut child: Command, mark: &str| {
            let name = "system::tools::tests::hidden_children_have_no_console";
            let child = child.args(["--exact", name]).env(MARK, mark);
            assert!(child.status().unwrap().success(), "{mark}");
        };
        let program = std::env::current_exe().unwrap();
        let mark = std::env::var(MARK).unwrap_or_default();
        if mark == "worker" {
            return passes(child_command(program), "child");
        }
        if !mark.is_empty() {
            // SAFETY: GetConsoleWindow has no input or ownership requirements.
            assert!(unsafe { windows_sys::Win32::System::Console::GetConsoleWindow() }.is_null());
            return;
        }
        passes(hidden_command(&program), "hidden");
        let mut worker = Command::new(program);
        worker.creation_flags(DETACHED_PROCESS);
        passes(worker, "worker");
    }

    #[test]
    fn a_file_other_than_the_release_knows_is_not_used() {
        let root = crate::tests::support::temp_dir("fetched");
        let file = root.join("types");
        fs::write(&file, "known").unwrap();
        let nowhere = "http://127.0.0.1:1/types";
        let known = sha256_hex(b"known");
        assert_eq!(fetched(&file, nowhere, None, &known).unwrap(), b"known");
        fs::write(&file, "changed").unwrap();
        let error = format!("{:#}", fetched(&file, nowhere, None, &known).unwrap_err());
        assert!(
            error.starts_with("This needs a download the first time")
                && error.contains(": 127.0.0.1 cannot be reached: ")
                && error.matches(nowhere).count() == 1,
            "{error}"
        );
        let failure = crate::cloud::transport::fetch_public_json(nowhere, "open").unwrap_err();
        let error = &failure.0.m;
        assert!(
            error.starts_with("127.0.0.1 cannot be reached: ") && !error.contains(nowhere),
            "{error}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_script_is_a_tool_where_its_folder_is_named_or_on_the_path() {
        const FOLDER: &str = "RENIUM_TEST_TOOLS";
        let Some(root) = std::env::var_os(FOLDER).map(PathBuf::from) else {
            let root = crate::tests::support::temp_dir("tools");
            for script in ["on-path/known.bat", "project/own.cmd", "project/in/its.bat"] {
                let script = root.join(script);
                fs::create_dir_all(script.parent().unwrap()).unwrap();
                fs::write(script, "@echo off\r\necho ran %1").unwrap();
            }
            let name = "a_script_is_a_tool_where_its_folder_is_named_or_on_the_path";
            let mut path = vec![root.join("on-path"), ".".into()];
            path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            let ran = hidden_command(std::env::current_exe().unwrap())
                .args(["--exact", &format!("system::tools::tests::{name}")])
                .env(FOLDER, &root)
                .env("PATH", std::env::join_paths(path).unwrap())
                .current_dir(root.join("project"))
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ran.stdout) + String::from_utf8_lossy(&ran.stderr);
            assert!(said.contains(" 1 passed;"), "{said}");
            return;
        };
        let run = |tool: &str, cwd: &str| {
            let ran = run_external_tool_output(tool, &["a b".to_string()], &root.join(cwd));
            let said = |output: Output| String::from_utf8_lossy(&output.stdout).trim().to_owned();
            ran.map(|(tool, output)| (tool, said(output))).ok()
        };
        let ran = |tool: &str| Some((tool.to_string(), "ran \"a b\"".to_string()));
        assert_eq!(run("known", "project"), ran("known.bat"));
        assert_eq!(run("own", "project"), None);
        assert_eq!(run("its.bat", "project/in"), None);
        assert_eq!(run("project/own.cmd", ""), ran("project/own.cmd"));
        assert_eq!(run("in\\its.bat", "project"), ran("in\\its.bat"));
        let own = root.join("project/own.cmd").display().to_string();
        assert_eq!(run(&own, "on-path"), ran(&own));
        assert_eq!(run("hostname", "project").unwrap().0, "hostname");

        let tried = ["git", "git.exe", "git.cmd", "git.bat"];
        assert_eq!(external_tool_candidates("git"), tried);
        for given in ["git.exe", "in/git", "in\\git"] {
            assert_eq!(external_tool_candidates(given), [given]);
        }
    }
}
