//! What Renium up to 0.7.6 kept of a sync: its scopes whole as they were
//! before, and one digest of them after.

use super::*;

/// Beside the entries once those of an older Renium are taken over.
const TAKEN_OVER: &str = "taken-over";

/// The entry an older Renium reads.
const OLDER_RECORD: &str = "sync.rmp";

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
struct OlderRecord {
    version: u8,
    committed_at: u64,
    source: PathBuf,
    scopes: Vec<PathBuf>,
    before: StoredSnapshot,
    expected: Option<[u8; 32]>,
    reverted: bool,
    #[serde(default)]
    separate_stores: bool,
    #[serde(default)]
    operation: String,
}

/// Writes the entries an older Renium left in `folder` as entries of this one
/// beside them, the first time.
pub(super) fn take_over(root: &Path, folder: &Path) -> Result<()> {
    let mark = folder.join(TAKEN_OVER);
    if mark.is_file() {
        return Ok(());
    }
    let read = |directory: PathBuf| -> Option<(PathBuf, OlderRecord)> {
        let bytes = fs::read(directory.join(OLDER_RECORD)).ok()?;
        let older = rmp_serde::from_slice::<OlderRecord>(&bytes).ok()?;
        (older.version == 1 && older.separate_stores && !older.reverted)
            .then_some((directory, older))
    };
    drop_oldest_entries(folder, KEPT_ENTRIES, true);
    let mut entries = (fs::read_dir(folder)?.flatten())
        .filter_map(|entry| read(entry.path()))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(_, older)| std::cmp::Reverse(older.committed_at));
    let scopes = entries.iter().flat_map(|(_, older)| older.scopes.clone());
    let mut tops = Vec::<PathBuf>::new();
    for scope in scopes.collect::<BTreeSet<_>>() {
        if tops.last().is_none_or(|top| !scope.starts_with(top)) {
            tops.push(scope);
        }
    }
    let mut then = capture_snapshot(root, &tops)?;
    for (directory, older) in entries {
        if let Err(error) = take_over_entry(&directory, older, &mut then) {
            log_global(
                2,
                format_args!("[renium] {}: {error:#}", directory.display()),
            );
        }
    }
    // Reading the history of a project that cannot be written needs no mark.
    let _ = atomic_write_file(&mark, b"");
    Ok(())
}

/// `then` holds what the files held after the entry, as far as the entries
/// tell, and before it on return.
fn take_over_entry(directory: &Path, older: OlderRecord, then: &mut ProjectSnapshot) -> Result<()> {
    let before = older.before.load_at(&directory.join("packs"), |_| true)?;
    let in_scope = |path: &Path| selected(path, &older.scopes);
    let known = older.expected == Some(digest_within(then, &older.scopes));
    let paths = before.entries.keys().chain(then.entries.keys());
    let files = (paths.collect::<BTreeSet<_>>().into_iter())
        .filter(|path| in_scope(path) && before.entries.get(*path) != then.entries.get(*path))
        .map(|path| {
            let after = then.entries.get(path);
            // Edited since, and no entry says what the sync itself left.
            let edited = Some((Held::File(PieceId::default()), Vec::new()));
            let after = if known {
                after.and_then(held_entry)
            } else {
                edited
            };
            (
                path.clone(),
                [before.entries.get(path).and_then(held_entry), after],
            )
        })
        .collect();
    let push = older.operation == "push";
    let mut history = SyncHistory {
        directory: directory.to_path_buf(),
        record: SyncHistoryRecord {
            version: VERSION,
            committed_at: older.expected.map(|_| older.committed_at),
            source: older.source,
            operation: if push { "ps" } else { "pl" }.into(),
            scopes: older.scopes.clone(),
            files: BTreeMap::new(),
            studio: BTreeMap::new(),
            pieces: BTreeMap::new(),
            undone: false,
            undid: Vec::new(),
            own: Default::default(),
            carries: false,
            sent: BTreeMap::new(),
        },
        mutation_started: None,
    };
    history.note(files)?;
    history.save()?;
    // A push changed Studio, and `before` is what Studio held.
    if !push {
        then.entries.retain(|path, _| !in_scope(path));
        then.entries.extend(before.entries);
    }
    Ok(())
}

fn digest_within(snapshot: &ProjectSnapshot, scopes: &[PathBuf]) -> [u8; 32] {
    let mut hash = Sha256::new();
    let mut bytes = |value: &[u8]| {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    };
    for (path, entry) in &snapshot.entries {
        if !selected(path, scopes) {
            continue;
        }
        bytes(&(path.components().count() as u64).to_le_bytes());
        for component in path.components() {
            bytes(component.as_os_str().to_string_lossy().as_bytes());
        }
        match entry {
            SnapshotEntry::Directory => bytes(b"directory"),
            SnapshotEntry::File(value) => {
                bytes(b"file");
                bytes(value);
            }
            SnapshotEntry::Symlink { target, directory } => {
                bytes(if *directory {
                    b"directory-link"
                } else {
                    b"file-link"
                });
                bytes(target.to_string_lossy().as_bytes());
            }
        }
    }
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::temp_dir;

    #[test]
    fn entries_of_an_older_renium_are_taken_back_like_its_own() -> Result<()> {
        let root = temp_dir("older-history");
        let folder = root.join(FOLDER);
        let script = |text: &str| ProjectSnapshot {
            entries: BTreeMap::from([
                ("src".into(), SnapshotEntry::Directory),
                ("src/A.luau".into(), SnapshotEntry::File(text.into())),
            ]),
        };
        for (id, operation, before, after) in [
            ("1-a", "pull", "one", "two"),
            ("2-b", "push", "studio", "two"),
            ("3-c", "pull", "two", "three"),
        ] {
            let directory = folder.join(id);
            let scopes = vec![PathBuf::from("src")];
            fs::create_dir_all(&directory)?;
            let older = OlderRecord {
                version: 1,
                committed_at: id[..1].parse::<u64>()? * 1_000_000,
                source: "src".into(),
                before: StoredSnapshot::write_at(
                    &directory.join("packs"),
                    script(before).entries.iter(),
                )?,
                expected: Some(digest_within(&script(after), &scopes)),
                scopes,
                reverted: false,
                separate_stores: true,
                operation: operation.into(),
            };
            fs::write(directory.join(OLDER_RECORD), rmp_serde::to_vec(&older)?)?;
        }
        fs::create_dir(root.join("src"))?;
        let file = root.join("src/A.luau");
        fs::write(&file, "three")?;
        let commands = committed_entries(&root)?;
        let commands = commands.iter().map(|entry| entry.record.operation.as_str());
        assert_eq!(commands.collect::<Vec<_>>(), ["pl", "ps", "pl"]);
        for (id, text) in [("3-c", "two"), ("1-a", "one")] {
            revert_sync(&root, Path::new("src"), id)?;
            assert_eq!(fs::read_to_string(&file)?, text);
        }

        for name in ["1-a", "2-b", "3-c"] {
            fs::remove_file(folder.join(name).join(RECORD))?;
        }
        fs::remove_file(folder.join(TAKEN_OVER))?;
        fs::write(&file, "edited since")?;
        let refused = revert_sync(&root, Path::new("src"), "3-c").unwrap_err();
        assert!(refused.to_string().contains("changed outside rbx since"));
        let whole = sync_entry_file(&root, Path::new("src"), "3-c", Path::new("src/A.luau"))?;
        assert_eq!(whole.bytes, b"two");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
