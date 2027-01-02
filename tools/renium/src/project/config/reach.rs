//! What the files of a project may ask for beyond the project. Who wrote them
//! need not be who uses the computer.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Result, bail};

use super::{read_json_object_or_empty, user_config_path};
use crate::app::update::lifecycle_state_dir;
use crate::system::contents::Seen;
use crate::system::files::{canonical_path, home_directory, resolve_by_name};

pub(super) const SETTING: &str = "trustedProjects";
/// Written when the first version ran that asks for trust.
const SINCE: &str = "asks-for-trust";

/// The folders of a home that programs keep their files in, beside hidden ones.
const PROGRAMS: [&str; 2] = ["appdata", "library"];
/// What PowerShell runs whenever it starts lies in these.
const SHELL: [&str; 2] = ["powershell", "windowspowershell"];
/// The folders of a home that no project takes as a whole.
const PERSONAL: [&str; 9] = [
    "desktop",
    "documents",
    "downloads",
    "dropbox",
    "movies",
    "music",
    "onedrive",
    "pictures",
    "videos",
];
/// The folders of a drive that hold the system and its programs.
const SYSTEM: &[&str] = if cfg!(windows) {
    &["program files", "programdata", "windows"]
} else {
    &[
        "applications",
        "boot",
        "dev",
        "etc",
        "library",
        "proc",
        "root",
        "run",
        "sys",
        "system",
        "usr",
        "var",
    ]
};

/// Where `path` really is, also where its last folders do not exist yet.
fn really_at(path: &Path) -> PathBuf {
    let path = resolve_by_name(path).0;
    let there = path.ancestors().find_map(|at| {
        let real = canonical_path(at).ok()?;
        let missing = path.strip_prefix(at).ok()?;
        Some(real.components().chain(missing.components()).collect())
    });
    there.unwrap_or(path)
}

/// Whether the folder that `below` begins with is one of `names`, or one of
/// those with more behind its name.
fn begins_with(below: &Path, names: &[&str]) -> bool {
    let first = below.iter().next().unwrap_or_default();
    let first = first.to_string_lossy().to_lowercase();
    names.iter().any(|name| {
        let rest = first.strip_prefix(name);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    })
}

/// Whether `source` is what no project needs, seen from the one at `root`: the
/// user's own files as a whole, those of another user, of programs or of the system.
fn is_kept(source: &Path, root: &Path, home: Option<&Path>) -> bool {
    let near = root.ancestors().find(|at| source.starts_with(at));
    let is_near =
        |folder: &Path| near.is_some_and(|near| near != folder && near.starts_with(folder));
    if let Some(home) = home {
        if home.starts_with(source) {
            return true;
        }
        if let Ok(below) = source.strip_prefix(home) {
            let is_hidden = below.to_string_lossy().starts_with('.');
            let mut parts = below.iter().map(Path::new);
            return parts.clone().all(|part| begins_with(part, &PERSONAL))
                || parts.any(|part| begins_with(part, &SHELL))
                || !is_near(home) && (is_hidden || begins_with(below, &PROGRAMS));
        }
        let homes = home.parent().filter(|homes| homes.parent().is_some());
        if let Some(below) = homes.and_then(|homes| source.strip_prefix(homes).ok()) {
            let is_shared = begins_with(below, &["public", "shared"]);
            return !is_shared && !homes.is_some_and(is_near);
        }
    }
    let Some(drive) = source.ancestors().last() else {
        return false;
    };
    let below = source.strip_prefix(drive).unwrap_or(source);
    let below = below.strip_prefix("private").unwrap_or(below);
    // A Mac keeps its system and its temporary folders in one.
    let is_near = is_near(drive) && near != Some(&drive.join("private"));
    !is_near && (below.as_os_str().is_empty() || begins_with(below, SYSTEM))
}

/// When this computer got the first version that asks for trust.
fn since() -> Option<SystemTime> {
    let program = std::env::current_exe().ok();
    let program = program.and_then(|program| Seen::at(&program).ok()?.changed());
    let marked = lifecycle_state_dir().ok().map(|folder| folder.join(SINCE));
    let marked = marked.and_then(|file| fs::metadata(file).ok()?.modified().ok());
    program.into_iter().chain(marked).min()
}

pub(crate) fn note_since() {
    if let Ok(file) = lifecycle_state_dir().map(|folder| folder.join(SINCE)) {
        let _ = fs::File::create_new(file);
    }
}

/// Whether something in the folder was there `before`. An archive and a clone
/// bring times along, and not when this computer last changed the entry. A link
/// counts for nothing: it can lead to what is old.
fn stood(folder: &Path, before: SystemTime) -> bool {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let entries = entries.filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()));
    let changed = entries.filter_map(|entry| Seen::at(&entry.path()).ok()?.changed());
    changed
        .into_iter()
        .any(|changed| changed > SystemTime::UNIX_EPOCH && changed < before)
}

fn named_projects() -> Vec<String> {
    let config = user_config_path().and_then(|path| read_json_object_or_empty(&path));
    let named = config.ok().and_then(|config| {
        let named = config[SETTING].as_array()?.iter();
        Some(
            named
                .filter_map(|project| project.as_str().map(str::to_owned))
                .collect(),
        )
    });
    named.unwrap_or_default()
}

/// The project that `root` is in: a copy that Renium made stands for the one
/// that holds it.
fn own_root(root: &Path) -> PathBuf {
    let root = really_at(root);
    root.iter().take_while(|part| *part != ".renium").collect()
}

/// Why the project at `root` is not trusted, with the command for it; None
/// where the user said so or used it before Renium asked, and in a workflow,
/// where nobody can answer.
pub(crate) fn distrust(root: &Path) -> Option<String> {
    let root = own_root(root);
    let mut named = named_projects();
    let is_named = (named.iter().map(Path::new))
        .any(|project| project.is_absolute() && root.starts_with(really_at(project)));
    let in_workflow = cfg!(not(test)) && std::env::var_os("CI").is_some();
    if in_workflow || is_named || since().is_some_and(|since| stood(&root, since)) {
        return None;
    }
    named.push(root.display().to_string());
    Some(format!(
        "The files of a project can be somebody else's. If you know this one, allow it once on this computer: `rbx cfg set {SETTING} \"{}\"`",
        named.join(",")
    ))
}

/// Refuses that the project at `root` uses `source` where that is no folder of
/// projects and the project is not trusted.
pub(crate) fn ensure_reachable(root: &Path, source: &Path, what: &str) -> Result<()> {
    let (root, source) = (own_root(root), really_at(source));
    let is_temporary = || source.starts_with(really_at(&std::env::temp_dir()));
    if source.starts_with(&root) || is_temporary() {
        return Ok(());
    }
    let home = home_directory().map(|home| really_at(&home));
    if !is_kept(&source, &root, home.as_deref()) {
        return Ok(());
    }
    match distrust(&root) {
        Some(why) => bail!("{what} is {}, outside the project. {why}", source.display()),
        None => Ok(()),
    }
}

/// Whether `path` leads into the folder of a Git repository, in any spelling
/// that Windows takes for it: Git runs what lies there.
pub(crate) fn is_of_git(path: &Path) -> bool {
    path.iter().any(|part| {
        let part = part.to_string_lossy().to_lowercase();
        let name = part.split(':').next().unwrap_or_default();
        matches!(name.trim_end_matches(['.', ' ']), ".git" | "git~1")
    })
}

/// Whether a command may write or remove `path` because the project at `root`
/// notes it in its own files.
pub(crate) fn may_change(root: &Path, path: &Path) -> bool {
    !is_of_git(path.strip_prefix(root).unwrap_or(path))
        && ensure_reachable(root, &root.join(path), "").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_project_reaches_the_folders_of_projects() {
        let top = if cfg!(windows) { "C:\\" } else { "/" };
        let at = |path: &str| Path::new(top).join(path);
        let home = at("home/me");
        let is_kept = |source: &str, root: &str| is_kept(&at(source), &at(root), Some(&home));
        for (source, root) in [
            ("home/me/shared", "home/me/game"),
            ("home/me/work/shared", "home/me/game/lobby"),
            ("home/me/Documents/shared", "home/me/Documents/game"),
            ("home/me/.dev/shared", "home/me/.dev/game"),
            ("srv/shared", "srv/game"),
            ("shared", "game"),
            ("home/me/shared", "game"),
            ("home/me/Documents/shared", "home/me/game"),
            ("home/Shared/lib", "home/me/game"),
        ] {
            assert!(!is_kept(source, root), "{source} of {root}");
        }
        let (system, work) = if cfg!(windows) {
            ("Program Files (x86)/a", "ProgramData/work")
        } else {
            ("etc/a", "var/work")
        };
        assert!(!is_kept(&format!("{work}/shared"), &format!("{work}/game")));
        for (source, root) in [
            ("home/me/.keys/one", "home/me/game"),
            ("home/me/Documents", "home/me/Downloads/game"),
            ("home/me/Downloads", "home/me/Downloads/game"),
            ("home/me/OneDrive - Work/Desktop", "home/me/game"),
            ("home/me/Documents/PowerShell/a", "home/me/Documents/game"),
            ("home/me/AppData/Roaming", "srv/game"),
            ("home/me", "home/me/game"),
            ("home/you/game", "home/me/game"),
            ("home", "home/me/game"),
            ("", "srv/game"),
            (system, "srv/game"),
            ("private", "srv/game"),
            (&format!("private/{system}"), "private/tmp/game"),
        ] {
            assert!(is_kept(source, root), "{source} of {root}");
        }
    }

    #[test]
    fn a_project_from_before_is_known_by_what_it_cannot_bring_along() {
        let folder = crate::tests::support::temp_dir("reach-before");
        let before = SystemTime::now() - Duration::from_secs(60);
        let file = fs::File::create(folder.join("default.project.json")).unwrap();
        file.set_modified(before - Duration::from_secs(60)).unwrap();
        drop(file);
        assert!(!stood(&folder, before));
        assert!(stood(&folder, SystemTime::now() + Duration::from_secs(60)));
        let why = distrust(&folder).unwrap();
        assert!(why.contains("rbx cfg set trustedProjects"), "{why}");
    }

    #[test]
    fn one_word_lets_a_new_project_reach_a_hidden_folder() {
        use crate::tests::support::runs_for_a_new_user;
        if !runs_for_a_new_user(concat!(
            "project::config::reach::tests::",
            "one_word_lets_a_new_project_reach_a_hidden_folder"
        )) {
            return;
        }
        let home = home_directory().unwrap();
        let [games, hidden, temporary] = ["games", ".keys", ".tmp"].map(|name| home.join(name));
        for folder in [&games, &hidden, &temporary] {
            fs::create_dir(folder).unwrap();
        }
        for variable in ["TMPDIR", "TEMP", "TMP"] {
            unsafe { std::env::set_var(variable, &temporary) };
        }
        let (game, other) = (games.join("game"), games.join("other"));
        for project in [&game, &other] {
            fs::create_dir_all(project.join("src")).unwrap();
        }
        let reach = |root: &Path, source: &Path| {
            let reached = ensure_reachable(root, source, "src");
            reached.map_err(|error| error.to_string())
        };
        for own in [game.join("PowerShell"), temporary.join("made")] {
            assert_eq!(reach(&game, &own), Ok(()));
        }
        let asks_for = |root: &Path, all: &str| {
            let told = reach(root, &hidden).unwrap_err();
            let command = format!("`rbx cfg set trustedProjects \"{all}\"`");
            assert!(told.contains(&command), "{told}");
        };
        let [is, also] = [&game, &other].map(|project| own_root(project).display().to_string());
        asks_for(&game, &is);
        let config = user_config_path().unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let named = serde_json::json!({ SETTING: [is] }).to_string();
        fs::write(config, named).unwrap();
        assert_eq!(reach(&game, &hidden), Ok(()));
        asks_for(&other, &format!("{is},{also}"));
        // What was on this computer before Renium asked needs no word.
        let old = if cfg!(windows) { "C:/Windows" } else { "/usr" };
        assert_eq!(distrust(Path::new(old)), None);
    }

    #[test]
    fn a_note_changes_neither_git_nor_the_system() {
        let root = crate::tests::support::temp_dir("reach-note");
        let system = if cfg!(windows) {
            "C:/Windows/a"
        } else {
            "/etc/a"
        };
        for (path, may) in [
            ("src/A.luau", true),
            (".github/a.yml", true),
            ("lib/.gitignore", true),
            (".git/hooks/a", false),
            ("lib/.GIT./config", false),
            (".git::$INDEX_ALLOCATION/config", false),
            (system, false),
        ] {
            assert_eq!(may_change(&root, Path::new(path)), may, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_as_where_it_leads() {
        let root = crate::tests::support::temp_dir("reach-link");
        std::os::unix::fs::symlink("/etc", root.join("src")).unwrap();
        assert!(ensure_reachable(&root, &root.join("lib"), "src").is_ok());
        assert!(ensure_reachable(&root, &root.join("src/new"), "src").is_err());
    }
}
