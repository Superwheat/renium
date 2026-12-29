//! Explicitly installed, process-isolated plugins that add commands to Renium.
//! Ordinary commands do no discovery.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use renium_plugin_sdk::{
    Invocation, MANIFEST, Manifest, PROTOCOL, PluginContext, lease, plugin_home,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cli::queue::asks_for_help;
use crate::system::files::{file_sha256_hex, sha256_hex};

mod manifest;
mod scaffold;
mod snapshot;
#[cfg(test)]
mod tests;

#[derive(Args)]
pub(crate) struct PluginArgs {
    #[command(subcommand)]
    command: PluginCommand,
}

impl PluginArgs {
    pub(crate) fn installs(&self) -> bool {
        matches!(self.command, PluginCommand::Install { path: Some(_), .. })
    }
}

#[derive(Subcommand)]
enum PluginCommand {
    /// Create a standalone Rust starter, with its SDK included. Does not build it.
    New {
        /// Name of the plugin, which its commands go by.
        name: String,
        /// Folder to create (default: the name, here).
        path: Option<PathBuf>,
    },
    /// Register a trusted local plugin. Never builds or runs it during installation.
    /// Without PATH, install Renium's own plugin in Studio.
    Install {
        /// Folder of the plugin.
        path: Option<PathBuf>,
        /// Allow edits/rebuilds without reinstalling. Only use for code you develop.
        #[arg(long, requires = "path")]
        dev: bool,
    },
    /// Remove Renium's own plugin from Studio.
    Uninstall,
    /// List installed plugins without running them.
    List,
    /// Show commands, permissions and agent guidance without running plugin code.
    Info {
        /// Installed plugin.
        name: String,
    },
    /// Validate source metadata without requiring an executable.
    Check {
        /// Folder of the plugin.
        path: PathBuf,
    },
    /// Export the selected project's complete projection into a new isolated project.
    Snapshot {
        /// Folder for the new project.
        destination: PathBuf,
    },
    /// Inspect process liveness without depending on a Studio bridge connection.
    Process {
        /// Process id.
        pid: std::num::NonZeroU32,
        /// Terminate this Studio process, which must have started at --started-unix
        #[arg(long, requires = "started_unix")]
        terminate_studio: bool,
        /// Start time the process reported when it was launched
        #[arg(long)]
        started_unix: Option<u64>,
    },
    /// Verify that the active daemon can enforce plugin resource ownership.
    RuntimeCheck,
    /// Unregister a plugin; preserve its source, state and resource leases.
    Remove {
        /// Installed plugin.
        name: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Registration {
    directory: PathBuf,
    manifest_hash: String,
    executable_hash: String,
    dev: bool,
}

fn registration_path(home: &Path, name: &str) -> Result<PathBuf> {
    if !renium_plugin_sdk::valid_name(name) {
        bail!("Invalid plugin name: {name}");
    }
    Ok(home.join("installed").join(format!("{name}.json")))
}

fn load(directory: &Path) -> Result<(Manifest, Vec<u8>)> {
    let path = directory.join(MANIFEST);
    let bytes = bounded_read(&path, 1024 * 1024)?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).context("Invalid renium-plugin.json")?;
    manifest::validate(&manifest)?;
    if let Some(guide) = &manifest.guide {
        contained_file(directory, guide)?;
    }
    Ok((manifest, bytes))
}

const GUIDE_LIMIT: u64 = 64 * 1024;

/// The guide `rbx plugin info` prints; check and install refuse a guide it
/// could not print.
fn read_guide(directory: &Path, guide: &Path) -> Result<String> {
    let path = contained_file(directory, guide)?;
    let size = fs::metadata(&path)
        .with_context(|| format!("Cannot read the plugin guide {}", guide.display()))?
        .len();
    if size > GUIDE_LIMIT {
        bail!(
            "The plugin guide {} is {size} bytes; a guide can be at most {GUIDE_LIMIT} bytes (64 KiB)",
            guide.display()
        );
    }
    String::from_utf8(bounded_read(&path, GUIDE_LIMIT)?)
        .with_context(|| format!("The plugin guide {} is not UTF-8 text", guide.display()))
}

fn bounded_read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("{} exceeds its size limit", path.display());
    }
    Ok(bytes)
}

fn contained_file(directory: &Path, path: &Path) -> Result<PathBuf> {
    if path.is_absolute()
        || path.components().any(|p| {
            !matches!(
                p,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        bail!(
            "Plugin paths must stay inside their directory: {}",
            path.display()
        );
    }
    let root = fs::canonicalize(directory)?;
    let file = fs::canonicalize(root.join(path)).with_context(|| {
        format!(
            "Missing {}; build the plugin first if this is its executable",
            path.display()
        )
    })?;
    if !file.starts_with(&root) || !file.is_file() {
        bail!("Plugin file escapes its directory or is not a file");
    }
    Ok(file)
}

fn executable(directory: &Path, manifest: &Manifest) -> Result<(PathBuf, Vec<String>)> {
    let argv = manifest
        .executable
        .get(std::env::consts::OS)
        .or_else(|| manifest.executable.get("default"))
        .with_context(|| {
            format!(
                "Plugin {} does not support {}",
                manifest.name,
                std::env::consts::OS
            )
        })?;
    #[cfg(windows)]
    if !Path::new(&argv[0])
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        bail!("Windows plugin entry points must be .exe files, not shell/batch scripts");
    }
    Ok((
        contained_file(directory, Path::new(&argv[0]))?,
        argv[1..].to_vec(),
    ))
}

fn ensure_installed(registration: &Path, name: &str) -> Result<()> {
    if !registration.try_exists()? {
        bail!("Plugin '{name}' is not installed; see rbx plugin list");
    }
    Ok(())
}

fn installed(home: &Path, name: &str) -> Result<(Registration, Manifest)> {
    let path = registration_path(home, name)?;
    ensure_installed(&path, name)?;
    let registration: Registration = serde_json::from_slice(&bounded_read(&path, 65536)?)
        .with_context(|| format!("Invalid registration for {name}; reinstall it"))?;
    let (manifest, bytes) = load(&registration.directory)?;
    if manifest.name != name {
        bail!("Plugin was renamed; reinstall it");
    }
    if !registration.dev && sha256_hex(&bytes) != registration.manifest_hash {
        bail!("Plugin manifest changed; inspect it and run rbx plugin install PATH again");
    }
    Ok((registration, manifest))
}

pub(crate) fn manage(args: PluginArgs) -> Result<()> {
    let result = match args.command {
        PluginCommand::New { name, path } => scaffold::create(&name, path.as_deref())?,
        PluginCommand::Check { path } => {
            let (manifest, _) = load(&path)?;
            if let Some(guide) = &manifest.guide {
                read_guide(&path, guide)?;
            }
            json!({"valid":true,"name":manifest.name,"commands":manifest.commands,"compiled":false})
        }
        PluginCommand::Snapshot { destination } => snapshot::create(&destination)?,
        PluginCommand::Process {
            pid,
            terminate_studio,
            started_unix,
        } => process_report(pid.get(), terminate_studio, started_unix)?,
        PluginCommand::RuntimeCheck => {
            let capabilities = crate::automation::commands::daemon_result(
                crate::automation::op::CAP,
                None,
                json!({}),
                false,
                None,
            )?;
            if capabilities["pluginResourceLeases"].as_u64() != Some(1) {
                bail!(
                    "The running daemon does not support plugin resource leases. Restart Renium's daemon with this build before using a plugin that leases Studio places"
                );
            }
            json!({"pluginResourceLeases":1,"ready":true})
        }
        PluginCommand::Install { path: None, .. } => {
            return crate::cli::rojo::run_line(&["setup", "--plugin-only"], None);
        }
        PluginCommand::Uninstall => {
            let line = ["setup", "--uninstall", "--plugin-only"];
            return crate::cli::rojo::run_line(&line, None);
        }
        PluginCommand::Install {
            path: Some(path),
            dev,
        } => {
            let directory = fs::canonicalize(path)?;
            let (manifest, bytes) = load(&directory)?;
            if let Some(guide) = &manifest.guide {
                read_guide(&directory, guide)?;
            }
            let (exe, _) = executable(&directory, &manifest)?;
            let registration = Registration {
                directory,
                manifest_hash: sha256_hex(&bytes),
                executable_hash: file_sha256_hex(&exe)?,
                dev,
            };
            let path = registration_path(&plugin_home()?, &manifest.name)?;
            fs::create_dir_all(path.parent().context("Missing registration parent")?)?;
            crate::system::files::atomic_write_file(&path, &serde_json::to_vec(&registration)?)?;
            json!({
                "installed":manifest.name,
                "dev":dev,
                "permissions":manifest.permissions,
                "next":[format!("rbx plugin info {}", manifest.name), format!("rbx {} --help", manifest.name)],
                "trust":"Native plugins run with your user privileges. Install only trusted code."
            })
        }
        PluginCommand::List => {
            let home = plugin_home()?;
            let directory = home.join("installed");
            let mut entries = Vec::new();
            if directory.try_exists()? {
                for entry in fs::read_dir(directory)? {
                    let path = entry?.path();
                    if path.extension().and_then(|v| v.to_str()) != Some("json") {
                        continue;
                    }
                    let name = path
                        .file_stem()
                        .and_then(|v| v.to_str())
                        .unwrap_or_default();
                    entries.push(match installed(&home, name) {
                        Ok((r,m)) => json!({"name":m.name,"version":m.version,"description":m.description,"dev":r.dev}),
                        Err(error) => json!({"name":name,"error":format!("{error:#}")}),
                    });
                }
            }
            entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            json!({"plugins":entries})
        }
        PluginCommand::Info { name } => {
            let (registration, manifest) = installed(&plugin_home()?, &name)?;
            let guide = manifest
                .guide
                .as_ref()
                .map(|path| read_guide(&registration.directory, path))
                .transpose()?;
            let directory =
                crate::system::files::strip_extended_prefix(registration.directory.clone());
            json!({"manifest":manifest,"guide":guide,"directory":directory,"dev":registration.dev})
        }
        PluginCommand::Remove { name } => {
            let path = registration_path(&plugin_home()?, &name)?;
            ensure_installed(&path, &name)?;
            fs::remove_file(path)?;
            json!({"removed":name,"statePreserved":true})
        }
    };
    crate::app::output::print_json_output(&result, false)?;
    Ok(())
}

pub(crate) fn is_installed(name: &str) -> bool {
    plugin_home()
        .and_then(|home| Ok(registration_path(&home, name)?.try_exists()?))
        .unwrap_or(false)
}

fn read(args: Vec<OsString>) -> Result<(PathBuf, Registration, Manifest, clap::ArgMatches)> {
    let name = args
        .first()
        .and_then(|s| s.to_str())
        .context("Missing plugin command")?;
    let home = plugin_home()?;
    if !registration_path(&home, name)?.try_exists()? {
        return Err(crate::cli::jobs::unknown(&[name.to_string()]));
    }
    let (registration, manifest) = installed(&home, name)?;
    let (matches, _) =
        crate::cli::respell::parse(|_| Box::new(manifest::command(&manifest)), args)?;
    Ok((home, registration, manifest, matches))
}

pub(crate) fn check(args: Vec<OsString>) -> Result<()> {
    match read(args) {
        Err(error) if !asks_for_help(&error) => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn run(args: Vec<OsString>, project: Option<&Path>) -> Result<()> {
    let (home, registration, manifest, matches) = match read(args) {
        Ok(read) => read,
        Err(error) if asks_for_help(&error) => {
            print!("{error}");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let (name, options) = matches
        .subcommand()
        .context("Choose a plugin command; see --help")?;
    let definition = &manifest.commands[name];
    let arguments = manifest::arguments(definition, options);
    let session = matches
        .get_one::<String>("session")
        .cloned()
        .or_else(|| std::env::var("RENIUM_SESSION_ID").ok())
        .or_else(|| std::env::var("CODEX_THREAD_ID").ok());
    let (exe, argv) = executable(&registration.directory, &manifest)?;
    if !registration.dev && file_sha256_hex(&exe)? != registration.executable_hash {
        bail!("Plugin executable changed; inspect/rebuild it and reinstall");
    }
    let state_directory = home.join("state").join(&manifest.name);
    fs::create_dir_all(&state_directory)?;
    let invocation = Invocation {
        protocol: PROTOCOL,
        command: name.into(),
        arguments,
        timeout_seconds: definition.timeout_seconds,
        context: PluginContext {
            plugin: manifest.name,
            directory: registration.directory.clone(),
            state_directory,
            workspace: fs::canonicalize(std::env::current_dir()?)?,
            project: project.map(std::path::absolute).transpose()?,
            place: crate::studio::target::place_filter(),
            session,
            resource_lease: None,
            renium: std::env::current_exe()?,
            permissions: manifest.permissions,
        },
    };
    #[cfg(target_os = "linux")]
    crate::use_huge_pages(true);
    let mut command = Command::new(exe);
    command
        .args(argv)
        .current_dir(&invocation.context.workspace);
    command.env_remove("RENIUM_RESOURCE_LEASE");
    let mut input = serde_json::to_vec(&invocation)?;
    input.push(b'\n');
    let output = renium_plugin_sdk::process::output(
        command,
        &input,
        Duration::from_secs(definition.timeout_seconds),
    )?;
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    let diagnostics = diagnostics.trim();
    if !diagnostics.is_empty() {
        crate::log_global(
            4,
            format_args!("plugin {}: {}", invocation.context.plugin, diagnostics),
        );
    }
    let response: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "Plugin returned no JSON response (exit status {}); stdout is reserved for its protocol{}",
            output.status,
            diagnostics_note(diagnostics)
        )
    })?;
    if response["protocol"].as_u64() != Some(u64::from(PROTOCOL)) {
        bail!("Unsupported plugin response protocol");
    }
    if response["ok"].as_bool() != Some(true) {
        bail!(
            "{}",
            response["error"]
                .as_str()
                .unwrap_or("Plugin failed without an error")
        );
    }
    if !output.status.success() {
        bail!(
            "Plugin reported success but exited with {}{}",
            output.status,
            diagnostics_note(diagnostics)
        );
    }
    let result = response
        .get("result")
        .context("Plugin response omitted result")?;
    crate::app::output::print_json_output(result, false)?;
    Ok(())
}

// A PID alone can be reused; a Studio is identified by its PID and start time.
// Studio's start time is second-granular (and derived from elapsed time on macOS).
const START_TIME_TOLERANCE_SECONDS: u64 = 3;

fn process_report(pid: u32, terminate_studio: bool, started_unix: Option<u64>) -> Result<Value> {
    let alive = renium_plugin_sdk::process::alive(pid)?;
    let studio = crate::studio::diagnosis::studio_processes()
        .into_iter()
        .find(|process| process.pid == pid);
    let started = studio.as_ref().and_then(|process| process.started_unix);
    let same_studio = match (started, started_unix) {
        (Some(actual), Some(expected)) => actual.abs_diff(expected) <= START_TIME_TOLERANCE_SECONDS,
        _ => false,
    };
    let mut report = json!({
        "pid": pid,
        "alive": alive,
        "studio": studio.is_some(),
        "startedUnix": started,
    });
    if studio.is_some()
        && let Some(reason) = crate::studio::diagnosis::studio_open_failure(pid, started)
    {
        report["openFailure"] = json!(reason);
    }
    if terminate_studio {
        if studio.is_none() || !same_studio {
            bail!(
                "Process {pid} is not the Roblox Studio that started at {}; nothing was terminated",
                started_unix.unwrap_or_default()
            );
        }
        terminate_owned_studio(pid)?;
        // macOS delivers the termination asynchronously; answer with the
        // process state the caller can act on.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && renium_plugin_sdk::process::alive(pid)? {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        report["alive"] = json!(renium_plugin_sdk::process::alive(pid)?);
        report["terminated"] = json!(true);
    }
    Ok(report)
}

fn terminate_owned_studio(pid: u32) -> Result<()> {
    crate::studio::automation::end_studio(pid)
}

fn diagnostics_note(diagnostics: &str) -> String {
    if diagnostics.is_empty() {
        return String::new();
    }
    let mut start = diagnostics.len().saturating_sub(2000);
    while !diagnostics.is_char_boundary(start) {
        start += 1;
    }
    format!(". Plugin diagnostics: {}", &diagnostics[start..])
}

pub(crate) fn environment_claim() -> Result<Option<lease::Claim>> {
    std::env::var("RENIUM_RESOURCE_LEASE")
        .ok()
        .map(|raw| serde_json::from_str(&raw).context("Invalid resource lease"))
        .transpose()
}

pub(crate) fn verify_lease_ack(required: bool, response: &Value) -> Result<()> {
    if required && response["resourceLeaseProtected"].as_bool() != Some(true) {
        bail!(
            "The running daemon did not confirm exclusive Studio ownership. Restart Renium's daemon with this build before retrying; no command was sent"
        );
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// A test's lease registry, used in place of the user's on its thread.
    pub(crate) static TEST_LEASES: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn place_leases() -> Result<lease::Registry> {
    #[cfg(test)]
    if let Some(root) = TEST_LEASES.with_borrow(Clone::clone) {
        return Ok(lease::Registry::new(root));
    }
    lease::Registry::user()
}

pub(crate) fn verify_place_lease(place: Option<i64>, claim: Option<&lease::Claim>) -> Result<()> {
    match place.filter(|id| *id > 0) {
        Some(id) => place_leases()?.verify(&format!("studio-place-{id}"), claim),
        None if claim.is_some() => {
            bail!("A leased Studio operation requires an explicit published place ID")
        }
        _ => Ok(()),
    }
}
