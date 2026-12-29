use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::app::build::VERSION as BUILD_VERSION;
use crate::app::mcp::register;
use crate::app::output::emit_global_output;
use crate::app::update;
use crate::cli::SetupArgs;
#[cfg(target_os = "linux")]
use crate::project::workflows::vinegar;
use crate::rbx::decode::rbx_variant_to_source_string;
#[cfg(target_os = "macos")]
use crate::studio::native::serializer;
use crate::system::files::{resolved_current_executable, sha256_hex};
use crate::system::tools::download_to_file;

const GITHUB_REPO: &str = "Superwheat/renium";
pub(crate) const PLUGIN_ASSET_NAME: &str = "Renium.rbxm";

#[cfg(target_os = "macos")]
fn response_with(mut response: Value, key: &str, value: Value) -> Value {
    response
        .as_object_mut()
        .expect("setup response is an object")
        .insert(key.to_string(), value);
    response
}

/// Where Studio keeps its user's own files: the Plugins folder, and beside it
/// a folder per account with the settings of its plugins.
pub(crate) fn studio_user_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let local = std::env::var("LOCALAPPDATA")
            .context("LOCALAPPDATA is not set; cannot locate the Roblox Plugins folder")?;
        Ok(PathBuf::from(local).join("Roblox"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME")
            .context("HOME is not set; cannot locate the Roblox Plugins folder")?;
        Ok(PathBuf::from(home).join("Documents").join("Roblox"))
    }
    #[cfg(target_os = "linux")]
    {
        let roblox = vinegar::roblox_directory();
        (roblox.and_then(|roblox| vinegar::user_directory(&roblox))).context(STUDIO_HAS_NOT_RUN)
    }
}

#[cfg(target_os = "linux")]
const STUDIO_HAS_NOT_RUN: &str =
    "Studio has not run here yet. `rbx so FILE` starts it and brings the plugin, or pass --dir";

const SETTINGS_FILE: &str = "GlobalSettings_13.xml";

/// The settings every Studio reads while it starts and saves when one changes.
pub(crate) fn studio_settings_file() -> Option<PathBuf> {
    #[cfg(windows)]
    let folder = studio_user_dir().ok()?;
    #[cfg(target_os = "macos")]
    let folder = crate::system::files::home_directory()?.join("Library/Roblox");
    #[cfg(target_os = "linux")]
    let folder = vinegar::roblox_directory()?;
    Some(folder.join(SETTINGS_FILE))
}

/// Where Studio loads local plugins from: the folder named in the settings it
/// saved, else its own.
pub(crate) fn roblox_plugins_dir() -> Result<PathBuf> {
    let user = studio_user_dir()?;
    #[cfg(target_os = "linux")]
    let folder = vinegar::roblox_directory().and_then(|roblox| plugins_dir_of(&roblox));
    #[cfg(not(target_os = "linux"))]
    let folder = studio_settings_file()
        .and_then(|file| fs::read_to_string(file).ok())
        .and_then(|settings| plugins_dir_in(&settings))
        .map(PathBuf::from);
    Ok(folder.unwrap_or_else(|| user.join("Plugins")))
}

/// That folder of one of the Studios on Linux.
#[cfg(target_os = "linux")]
fn plugins_dir_of(roblox: &Path) -> Option<PathBuf> {
    let settings = fs::read_to_string(roblox.join(SETTINGS_FILE)).unwrap_or_default();
    let chosen = plugins_dir_in(&settings).and_then(|folder| vinegar::drive_path(roblox, &folder));
    match chosen {
        Some(folder) => Some(PathBuf::from(folder)),
        None => Some(vinegar::user_directory(roblox)?.join("Plugins")),
    }
}

/// The plugins in the Studios on Linux beside the one that ran last.
fn other_plugins(own: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    let folders = vinegar::roblox_directories().into_iter().flatten();
    #[cfg(target_os = "linux")]
    let folders = folders.filter_map(|roblox| plugins_dir_of(&roblox));
    #[cfg(not(target_os = "linux"))]
    let folders = std::iter::empty::<PathBuf>();
    folders
        .filter(|folder| folder != own)
        .map(|folder| folder.join(PLUGIN_ASSET_NAME))
        .collect()
}

fn plugins_dir_in(settings: &str) -> Option<String> {
    let (_, folder) = settings.split_once("<QDir name=\"PluginsDir\">")?;
    let (folder, _) = folder.split_once("</QDir>")?;
    (!folder.is_empty()).then(|| folder.replace("&amp;", "&"))
}

fn renium_plugin_source(bytes: &[u8]) -> Result<String> {
    let dom = if bytes.starts_with(b"<roblox!") {
        rbx_binary::from_reader(bytes)
            .context("The plugin file is not a valid binary Roblox model")?
    } else {
        rbx_xml::from_reader_default(bytes)
            .context("The plugin file is not a valid XML Roblox model")?
    };
    let runtime = dom
        .descendants()
        .find(|instance| {
            instance.name == "BridgePluginRuntime" && instance.class.as_str() == "ModuleScript"
        })
        .context("The plugin file is not a Renium Studio plugin")?;
    let source = runtime
        .properties
        .iter()
        .find_map(|(name, value)| (name.as_str() == "Source").then_some(value))
        .and_then(rbx_variant_to_source_string)
        .context("The Renium Studio plugin runtime has no readable source")?;
    if !source.contains("BRIDGE_VERSION") {
        bail!("The plugin file is not a Renium Studio plugin");
    }
    Ok(source)
}

fn renium_plugin_version(bytes: &[u8]) -> Result<String> {
    let source = renium_plugin_source(bytes)?;
    let marker = "local BRIDGE_VERSION = \"";
    let start = source
        .find(marker)
        .map(|index| index + marker.len())
        .context("The Renium Studio plugin has no readable version")?;
    let rest = &source[start..];
    let end = rest
        .find('"')
        .context("The Renium Studio plugin version is malformed")?;
    let version = &rest[..end];
    if version.is_empty() {
        bail!("The Renium Studio plugin version is empty");
    }
    Ok(version.to_string())
}

pub(crate) fn validate_rbxm(bytes: &[u8]) -> Result<()> {
    validate_rbxm_version(bytes, BUILD_VERSION)
}

pub(crate) fn validate_rbxm_version(bytes: &[u8], expected: &str) -> Result<()> {
    let version = renium_plugin_version(bytes)?;
    if version != expected {
        bail!("The Studio plugin version {version} does not match Renium {expected}");
    }
    Ok(())
}

/// What the update of Renium 0.7.6 leaves out, done once by the program it installed.
#[cfg(target_os = "macos")]
pub(crate) use serializer::replace_older_helper as finish_update;

/// Renium 0.7.6 kept keys inside the installation, which updates replace, and
/// its update has no plugin for the Studio Vinegar runs: the first run that
/// finds that one puts the plugin there. The first run of a version that the
/// installer brought replaces it.
#[cfg(target_os = "linux")]
pub(crate) fn finish_update() -> Result<()> {
    let state = update::lifecycle_state_dir()?;
    move_user_files(&update::user_data_dir()?, &state)?;
    let placed = ["plugin-placed", "plugin-placed-in-renium-studio"];
    for (roblox, placed) in vinegar::roblox_directories().into_iter().zip(placed) {
        if let Some(plugins) = roblox.and_then(|roblox| plugins_dir_of(&roblox)) {
            place_plugin(&plugins, &state.join(placed), bundled_plugin)?;
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn move_user_files(installation: &Path, state: &Path) -> Result<()> {
    for name in [
        crate::cloud::keys::KEYS_FILE,
        crate::collab::relay::PREFERENCES_FILE,
    ] {
        let (before, kept) = (installation.join(name), state.join(name));
        if before.is_file() && !kept.exists() {
            fs::create_dir_all(kept.parent().context("No folder for the file")?)?;
            fs::rename(before, kept)?;
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn place_plugin(
    plugins: &Path,
    placed: &Path,
    bundled: impl FnOnce() -> Option<PathBuf>,
) -> Result<()> {
    let installed = plugins.join(PLUGIN_ASSET_NAME);
    let due = match fs::read_to_string(placed) {
        Ok(version) => version != BUILD_VERSION && installed.exists(),
        Err(_) => true,
    };
    if due && let Some(bundled) = bundled() {
        update::install_bytes(&installed, &fs::read(bundled)?)?;
        update::install_bytes(placed, BUILD_VERSION.as_bytes())?;
    }
    Ok(())
}

/// The plugin this installation brings: beside the program, or among the
/// assets of the editor extension that carries it.
pub(crate) fn bundled_plugin() -> Option<PathBuf> {
    let folder = resolved_current_executable().ok()?.parent()?.to_path_buf();
    [
        folder.join(PLUGIN_ASSET_NAME),
        folder.join("../../assets").join(PLUGIN_ASSET_NAME),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

struct PluginSource {
    bytes: Vec<u8>,
    label: String,
    /// The copy beside the executable that these downloaded bytes can replace.
    replaces: Option<PathBuf>,
}

/// The plugin to install: `--file`, else the copy beside the executable when it is the plugin of `version`
/// (an installer writes that copy, and it can be from another release than the executable), else a download.
fn plugin_source(
    file: Option<&str>,
    bundled: Option<&Path>,
    version: &str,
    download: impl FnOnce(&Path) -> Result<String>,
) -> Result<PluginSource> {
    if let Some(file) = file {
        let path = Path::new(file);
        if !path.is_file() {
            bail!("--file {} does not exist", path.display());
        }
        return Ok(PluginSource {
            bytes: fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?,
            label: format!("file {file}"),
            replaces: None,
        });
    }
    if let Some(path) = bundled
        && let Ok(bytes) = fs::read(path)
        && validate_rbxm_version(&bytes, version).is_ok()
    {
        return Ok(PluginSource {
            bytes,
            label: format!("bundled {}", path.display()),
            replaces: None,
        });
    }
    let staging = std::env::temp_dir().join(format!("renium-plugin-{}.rbxm", std::process::id()));
    let fetched = download(&staging).and_then(|label| {
        let bytes =
            fs::read(&staging).with_context(|| format!("Failed to read {}", staging.display()))?;
        Ok((bytes, label))
    });
    let _ = fs::remove_file(&staging);
    match (fetched, bundled) {
        (Ok((bytes, label)), _) => Ok(PluginSource {
            bytes,
            label,
            replaces: bundled.map(Path::to_path_buf),
        }),
        (Err(error), Some(path)) => Err(error.context(format!(
            "{} is not the plugin of Renium {version}",
            path.display()
        ))),
        (Err(error), None) => Err(error),
    }
}

fn download_compatible_plugin(destination: &Path) -> Result<String> {
    let url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/v{BUILD_VERSION}/{PLUGIN_ASSET_NAME}"
    );
    download_to_file(&url, destination).with_context(|| {
        format!(
            "Could not download the Studio plugin; check your network or pass --file with a local {PLUGIN_ASSET_NAME}"
        )
    })?;
    Ok(url)
}

/// Takes back what an installation wrote outside Studio and tells the result,
/// `plugins` being those that were removed.
fn finish_uninstall(plugins: &[(PathBuf, String)], plugin_only: bool) -> Result<()> {
    let folders = plugins.iter().map(|(path, _)| path.display().to_string());
    let folders = folders.collect::<Vec<_>>();
    let mut text = match folders.is_empty() {
        false => format!("Removed the Studio plugin from {}", folders.join(" and ")),
        true => "No Studio plugin was installed".to_string(),
    };
    let (removed, version) = plugins.first().cloned().unzip();
    let mut response = json!({
        "ok": true,
        "action": "uninstall",
        "removed": removed,
        "removedVersion": version,
    });
    if plugin_only {
        return emit_global_output(&response, &text);
    }
    let agent_hints = crate::app::agent_hints::remove()?;
    let mcp = register::remove();
    response["agentHintsRemoved"] = json!(agent_hints);
    response["mcpRemoved"] = json!(mcp.changed);
    if !mcp.failed.is_empty() {
        response["mcpFailed"] = mcp.failures();
    }
    if let Some(note) = mcp.describe("removed from") {
        text = format!("{text}; {note}");
    }
    emit_global_output(&response, &text)
}

/// Says which files of agents hold the note and the server of Renium and which
/// lack them.
fn told_agents(status: &Value) -> String {
    let mut text = String::new();
    for (what, key) in [("Renium note", "agentHints"), ("MCP server", "mcp")] {
        for (present, how, then) in [
            (true, "in", ""),
            (false, "missing from", "; `rbx setup` adds it"),
        ] {
            let files = status[key].as_array().into_iter().flatten();
            let files = files.filter(|file| file["present"] == present);
            let paths = files.filter_map(|file| file["path"].as_str());
            let paths = paths.collect::<Vec<_>>().join(", ");
            if !paths.is_empty() {
                text.push_str(&format!("\n{what} {how} {paths}{then}"));
            }
        }
    }
    text
}

/// Tells the installed agents of Renium, in their notes and as an MCP server.
fn tell_agents(response: &mut Value, text: &mut String) -> Result<()> {
    let (agent_hints, failed) = crate::app::agent_hints::install(BUILD_VERSION);
    let notes = (!agent_hints.is_empty() || failed.is_empty())
        .then(|| crate::app::agent_hints::describe(&agent_hints));
    let failed =
        (!failed.is_empty()).then(|| format!("an agent got no Renium note: {}", failed.join("; ")));
    let mcp = register::install(&register::setup_executable()?);
    response["agentHints"] = json!(crate::app::agent_hints::status());
    response["agentHintsWritten"] = json!(agent_hints);
    response["mcpRegistered"] = json!(mcp.changed);
    if !mcp.failed.is_empty() {
        response["mcpFailed"] = mcp.failures();
    }
    for note in [notes, failed, mcp.describe("added to")]
        .into_iter()
        .flatten()
    {
        *text = format!("{text}; {note}");
    }
    Ok(())
}

pub(crate) fn setup_command(args: SetupArgs) -> Result<()> {
    let selected_actions =
        usize::from(args.status) + usize::from(args.repair) + usize::from(args.uninstall);
    if selected_actions > 1 {
        bail!("Use only one of --status, --repair, or --uninstall");
    }
    let plugins_dir = match args.dir.as_ref() {
        Some(dir) => PathBuf::from(dir),
        None => match roblox_plugins_dir() {
            Err(_) if args.uninstall && !args.dry_run => {
                let _lifecycle_lock = update::acquire_lifecycle_lock()?;
                return finish_uninstall(&[], args.plugin_only);
            }
            // Vinegar makes the folder with its first Studio, which gets the
            // plugin then.
            #[cfg(target_os = "linux")]
            Err(_) if args.status => {
                let response = json!({
                    "ok": false,
                    "action": "status",
                    "installed": false,
                    "version": BUILD_VERSION,
                    "agentHints": crate::app::agent_hints::status(),
                    "mcp": register::status(),
                });
                let text = format!("{STUDIO_HAS_NOT_RUN}{}", told_agents(&response));
                return emit_global_output(&response, &text);
            }
            #[cfg(target_os = "linux")]
            Err(_) if !args.plugin_only && !args.dry_run => {
                let mut response = json!({ "ok": true, "action": "setup", "installedTo": null });
                let mut text = STUDIO_HAS_NOT_RUN.to_string();
                tell_agents(&mut response, &mut text)?;
                return emit_global_output(&response, &text);
            }
            found => found?,
        },
    };
    let target = plugins_dir.join(PLUGIN_ASSET_NAME);
    let others = match args.dir {
        Some(_) => Vec::new(),
        None => other_plugins(&plugins_dir),
    };

    let bundled = bundled_plugin();
    if args.status {
        let installed = target.is_file();
        let installed_bytes = installed.then(|| fs::read(&target)).transpose()?;
        let installed_hash = installed_bytes.as_deref().map(sha256_hex);
        let installed_version = installed_bytes
            .as_deref()
            .and_then(|bytes| renium_plugin_version(bytes).ok());
        let identified = installed_version.is_some();
        let compatible = installed_version.as_deref() == Some(BUILD_VERSION);
        let bundled_hash = bundled
            .as_deref()
            .map(fs::read)
            .transpose()?
            .map(|bytes| sha256_hex(&bytes));
        let response = json!({
            "ok": installed && compatible,
            "action": "status",
            "installed": installed,
            "identified": identified,
            "compatible": compatible,
            "installedAt": target,
            "installedVersion": installed_version,
            "installedSha256": installed_hash,
            "bundledSha256": bundled_hash,
            "matchesBundled": installed_hash.is_some() && installed_hash == bundled_hash,
            "version": BUILD_VERSION,
            "agentHints": crate::app::agent_hints::status(),
            "mcp": register::status(),
        });
        #[cfg(target_os = "macos")]
        let response = if args.dir.is_none() {
            response_with(
                response,
                "studioPatches",
                json!(serializer::studio_patch_status()?),
            )
        } else {
            response
        };
        let text = if !installed {
            format!(
                "The Renium Studio plugin is not installed at {}",
                target.display()
            )
        } else if !compatible {
            match installed_version {
                Some(version) => format!(
                    "Renium Studio plugin {version} is installed at {} and does not match {BUILD_VERSION}",
                    target.display()
                ),
                None => format!(
                    "The file at {} is not an identifiable Renium Studio plugin",
                    target.display()
                ),
            }
        } else {
            format!(
                "Renium Studio plugin {} is installed at {}",
                BUILD_VERSION,
                target.display()
            )
        };
        let text = format!("{text}{}", told_agents(&response));
        return emit_global_output(&response, &text);
    }
    if args.uninstall {
        let _lifecycle_lock = (!args.dry_run)
            .then(update::acquire_lifecycle_lock)
            .transpose()?;
        let installed_bytes = target.is_file().then(|| fs::read(&target)).transpose()?;
        let installed_version = installed_bytes
            .as_deref()
            .map(renium_plugin_version)
            .transpose()
            .with_context(|| {
                format!(
                    "Refusing to remove {} because it is not an identifiable Renium Studio plugin",
                    target.display()
                )
            })?;
        if args.dry_run {
            #[cfg(target_os = "macos")]
            let studio = args
                .dir
                .is_none()
                .then(serializer::patched_studio_path)
                .transpose()?;
            let response = json!({
                "ok": true,
                "action": "uninstall",
                "dryRun": true,
                "wouldRemove": target,
                "installed": target.is_file(),
                "installedVersion": installed_version,
            });
            #[cfg(target_os = "macos")]
            let response = if let Some(studio) = studio {
                response_with(response, "wouldRestoreStudio", json!(studio))
            } else {
                response
            };
            return emit_global_output(
                &response,
                &format!("Would remove the Studio plugin at {}", target.display()),
            );
        }
        #[cfg(target_os = "macos")]
        let studio_patch_removal = args
            .dir
            .is_none()
            .then(serializer::begin_studio_patch_removal)
            .transpose()?;
        if target.is_file()
            && let Err(error) = fs::remove_file(&target)
        {
            #[cfg(target_os = "macos")]
            if let Some(removal) = studio_patch_removal
                && let Err(rollback_error) = removal.rollback()
            {
                return Err(error).context(format!(
                    "Failed to remove {} and Studio patch rollback failed: {rollback_error:#}",
                    target.display()
                ));
            }
            return Err(error).with_context(|| format!("Failed to remove {}", target.display()));
        }
        #[cfg(target_os = "macos")]
        if let Some(removal) = studio_patch_removal {
            removal.commit()?;
        }
        let mut removed = Vec::from_iter(installed_version.map(|version| (target, version)));
        for other in others {
            if let Ok(version) = fs::read(&other)
                .map_err(Into::into)
                .and_then(|bytes| renium_plugin_version(&bytes))
            {
                fs::remove_file(&other)
                    .with_context(|| format!("Failed to remove {}", other.display()))?;
                removed.push((other, version));
            }
        }
        return finish_uninstall(&removed, args.plugin_only);
    }
    let PluginSource {
        bytes,
        label: source_label,
        replaces,
    } = plugin_source(
        args.file.as_deref(),
        bundled.as_deref(),
        BUILD_VERSION,
        download_compatible_plugin,
    )?;
    validate_rbxm(&bytes)?;

    if args.dry_run {
        #[cfg(target_os = "macos")]
        let studio = args
            .dir
            .is_none()
            .then(|| serializer::setup_studio_patch(true))
            .transpose()?;
        let response = json!({
            "ok": true,
            "action": "setup",
            "dryRun": true,
            "source": source_label,
            "wouldInstallTo": target.display().to_string(),
            "bytes": bytes.len(),
        });
        #[cfg(target_os = "macos")]
        let response = if let Some(studio) = studio {
            response_with(
                response,
                "wouldPatchStudioAt",
                json!(studio.display().to_string()),
            )
        } else {
            response
        };
        return emit_global_output(
            &response,
            &format!(
                "Would install the Studio plugin from {source_label} to {}",
                target.display()
            ),
        );
    }

    let _lifecycle_lock = update::acquire_lifecycle_lock()?;
    std::fs::create_dir_all(&plugins_dir)
        .with_context(|| format!("Failed to create {}", plugins_dir.display()))?;
    #[cfg(target_os = "macos")]
    let previous_plugin = fs::read(&target).ok();
    update::install_bytes(&target, &bytes)?;
    for other in &others {
        update::install_bytes(other, &bytes)?;
    }
    if args.dir.is_none()
        && let Some(outdated) = replaces.as_deref()
    {
        let _ = update::install_bytes(outdated, &bytes);
    }

    #[cfg(target_os = "macos")]
    // An explicit plugin destination is a scoped plugin installation, including
    // repair/uninstall. It must not inspect or mutate machine-wide Studio apps.
    let studio = match (args.dir.is_none() && serializer::source_studio_path().is_ok())
        .then(|| serializer::setup_studio_patch(false))
        .transpose()
    {
        Ok(path) => path,
        Err(error) => {
            let rollback = if let Some(previous) = previous_plugin.as_deref() {
                update::install_bytes(&target, previous)
            } else if target.is_file() {
                fs::remove_file(&target).map_err(anyhow::Error::from)
            } else {
                Ok(())
            };
            if let Err(rollback_error) = rollback {
                return Err(error).context(format!(
                    "Studio patch setup failed and plugin rollback failed: {rollback_error:#}"
                ));
            }
            return Err(error);
        }
    };
    let mut response = json!({
        "ok": true,
        "action": if args.repair { "repair" } else { "setup" },
        "source": source_label,
        "installedTo": target.display().to_string(),
        "bytes": bytes.len(),
        "note": "Restart Roblox Studio (or toggle the plugin) to load the new version",
    });
    let mut text = format!(
        "Installed the Studio plugin from {source_label} to {}",
        target.display()
    );
    if !args.plugin_only {
        tell_agents(&mut response, &mut text)?;
    }
    #[cfg(target_os = "macos")]
    if args.dir.is_none() && studio.is_none() {
        let note = "Roblox Studio is not installed here. Install it, then run `rbx setup` again";
        response["note"] = json!(note);
        text = format!("{text}. {note}");
    }
    #[cfg(target_os = "macos")]
    let response = if let Some(studio) = studio {
        response_with(
            response_with(response, "studio", json!(studio.display().to_string())),
            "note",
            json!("Restart Roblox Studio to load the updated Renium plugin and native helper"),
        )
    } else {
        response
    };
    emit_global_output(&response, &text)
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use super::*;

    fn plugin_model(version: &str) -> Vec<u8> {
        let runtime = InstanceBuilder::new("ModuleScript")
            .with_name("BridgePluginRuntime")
            .with_property(
                "Source",
                format!("local BRIDGE_VERSION = \"{version}\"\nreturn {{}}\n"),
            );
        let dom = WeakDom::new(InstanceBuilder::new("Folder").with_child(runtime));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[dom.root_ref()]).unwrap();
        bytes
    }

    fn released(staging: &Path) -> Result<String> {
        fs::write(staging, plugin_model("0.6.4"))?;
        Ok("release".to_string())
    }

    fn unreachable(_: &Path) -> Result<String> {
        bail!("no network")
    }

    #[test]
    fn a_bundled_plugin_of_another_release_is_replaced_by_a_download() {
        let folder = std::env::temp_dir().join(format!("renium-setup-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let bundled = folder.join(PLUGIN_ASSET_NAME);
        let given = folder.join("given.rbxm");
        fs::write(&given, plugin_model("0.6.3")).unwrap();

        fs::write(&bundled, plugin_model("0.6.4")).unwrap();
        let current = plugin_source(None, Some(&bundled), "0.6.4", unreachable).unwrap();
        assert_eq!(current.bytes, plugin_model("0.6.4"));
        assert_eq!(current.label, format!("bundled {}", bundled.display()));
        assert_eq!(current.replaces, None);

        for outdated in [plugin_model("0.5.8"), b"not a model".to_vec()] {
            fs::write(&bundled, outdated).unwrap();
            let downloaded = plugin_source(None, Some(&bundled), "0.6.4", released).unwrap();
            assert_eq!(downloaded.bytes, plugin_model("0.6.4"));
            assert_eq!(downloaded.label, "release");
            assert_eq!(downloaded.replaces.as_deref(), Some(bundled.as_path()));
        }

        let chosen = plugin_source(given.to_str(), Some(&bundled), "0.6.4", unreachable).unwrap();
        assert_eq!(chosen.bytes, plugin_model("0.6.3"));
        assert_eq!(chosen.replaces, None);

        let offline = plugin_source(None, Some(&bundled), "0.6.4", unreachable)
            .err()
            .map(|error| format!("{error:#}"));
        assert_eq!(
            offline,
            Some(format!(
                "{} is not the plugin of Renium 0.6.4: no network",
                bundled.display()
            ))
        );

        let alone = plugin_source(None, None, "0.6.4", released).unwrap();
        assert_eq!(alone.bytes, plugin_model("0.6.4"));
        assert_eq!(alone.replaces, None);
    }

    #[test]
    fn keys_leave_the_folder_an_update_replaces() {
        let folder = std::env::temp_dir().join(format!("renium-kept-keys-{}", std::process::id()));
        let [installation, state] = ["share/renium", "state/renium"].map(|path| folder.join(path));
        fs::create_dir_all(installation.join("private")).unwrap();
        for text in ["first", "second"] {
            fs::write(installation.join("private/api-keys.json"), text).unwrap();
            move_user_files(&installation, &state).unwrap();
            assert_eq!(
                fs::read_to_string(state.join("private/api-keys.json")).unwrap(),
                "first"
            );
        }
    }

    #[test]
    fn the_first_run_of_a_version_places_the_plugin_and_a_removed_one_stays_away() {
        let folder =
            std::env::temp_dir().join(format!("renium-first-plugin-{}", std::process::id()));
        let [bundled, plugins, placed] =
            ["own/plugin", "Roblox/Plugins", "state/plugin-placed"].map(|path| folder.join(path));
        let installed = plugins.join(PLUGIN_ASSET_NAME);
        place_plugin(&plugins, &placed, || None).unwrap();
        assert!(!installed.exists() && !placed.exists());
        for (path, bytes) in [(&bundled, "new"), (&installed, "old")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        place_plugin(&plugins, &placed, || Some(bundled.clone())).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        fs::write(&installed, "old").unwrap();
        fs::write(&placed, "0.0.1").unwrap();
        place_plugin(&plugins, &placed, || Some(bundled.clone())).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        fs::remove_file(&installed).unwrap();
        for version in [BUILD_VERSION, "0.0.1"] {
            fs::write(&placed, version).unwrap();
            place_plugin(&plugins, &placed, || Some(bundled.clone())).unwrap();
            assert!(!installed.exists());
        }
    }

    #[test]
    fn the_plugins_folder_is_the_one_studio_was_told() {
        for (settings, expected) in [
            (
                r#"<QDir name="LocalAssetsFolder">C:/a</QDir><QDir name="PluginsDir">D:/R&amp;D</QDir>"#,
                Some("D:/R&D"),
            ),
            (r#"<QDir name="PluginsDir"></QDir>"#, None),
            ("", None),
        ] {
            assert_eq!(plugins_dir_in(settings).as_deref(), expected);
        }
    }
}
