//! The last sync of the files that cannot say what Studio holds. A sync goes
//! past them, so what they hold then is not what both sides held: the sync
//! before stays their last until they say again what Studio holds.

use super::*;
use crate::snapshot::export::collect_publish_hashes;
use crate::system::files::atomic_write_note;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Kept {
    service: String,
    files: PathMap<String>,
    /// Whether the last capture found nothing there that the files cannot say.
    said: bool,
    /// What the files held when a sync told that they cannot say it.
    #[serde(default)]
    told: Option<BTreeMap<PathBuf, String>>,
}

fn digests(root: &Path, path: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let files = collect_publish_hashes(root, &[path.to_path_buf()])?;
    let digests = files
        .iter()
        .filter_map(|(file, state)| Some((file.clone(), publish_digest(Some(state))?.to_string())));
    Ok(digests.collect())
}

/// Each by the path of the file or folder in the project.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Aside(BTreeMap<PathBuf, Kept>);

fn aside_path(state: &Path) -> PathBuf {
    state.with_extension("").with_extension("aside")
}

impl Aside {
    pub(crate) fn read(state: &Path) -> Result<Self> {
        let bytes = reach(aside_path(state), |at| unless_gone(fs::read(at)))?;
        Ok((bytes.and_then(|bytes| rmp_serde::from_slice(&bytes).ok())).unwrap_or_default())
    }

    /// Without those a sync settles now.
    pub(crate) fn unsaid(&self) -> Self {
        let mut unsaid = self.clone();
        unsaid.0.retain(|_, kept| !kept.said);
        unsaid
    }

    pub(crate) fn write(&self, state: &Path) -> Result<()> {
        let path = aside_path(state);
        if self.0.is_empty() {
            return reach(path, |at| {
                unless_gone(crate::system::files::remove_file(at)).map(drop)
            });
        }
        atomic_write_note(&path, &rmp_serde::to_vec(self)?)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Gives `files`, the digests of a sync, those of the one before where it
    /// went past them.
    pub(crate) fn put_back(&self, files: &mut PathMap<String>) {
        for (path, kept) in &self.0 {
            files.retain(|file, _| !file.starts_with(path));
            files.extend(kept.files.clone());
        }
    }
}

/// The files with edits that the syncs of the pair went past.
pub(crate) fn edited_aside(root: &Path, key: &str) -> Result<BTreeSet<PathBuf>> {
    let aside = Aside::read(&pull_state_path(root, key))?;
    let paths = aside.0.keys().cloned().collect::<Vec<_>>();
    let now = collect_publish_hashes(root, &paths)?;
    let then = (aside.0.values().flat_map(|kept| &kept.files)).collect::<BTreeMap<_, _>>();
    let holds = |path: &&PathBuf| {
        publish_digest(now.get(*path)) == then.get(*path).map(|digest| digest.as_str())
    };
    let files = now.keys().chain(then.keys().copied());
    Ok(files.filter(|path| !holds(path)).cloned().collect())
}

/// Has the next note of the last sync, one of a push, hold for those it `sent`.
pub(crate) fn sent_aside(state: &Path, sent: impl Fn(&Path) -> bool) -> Result<()> {
    let known = Aside::read(state)?;
    let mut aside = known.clone();
    for (path, kept) in &mut aside.0 {
        kept.said |= sent(path);
    }
    if aside == known {
        return Ok(());
    }
    aside.write(state)
}

/// Lets go of what a sync of the paths `synced` settled: all in them that it
/// `sent`, and else what the last capture found the files to say again.
pub(crate) fn settle_aside(root: &Path, key: &str, synced: &[PathBuf], sent: bool) -> Result<()> {
    let state = pull_state_path(root, key);
    let mut aside = Aside::read(&state)?;
    let kept = aside.0.len();
    let synced = ScopeSet::new(synced);
    (aside.0).retain(|path, kept| !((sent || kept.said) && synced.contains(path)));
    if aside.0.len() == kept {
        return Ok(());
    }
    aside.write(&state)
}

/// Notes that a sync told what Studio changed of the `unheld`, so that what is
/// edited in their files from now on is sent.
pub(crate) fn told_aside(state: &Path, root: &Path, unheld: &[config::Unheld]) -> Result<()> {
    let known = Aside::read(state)?;
    let mut aside = known.clone();
    for unheld in unheld {
        if unheld.kind == config::UnheldKind::Changed
            && let Some(kept) = aside.0.get_mut(&unheld.path)
            && kept.told.is_none()
        {
            kept.told = Some(digests(root, &unheld.path)?);
        }
    }
    if aside == known {
        return Ok(());
    }
    aside.write(state)
}

/// Keeps what the `last` sync left in the files that a capture of `services`
/// found `unheld`, and finds those edited since a sync told of them.
pub(crate) fn keep_aside(
    last: &SyncedFiles,
    root: &Path,
    services: &BTreeSet<String>,
    unheld: &mut [config::Unheld],
) -> Result<()> {
    let known = Aside::read(&last.path)?;
    let mut aside = known.clone();
    for kept in aside.0.values_mut() {
        kept.said |= services.contains(&kept.service);
    }
    let unsaid = (unheld.iter_mut()).filter(|it| {
        !matches!(
            it.kind,
            config::UnheldKind::Unsent | config::UnheldKind::Absent
        )
    });
    for unheld in unsaid {
        let Ok(path) = unheld.path.strip_prefix(root) else {
            continue;
        };
        if let Some(kept) = aside.0.get_mut(path) {
            kept.said = false;
            if let Some(told) = &kept.told
                && *told != digests(root, path)?
                && last.kept(path).is_some()
            {
                unheld.kind = config::UnheldKind::Edited;
                unheld.note = None;
            }
            continue;
        }
        let files = (last.hashes.at_and_below(path))
            .map(|(file, digest)| (file.clone(), digest.clone()))
            .collect::<PathMap<_>>();
        if !files.is_empty() {
            let kept = Kept {
                service: unheld.service.clone(),
                files,
                said: false,
                told: None,
            };
            aside.0.insert(path.to_path_buf(), kept);
        }
    }
    if aside == known {
        return Ok(());
    }
    aside.write(&last.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_edited_since_a_sync_went_past_them_are_named() -> Result<()> {
        let root = crate::tests::support::temp_dir("edited-aside");
        let folder = root.join("src/Workspace/Kit");
        fs::create_dir_all(&folder)?;
        for name in ["Stays", "Edited", "Removed"] {
            fs::write(folder.join(name).with_extension("luau"), "return 1\n")?;
        }
        let kit = PathBuf::from("src/Workspace/Kit");
        let kept = Kept {
            service: "Workspace".into(),
            files: digests(&root, &kit)?.into_iter().collect(),
            said: false,
            told: None,
        };
        assert_eq!(edited_aside(&root, "pair")?, BTreeSet::new());
        let state = pull_state_path(&root, "pair");
        fs::create_dir_all(state.parent().unwrap())?;
        Aside(BTreeMap::from([(kit.clone(), kept)])).write(&state)?;
        assert_eq!(edited_aside(&root, "pair")?, BTreeSet::new());
        fs::write(folder.join("Edited.luau"), "return 2\n")?;
        fs::write(folder.join("New.luau"), "return 3\n")?;
        fs::remove_file(folder.join("Removed.luau"))?;
        let edited = ["Edited", "New", "Removed"].map(|name| kit.join(name).with_extension("luau"));
        assert_eq!(edited_aside(&root, "pair")?, BTreeSet::from(edited));
        settle_aside(&root, "pair", std::slice::from_ref(&kit), true)?;
        assert_eq!(edited_aside(&root, "pair")?, BTreeSet::new());

        Aside::default().write(&state)?;
        let hashes = digests(&root, &kit)?.into_iter().collect::<PathMap<_>>();
        let last = SyncedFiles {
            path: state.clone(),
            hashes: Arc::new(hashes),
            ..Default::default()
        };
        use config::UnheldKind::{Absent, Gone, Unsent};
        for (kind, is_kept) in [(Absent, false), (Unsent, false), (Gone, true)] {
            let mut unheld = [config::Unheld {
                service: "Workspace".into(),
                path: folder.clone(),
                kind,
                note: None,
            }];
            keep_aside(&last, &root, &BTreeSet::new(), &mut unheld)?;
            let kept = Aside::read(&state)?.0.contains_key(&kit);
            assert_eq!(kept, is_kept, "{kind:?}");
        }
        Ok(())
    }
}
