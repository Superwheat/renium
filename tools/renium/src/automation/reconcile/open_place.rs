//! A place file holds what its Studio saved last, and a Studio that opens it
//! starts from that, whatever an earlier one had taken since. Each place file
//! a project syncs with has what its last save held beside the last sync, so
//! that work lost with a crash or an unsaved close is known to be missing.

use super::*;
use crate::snapshot::export::is_store_path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct OpenStudio {
    pub(super) runtime_id: String,
    pub(super) pid: u32,
    pub(super) started: u64,
}

impl OpenStudio {
    fn of(
        context: &BoundContext,
        bridge: &BridgeServer,
        known: Option<&OpenStudio>,
    ) -> Option<Self> {
        let runtime_id = context.runtime_id.as_deref()?;
        if let Some(known) = known.filter(|studio| studio.runtime_id == runtime_id) {
            return Some(known.clone());
        }
        let pid = (bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id)).ok()?;
        Some(Self {
            runtime_id: runtime_id.to_string(),
            pid,
            started: crate::studio::diagnosis::studio_process_started_unix(pid)?,
        })
    }

    fn same_process(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started.abs_diff(other.started) <= CLOCK_SLACK
    }

    fn opened(&self, file: &LocalFileStamp) -> bool {
        self.started + CLOCK_SLACK >= file.modified_seconds
    }
}

/// How far a process's start time and a file's time may be apart in whole
/// seconds for the same moment.
const CLOCK_SLACK: u64 = 2;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct OpenPlace {
    file: LocalFileStamp,
    studio: Option<OpenStudio>,
    /// The paths the file was built from or imported into: what `held` does
    /// not have of them the file has not either.
    scopes: BTreeSet<PathBuf>,
    /// The stores `held` has.
    stores: BTreeSet<PathBuf>,
    /// What a Studio opened without, of the files synced before.
    lost: BTreeSet<PathBuf>,
}

/// A place file's state on disk: `held` is what its last save held.
struct PlaceState {
    held: PathBuf,
    known: PathBuf,
}

impl PlaceState {
    fn of(root: &Path, place: &Path) -> Result<Self> {
        let held = place_state_path(root, place)?;
        let known = held.with_extension("").with_extension("open");
        Ok(Self { held, known })
    }

    fn read(&self) -> Result<Option<OpenPlace>> {
        match fs::read(&self.known) {
            Ok(bytes) => Ok(rmp_serde::from_slice(&bytes).ok()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, open: &OpenPlace) -> Result<()> {
        atomic_write_file(&self.known, &rmp_serde::to_vec(open)?)
    }

    fn held(&self) -> Result<SyncedFiles> {
        Ok(
            SyncedFiles::read(self.held.clone())?.unwrap_or(SyncedFiles {
                path: self.held.clone(),
                ..Default::default()
            }),
        )
    }

    /// The file was saved with what the last sync left.
    fn saved(
        &self,
        open: &mut OpenPlace,
        file: LocalFileStamp,
        last: Option<&SyncedFiles>,
    ) -> Result<()> {
        open.file = file;
        if let Some(last) = last {
            last.copy_to(&self.held)?;
            open.stores = stores(last).cloned().collect();
        }
        Ok(())
    }

    /// Takes `files`, as Studio holds them, for what the file holds of the
    /// stores nothing is known of yet.
    fn learn(
        &self,
        context: &BoundContext,
        open: &mut OpenPlace,
        files: &SyncedFiles,
    ) -> Result<()> {
        let unknown = (stores(files).filter(|store| !open.stores.contains(*store)))
            .cloned()
            .collect::<HashSet<_>>();
        if unknown.is_empty() {
            return Ok(());
        }
        let service = |path: &Path| {
            crate::editor::paths::service_from_changed_path(
                Path::new(&context.source),
                &Path::new(&context.root).join(path),
            )
        };
        let services = (unknown.iter())
            .filter_map(|store| crate::project::storage::store_service_name(store))
            .collect::<HashSet<_>>();
        let built = ScopeSet::new(&open.scopes);
        let mut hashes = Arc::unwrap_or_clone(self.held()?.hashes);
        hashes.extend(
            (files.hashes.iter())
                .filter(|(path, _)| {
                    unknown.contains(*path)
                        || !built.contains(path)
                            && service(path).is_some_and(|name| services.contains(&name))
                })
                .map(|(path, digest)| (path.clone(), digest.clone())),
        );
        SyncedFiles {
            path: files.path.clone(),
            hashes: Arc::new(hashes),
        }
        .copy_to(&self.held)?;
        open.stores.extend(unknown);
        Ok(())
    }
}

fn stores(files: &SyncedFiles) -> impl Iterator<Item = &PathBuf> {
    files.hashes.keys().filter(|path| is_store_path(path))
}

fn state_of(context: &BoundContext, place: Option<&str>) -> Result<Option<PlaceState>> {
    place
        .map(|place| PlaceState::of(Path::new(&context.root), Path::new(place)))
        .transpose()
}

fn last_synced(context: &BoundContext, key: &str) -> Result<Option<SyncedFiles>> {
    let root = Path::new(&context.root);
    if let Some(files) = saved_synced_files(root, key)? {
        return Ok(Some(files));
    }
    Ok(read_record(context, key)?.and_then(|record| recorded_sync(root, key, &record)))
}

fn recorded_sync(root: &Path, key: &str, record: &PairRecord) -> Option<SyncedFiles> {
    let baseline = record.baseline.as_ref()?;
    Some(SyncedFiles {
        path: pull_state_path(root, key),
        hashes: Arc::new(baseline.file_digests(|_| true).collect()),
    })
}

/// The last sync with the place `identity` names. A Studio that opened the
/// place file since starts from what the file held then.
pub(super) fn follow_place(
    context: &BoundContext,
    bridge: &BridgeServer,
    identity: &PairIdentity,
) -> Result<Option<SyncedFiles>> {
    let known = state_of(context, identity.local_file.as_deref())?
        .map(|state| state.read())
        .transpose()?
        .flatten();
    let studio = OpenStudio::of(context, bridge, known.and_then(|open| open.studio).as_ref());
    follow_studio(context, identity, studio)
}

pub(super) fn follow_studio(
    context: &BoundContext,
    identity: &PairIdentity,
    studio: Option<OpenStudio>,
) -> Result<Option<SyncedFiles>> {
    let key = identity.pair_key();
    let mut last = last_synced(context, &key)?;
    let place = identity.local_file.as_deref();
    let (Some(state), Some(file)) = (state_of(context, place)?, local_file_stamp(place)?) else {
        return Ok(last);
    };
    let known = state.read()?;
    let mut open = known.clone().unwrap_or(OpenPlace {
        file: file.clone(),
        ..Default::default()
    });
    let replaced = !(open.studio.as_ref())
        .zip(studio.as_ref())
        .is_some_and(|(known, now)| known.same_process(now));
    let opened = studio.as_ref().filter(|_| replaced);
    let saved = open.file != file;
    let saved_before = opened.is_none_or(|studio| studio.opened(&file));
    if saved && saved_before {
        state.saved(&mut open, file.clone(), last.as_ref())?;
    }
    if known.is_some() && opened.is_some_and(|studio| studio.opened(&open.file)) {
        let held = state.held()?;
        if last.as_ref().is_none_or(|last| last.hashes != held.hashes) {
            if let Some(last) = &last {
                open.lost.extend(missing(context, last, &held)?);
            }
            last = Some(held.copy_to(&pull_state_path(Path::new(&context.root), &key))?);
        }
    }
    if saved && !saved_before || known.is_none() {
        state.saved(&mut open, file, last.as_ref())?;
    }
    open.studio = studio.or(open.studio);
    if known.as_ref() != Some(&open) {
        state.write(&open)?;
    }
    Ok(last)
}

/// What `held` has otherwise than the last sync, where the files still do.
fn missing(context: &BoundContext, last: &SyncedFiles, held: &SyncedFiles) -> Result<Vec<PathBuf>> {
    let differing = (last.hashes.keys().chain(held.hashes.keys()))
        .filter(|path| last.hashes.get(*path) != held.hashes.get(*path))
        .filter(|path| {
            let file = fs::read(Path::new(&context.root).join(path)).ok();
            file.map(|bytes| crate::system::files::sha256_hex(&bytes))
                .as_ref()
                != held.hashes.get(*path)
        })
        .cloned();
    let (stores, mut missing) =
        differing.partition::<HashSet<_>, _>(|path: &PathBuf| is_store_path(path));
    let copies = |files: &SyncedFiles| ProjectSnapshot {
        entries: (stores.iter())
            .filter_map(|path| Some((path.clone(), SnapshotEntry::File(files.store(path)?))))
            .collect(),
    };
    missing.extend(snapshot_path_differences(
        &copies(last),
        &copies(held),
        &stores,
    )?);
    Ok(missing.into_iter().collect())
}

/// Notes a save of the place file since the last look, before what `record`
/// synced last moves on.
pub(super) fn follow_save(context: &BoundContext, key: &str, record: &PairRecord) -> Result<()> {
    let place = record.identity.local_file.as_deref();
    let (Some(state), Some(file)) = (state_of(context, place)?, local_file_stamp(place)?) else {
        return Ok(());
    };
    let Some(mut open) = state.read()?.filter(|open| open.file != file) else {
        return Ok(());
    };
    let root = Path::new(&context.root);
    let last = saved_synced_files(root, key)?.or_else(|| recorded_sync(root, key, record));
    state.saved(&mut open, file, last.as_ref())?;
    state.write(&open)
}

/// Takes Studio's side of a first sync for what its place file holds, where
/// it is about to change.
pub(super) fn learn_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    studio: &ProjectSnapshot,
    differences: &HashSet<PathBuf>,
) -> Result<()> {
    if differences.is_empty() {
        return Ok(());
    }
    let identity = PairIdentity::from_context(context, bridge)?;
    let Some(state) = state_of(context, identity.local_file.as_deref())? else {
        return Ok(());
    };
    if state.read()?.is_none() {
        follow_place(context, bridge, &identity)?;
    }
    let Some(mut open) = state.read()? else {
        return Ok(());
    };
    if !(studio.entries.keys()).any(|path| is_store_path(path) && !open.stores.contains(path)) {
        return Ok(());
    }
    let files = SyncedFiles {
        path: state.held.clone(),
        hashes: Arc::new(file_digests(studio).into_iter().collect()),
    };
    for (path, entry) in &studio.entries {
        if let SnapshotEntry::File(bytes) = entry
            && is_store_path(path)
            && !open.stores.contains(path)
        {
            files.keep_store(bytes)?;
        }
    }
    state.learn(context, &mut open, &files)?;
    state.write(&open)
}

/// Takes what a first pull of a service wrote for what the place file holds.
pub(crate) fn learn_pulled(
    context: &BoundContext,
    bridge: &BridgeServer,
    pulled: &BTreeMap<PathBuf, PublishEntryState>,
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let Some(state) = state_of(context, identity.local_file.as_deref())? else {
        return Ok(());
    };
    let Some(mut open) = state.read()? else {
        return Ok(());
    };
    if !(pulled.keys()).any(|path| is_store_path(path) && !open.stores.contains(path)) {
        return Ok(());
    }
    let digests = (pulled.iter())
        .filter_map(|(path, state)| Some((path.clone(), publish_digest(Some(state))?.into())));
    let files = SyncedFiles {
        path: pull_state_path(Path::new(&context.root), &identity.pair_key()),
        hashes: Arc::new(digests.collect()),
    };
    state.learn(context, &mut open, &files)?;
    state.write(&open)
}

/// Remembers the files `place` was just built from or imported into.
pub(crate) fn remember_place(
    root: &Path,
    place: &Path,
    scopes: &[PathBuf],
    files: &BTreeMap<PathBuf, PublishEntryState>,
) -> Result<()> {
    let state = PlaceState::of(root, place)?;
    let Some(file) = local_file_stamp(place.to_str())? else {
        return Ok(());
    };
    state.held()?.remember(scopes, &[], files)?;
    let mut built = state.read()?.map_or_else(BTreeSet::new, |open| open.scopes);
    built.extend(scopes.iter().cloned());
    state.write(&OpenPlace {
        file,
        scopes: built,
        stores: stores(&state.held()?).cloned().collect(),
        ..Default::default()
    })
}

/// After a push: names what it sent again because Studio had opened without
/// it, and notes the save of a push that Studio took through its place file.
pub(crate) fn note_sent_again(
    context: &BoundContext,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let place = identity.local_file.as_deref();
    if summary.contains_key("protectedOfflineApply")
        && let (Some(state), Some(file)) = (state_of(context, place)?, local_file_stamp(place)?)
        && let Some(mut open) = state.read()?
    {
        let last = last_synced(context, &identity.pair_key())?;
        state.saved(&mut open, file, last.as_ref())?;
        state.write(&open)?;
    }
    let Some(sent) = sent_again(context, &identity)? else {
        return Ok(());
    };
    let note = match summary.get("note").and_then(Value::as_str) {
        Some(note) => format!("{sent} {note}"),
        None => sent,
    };
    summary.insert("note".into(), json!(note));
    Ok(())
}

/// Names what was sent again since a Studio opened without it, once.
pub(crate) fn sent_again(
    context: &BoundContext,
    identity: &PairIdentity,
) -> Result<Option<String>> {
    const NAMED: usize = 5;
    let Some(state) = state_of(context, identity.local_file.as_deref())? else {
        return Ok(None);
    };
    let Some(mut open) = state.read()?.filter(|open| !open.lost.is_empty()) else {
        return Ok(None);
    };
    let (held, last) = (
        state.held()?,
        last_synced(context, &identity.pair_key())?.unwrap_or_default(),
    );
    let sent = (open.lost.iter())
        .filter(|path| last.hashes.get(*path) != held.hashes.get(*path))
        .cloned()
        .collect::<Vec<_>>();
    if sent.is_empty() {
        return Ok(None);
    }
    open.lost.retain(|path| !sent.contains(path));
    state.write(&open)?;
    let mut named = (sent.iter().take(NAMED))
        .map(|path| conflict_path(path))
        .collect::<Vec<_>>()
        .join(", ");
    if sent.len() > NAMED {
        named += &format!(" and {} more", sent.len() - NAMED);
    }
    Ok(Some(format!(
        "Studio opened this place without work it had taken before, because the place was not saved after it. Sent again: {named}."
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [&str; 2] = [
        "src/ReplicatedStorage/Config.luau",
        "instances/ReplicatedStorage.renium",
    ];

    /// What a Studio is synced from, and what is then said to be sent again,
    /// after `syncs` of the texts named, saves (`*`) and Studios (their start).
    #[test]
    fn a_studio_starts_from_the_last_save_of_its_place_file() -> Result<()> {
        let root = crate::tests::support::temp_dir("open-place");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        for file in FILES {
            fs::create_dir_all(root.join(file).parent().unwrap())?;
        }
        fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#)?;
        let place = root.join("place.rbxl");
        let at = |seconds: u64| -> Result<()> {
            (fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&place)?)
            .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))?;
            Ok(())
        };
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: String::new(),
            root: root.to_string_lossy().into_owned(),
            experience: String::new(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        let identity = PairIdentity {
            experience: String::new(),
            project: context.root.clone(),
            fingerprint: String::new(),
            game_id: None,
            place_id: None,
            local_file: place.to_str().map(str::to_string),
        };
        let studio = |started: u64, plugin: &str| OpenStudio {
            runtime_id: format!("{started}{plugin}"),
            pid: 7,
            started,
        };
        let look = |studio: &OpenStudio| follow_studio(&context, &identity, Some(studio.clone()));
        let write = |text: &str| -> Result<()> {
            atomic_write_file(&root.join(FILES[0]), text.as_bytes())?;
            let service = "ReplicatedStorage".to_string();
            let mut instance =
                SettingsBytecodeInstance::new("id".into(), service.clone(), service, None);
            instance.attributes.insert("Text".into(), json!(text));
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![instance],
            }
            .write_file(&root.join(FILES[1]))
        };
        let sync = |studio: &OpenStudio| -> Result<()> {
            let last = look(studio)?.unwrap_or(SyncedFiles {
                path: pull_state_path(&root, &identity.pair_key()),
                ..Default::default()
            });
            let scopes = ["src", "instances"].map(PathBuf::from);
            let files = capture_snapshot(&root, &scopes)?;
            last.advance(&scopes, &[], file_digests(&files).into_iter())
        };
        let from = |studio: &OpenStudio| -> Result<Option<String>> {
            let last = look(studio)?.unwrap();
            let store = last.store(Path::new(FILES[1])).map(SnapshotEntry::File);
            let document = settings_document(store.as_ref())?;
            let text = document.instances[0].attributes.get("Text");
            Ok(text.and_then(Value::as_str).map(str::to_string))
        };
        let again = || sent_again(&context, &identity);

        at(1000)?;
        let first = studio(1010, "");
        for text in ["one", "two"] {
            write(text)?;
            sync(&first)?;
        }
        assert_eq!(from(&first)?.as_deref(), Some("two"));
        assert_eq!(from(&studio(1010, "reloaded"))?.as_deref(), Some("two"));
        at(1100)?;
        write("three")?;
        sync(&first)?;

        for start in [1200, 1300] {
            let opened = studio(start, "");
            assert_eq!(from(&opened)?.as_deref(), Some("two"));
            assert_eq!(again()?, None);
            sync(&opened)?;
            let said = again()?.unwrap();
            assert!(FILES.iter().all(|file| said.contains(file)), "{said}");
            assert_eq!(again()?, None);
            assert_eq!(from(&opened)?.as_deref(), Some("three"));
        }

        let saved_at_once = studio(1400, "");
        at(1500)?;
        assert_eq!(from(&saved_at_once)?.as_deref(), Some("two"));
        write("four")?;
        sync(&saved_at_once)?;
        assert_eq!(from(&studio(1600, ""))?.as_deref(), Some("two"));

        at(1700)?;
        let states = crate::snapshot::export::collect_publish_hashes(
            &root,
            &["src", "instances"].map(PathBuf::from),
        )?;
        remember_place(
            &root,
            &place,
            &["src", "instances"].map(PathBuf::from),
            &states,
        )?;
        assert_eq!(from(&studio(1600, ""))?.as_deref(), Some("two"));
        assert_eq!(from(&studio(1800, ""))?.as_deref(), Some("four"));

        // The first pull of a store tells what the place file holds, but for
        // the files the place was built from.
        let state = PlaceState::of(&root, &place)?;
        let mut open = state.read()?.unwrap();
        open.scopes = BTreeSet::from(["src/Lighting/Built.luau".into()]);
        let pulled = [
            "instances/Lighting.renium",
            "src/Lighting/Made.luau",
            "src/Lighting/Built.luau",
        ]
        .map(PathBuf::from);
        let files = SyncedFiles {
            path: pull_state_path(&root, &identity.pair_key()),
            hashes: Arc::new(pulled.clone().map(|path| (path, "new".into())).into()),
        };
        state.learn(&context, &mut open, &files)?;
        let held = state.held()?.hashes;
        assert_eq!(
            pulled.map(|path| held.contains_key(&path)),
            [true, true, false]
        );
        Ok(())
    }
}
