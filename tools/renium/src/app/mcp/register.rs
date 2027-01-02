//! Registers `rbx mcp` as the `renium` MCP server with the agents installed
//! for this user. An entry is added or removed as text, so every other key,
//! comment and the file's layout stay as they were; the edited file must
//! parse back to the original plus or minus that entry before it is written,
//! and the original is kept beside it as `<file>.renium.bak`.
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::app::agent_hints::agent_path;
use crate::app::output::{ReportedFailure, print_json_output};
use crate::project::config::{jsonc_holding, parse_jsonc_value};
use crate::system::files::{canonical_path, home_directory, read_if_there, write_shared_file};

const NAME: &str = "renium";
/// Codex stops waiting for a tool after 60 seconds unless told otherwise.
const CODEX_TOOL_TIMEOUT_SECONDS: i64 = super::COMMAND_TIMEOUT.as_secs() as i64;

#[derive(Clone, Copy)]
enum Kind {
    McpServers,
    OpenCode,
    Codex,
}

/// An agent counts as installed when its folder exists (or, for Claude
/// Code, its config file); nothing is written for agents that are not.
const TARGETS: [(&str, &str, Kind); 7] = [
    (".claude", ".claude.json", Kind::McpServers),
    (".codex", ".codex/config.toml", Kind::Codex),
    (".cursor", ".cursor/mcp.json", Kind::McpServers),
    (
        ".codeium/windsurf",
        ".codeium/windsurf/mcp_config.json",
        Kind::McpServers,
    ),
    (".gemini", ".gemini/settings.json", Kind::McpServers),
    (
        ".gemini/config",
        ".gemini/config/mcp_config.json",
        Kind::McpServers,
    ),
    (
        ".config/opencode",
        ".config/opencode/opencode.json",
        Kind::OpenCode,
    ),
];

#[derive(Default)]
pub(crate) struct Registration {
    pub(crate) changed: Vec<PathBuf>,
    pub(crate) unchanged: Vec<PathBuf>,
    pub(crate) failed: Vec<(PathBuf, String)>,
}

impl Registration {
    pub(crate) fn failures(&self) -> Value {
        Value::Array(
            self.failed
                .iter()
                .map(|(path, error)| json!({"path": path, "error": error}))
                .collect(),
        )
    }

    /// One sentence for setup's text output, when anything happened.
    pub(crate) fn describe(&self, action: &str) -> Option<String> {
        let join = |paths: Vec<&PathBuf>| {
            paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut parts = Vec::new();
        if !self.changed.is_empty() {
            parts.push(format!(
                "renium MCP server {action} {}",
                join(self.changed.iter().collect())
            ));
        }
        if !self.failed.is_empty() {
            parts.push(format!(
                "MCP registration failed for {}",
                join(self.failed.iter().map(|(path, _)| path).collect())
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// `rbx mcp --install` registers the executable that runs it.
pub(crate) fn command(uninstall: bool) -> Result<()> {
    let home = home_directory().context("Cannot find the home folder")?;
    let (registration, executable) = if uninstall {
        (remove_in(&home), None)
    } else {
        let executable = std::env::current_exe().context("Cannot locate the Renium executable")?;
        let executable = canonical_path(&executable).unwrap_or(executable);
        (install_in(&home, &executable), Some(executable))
    };
    let mut response = json!({
        "ok": registration.failed.is_empty(),
        "changed": registration.changed,
    });
    if let Some(executable) = executable {
        response["command"] = json!(executable);
        if !registration.unchanged.is_empty() {
            response["present"] = json!(registration.unchanged);
        }
        if !registration.changed.is_empty() {
            response["note"] = json!("Agents see it in sessions started from now on");
        } else if registration.unchanged.is_empty() && registration.failed.is_empty() {
            response["note"] = json!(
                "No settings of an agent were found here. Add this command with the argument `mcp` to your agent as an MCP server"
            );
        }
    }
    if !registration.failed.is_empty() {
        response["failed"] = registration.failures();
    }
    print_json_output(&response, false)?;
    if registration.failed.is_empty() {
        Ok(())
    } else {
        Err(ReportedFailure.into())
    }
}

/// The installed core, which updates replace in place, when there is one:
/// setup may run from a staging folder that is gone afterwards.
pub(crate) fn setup_executable() -> Result<PathBuf> {
    let name = if cfg!(windows) {
        "renium.exe"
    } else {
        "renium"
    };
    let executable = match crate::app::update::installer_core_root()
        .map(|root| root.join(name))
        .filter(|path| path.is_file())
    {
        Some(installed) => installed,
        None => std::env::current_exe().context("Cannot locate the Renium executable")?,
    };
    Ok(canonical_path(&executable).unwrap_or(executable))
}

pub(crate) fn install(executable: &Path) -> Registration {
    home_directory()
        .map(|home| install_in(&home, executable))
        .unwrap_or_default()
}

pub(crate) fn remove() -> Registration {
    home_directory()
        .map(|home| remove_in(&home))
        .unwrap_or_default()
}

/// Adds the entry where an agent has none; an existing `renium` entry is
/// left alone, unless it is Renium's own with a shorter time limit.
pub(crate) fn install_in(home: &Path, executable: &Path) -> Registration {
    let command = executable.to_string_lossy();
    apply(home, |text, kind| match kind {
        Kind::Codex => toml_add(text, &command),
        Kind::McpServers => json_add(
            text,
            "mcpServers",
            json!({"command": command, "args": ["mcp"]}),
        ),
        Kind::OpenCode => json_add(
            text,
            "mcp",
            json!({"type": "local", "command": [command, "mcp"], "enabled": true}),
        ),
    })
}

fn without(text: &str, kind: Kind) -> Result<Option<String>> {
    match kind {
        Kind::Codex => toml_remove(text),
        Kind::McpServers => json_remove(text, "mcpServers"),
        Kind::OpenCode => json_remove(text, "mcp"),
    }
}

pub(crate) fn remove_in(home: &Path) -> Registration {
    apply(home, without)
}

/// Whether each agent that is installed knows the server.
pub(crate) fn status() -> Value {
    let files = home_directory().map(|home| target_files(&home));
    let known = |path: &Path, kind| {
        fs::read_to_string(path).is_ok_and(|text| matches!(without(&text, kind), Ok(Some(_))))
    };
    let files = files.into_iter().flatten();
    files
        .map(|(path, kind)| json!({ "path": path, "present": known(&path, kind) }))
        .collect()
}

fn target_files(home: &Path) -> Vec<(PathBuf, Kind)> {
    let mut files = Vec::new();
    for (marker, file, kind) in TARGETS {
        let path = agent_path(home, file);
        if agent_path(home, marker).is_dir() || path.is_file() {
            files.push((path, kind));
        }
    }
    let t3_antigravity = agent_path(home, ".t3/userdata/providers/antigravity");
    if let Ok(entries) = fs::read_dir(&t3_antigravity) {
        let mut provider_configs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join("config"))
            .filter(|dir| dir.is_dir())
            .map(|dir| dir.join("mcp_config.json"))
            .collect();
        provider_configs.sort();
        for path in provider_configs {
            files.push((path, Kind::McpServers));
        }
    }
    files
}

fn apply(home: &Path, edit: impl Fn(&str, Kind) -> Result<Option<String>>) -> Registration {
    let mut registration = Registration::default();
    for (path, kind) in target_files(home) {
        match edit_file(&path, |text| edit(text, kind)) {
            Ok(true) => registration.changed.push(path),
            Ok(false) => registration.unchanged.push(path),
            Err(error) => registration
                .failed
                .push((path, format!("{error:#}; edit it by hand"))),
        }
    }
    registration
}

fn edit_file(path: &Path, edit: impl Fn(&str) -> Result<Option<String>>) -> Result<bool> {
    let current = read_if_there(path)?;
    let Some(updated) = edit(current.as_deref().unwrap_or_default())
        .with_context(|| format!("Could not update {}", path.display()))?
    else {
        return Ok(false);
    };
    if current.is_some() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".renium.bak");
        fs::copy(path, &backup).with_context(|| format!("Failed to back up {}", path.display()))?;
    }
    write_shared_file(path, &updated)?;
    Ok(true)
}

fn json_add(text: &str, container: &str, entry: Value) -> Result<Option<String>> {
    let mut expected = match text.trim_start_matches('\u{feff}').trim() {
        "" => json!({}),
        _ => parse_jsonc_value(text).context("It is not valid JSON")?,
    };
    match expected.get(container) {
        Some(Value::Object(servers)) if servers.contains_key(NAME) => return Ok(None),
        Some(Value::Object(_)) | None => {}
        Some(_) => bail!("Its `{container}` is not an object"),
    }
    ensure!(expected.is_object(), "Expected an object");
    expected[container][NAME] = entry;
    Ok(Some(jsonc_holding(text, &expected)?))
}

fn json_remove(text: &str, container: &str) -> Result<Option<String>> {
    if text.trim_start_matches('\u{feff}').trim().is_empty() {
        return Ok(None);
    }
    let mut expected = parse_jsonc_value(text).context("It is not valid JSON")?;
    let servers = expected.get_mut(container).and_then(Value::as_object_mut);
    if servers.and_then(|servers| servers.remove(NAME)).is_none() {
        return Ok(None);
    }
    Ok(Some(jsonc_holding(text, &expected)?))
}

fn toml_add(text: &str, command: &str) -> Result<Option<String>> {
    let before: toml::Table = toml::from_str(text).context("It is not valid TOML")?;
    if let Some(entry) = before
        .get("mcp_servers")
        .and_then(|servers| servers.get(NAME))
        .and_then(toml::Value::as_table)
    {
        let shorter = entry.len() == 3
            && entry.get("tool_timeout_sec") == Some(&toml::Value::Integer(15 * 60));
        return match shorter.then(|| toml_remove(text)).transpose()? {
            Some(Some(rest)) => toml_add(&rest, command),
            _ => Ok(None),
        };
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut entry = toml::Table::new();
    entry.insert("command".into(), toml::Value::String(command.to_string()));
    entry.insert(
        "args".into(),
        toml::Value::Array(vec![toml::Value::String("mcp".into())]),
    );
    entry.insert(
        "tool_timeout_sec".into(),
        toml::Value::Integer(CODEX_TOOL_TIMEOUT_SECONDS),
    );
    let block = [
        format!("[mcp_servers.{NAME}]"),
        format!("command = {}", entry["command"]),
        format!("args = {}", entry["args"]),
        format!("tool_timeout_sec = {}", entry["tool_timeout_sec"]),
    ]
    .join(newline);
    let mut updated = text.to_string();
    if !updated.trim().is_empty() {
        if !updated.ends_with('\n') {
            updated.push_str(newline);
        }
        updated.push_str(newline);
    }
    updated.push_str(&block);
    updated.push_str(newline);
    let mut expected = before;
    let servers = expected
        .entry("mcp_servers")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(servers) = servers {
        servers.insert(NAME.into(), toml::Value::Table(entry));
    }
    ensure!(
        toml::from_str::<toml::Table>(&updated).ok() == Some(expected),
        "Adding [mcp_servers.{NAME}] would change other settings"
    );
    Ok(Some(updated))
}

fn toml_remove(text: &str) -> Result<Option<String>> {
    let before: toml::Table = toml::from_str(text).context("It is not valid TOML")?;
    if before
        .get("mcp_servers")
        .and_then(|servers| servers.get(NAME))
        .is_none()
    {
        return Ok(None);
    }
    let mut updated = String::with_capacity(text.len());
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        if let Some(path) = toml_header(line) {
            skipping = path.len() >= 2 && path[0] == "mcp_servers" && path[1] == NAME;
        }
        if !skipping {
            updated.push_str(line);
        }
    }
    if skipping {
        let kept = updated.trim_end().len();
        updated.truncate(kept);
        if !updated.is_empty() {
            updated.push_str(if text.contains("\r\n") { "\r\n" } else { "\n" });
        }
    }
    let mut expected = before;
    if let Some(toml::Value::Table(servers)) = expected.get_mut("mcp_servers") {
        servers.remove(NAME);
    }
    let without_empty_servers = |mut table: toml::Table| {
        if table
            .get("mcp_servers")
            .and_then(toml::Value::as_table)
            .is_some_and(toml::Table::is_empty)
        {
            table.remove("mcp_servers");
        }
        table
    };
    ensure!(
        toml::from_str::<toml::Table>(&updated)
            .ok()
            .map(without_empty_servers)
            == Some(without_empty_servers(expected)),
        "[mcp_servers.{NAME}] is not a plain table there"
    );
    Ok(Some(updated))
}

/// The key path of a `[table]` or `[[array]]` header line.
pub(crate) fn toml_header(line: &str) -> Option<Vec<String>> {
    let line = line.trim_start();
    if !line.starts_with('[') {
        return None;
    }
    let table: toml::Table = toml::from_str(line).ok()?;
    let mut path = Vec::new();
    let mut current = &table;
    loop {
        let mut entries = current.iter();
        let Some((key, value)) = entries.next() else {
            return (!path.is_empty()).then_some(path);
        };
        if entries.next().is_some() {
            return None;
        }
        path.push(key.clone());
        current = match value {
            toml::Value::Table(table) => table,
            toml::Value::Array(items) => match items.as_slice() {
                [toml::Value::Table(table)] => table,
                _ => return None,
            },
            _ => return None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = r"C:\Users\Ada\AppData\Local\Renium\bin\renium.exe";

    fn standard() -> Value {
        json!({"command": COMMAND, "args": ["mcp"]})
    }

    #[test]
    fn a_json_entry_joins_the_existing_servers_in_their_layout_and_leaves_cleanly() {
        let original = "{\r\n    \"theme\": \"dark\", // keep\r\n    \"mcpServers\": {\r\n        \"other\": {\"command\": \"node\"}\r\n    }\r\n}\r\n";
        let added = json_add(original, "mcpServers", standard())
            .unwrap()
            .unwrap();
        assert_eq!(
            added,
            "{\r\n    \"theme\": \"dark\", // keep\r\n    \"mcpServers\": {\r\n        \"other\": {\"command\": \"node\"},\r\n        \"renium\": {\r\n            \"args\": [\"mcp\"],\r\n            \"command\": \"C:\\\\Users\\\\Ada\\\\AppData\\\\Local\\\\Renium\\\\bin\\\\renium.exe\"\r\n        }\r\n    }\r\n}\r\n"
        );
        assert!(
            json_add(&added, "mcpServers", standard())
                .unwrap()
                .is_none()
        );
        assert_eq!(
            json_remove(&added, "mcpServers").unwrap().unwrap(),
            original
        );
        assert!(json_remove(original, "mcpServers").unwrap().is_none());

        let home = crate::system::files::create_unique_directory(&std::env::temp_dir(), "servers");
        let file = home.unwrap().join("settings.json");
        fs::write(&file, original).unwrap();
        crate::system::files::away_for_a_moment(&file);
        assert!(edit_file(&file, |text| json_add(text, "mcpServers", standard())).unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), added);
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_codex_entry_is_appended_and_removed_without_touching_the_rest() {
        let original = "model = \"gpt-5\"\n# keep\n\n[mcp_servers.other]\ncommand = \"node\"\n";
        let added = toml_add(original, COMMAND).unwrap().unwrap();
        assert!(added.starts_with(original));
        let table: toml::Table = toml::from_str(&added).unwrap();
        assert_eq!(
            table["mcp_servers"][NAME]["command"].as_str(),
            Some(COMMAND)
        );
        assert_eq!(
            table["mcp_servers"][NAME]["tool_timeout_sec"].as_integer(),
            Some(4500)
        );
        assert!(toml_add(&added, COMMAND).unwrap().is_none());
        // The last line of a file may have no end, and its lines those of Windows.
        for (before, end) in [("a = 1", "\n"), ("a = 1\r\nb = 2", "\r\n")] {
            let added = toml_add(before, COMMAND).unwrap().unwrap();
            let begins = format!("{before}{end}{end}[mcp_servers.{NAME}]{end}");
            let ends = format!("tool_timeout_sec = 4500{end}");
            assert!(
                added.starts_with(&begins) && added.ends_with(&ends),
                "{added:?}"
            );
        }
        let shorter = added.replace("4500", "900");
        assert_eq!(toml_add(&shorter, COMMAND).unwrap().unwrap(), added);
        assert_eq!(toml_remove(&added).unwrap().unwrap(), original);
        let followed = format!("{added}\n[projects.x]\ntrust_level = \"trusted\"\n");
        assert_eq!(
            toml_remove(&followed).unwrap().unwrap(),
            format!("{original}\n[projects.x]\ntrust_level = \"trusted\"\n")
        );
        assert!(toml_add("mcp_servers = { other = { command = \"x\" } }\n", COMMAND).is_err());
    }
}
