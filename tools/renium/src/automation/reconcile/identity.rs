use super::*;
use crate::automation::StudioReopenTarget;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PairIdentity {
    pub(crate) experience: String,
    pub(crate) project: String,
    pub(crate) fingerprint: String,
    pub(crate) game_id: Option<i64>,
    pub(crate) place_id: Option<i64>,
    #[serde(default)]
    pub(crate) local_file: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct LocalFileStamp {
    pub(crate) length: u64,
    pub(crate) modified_seconds: u64,
    pub(crate) modified_nanos: u32,
}

pub(crate) fn local_file_stamp(path: Option<&str>) -> Result<Option<LocalFileStamp>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to inspect local place file {path}"));
        }
    };
    let modified = metadata
        .modified()
        .with_context(|| format!("Failed to read local place timestamp for {path}"))?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(Some(LocalFileStamp {
        length: metadata.len(),
        modified_seconds: modified.as_secs(),
        modified_nanos: modified.subsec_nanos(),
    }))
}

impl PairIdentity {
    pub(crate) fn from_context(context: &BoundContext, bridge: &BridgeServer) -> Result<Self> {
        let published = context.game_id.is_some_and(|value| value > 0)
            && context.place_id.is_some_and(|value| value > 0);
        Ok(Self {
            experience: canonical_string(Path::new(&context.experience))?,
            project: canonical_string(Path::new(&context.root))?,
            fingerprint: context.fingerprint.clone(),
            game_id: context.game_id.filter(|value| *value > 0),
            place_id: context.place_id.filter(|value| *value > 0),
            local_file: if published {
                None
            } else {
                let open = (context.runtime_id.as_deref())
                    .and_then(|runtime_id| local_place_path_for_runtime(bridge, runtime_id));
                let file = match open {
                    Some(file) => Some(file),
                    None => saved_local_file_for_context(context)?,
                };
                file.map(|path| canonical_string(&path)).transpose()?
            },
        })
    }

    pub(crate) fn pair_key(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.experience.as_bytes());
        hash.update([0]);
        hash.update(self.project.as_bytes());
        hash.update([0]);
        hash.update(self.game_id.unwrap_or_default().to_le_bytes());
        hash.update(self.place_id.unwrap_or_default().to_le_bytes());
        if let Some(local_file) = &self.local_file {
            hash.update([0]);
            hash.update(local_file.as_bytes());
        }
        crate::system::files::hex(&hash.finalize())
    }

    pub(super) fn target(&self) -> StudioReopenTarget {
        StudioReopenTarget {
            file: self.local_file.as_ref().map(PathBuf::from),
            game_id: self.game_id,
            place_id: self.place_id,
        }
    }

    pub(crate) fn same_pair(&self, other: &Self) -> bool {
        self.experience == other.experience
            && self.project == other.project
            && self.game_id == other.game_id
            && self.place_id == other.place_id
            && self.local_file == other.local_file
    }

    pub(crate) fn target_key(&self) -> String {
        match (self.game_id, self.place_id) {
            (Some(game_id), Some(place_id)) => format!("published:{game_id}:{place_id}"),
            _ => self.local_file.as_ref().map_or_else(
                || format!("local-unresolved:{}", self.project),
                |path| format!("local-file:{path}"),
            ),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RecoveryHead {
    pub(crate) editor_before: String,
    pub(crate) studio_before: String,
    pub(crate) intended: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StudioCheckpoint {
    pub(crate) runtime_id: String,
    pub(crate) change_tracker_version: u64,
    pub(crate) seq: u64,
    pub(crate) service_generations: BTreeMap<String, u64>,
}

pub(crate) fn checkpoint_generations(state: &Value) -> Option<&Map<String, Value>> {
    state["checkpointGenerations"]
        .as_object()
        .or_else(|| state["serviceGenerations"].as_object())
}

impl StudioCheckpoint {
    pub(crate) fn from_state(context: &BoundContext, state: &Value) -> Option<Self> {
        let services = sync_services();
        if state["tracking"].as_bool() != Some(true)
            || state["trackedServices"].as_u64() != u64::try_from(services.len()).ok()
            || !state["dirtyServices"].as_array().is_some_and(Vec::is_empty)
            || !state["fullSyncServices"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return None;
        }
        let runtime_id = state["runtimeId"].as_str()?;
        if context.runtime_id.as_deref() != Some(runtime_id) {
            return None;
        }
        let generations = checkpoint_generations(state)?;
        if generations.len() != services.len() {
            return None;
        }
        let service_generations = services
            .into_iter()
            .map(|service| Some((service.clone(), generations.get(&service)?.as_u64()?)))
            .collect::<Option<_>>()?;
        Some(Self {
            runtime_id: runtime_id.to_string(),
            change_tracker_version: state["changeTrackerVersion"].as_u64()?,
            seq: state["seq"].as_u64()?,
            service_generations,
        })
    }

    pub(crate) fn matches_state(&self, context: &BoundContext, state: &Value) -> bool {
        Self::from_state(context, state).as_ref() == Some(self)
    }

    pub(crate) fn changed_services(
        &self,
        context: &BoundContext,
        state: &Value,
    ) -> Option<Vec<String>> {
        let services = sync_services();
        if state["tracking"].as_bool() != Some(true)
            || state["trackedServices"].as_u64() != u64::try_from(services.len()).ok()
            || state["runtimeId"].as_str()? != self.runtime_id
            || context.runtime_id.as_deref() != Some(self.runtime_id.as_str())
            || state["changeTrackerVersion"].as_u64()? != self.change_tracker_version
            || state["seq"].as_u64()? < self.seq
            || state["referencePathsMayChange"].as_bool() == Some(true)
        {
            return None;
        }
        let generations = checkpoint_generations(state)?;
        if generations.len() != services.len() {
            return None;
        }
        let allowed = services.iter().map(String::as_str).collect::<HashSet<_>>();
        let mut changed = BTreeSet::new();
        for key in ["dirtyServices", "fullSyncServices"] {
            for service in state[key].as_array()?.iter().map(Value::as_str) {
                let service = service?;
                if !allowed.contains(service) {
                    return None;
                }
                changed.insert(service.to_string());
            }
        }
        for service in &services {
            let current = generations.get(service)?.as_u64()?;
            if self.service_generations.get(service) != Some(&current) {
                changed.insert(service.clone());
            }
        }
        if state["seq"].as_u64()? != self.seq && changed.is_empty() {
            return None;
        }
        Some(changed.into_iter().collect())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PairRecord {
    pub(crate) version: u8,
    pub(crate) identity: PairIdentity,
    pub(crate) mode: PairMode,
    pub(crate) conflict_preference: ConflictPreference,
    pub(crate) runtime_settings: Map<String, Value>,
    #[serde(default)]
    pub(crate) baseline: Option<StoredSnapshot>,
    #[serde(default)]
    pub(crate) head: Option<RecoveryHead>,
    #[serde(default, with = "stored")]
    pub(crate) conflicts: Arc<Vec<Conflict>>,
    #[serde(default)]
    pub(crate) resolution_required: bool,
    #[serde(default)]
    pub(crate) last_runtime_id: Option<String>,
    /// The place file as an older Renium saw it. Nothing reads these; the
    /// fields after them are found by their position.
    #[serde(default)]
    pub(crate) local_file_stamp: Option<LocalFileStamp>,
    #[serde(default)]
    pub(crate) local_file_digest: Option<String>,
    #[serde(default)]
    pub(crate) studio_checkpoint: Option<StudioCheckpoint>,
    /// What verify mode found different, path by path (`push:` / `pull:`).
    #[serde(default)]
    pub(crate) differences: Vec<String>,
    /// Whether Studio holds what no file of the project can say, which only a
    /// comparison of both sides whole tells.
    #[serde(default)]
    pub(crate) studio_differs: bool,
}

impl PairRecord {
    /// The state of Studio in which it holds the last sync and nothing else.
    pub(crate) fn synced_checkpoint(&self) -> Option<&StudioCheckpoint> {
        (self.studio_checkpoint.as_ref()).filter(|_| !self.studio_differs)
    }

    /// Whether conflicts or verify differences wait for a decision; writes
    /// hold until they are settled.
    pub(crate) fn has_open_review(&self) -> bool {
        !self.conflicts.is_empty() || !self.differences.is_empty()
    }

    pub(crate) fn clear_review(&mut self) {
        self.conflicts = Arc::default();
        self.differences.clear();
    }

    /// Whether the push or pull that `settle` records decided the last of an
    /// open review, after which both sides wait for a whole comparison.
    pub(crate) fn settle_review(&mut self, settle: impl FnOnce(&mut Self)) -> bool {
        let open = self.has_open_review();
        settle(self);
        let settled = open && !self.has_open_review();
        self.resolution_required &= !settled;
        settled
    }

    /// Brings a record that kept conflicts as sentences to this version:
    /// verify mode's difference lines go back to `differences`, and every
    /// other sentence stays a conflict no side can be chosen for, so the
    /// writes it held stay held until the next comparison.
    pub(super) fn upgrade(&mut self) {
        if self.version != SENTENCE_CONFLICTS_RECORD_VERSION {
            return;
        }
        let (differences, conflicts) =
            self.conflicts
                .iter()
                .cloned()
                .partition::<Vec<_>, _>(|conflict| {
                    conflict.path.is_empty() && is_difference_line(&conflict.detail)
                });
        self.differences = differences
            .into_iter()
            .map(|conflict| conflict.detail)
            .collect();
        self.conflicts = Arc::new(conflicts);
        self.version = RECORD_VERSION;
    }
}

pub(crate) fn saved_pair_identities(root: &Path, experience: &Path) -> Result<Vec<PairIdentity>> {
    let record_dir = root.join(".renium").join(RECORD_DIR);
    let entries = match fs::read_dir(&record_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to inspect {}", record_dir.display()));
        }
    };
    let project = canonical_string(root)?;
    let experience = canonical_string(experience)?;
    let mut identities = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            != Some("rmp")
        {
            continue;
        }
        let Some(bytes) = unless_gone(fs::read(entry.path()))? else {
            continue;
        };
        let Ok(record) = rmp_serde::from_slice::<PairRecord>(&bytes) else {
            continue;
        };
        if !matches!(
            record.version,
            RECORD_VERSION | SENTENCE_CONFLICTS_RECORD_VERSION
        ) || record.identity.project != project
            || record.identity.experience != experience
        {
            continue;
        }
        identities.push(record.identity);
    }
    Ok(identities)
}

pub(crate) fn saved_studio_target_for_root(
    root: &Path,
    experience: &Path,
) -> Result<Option<StudioReopenTarget>> {
    let mut targets = Vec::new();
    for identity in saved_pair_identities(root, experience)? {
        let mut target = identity.target();
        target.file = target.file.filter(|path| path.is_file());
        if target.names_a_place() && !targets.contains(&target) {
            targets.push(target);
        }
    }
    Ok((targets.len() == 1).then(|| targets.pop().unwrap()))
}

pub(crate) fn saved_local_file_for_context(context: &BoundContext) -> Result<Option<PathBuf>> {
    let files = saved_pair_identities(Path::new(&context.root), Path::new(&context.experience))?
        .into_iter()
        .filter_map(|identity| identity.local_file.map(PathBuf::from))
        .filter(|file| file.is_file())
        .collect::<HashSet<_>>();
    if files.len() > 1 {
        bail!(
            "More than one local Studio file is paired with this project; pass the file to rbx ro"
        );
    }
    Ok(files.into_iter().next())
}

pub(crate) fn canonical_string(path: &Path) -> Result<String> {
    let found = canonical_path(path).with_context(|| format!("Cannot find {}", path.display()))?;
    Ok(found.to_string_lossy().into_owned())
}

pub(crate) fn record_path(context: &BoundContext, key: &str) -> PathBuf {
    Path::new(&context.root)
        .join(".renium")
        .join(RECORD_DIR)
        .join(format!("{key}.rmp"))
}

pub(crate) fn load_record(context: &BoundContext, key: &str) -> Result<Option<PairRecord>> {
    let record = read_record(context, key)?;
    if let Some(record) = &record {
        super::open_place::follow_save(context, key, record)?;
    }
    Ok(record)
}

/// The record read or written last, with the bytes that say it.
static LAST_RECORD: Mutex<Option<(FileBytes, PairRecord)>> = Mutex::new(None);

pub(super) fn read_record(context: &BoundContext, key: &str) -> Result<Option<PairRecord>> {
    let path = record_path(context, key);
    let bytes = match contents::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to read {}", path.display()));
        }
    };
    let last = LAST_RECORD.lock_recover();
    let known = last.as_ref().filter(|(read, _)| *read == bytes);
    let known = known.map(|(_, record)| record.clone());
    drop(last);
    let mut record = match known {
        Some(record) => record,
        None => {
            let mut record: PairRecord = rmp_serde::from_slice(&bytes)
                .with_context(|| format!("Failed to decode {}", path.display()))?;
            record.upgrade();
            *LAST_RECORD.lock_recover() = Some((bytes, record.clone()));
            record
        }
    };
    if let Some(baseline) = record.baseline.as_mut()
        && baseline.migrate_store_paths(Path::new(&context.root))?
    {
        record.studio_checkpoint = None;
        write_record(context, key, &record)?;
    }
    if let Some(baseline) = record.baseline.as_ref()
        && !baseline.packs_present(Path::new(&context.root), key)
    {
        log_global(
            1,
            format_args!(
                "[renium] reconciliation baseline packs are missing for {key}; the next pairing rebuilds the baseline"
            ),
        );
        record.baseline = None;
        record.studio_checkpoint = None;
        write_record(context, key, &record)?;
    }
    Ok(Some(record))
}

pub(super) fn write_full_record(
    context: &BoundContext,
    key: &str,
    record: &PairRecord,
    synced: &[PathBuf],
) -> Result<()> {
    write_record(context, key, record)?;
    settle_aside(Path::new(&context.root), key, synced, false)?;
    let path = pull_state_path(Path::new(&context.root), key);
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn write_record(context: &BoundContext, key: &str, record: &PairRecord) -> Result<()> {
    let path = record_path(context, key);
    let encoded = rmp_serde::to_vec(record).context("Failed to encode reconciliation state")?;
    let encoded = FileBytes::from(encoded);
    if !contents::holds(&path, &encoded).unwrap_or(false) {
        atomic_write_file(&path, &encoded)?;
    }
    // Conflicts are not written with all they say.
    if record.conflicts.is_empty() {
        *LAST_RECORD.lock_recover() = Some((encoded, record.clone()));
    }
    if let Some(baseline) = &record.baseline {
        let _ = baseline.prune(Path::new(&context.root), key);
    } else {
        let _ = StoredSnapshot::clear(Path::new(&context.root), key);
    }
    Ok(())
}
