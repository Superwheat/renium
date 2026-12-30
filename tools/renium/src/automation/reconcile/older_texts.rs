//! Which scripts of a place that was never synced with the project are only
//! older there. A project often comes from a test place or a local copy, and
//! goes to the game's own place later: nothing tells then what the files and
//! Studio had in common. Where Studio holds a script just as the project had it
//! once, by a commit or by the last sync with another place, nobody else has
//! worked on it, and the files are ahead. Any other difference may be work of
//! somebody else.

use sha1::{Digest as _, Sha1};

use super::file_edits::digests_of;
use super::*;
use crate::system::tools::run_git_bytes;

/// How many files one call of Git is asked about.
const ASKED_AT_ONCE: usize = 100;

/// The scripts among `differences` that `files`, the last sync, does not know
/// and that Studio holds as the project had them before.
pub(super) fn older_in_studio(
    root: &Path,
    files: &SyncedFiles,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let unknown = |path: &&PathBuf| {
        is_source_path(path)
            && files.digest(path).is_none()
            && matches!(project.entries.get(*path), Some(SnapshotEntry::File(_)))
    };
    let mut asked = (differences.iter().filter(unknown))
        .filter_map(|path| match studio.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Some((path.as_path(), bytes.as_slice())),
            _ => None,
        })
        .collect::<Vec<(&Path, &[u8])>>();
    if asked.is_empty() {
        return Vec::new();
    }
    let elsewhere = synced_elsewhere(root, &files.path);
    let mut older = Vec::new();
    asked.retain(|(path, text)| {
        let was_synced = digests_of(path, text).any(|digest| {
            (elsewhere.iter()).any(|synced| synced.digest(path) == Some(digest.as_str()))
        });
        if was_synced {
            older.push(path.to_path_buf());
        }
        !was_synced
    });
    for some in asked.chunks(ASKED_AT_ONCE) {
        // Without Git, or without a commit, there is no history to ask.
        older.extend(held_by_a_commit(root, some).unwrap_or_default());
    }
    older
}

/// The last syncs of the project with places other than the one of `state`.
fn synced_elsewhere(root: &Path, state: &Path) -> Vec<SyncedFiles> {
    let folder = state.parent().and_then(|folder| fs::read_dir(folder).ok());
    let states = folder.into_iter().flatten().flatten();
    let states = states
        .map(|entry| entry.path())
        .filter(|path| path != state);
    let keys = states.filter_map(|path| {
        let name = path.file_name()?.to_str()?;
        Some(name.strip_suffix(".pull.rmp")?.to_owned())
    });
    keys.filter_map(|key| saved_synced_files(root, &key).ok()?)
        .collect()
}

/// The id Git gives a file.
fn blob_id(bytes: &[u8]) -> String {
    let mut hash = Sha1::new();
    hash.update(format!("blob {}\0", bytes.len()));
    hash.update(bytes);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Those of `scripts` whose text the same file had in a commit that the checked
/// out one goes back to.
fn held_by_a_commit(root: &Path, scripts: &[(&Path, &[u8])]) -> Result<Vec<PathBuf>> {
    let ids = (scripts.iter())
        .map(|(path, text)| {
            let name = path.to_string_lossy().replace('\\', "/");
            let text = crate::system::text::normalized_source_bytes(text).collect::<Vec<u8>>();
            let windows = String::from_utf8_lossy(&text).replace('\n', "\r\n");
            (name, (*path, [blob_id(&text), blob_id(windows.as_bytes())]))
        })
        .collect::<HashMap<_, _>>();
    let asked = "log --format= --raw --no-abbrev --no-renames --relative -z HEAD --";
    let asked = asked.split(' ').map(str::to_owned);
    let asked = asked.chain(ids.keys().map(|name| format!(":(literal){name}")));
    let told = run_git_bytes("git", &asked.collect::<Vec<_>>(), root)?;
    let told = String::from_utf8_lossy(&told);
    // `:mode mode id id M`, then the file.
    let mut words = told.split('\0');
    let mut held = BTreeSet::new();
    while let (Some(change), Some(name)) = (words.next(), words.next()) {
        let id = change.split(' ').nth(3).unwrap_or_default();
        if let Some((path, texts)) = ids.get(name)
            && texts.iter().any(|text| text == id)
        {
            held.insert(path.to_path_buf());
        }
    }
    Ok(held.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::export::SettledFiles;

    #[test]
    fn a_script_is_older_in_studio_only_with_a_text_the_project_had() -> Result<()> {
        let root = crate::tests::support::temp_dir("older-texts");
        let git = |arguments: &str| {
            let arguments = arguments.split(' ').map(str::to_owned).collect::<Vec<_>>();
            run_git_bytes("git", &arguments, &root)
        };
        // The project may be a folder of its repository.
        let project = root.join("game");
        fs::create_dir_all(project.join("src"))?;
        let names = ["Old", "Windows", "Theirs", "Elsewhere", "Known"];
        let at = |name: &str| Path::new("src").join(format!("{name}.luau"));
        git("init -q")?;
        for text in ["return 1\n", "return 2\n"] {
            for name in names {
                fs::write(project.join(at(name)), text)?;
            }
            git("add -A")?;
            git("-c user.name=x -c user.email=x@x -c core.autocrlf=false commit -qm x")?;
        }
        let snapshot = |texts: [&str; 5]| {
            let files = names.iter().zip(texts);
            let files = files.map(|(name, text)| (at(name), SnapshotEntry::file(text.as_bytes())));
            ProjectSnapshot {
                entries: files.collect(),
            }
        };
        let now = "return 3\n";
        let files = snapshot([now; 5]);
        let studio = snapshot([
            "return 1\n",
            "return 2\r\n",
            "return 1 -- theirs\n",
            "return 4\n",
            "return 1\n",
        ]);
        let synced = |key: &str, held: &[(&str, &str)]| -> Result<SyncedFiles> {
            let state = pull_state_path(&project, key);
            fs::create_dir_all(state.parent().unwrap())?;
            let files = SyncedFiles {
                path: state,
                ..Default::default()
            };
            let held = held.iter().map(|(name, text)| {
                let sha256 = crate::system::files::sha256_hex(text.as_bytes());
                (at(name), sha256)
            });
            files.advance(&["src".into()], &[], held, SettledFiles::new())
        };
        synced("test-place", &[("Elsewhere", "return 4\n")])?;
        let known = synced("this-place", &[("Known", "return 5\n")])?;
        let differences = names.map(at).into();
        let mut older = older_in_studio(&project, &known, (&files, &studio), &differences);
        older.sort();
        assert_eq!(older, ["Elsewhere", "Old", "Windows"].map(at));
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
