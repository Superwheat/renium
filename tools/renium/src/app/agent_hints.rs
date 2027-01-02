//! A short Renium note in the global instruction files of installed agents,
//! so an agent that has never seen a Renium project learns that `rbx`
//! exists and how to start. Per-project guides take over after `rbx init`.
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::system::files::{home_directory, read_if_there, write_shared_file};

const START: &str = "<!-- renium:start -->";
const END: &str = "<!-- renium:end -->";

pub(crate) struct AgentHintTarget {
    pub(crate) agent: &'static str,
    pub(crate) path: PathBuf,
}

fn hint_block(version: &str) -> String {
    format!(
        "{START}\n\
Renium {version} is installed. `rbx` is a terminal tool for Roblox Studio: two-way sync between a project folder and the open place, live Luau, saved-data queries, playtests and captures. \
Prefer the `renium` MCP tool (`rbx`) over shelling out to `rbx` in a terminal; its `run` takes the same commands, one to a line. Start with the requested work and skip routine version, help and status checks. \
If no `renium` MCP tool is active in this environment, run `rbx mcp --install` once (or register `renium mcp` in this client's MCP config if it is an unrecognized environment) so future sessions use MCP automatically. \
In a Roblox project folder run `rbx init` once, then read the RENIUM.md it creates and follow it. \
For an existing place file, run `rbx init` in its folder and then `rbx pi FILE`: it imports the whole place into the project files without Studio. \
Open it in Studio (`rbx so FILE`) only for what needs a running place: Play, live Luau, captures. \
`rbx` reports \"No Renium project\" outside a project folder; it never creates one by itself.\n\
{END}\n"
    )
}

/// Where an agent keeps `file`: in the home folder, or, for this user, where
/// the agent's own variable moved its folder.
pub(crate) fn agent_path(home: &Path, file: &str) -> PathBuf {
    let (folder, below) = file.split_once('/').unwrap_or((file, ""));
    let variable = match folder {
        ".claude" | ".claude.json" => Some("CLAUDE_CONFIG_DIR"),
        ".codex" => Some("CODEX_HOME"),
        ".config" => Some("XDG_CONFIG_HOME"),
        _ => None,
    };
    let moved = variable
        .filter(|_| home_directory().as_deref() == Some(home))
        .and_then(std::env::var_os)
        .filter(|moved| !moved.is_empty());
    let folder = match moved {
        Some(moved) if folder == ".claude.json" => Path::new(&moved).join(folder),
        Some(moved) => moved.into(),
        None => home.join(folder),
    };
    let parts = below.split('/').filter(|part| !part.is_empty());
    parts.fold(folder, |path, part| path.join(part))
}

/// Instruction files of agents that are installed for this user. An agent is
/// installed when its home-level folder exists; the file is created when
/// missing because these agents read it whenever it is present.
pub(crate) fn targets_in(home: &Path) -> Vec<AgentHintTarget> {
    let candidates: [(&str, &str, &str); 5] = [
        ("Claude Code", ".claude", ".claude/CLAUDE.md"),
        ("Codex", ".codex", ".codex/AGENTS.md"),
        ("Gemini CLI", ".gemini", ".gemini/GEMINI.md"),
        ("OpenCode", ".config/opencode", ".config/opencode/AGENTS.md"),
        (
            "Windsurf",
            ".codeium/windsurf",
            ".codeium/windsurf/memories/global_rules.md",
        ),
    ];
    candidates
        .into_iter()
        .filter(|(_, marker, _)| agent_path(home, marker).is_dir())
        .map(|(agent, _, file)| AgentHintTarget {
            agent,
            path: agent_path(home, file),
        })
        .collect()
}

pub(crate) fn targets() -> Vec<AgentHintTarget> {
    home_directory()
        .map(|home| targets_in(&home))
        .unwrap_or_default()
}

fn strip_block(text: &str) -> String {
    let Some(start) = text.find(START) else {
        return text.to_string();
    };
    let Some(end) = text[start..].find(END) else {
        return text.to_string();
    };
    let after = text[start + end + END.len()..].trim_start_matches(['\r', '\n']);
    let mut before = text[..start].to_string();
    while before.ends_with('\n') || before.ends_with('\r') {
        before.pop();
    }
    if before.is_empty() {
        after.to_string()
    } else if after.trim().is_empty() {
        format!("{before}\n")
    } else {
        format!("{before}\n\n{after}")
    }
}

fn with_block(text: &str, version: &str) -> String {
    let base = strip_block(text);
    let block = hint_block(version);
    if base.trim().is_empty() {
        return block;
    }
    let mut result = base;
    while result.ends_with('\n') || result.ends_with('\r') {
        result.pop();
    }
    format!("{result}\n\n{block}")
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let crlf = fs::read_to_string(path).is_ok_and(|current| current.contains("\r\n"));
    match crlf {
        true => write_shared_file(path, &text.replace('\n', "\r\n")),
        false => write_shared_file(path, text),
    }
}

/// Writes or refreshes the note for every installed agent and returns the
/// files that changed, and why others did not: nobody may write one that a
/// dotfile manager keeps.
pub(crate) fn install_in(home: &Path, version: &str) -> (Vec<PathBuf>, Vec<String>) {
    let (mut changed, mut failed) = (Vec::new(), Vec::new());
    for target in targets_in(home) {
        let Ok(current) = read_if_there(&target.path) else {
            continue;
        };
        let current = current.unwrap_or_default().replace("\r\n", "\n");
        let wanted = with_block(&current, version);
        if current != wanted {
            match write_text(&target.path, &wanted) {
                Ok(()) => changed.push(target.path),
                Err(error) => failed.push(format!("{error:#}")),
            }
        }
    }
    (changed, failed)
}

/// The home whose notes this program may write: they name the version that is
/// installed, which a copy running from somewhere else is not.
fn own_home() -> Option<PathBuf> {
    home_directory().filter(|_| crate::app::update::is_installed())
}

pub(crate) fn install(version: &str) -> (Vec<PathBuf>, Vec<String>) {
    own_home().map_or_else(Default::default, |home| install_in(&home, version))
}

/// The version a written note names.
fn noted_version(text: &str) -> Option<semver::Version> {
    let start = text.find(START)?;
    let block = &text[start..start + text[start..].find(END)?];
    let named = block
        .split_once("Renium ")?
        .1
        .split_once(" is installed")?
        .0;
    semver::Version::parse(named).ok()
}

/// Brings a note that names an older version up to this one, where it
/// stands in its file. An update replaces the executable without running
/// setup, and an agent quotes the version it reads in the note.
pub(crate) fn refresh_in(home: &Path, version: &str) -> Result<Vec<PathBuf>> {
    let Ok(running) = semver::Version::parse(version) else {
        return Ok(Vec::new());
    };
    let mut changed = Vec::new();
    for target in targets_in(home) {
        let Ok(current) = fs::read_to_string(&target.path) else {
            continue;
        };
        let current = current.replace("\r\n", "\n");
        if noted_version(&current).is_none_or(|noted| noted >= running) {
            continue;
        }
        let Some(start) = current.find(START) else {
            continue;
        };
        let Some(end) = current[start..].find(END) else {
            continue;
        };
        let wanted = format!(
            "{}{}{}",
            &current[..start],
            hint_block(version).trim_end(),
            &current[start + end + END.len()..]
        );
        write_text(&target.path, &wanted)?;
        changed.push(target.path);
    }
    Ok(changed)
}

pub(crate) fn refresh(version: &str) -> Result<Vec<PathBuf>> {
    match own_home() {
        Some(home) => refresh_in(&home, version),
        None => Ok(Vec::new()),
    }
}

/// Removes the note; a file that held nothing else is deleted.
pub(crate) fn remove_in(home: &Path) -> Result<Vec<PathBuf>> {
    let mut changed = Vec::new();
    for target in targets_in(home) {
        let Ok(current) = fs::read_to_string(&target.path) else {
            continue;
        };
        if !current.contains(START) {
            continue;
        }
        let stripped = strip_block(&current.replace("\r\n", "\n"));
        if stripped.trim().is_empty() {
            fs::remove_file(&target.path)
                .with_context(|| format!("Failed to remove {}", target.path.display()))?;
        } else {
            write_text(&target.path, &stripped)?;
        }
        changed.push(target.path);
    }
    Ok(changed)
}

pub(crate) fn remove() -> Result<Vec<PathBuf>> {
    match home_directory() {
        Some(home) => remove_in(&home),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn status() -> Value {
    Value::Array(
        targets()
            .into_iter()
            .map(|target| {
                let present = fs::read_to_string(&target.path)
                    .is_ok_and(|text| text.contains(START) && text.contains(END));
                json!({"agent": target.agent, "path": target.path, "present": present})
            })
            .collect(),
    )
}

pub(crate) fn describe(paths: &[PathBuf]) -> String {
    match paths.len() {
        0 => "no agent instruction files needed a Renium note".to_string(),
        _ => format!(
            "Renium note written to {}",
            paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::files::away_for_a_moment;

    struct ScratchHome(PathBuf);

    impl ScratchHome {
        /// A folder of its own: two tests that start in the same tick of the
        /// clock, which is a microsecond on macOS, must not share one.
        fn new() -> Result<Self> {
            Ok(Self(crate::tests::support::temp_dir("agent-hints")))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScratchHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn notes_are_added_once_refreshed_on_change_and_removed_cleanly() -> Result<()> {
        let home = ScratchHome::new()?;
        fs::create_dir_all(home.path().join(".claude"))?;
        fs::create_dir_all(home.path().join(".codex"))?;
        fs::write(
            home.path().join(".codex/AGENTS.md"),
            "Be brief.\r\nUse the memory skill.\r\n",
        )?;
        // Wherever a write ends, the file holds the old text or the new one.
        let before = home.path().join("before.md");
        fs::hard_link(home.path().join(".codex/AGENTS.md"), &before)?;
        let (changed, _) = install_in(home.path(), "1.0.0");
        assert_eq!(changed.len(), 2);
        assert_eq!(
            fs::read_to_string(&before)?,
            "Be brief.\r\nUse the memory skill.\r\n"
        );
        let codex = fs::read_to_string(home.path().join(".codex/AGENTS.md"))?;
        assert!(
            codex
                .starts_with("Be brief.\r\nUse the memory skill.\r\n\r\n<!-- renium:start -->\r\n")
        );
        assert!(codex.contains("Renium 1.0.0 is installed"));
        assert!(fs::read_to_string(home.path().join(".claude/CLAUDE.md"))?.starts_with(START));
        assert!(!home.path().join(".gemini/GEMINI.md").exists());

        assert_eq!(install_in(home.path(), "1.0.0"), (Vec::new(), Vec::new()));
        away_for_a_moment(&home.path().join(".codex/AGENTS.md"));
        let (changed, _) = install_in(home.path(), "1.1.0");
        assert_eq!(changed.len(), 2);
        let codex = fs::read_to_string(home.path().join(".codex/AGENTS.md"))?;
        assert_eq!(codex.matches(START).count(), 1);
        assert!(codex.contains("Renium 1.1.0 is installed"));

        let removed = remove_in(home.path())?;
        assert_eq!(removed.len(), 2);
        assert_eq!(
            fs::read_to_string(home.path().join(".codex/AGENTS.md"))?,
            "Be brief.\r\nUse the memory skill.\r\n"
        );
        assert!(!home.path().join(".claude/CLAUDE.md").exists());
        assert!(remove_in(home.path())?.is_empty());
        let unread = b"\xff\xfeB\0e\0";
        fs::write(home.path().join(".claude/CLAUDE.md"), unread)?;
        assert_eq!(install_in(home.path(), "1.0.0").0.len(), 1);
        assert_eq!(fs::read(home.path().join(".claude/CLAUDE.md"))?, unread);
        // An agent may be there before the folder that its rules lie in.
        fs::create_dir_all(home.path().join(".codeium/windsurf"))?;
        let (changed, _) = install_in(home.path(), "1.0.0");
        let rules = home.path().join(".codeium/windsurf/memories");
        assert_eq!(changed, [rules.join("global_rules.md")]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_note_goes_into_the_private_file_a_link_leads_to() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let home = ScratchHome::new()?;
        let (kept, link) = (
            home.path().join("kept.md"),
            home.path().join(".codex/AGENTS.md"),
        );
        fs::create_dir_all(home.path().join(".codex"))?;
        fs::write(&kept, "Be brief.\n")?;
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o600))?;
        std::os::unix::fs::symlink(&kept, &link)?;
        install_in(home.path(), "1.0.0");
        assert!(fs::symlink_metadata(&link)?.is_symlink());
        assert!(fs::read_to_string(&kept)?.contains("Renium 1.0.0 is installed"));
        assert_eq!(fs::metadata(&kept)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn a_note_from_an_older_version_is_brought_up_where_it_stands() -> Result<()> {
        let home = ScratchHome::new()?;
        fs::create_dir_all(home.path().join(".claude"))?;
        fs::create_dir_all(home.path().join(".codex"))?;
        let file = home.path().join(".claude/CLAUDE.md");
        fs::write(
            &file,
            format!("top\n\n{}\n\nbottom\n", hint_block("0.6.2").trim_end()),
        )?;
        fs::write(home.path().join(".codex/AGENTS.md"), "Be brief.\n")?;

        assert_eq!(
            refresh_in(home.path(), "0.6.4")?,
            std::slice::from_ref(&file)
        );
        let text = fs::read_to_string(&file)?;
        assert!(text.starts_with("top\n\n<!-- renium:start -->\nRenium 0.6.4 is installed."));
        assert!(text.ends_with("<!-- renium:end -->\n\nbottom\n"));
        assert_eq!(
            fs::read_to_string(home.path().join(".codex/AGENTS.md"))?,
            "Be brief.\n",
            "a file without the note gets none"
        );
        assert!(refresh_in(home.path(), "0.6.4")?.is_empty());
        assert!(
            refresh_in(home.path(), "0.6.3")?.is_empty(),
            "an older build leaves a newer note alone"
        );
        Ok(())
    }

    #[test]
    fn a_note_in_the_middle_of_a_file_is_replaced_once() {
        let text = format!("top\n\n{}\n\nbottom\n", hint_block("0.1").trim_end());
        let updated = with_block(&text, "0.2");
        assert!(updated.contains("Renium 0.2 is installed"));
        assert!(!updated.contains("Renium 0.1 is installed"));
        assert_eq!(updated.matches(START).count(), 1);
        assert_eq!(strip_block(&text), "top\n\nbottom\n");
        let first = format!("{}\nbottom\n", hint_block("0.1"));
        assert_eq!(strip_block(&first), "bottom\n");
    }
}
