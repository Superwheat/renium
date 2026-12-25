use super::*;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SnapshotEntry {
    Directory,
    File(Vec<u8>),
    Symlink { target: PathBuf, directory: bool },
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectSnapshot {
    pub(crate) entries: BTreeMap<PathBuf, SnapshotEntry>,
}

/// Paths inside any of a set of scopes. Looking up each ancestor keeps a push
/// that names every file linear instead of scanning all scopes per path.
pub(crate) struct ScopeSet(HashSet<PathBuf>);

impl ScopeSet {
    pub(crate) fn new<'a>(scopes: impl IntoIterator<Item = &'a PathBuf>) -> Self {
        Self(scopes.into_iter().cloned().collect())
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        path.ancestors().any(|ancestor| self.0.contains(ancestor))
    }
}

/// How long the native helper observes attributes for a proof on Windows: it
/// refuses a longer lifetime, and a proof ends with its observer.
pub(crate) const NATIVE_RELAY_LIFETIME: Duration = Duration::from_secs(120);

/// A baseline on a native observer ends this long before the observer, so
/// Studio stops the tracking it kept for the baseline before the observer's
/// end would hand every instance to local listeners.
const NATIVE_RELAY_MARGIN: Duration = Duration::from_secs(5);

/// How long a baseline whose observer has no end lasts unused. Its proof does not
/// age; the limit only ends the tracking Studio keeps for a daemon that may
/// have gone, and each use renews it.
pub(crate) const BASELINE_IDLE: Duration = Duration::from_secs(30 * 60);

/// The native attribute observer a proof stands on.
pub(crate) struct NativeRelay {
    _guard: crate::studio::native::serializer::AttributeGuard,
    /// When the baseline on it ends. On macOS the observer lasts as long as
    /// its guard, so the baseline ends as one on local observation does.
    pub(crate) ends: Option<Instant>,
}

impl NativeRelay {
    /// An observer the helper started after `armed`.
    pub(crate) fn armed(
        guard: crate::studio::native::serializer::AttributeGuard,
        armed: Instant,
    ) -> Self {
        Self {
            _guard: guard,
            ends: cfg!(windows).then(|| armed + NATIVE_RELAY_LIFETIME - NATIVE_RELAY_MARGIN),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StructuralPathChange {
    WholeService,
    Children {
        parent: Vec<String>,
        child_names: Option<BTreeSet<String>>,
    },
}

impl StructuralPathChange {
    fn whole() -> Vec<Self> {
        vec![Self::WholeService]
    }

    pub(crate) fn matches_ref_path(&self, service: &str, segments: &[String]) -> bool {
        if segments.first().map(String::as_str) != Some(service) {
            return false;
        }
        match self {
            Self::WholeService => true,
            Self::Children {
                parent,
                child_names,
            } => {
                segments.len() > parent.len()
                    && segments.starts_with(parent)
                    && (child_names.as_ref())
                        .is_none_or(|names| names.contains(&segments[parent.len()]))
            }
        }
    }

    fn append_needles(&self, service: &str, needles: &mut Vec<Vec<String>>) {
        match self {
            Self::Children {
                parent,
                child_names: Some(names),
            } if !parent.is_empty() && !names.is_empty() && names.len() <= 64 => {
                let below = |name| [parent.as_slice(), std::slice::from_ref(name)].concat();
                needles.extend(names.iter().map(below));
            }
            Self::Children { parent, .. } if !parent.is_empty() => needles.push(parent.clone()),
            _ => needles.push(vec![service.to_string()]),
        }
    }
}

pub(crate) type StructuralChanges = BTreeMap<String, Vec<StructuralPathChange>>;

#[derive(Clone)]
pub(crate) struct PushedFromPull {
    pub(crate) sourcemap: SourcemapState,
    pub(crate) services: BTreeSet<String>,
    pub(crate) paths_moved: BTreeSet<String>,
    pub(crate) structural: StructuralChanges,
}

pub(crate) struct VerifiedFullPush {
    pub(crate) connections: Vec<usize>,
    pub(crate) input: Value,
    pub(crate) project: ProjectSnapshot,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) proof: Value,
    pub(crate) expires: Instant,
    /// Where the files are what a pull writes from Studio, the sourcemap as
    /// the last pull on them left it: a pull answered from the baseline
    /// writes the services it does not capture into the sourcemap as the
    /// file holds them. A whole push leaves the files only what a push
    /// sends: it sends no Game Settings and not the viewport's camera, so
    /// Studio may hold other values there, unless a settlement published
    /// them from its readback. A push of chosen paths keeps the sourcemap
    /// only where it changed script sources alone, each held by Studio with
    /// its file's final line break.
    pub(crate) sourcemap: Option<Box<SourcemapState>>,
    pub(crate) pushed_from_pull: Option<Box<PushedFromPull>>,
    pub(crate) left: LeftAlone,
    pub(crate) relay: Option<NativeRelay>,
}

/// Studio's own changes that a push left alone, for the next push while
/// Studio holds the same.
#[derive(Clone, Default)]
pub(crate) struct LeftAlone {
    /// The files with these changes.
    pub(crate) changed: HashSet<PathBuf>,
    /// What the files held wherever Studio's copy is not the same to the byte.
    pub(crate) files: BTreeMap<PathBuf, Option<SnapshotEntry>>,
    /// What tells these changes (`own_changes`).
    pub(crate) told: BTreeMap<PathBuf, String>,
}

impl LeftAlone {
    pub(crate) fn of(
        files: &ProjectSnapshot,
        studio: &ProjectSnapshot,
        changed: HashSet<PathBuf>,
    ) -> Self {
        let paths = project_replacement_paths(files, studio).into_iter();
        let files = paths
            .filter(|path| files.entries.get(path) != studio.entries.get(path))
            .map(|path| (path.clone(), files.entries.get(&path).cloned()))
            .collect();
        Self {
            changed,
            files,
            ..Default::default()
        }
    }

    /// Whether `project` still leaves all of it alone: nothing moved in the
    /// files of its services, so a push has no more to say there than before.
    pub(super) fn stands(
        &self,
        context: &BoundContext,
        (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    ) -> bool {
        let mut moved = project_replacement_paths(project, studio);
        moved.retain(|path| match self.files.get(path) {
            Some(entry) => entry.as_ref() != project.entries.get(path),
            None => project.entries.get(path) != studio.entries.get(path),
        });
        let services = services_for_snapshot_paths(context, &self.changed);
        let moved = services_for_snapshot_paths(context, &moved);
        !moved.iter().any(|service| services.contains(service))
    }

    /// What Studio holds once it took what the files did since: they are
    /// `files` now, of which `stores` changed, and `studio` is what it held for
    /// the ones before.
    pub(super) fn follow(
        &mut self,
        studio: &ProjectSnapshot,
        (mut files, stores): (ProjectSnapshot, StoreSides),
    ) -> Result<ProjectSnapshot> {
        for (path, was) in &mut self.files {
            let now = files.entries.get(path).cloned();
            let held = studio.entries.get(path);
            let held = match (held, stores.get(path)) {
                _ if now == *was => held.cloned(),
                (Some(SnapshotEntry::File(held)), Some(sides)) => {
                    Some(SnapshotEntry::File(studio_store_after(held, sides)?))
                }
                _ if self.changed.contains(path) => {
                    bail!("{}: Studio has changes of its own there", path.display())
                }
                _ => now.clone(),
            };
            *was = now;
            match held {
                Some(held) => files.entries.insert(path.clone(), held),
                None => files.entries.remove(path),
            };
        }
        self.files
            .retain(|path, file| file.as_ref() != files.entries.get(path));
        self.changed.retain(|path| self.files.contains_key(path));
        self.told.retain(|path, _| self.files.contains_key(path));
        Ok(files)
    }

    /// `project` with what Studio holds of its own.
    pub(super) fn taken_into(
        &self,
        project: &ProjectSnapshot,
        studio: &ProjectSnapshot,
    ) -> ProjectSnapshot {
        let mut project = project.clone();
        for path in &self.changed {
            match studio.entries.get(path) {
                Some(entry) => project.entries.insert(path.clone(), entry.clone()),
                None => project.entries.remove(path),
            };
        }
        project
    }
}

impl VerifiedFullPush {
    pub(crate) fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }

    /// A baseline used again lasts as long as a new one on its observer.
    pub(crate) fn renew(&mut self) {
        self.expires = baseline_expiry(self.relay.as_ref());
    }

    /// Whether the files say nothing that a push would send: `held` tells
    /// whether they are a project, which is the one Studio holds, with what
    /// the push before left alone unless this one `replaces` it.
    pub(super) fn says_nothing_new(
        &mut self,
        replaces: bool,
        held: impl FnOnce(&ProjectSnapshot) -> Result<bool>,
    ) -> Result<bool> {
        if replaces {
            return held(&self.project);
        }
        self.exchange_left();
        let same = held(&self.project);
        self.exchange_left();
        same
    }

    /// Has `project` be what the files held, and `left` what Studio does in
    /// place of it, or the other way round.
    pub(super) fn exchange_left(&mut self) {
        for (path, entry) in &mut self.left.files {
            *entry = match entry.take() {
                Some(entry) => self.project.entries.insert(path.clone(), entry),
                None => self.project.entries.remove(path),
            };
        }
    }
}

pub(crate) fn baseline_expiry(relay: Option<&NativeRelay>) -> Instant {
    relay
        .and_then(|relay| relay.ends)
        .unwrap_or_else(|| Instant::now() + BASELINE_IDLE)
}

pub(crate) type VerifiedFullPushCache = Arc<Mutex<HashMap<String, VerifiedFullPush>>>;

pub(crate) fn full_push_cache_input(
    args: &PushEditorChangesArgs,
    services: &[String],
) -> Result<Value> {
    let loaded = config::try_load_project(None, Some(&args.project.project_root))?;
    let links = crate::project::package_links::link_cache_fingerprint(
        &args.project.project_root,
        &args.project.src_root,
        args.link_cache_dir.as_deref(),
        args.override_packages,
    )?;
    Ok(json!({
        "root": args.project.project_root, "source": args.project.src_root, "services": services,
        "paths": args.paths, "changedPaths": args.changed_paths, "changedPathFiles": args.changed_paths_files,
        "ids": args.target_settings_ids, "properties": args.target_properties,
        "upsert": args.upsert_instances_only,
        "linkCache": args.link_cache_dir, "overridePackages": args.override_packages,
        "links": links,
        "configuration": loaded.as_ref().map(|loaded| &loaded.project),
    }))
}

/// The input of a whole push of the project `args` reads: a pull and a push
/// of chosen paths keep and use the baseline of `rbx ps`.
pub(crate) fn plain_push_input(args: &PushEditorChangesArgs) -> Result<Value> {
    let mut plain = PushEditorChangesArgs::new(args.project.clone(), args.bridge.clone());
    plain.link_cache_dir.clone_from(&args.link_cache_dir);
    plain.override_packages = args.override_packages;
    full_push_cache_input(&plain, &sync_services())
}

pub(crate) struct VerifiedFullPushCandidate {
    pub(crate) cached: VerifiedFullPush,
    pub(crate) files_unchanged: bool,
}

/// A baseline while a thread has its files follow what Studio took: the
/// requests that need the files alone wait for it.
pub(super) struct FollowedBaseline {
    pub(super) held: VerifiedFullPush,
    /// Gives the baseline with its files, or nothing where they are not known.
    pub(super) files: Option<std::thread::JoinHandle<Option<VerifiedFullPush>>>,
}

impl FollowedBaseline {
    fn with_files(self) -> Option<VerifiedFullPush> {
        let Some(files) = self.files else {
            return Some(self.held);
        };
        let files = files.join().ok()??;
        Some(VerifiedFullPush {
            project: files.project,
            sourcemap: files.sourcemap,
            pushed_from_pull: files.pushed_from_pull,
            left: files.left,
            ..self.held
        })
    }

    /// Holds it for the requests after, as `keep_baseline` does.
    pub(super) fn keep(self, bridge: &BridgeServer, runtime: &str, after: &str) {
        if self.files.is_none() {
            return keep_baseline(bridge, runtime, self.held, after);
        }
        let key = (bridge as *const BridgeServer as usize, runtime.to_string());
        PENDING_TARGETED_BASELINES.lock_recover().insert(key, self);
    }
}

type PendingBaselines = HashMap<(usize, String), FollowedBaseline>;

static PENDING_TARGETED_BASELINES: std::sync::LazyLock<Mutex<PendingBaselines>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn take_pending(bridge: &BridgeServer, runtime: &str) -> Option<FollowedBaseline> {
    let key = (bridge as *const BridgeServer as usize, runtime.to_string());
    PENDING_TARGETED_BASELINES.lock_recover().remove(&key)
}

pub(super) fn join_pending_targeted_baseline(bridge: &BridgeServer, runtime: &str) {
    if let Some(entry) = take_pending(bridge, runtime).and_then(FollowedBaseline::with_files) {
        let mut pushes = bridge.verified_full_pushes.lock_recover();
        pushes.entry(runtime.to_string()).or_insert(entry);
    }
}

pub(super) fn pull_state_path(root: &Path, key: &str) -> PathBuf {
    root.join(".renium")
        .join(RECORD_DIR)
        .join(format!("{key}.pull.rmp"))
}

pub(super) fn saved_synced_files(root: &Path, key: &str) -> Result<Option<SyncedFiles>> {
    let path = pull_state_path(root, key);
    super::common_state::wait_until_settled(&path);
    SyncedFiles::read(path)
}

/// The last sync of a project with a Studio, which says what the open place
/// holds where nothing can read it.
#[derive(Clone)]
pub(crate) struct LastSync {
    /// Where its state is kept.
    pub(crate) state: PathBuf,
    /// The file the Studio has open.
    pub(crate) place: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
}

impl LastSync {
    pub(crate) fn with(state: PathBuf, bridge: &BridgeServer) -> Self {
        let studio = crate::editor::review::studio_pid_for_bridge(bridge).ok();
        let place = move || crate::editor::review::local_place_path_for_pid(studio?);
        Self {
            state,
            place: Arc::new(place),
        }
    }

    /// What the place file holds of `service` itself, where it was saved
    /// after the sync.
    pub(crate) fn saved_root(&self, service: &str) -> Option<Map<String, Value>> {
        let place = (self.place)().filter(|place| saved_since(&self.state, place))?;
        let roots = crate::studio::native::editor::saved_service_roots(&place).ok()?;
        roots.get(service).cloned()
    }
}

pub(crate) fn pair_state(context: &BoundContext, bridge: &BridgeServer) -> Result<LastSync> {
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let state = pull_state_path(Path::new(&context.root), &key);
    Ok(LastSync::with(state, bridge))
}

/// Whether `place` was saved after the last sync whose state is at `state`.
fn saved_since(state: &Path, place: &Path) -> bool {
    let changed = |file: &Path| fs::metadata(file).and_then(|file| file.modified()).ok();
    changed(place)
        > changed(state).or_else(|| changed(&state.with_extension("").with_extension("rmp")))
}

/// What the root of `service` held at the last sync whose state is at `state`,
/// unless `place` was saved after it.
pub(crate) fn last_synced_root(
    state: &Path,
    place: Option<&Path>,
    service: &str,
) -> Option<Map<String, Value>> {
    if place.is_some_and(|place| saved_since(state, place)) {
        return None;
    }
    let store = last_synced_store(state, service)?;
    crate::settings::bytecode::property_edit::root_properties(&store).ok()
}

/// The store of `service` as Studio held it at the last sync, whose state is
/// at `state`.
pub(crate) fn last_synced_store(state: &Path, service: &str) -> Option<Vec<u8>> {
    let key = state.file_name()?.to_str()?.strip_suffix(".pull.rmp")?;
    let root = state.ancestors().nth(3)?;
    let files = saved_synced_files(root, key).ok()?.or_else(|| {
        let record = fs::read(state.with_file_name(format!("{key}.rmp"))).ok()?;
        super::open_place::recorded_sync(root, key, &rmp_serde::from_slice(&record).ok()?)
    })?;
    let holds_service = |path: &&PathBuf| {
        crate::snapshot::export::is_store_path(path)
            && crate::project::storage::store_target(path).is_some_and(|target| target == [service])
    };
    let store = files.kept(files.hashes.keys().find(holds_service)?)?;
    KnownUnkept::taken(&files, service, store).ok()
}

pub(crate) fn place_state_path(root: &Path, place: &Path) -> Result<PathBuf> {
    let place = canonical_string(place)?;
    Ok(pull_state_path(
        root,
        &crate::system::files::sha256_hex(place.as_bytes()),
    ))
}

/// Remembers what importing `place` left in the files, for `import_guard`
/// and for a Studio that opens the place.
pub(crate) fn remember_import(
    root: &Path,
    place: &Path,
    scopes: &[PathBuf],
    files: &BTreeMap<PathBuf, PublishEntryState>,
) -> Result<()> {
    super::open_place::remember_place(root, place, scopes, files)?;
    let path = pull_state_path(root, "import");
    let state = SyncedFiles::read(path.clone())?.unwrap_or(SyncedFiles {
        path,
        ..Default::default()
    });
    state
        .remember(scopes, &[], files, BTreeMap::new())
        .map(drop)
}

/// Tells the files that hold what an import or a sync of the project left in
/// them from those changed since.
pub(crate) fn import_guard(root: &Path) -> Result<PullGuard> {
    let mut states = Vec::new();
    for entry in WalkDir::new(root.join(".renium").join(RECORD_DIR)).max_depth(1) {
        let Ok(path) = entry.map(walkdir::DirEntry::into_path) else {
            break;
        };
        if path.to_string_lossy().ends_with(".pull.rmp") {
            states.extend(SyncedFiles::read(path)?.map(|files| files.hashes));
        } else if path.extension().is_some_and(|extension| extension == "rmp")
            && let Some(bytes) = unless_gone(fs::read(&path))?
            && let Ok(record) = rmp_serde::from_slice::<PairRecord>(&bytes)
            && let Some(baseline) = record.baseline
        {
            states.push(Arc::new(baseline.file_digests(|_| true).collect()));
        }
    }
    Ok(PullGuard::new(move |path, state| {
        let digest = publish_digest(state);
        digest.is_none() && states.is_empty()
            || (states.iter()).any(|files| files.get(path).map(String::as_str) == digest)
    }))
}

/// What the latest sync of the project left, with whichever place that was.
/// What a place file holds counts only where there was no sync.
pub(super) fn latest_sync(root: &Path) -> Result<Option<SyncedFiles>> {
    let states = fs::read_dir(root.join(".renium").join(RECORD_DIR));
    let latest = (states.into_iter().flatten().flatten())
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "rmp"))
        .max_by_key(|entry| {
            let of_place = entry
                .path()
                .with_extension("")
                .with_extension("open")
                .exists();
            (
                !of_place,
                entry.metadata().and_then(|state| state.modified()).ok(),
            )
        });
    let Some(name) = latest.map(|state| state.file_name().to_string_lossy().into_owned()) else {
        return Ok(None);
    };
    let key = name.split('.').next().unwrap_or_default();
    if let Some(files) = saved_synced_files(root, key)? {
        return Ok(Some(files));
    }
    // A push that settles the pair meanwhile leaves its record alone.
    let record = root.join(".renium").join(RECORD_DIR);
    let record = unless_gone(fs::read(record.join(format!("{key}.rmp"))))?;
    let record = record.and_then(|record| rmp_serde::from_slice::<PairRecord>(&record).ok());
    Ok(record.and_then(|record| super::open_place::recorded_sync(root, key, &record)))
}

pub(crate) fn synced_files(context: &BoundContext, bridge: &BridgeServer) -> Result<SyncedFiles> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let last = super::open_place::follow_place(context, bridge, &identity)?;
    Ok(last.unwrap_or_else(|| SyncedFiles {
        path: pull_state_path(Path::new(&context.root), &identity.pair_key()),
        ..Default::default()
    }))
}

/// What the copy of the last Live Sync holds at `paths`.
pub(crate) fn recorded_files(state: &Path, paths: &[PathBuf]) -> Option<ProjectSnapshot> {
    let key = state.file_name()?.to_str()?.strip_suffix(".pull.rmp")?;
    let record = fs::read(state.with_file_name(format!("{key}.rmp"))).ok()?;
    rmp_serde::from_slice::<PairRecord>(&record)
        .ok()?
        .baseline?
        .load_scopes(state.ancestors().nth(3)?, key, paths)
        .ok()
}

pub(super) fn remember_pushed(
    context: &BoundContext,
    bridge: &BridgeServer,
    paths: &[PathBuf],
    project: &ProjectSnapshot,
) -> Result<()> {
    remember_sent(context, bridge, paths, &[], project)
}

pub(super) fn remember_sent(
    context: &BoundContext,
    bridge: &BridgeServer,
    paths: &[PathBuf],
    unsent: &[PathBuf],
    project: &ProjectSnapshot,
) -> Result<()> {
    let digests = file_digests(project).into_iter();
    synced_files(context, bridge)?
        .advance(paths, unsent, digests, BTreeMap::new())
        .map(drop)
}

pub(super) fn file_digests(project: &ProjectSnapshot) -> Vec<(PathBuf, String)> {
    (project.entries.par_iter())
        .filter_map(|(path, entry)| match entry {
            SnapshotEntry::File(bytes) => {
                Some((path.clone(), crate::system::files::sha256_hex(bytes)))
            }
            SnapshotEntry::Symlink { .. } => Some((path.clone(), "link".into())),
            SnapshotEntry::Directory => None,
        })
        .collect()
}

/// Takes the runtime's baseline when it still applies to a push of `input`.
pub(crate) fn take_baseline(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<VerifiedFullPush> {
    take_followed_baseline(context, bridge, input)?.with_files()
}

/// `take_baseline` for a request that needs none of the files.
pub(super) fn take_followed_baseline(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<FollowedBaseline> {
    let runtime = context.runtime_id.as_deref()?;
    let pending = take_pending(bridge, runtime);
    // Take ownership before any RPC or native cleanup: another place must not
    // wait behind this place's verification or an expired observer's teardown.
    let held = bridge.verified_full_pushes.lock_recover().remove(runtime);
    let held = held.map(|held| FollowedBaseline { held, files: None });
    let followed = held.or(pending)?;
    let cached = &followed.held;
    let invalidated_by = if cached.expired() {
        Some("proof expired")
    } else if cached.connections != bridge.runtime_connection_signature(runtime) {
        Some("Studio connection changed")
    } else if cached.input != *input {
        Some("push configuration changed")
    } else {
        None
    };
    if let Some(reason) = invalidated_by {
        log_global(5, format_args!("[renium] full push cache miss: {reason}"));
        return None;
    }
    Some(followed)
}

// The retained proof says Studio still equals the files of the last verified
// push. Those files are then a complete baseline: an unchanged tree needs no
// push at all, and a changed tree needs only a file diff instead of a fresh
// Studio capture.
pub(crate) fn take_verified_full_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    args: &PushEditorChangesArgs,
) -> Result<Option<VerifiedFullPushCandidate>> {
    let input = full_push_cache_input(args, services)?;
    let Some(mut cached) = take_baseline(context, bridge, &input) else {
        return Ok(None);
    };
    let paths = std::mem::take(&mut cached.paths);
    let files_unchanged = cached.says_nothing_new(args.replace_studio, |project| {
        snapshot_matches_disk(&args.project.project_root, &paths, project)
    });
    cached.paths = paths;
    let files_unchanged = files_unchanged?;
    Ok(Some(VerifiedFullPushCandidate {
        cached,
        files_unchanged,
    }))
}

pub(crate) fn verified_full_push_proof_matches(
    context: &BoundContext,
    bridge: &BridgeServer,
    proof: &Value,
) -> Result<bool> {
    verified_full_push_proof_matches_with_options(context, bridge, proof, false, None)
}

/// Whether Studio still holds the proof of a baseline. It then keeps the
/// tracking of the baseline until `VerifiedFullPush::renew` ends it.
pub(crate) fn held_proof_matches(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &VerifiedFullPush,
) -> Result<bool> {
    let retain = baseline_expiry(held.relay.as_ref()).saturating_duration_since(Instant::now());
    verified_full_push_proof_matches_with_options(context, bridge, &held.proof, false, Some(retain))
}

pub(crate) fn verified_full_push_proof_matches_with_options(
    context: &BoundContext,
    bridge: &BridgeServer,
    proof: &Value,
    defer_terrain_proof: bool,
    retain: Option<Duration>,
) -> Result<bool> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    pin_edit_runtime(context, bridge)?;
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "start": false,
            "verifyPushProof": proof,
            "deferTerrainProof": defer_terrain_proof,
            "retainSeconds": retain.map(|retain| retain.as_secs()),
        }),
        BridgeTarget::Edit,
        runtime,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    if state["pushProofMatches"] == true {
        return Ok(true);
    }
    log_global(
        5,
        format_args!(
            "[renium] full push cache miss: {}",
            state["pushProofMismatch"]
                .as_str()
                .unwrap_or("Studio proof unavailable")
        ),
    );
    Ok(false)
}

pub(crate) fn capture_push_proof(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
) -> Result<Option<Value>> {
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "start": false, "capturePushProof": true }),
        BridgeTarget::Edit,
        &guard.runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    Ok(state
        .get("verifiedPushProof")
        .filter(|value| !value.is_null())
        .cloned())
}

pub(crate) fn capture_push_proof_for_settlement(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
) -> Result<Option<Value>> {
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "start": false, "capturePushProof": true, "keepForSettlement": true }),
        BridgeTarget::Edit,
        &guard.runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    Ok(state
        .get("verifiedPushProof")
        .filter(|value| !value.is_null())
        .cloned())
}

/// Holds `entry` as the runtime's baseline, dropping expired ones and the
/// oldest past eight.
pub(crate) fn keep_baseline(
    bridge: &BridgeServer,
    runtime: &str,
    entry: VerifiedFullPush,
    after: &str,
) {
    log_global(
        5,
        format_args!(
            "[renium] baseline: kept after {after} for {}s",
            entry
                .expires
                .saturating_duration_since(Instant::now())
                .as_secs()
        ),
    );
    let evicted = {
        let mut entries = bridge.verified_full_pushes.lock_recover();
        let expired = entries
            .iter()
            .filter(|(_, value)| value.expired())
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let mut evicted = expired
            .into_iter()
            .filter_map(|key| entries.remove(&key))
            .collect::<Vec<_>>();
        if entries.len() >= 8
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, value)| value.expires)
                .map(|(key, _)| key.clone())
        {
            evicted.extend(entries.remove(&oldest));
        }
        evicted.extend(entries.insert(runtime.to_string(), entry));
        evicted
    };
    drop(evicted);
}

pub(crate) fn retain_verified_full_push(
    bridge: &BridgeServer,
    input: Option<&Value>,
    paths: &[PathBuf],
    project: ProjectSnapshot,
    release: &StudioTrackingGuardRelease<'_>,
    relay: &mut Option<NativeRelay>,
) {
    let retained = RetainedPushScope::of(project, None, BTreeMap::new());
    retain_full_push_scoped(bridge, input, paths, retained, release, relay);
}

pub(crate) struct RetainedPushScope {
    pub(crate) project: ProjectSnapshot,
    pub(crate) sourcemap: Option<Box<SourcemapState>>,
    pub(crate) pushed_from_pull: Option<Box<PushedFromPull>>,
    pub(crate) left: LeftAlone,
    /// Where Studio has same-named siblings in another order than `project`.
    pub(crate) order: StudiosOrder,
}

impl RetainedPushScope {
    pub(crate) fn of(
        project: ProjectSnapshot,
        sourcemap: Option<Box<SourcemapState>>,
        order: StudiosOrder,
    ) -> Self {
        Self {
            project,
            sourcemap,
            pushed_from_pull: None,
            left: LeftAlone::default(),
            order,
        }
    }
}

pub(crate) fn retain_full_push_scoped(
    bridge: &BridgeServer,
    input: Option<&Value>,
    paths: &[PathBuf],
    mut retained: RetainedPushScope,
    release: &StudioTrackingGuardRelease<'_>,
    relay: &mut Option<NativeRelay>,
) {
    let (Some(input), Some(proof)) = (input, release.retained_proof.as_ref()) else {
        log_global(
            5,
            format_args!(
                "[renium] full push proof not retained: input={} proof={}",
                input.is_some(),
                release.retained_proof.is_some()
            ),
        );
        return;
    };
    if !release.studio_unchanged {
        log_global(
            5,
            format_args!("[renium] full push proof not retained: Studio changed during the push"),
        );
        return;
    }
    let relay = relay.take();
    if relay.is_none() && !release.retained_proof_local {
        log_global(
            5,
            format_args!("[renium] full push proof not retained: no native attribute guard"),
        );
        return;
    }
    match studio_order::stand_in_order(&mut retained.project, &retained.order) {
        Ok(files) => retained.left.files.extend(files),
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] full push proof not retained: {error:#}"),
            );
            return;
        }
    }
    let entry = VerifiedFullPush {
        connections: bridge.runtime_connection_signature(&release.runtime_id),
        input: input.clone(),
        project: retained.project,
        paths: paths.to_vec(),
        proof: proof.clone(),
        expires: baseline_expiry(relay.as_ref()),
        sourcemap: retained.sourcemap,
        pushed_from_pull: retained.pushed_from_pull,
        left: retained.left,
        relay,
    };
    keep_baseline(bridge, &release.runtime_id, entry, "full push");
}

const SOURCEMAP: &str = "sourcemap.json";

/// What the project's sourcemap path holds, as a publish records it.
pub(crate) type SourcemapState = BTreeMap<PathBuf, PublishEntryState>;

/// The sourcemap a baseline keeps after `published`: as the publish left
/// it, or `held` where it did not write one.
pub(crate) fn settled_sourcemap(
    published: &crate::snapshot::export::PublishedProjectChanges,
    held: Option<Box<SourcemapState>>,
) -> Option<Box<SourcemapState>> {
    let sourcemap = Path::new(SOURCEMAP);
    if !published.publish_paths.iter().any(|path| path == sourcemap) {
        return held;
    }
    Some(Box::new(
        published
            .settled
            .iter()
            .filter(|(path, _)| *path == sourcemap)
            .map(|(path, state)| (path.clone(), state.clone()))
            .collect(),
    ))
}

/// The sourcemap a baseline keeps after a push of chosen paths left its
/// files as `project`. A pull maps stores and file names; a push that
/// changed only script sources changes neither.
pub(crate) fn sourcemap_after_push(
    held: &VerifiedFullPush,
    project: &ProjectSnapshot,
    summary: &Map<String, Value>,
) -> Option<Box<SourcemapState>> {
    held.sourcemap
        .clone()
        .filter(|_| sources_alone_as_pulled(&held.project, project, summary))
}

/// Whether a push that left the files of `before` as `project` changed only
/// script sources, each of which a pull would leave as its file is. A pull
/// keeps the file where Studio holds its text under other line breaks, so
/// the push's `summary` must say only that none lost its file's final one.
pub(crate) fn sources_alone_as_pulled(
    before: &ProjectSnapshot,
    project: &ProjectSnapshot,
    summary: &Map<String, Value>,
) -> bool {
    let sources_only = before.entries.len() == project.entries.len()
        && before.entries.iter().all(|(path, entry)| {
            project
                .entries
                .get(path)
                .is_some_and(|now| now == entry || super::merge::is_source_path(path))
        });
    let exact =
        summary.get("sourceInexact").and_then(Value::as_u64) == Some(0) || before == project;
    if !(sources_only && exact) {
        log_global(
            5,
            format_args!(
                "[renium] baseline: a pull on it captures every service: {}",
                if sources_only {
                    "Studio may hold a script the push wrote without its file's final line break"
                } else {
                    "the push changed more than script sources"
                }
            ),
        );
    }
    sources_only && exact
}

/// Whether the project's sourcemap is as `held` says the last pull on it
/// left it.
pub(crate) fn sourcemap_as_left(root: &Path, held: &VerifiedFullPush) -> Result<bool> {
    let Some(left) = held.sourcemap.as_ref() else {
        return Ok(false);
    };
    sourcemap_state_as_left(root, left)
}

pub(crate) fn sourcemap_state_as_left(root: &Path, left: &SourcemapState) -> Result<bool> {
    Ok(
        crate::snapshot::export::collect_publish_hashes(root, &[PathBuf::from(SOURCEMAP)])?
            == *left,
    )
}

/// Has the baselines over the files of `root` take the sourcemap that was made
/// anew from these files for the one their pull left.
pub(crate) fn sourcemap_rewritten(held: &VerifiedFullPushCache, root: &Path) -> Result<()> {
    let left = crate::snapshot::export::collect_publish_hashes(root, &[SOURCEMAP.into()])?;
    for held in held.lock_recover().values_mut() {
        if held.input["root"] != json!(root) {
            continue;
        }
        let pushed = held.pushed_from_pull.as_deref_mut();
        let pushed = pushed.map(|pushed| &mut pushed.sourcemap);
        for sourcemap in pushed.into_iter().chain(held.sourcemap.as_deref_mut()) {
            sourcemap.clone_from(&left);
        }
    }
    Ok(())
}

/// A pull's use of the held baseline.
pub(crate) enum PullBaseline<'a> {
    /// Studio and the files still hold the baseline: the pull writes nothing.
    Unchanged,
    /// Studio moved since the baseline only in services the pull can capture
    /// alone; it falls back to a whole pull where that proves false.
    Scoped(Box<ScopedPull>),
    /// The pull captures under this lease, which may keep a new baseline.
    Capture(Box<PullLease<'a>>),
}

/// The tracking lease of a capturing pull and the proof it took before the
/// capture. Its fields drop in order: Lua tracking ends before native
/// observation.
pub(crate) struct PullLease<'a> {
    guard: StudioChangeGuard,
    release: StudioTrackingGuardRelease<'a>,
    root: PathBuf,
    input: Value,
    relay: Option<NativeRelay>,
}

/// Whether a pull writes Studio's whole export as it stands, which only then
/// is a baseline of `rbx ps`: every synced service, no file kept back,
/// nothing made from the export beside it (adapters, linked packages).
pub(crate) fn pull_is_whole(args: &crate::cli::PullArgs) -> Result<bool> {
    let mut services = crate::snapshot::import::parse_services(&args.services)?;
    services.sort();
    let mut synced = sync_services();
    synced.sort();
    if services != synced || args.export_all_properties || args.layout_src_root.is_some() {
        return Ok(false);
    }
    Ok(config::try_load_project(None, Some(&args.project_root))?
        .is_none_or(|loaded| loaded.project.adapters.is_empty()))
}

/// How a pull uses the held baseline: it answers from one Studio and the
/// files still hold, and otherwise takes a lease and a proof before its
/// capture. `None` where the pull cannot keep one.
pub(crate) fn pull_baseline<'a>(
    context: &BoundContext,
    bridge: &'a BridgeServer,
    args: &crate::cli::PullArgs,
) -> Result<Option<PullBaseline<'a>>> {
    let Some(runtime) = context.runtime_id.as_deref() else {
        return Ok(None);
    };
    if !pull_is_whole(args)? {
        return Ok(None);
    }
    let project = crate::cli::ProjectSourceArgs {
        project_root: args.project_root.clone(),
        src_root: args.src_dir.clone(),
    };
    let input = plain_push_input(&PushEditorChangesArgs::new(project, args.bridge.clone()))?;
    let mut held = take_baseline(context, bridge, &input);
    // Only files a pull would write, still as they were, answer a pull.
    let (files_unchanged, has_unsettled_push) = match held.as_ref() {
        Some(entry) if entry.sourcemap.is_some() => {
            if sourcemap_as_left(&args.project_root, entry)? {
                (
                    snapshot_matches_disk(&args.project_root, &entry.paths, &entry.project)?,
                    false,
                )
            } else {
                log_global(
                    5,
                    format_args!(
                        "[renium] baseline: pull whole: sourcemap.json is not as the last pull left it"
                    ),
                );
                (false, false)
            }
        }
        Some(entry) if entry.pushed_from_pull.is_some() => {
            let sm_ok = entry.pushed_from_pull.as_ref().is_some_and(|p| {
                sourcemap_state_as_left(&args.project_root, &p.sourcemap).unwrap_or(false)
            });
            if sm_ok {
                (
                    snapshot_matches_disk(&args.project_root, &entry.paths, &entry.project)?,
                    true,
                )
            } else {
                log_global(
                    5,
                    format_args!(
                        "[renium] baseline: pull whole: sourcemap.json is not as the last pull left it"
                    ),
                );
                (false, false)
            }
        }
        _ => (false, false),
    };
    if files_unchanged {
        let unchanged = match held.as_ref() {
            Some(entry) => held_proof_matches(context, bridge, entry)?,
            None => false,
        };
        if unchanged
            && !has_unsettled_push
            && let Some(mut entry) = held.take()
        {
            // Studio still holds the proof it held when it and these files
            // were one, and the files are still those files: a capture would
            // find nothing to write.
            entry.renew();
            log_global(5, format_args!("[renium] baseline: pull unchanged"));
            bridge
                .verified_full_pushes
                .lock_recover()
                .insert(runtime.to_string(), entry);
            return Ok(Some(PullBaseline::Unchanged));
        }
        if unchanged && has_unsettled_push {
            match plan_scoped_pull_after_push(&mut held) {
                Ok(Some(scoped)) => return Ok(Some(PullBaseline::Scoped(Box::new(scoped)))),
                Ok(None) => {}
                Err(error) => log_global(
                    5,
                    format_args!("[renium] baseline: pull not scoped: {error:#}"),
                ),
            }
        } else {
            match plan_scoped_pull(context, bridge, &mut held) {
                Ok(Some(scoped)) => return Ok(Some(PullBaseline::Scoped(Box::new(scoped)))),
                Ok(None) => {}
                Err(error) => log_global(
                    5,
                    format_args!("[renium] baseline: pull not scoped: {error:#}"),
                ),
            }
        }
    }
    let services = sync_services();
    let mut previous = held.as_mut().and_then(|entry| entry.relay.take());
    let mut relay = None;
    let (guard, state) = current_studio_change_guard_verifying(
        context,
        bridge,
        Some(services.as_slice()),
        held.as_ref().map(|entry| &entry.proof),
        |state| {
            super::push_flow::arm_native_attribute_relay(
                state,
                bridge,
                &services,
                &mut previous,
                &mut relay,
            )?;
            Ok(())
        },
    )?;
    if state["nativeRelayContinued"] == true {
        relay = previous.take();
    }
    let mut release =
        StudioTrackingGuardRelease::new(bridge, &guard.runtime_id, guard.tracking_guard_id.clone());
    release.retain_until = relay.as_ref().and_then(|relay| relay.ends);
    release.proof = capture_push_proof(bridge, &guard)?;
    Ok(Some(PullBaseline::Capture(Box::new(PullLease {
        guard,
        release,
        root: args.project_root.clone(),
        input,
        relay,
    }))))
}

impl PullLease<'_> {
    /// Keeps the files `published` wrote as the baseline when Studio held the
    /// proof from before the capture until now.
    pub(crate) fn keep(
        mut self,
        published: &crate::snapshot::export::PublishedProjectChanges,
    ) -> Result<()> {
        let not_kept = |reason: &str| {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after pull: {reason}"),
            );
        };
        let Some(proof) = self.release.proof.clone() else {
            not_kept("Studio gave no proof");
            return Ok(());
        };
        if !published.preserved.is_empty()
            || !published.read_only_links_restored.is_empty()
            || !published.studio_overrides.is_empty()
        {
            not_kept("the pull kept files back");
            return Ok(());
        }
        let project = if let Some(cached) = published.take_after_snapshot() {
            cached
        } else {
            capture_snapshot(&self.root, &published.publish_paths)?
        };
        if !publish_settled(&project, &published.settled) {
            not_kept("the files changed after the pull wrote them");
            return Ok(());
        }
        let bridge = self.release.bridge;
        release_tracking_lease(bridge, &self.guard, &mut self.release, json!({}))?;
        if self.release.retained_proof.as_ref() != Some(&proof) || !self.release.studio_unchanged {
            not_kept("Studio changed during the pull");
            return Ok(());
        }
        if self.relay.is_none() && !self.release.retained_proof_local {
            not_kept("no native attribute guard");
            return Ok(());
        }
        // The capture came after the proof, and Studio held that proof with
        // no tracked change until the files were written and read back as the
        // publish left them: the files hold what Studio holds at this proof.
        let entry = VerifiedFullPush {
            connections: bridge.runtime_connection_signature(&self.release.runtime_id),
            input: self.input,
            project,
            paths: published.publish_paths.clone(),
            proof,
            expires: baseline_expiry(self.relay.as_ref()),
            sourcemap: settled_sourcemap(published, None),
            pushed_from_pull: None,
            left: LeftAlone::default(),
            relay: self.relay,
        };
        keep_baseline(bridge, &self.release.runtime_id, entry, "pull");
        Ok(())
    }
}

/// Whether `files` holds exactly what a publish left at its paths.
pub(crate) fn publish_settled(
    files: &ProjectSnapshot,
    settled: &BTreeMap<PathBuf, PublishEntryState>,
) -> bool {
    let settled = settled
        .iter()
        .filter(|(path, _)| !derived_project_path(path))
        .collect::<Vec<_>>();
    settled.len() == files.entries.len()
        && settled.par_iter().all(|(path, state)| {
            files.entries.get(*path).is_some_and(|entry| {
                *state
                    == &match entry {
                        SnapshotEntry::Directory => PublishEntryState::Directory,
                        SnapshotEntry::File(bytes) => {
                            crate::snapshot::export::file_publish_state(bytes)
                        }
                        SnapshotEntry::Symlink { target, .. } => {
                            PublishEntryState::Symlink(target.clone())
                        }
                    }
            })
        })
}

/// What Studio holds against a held proof, as the plugin answers: the
/// services it moved in, each with the instances touched since the proof,
/// or why it cannot say.
#[derive(Debug, PartialEq)]
pub(crate) enum ProofScope {
    Unknown(String),
    Services {
        services: BTreeSet<String>,
        touched: BTreeMap<String, Option<Vec<TouchedInstance>>>,
        values_only: BTreeSet<String>,
    },
}

/// An instance touched since a proof, by where it stands now: its `values`,
/// its `subtree`, or the set of its `children`. At the service itself, the
/// instances that `came` to it or are `gone` from it, or `left` where an old
/// place is unknown. The daemon logs these.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TouchedInstance {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<u64>,
    pub(crate) kind: String,
    /// What changed of a `values` instance, where Studio named it.
    pub(crate) fields: Option<TouchedFields>,
    /// Where a `subtree` instance stands.
    pub(crate) place: Option<TouchedPlace>,
    /// The debug ids of what came or left.
    pub(crate) debug_ids: Vec<String>,
}

/// An instance and its parent by their debug ids, and when it arrived there
/// among the others that did, unless only its name changed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchedPlace {
    pub(crate) debug_id: String,
    pub(crate) parent_debug_id: String,
    pub(crate) arrived: Option<u64>,
}

/// What changed of an instance whose values alone changed: its properties by
/// the names Studio announced them under, its attributes, its tags; with the
/// instance's debug id.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchedFields {
    pub(crate) debug_id: String,
    pub(crate) properties: Vec<String>,
    pub(crate) attributes: bool,
    pub(crate) tags: bool,
}

pub(crate) struct ProofBulkScope {
    pub(crate) services: BTreeSet<String>,
    pub(crate) values_only: BTreeSet<String>,
    pub(crate) changed_class_properties: BTreeMap<String, Vec<(String, String)>>,
    pub(crate) expected_terrain_digest: Option<String>,
    pub(crate) terrain_differs: bool,
    pub(crate) terrain_only_workspace: bool,
}

impl ProofBulkScope {
    pub(crate) fn parse(answer: &Value) -> Option<Self> {
        if answer.get("unknown").and_then(Value::as_str).is_some() {
            return None;
        }
        let services = answer["services"]
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_string))
            .collect::<Option<BTreeSet<_>>>()?;
        let values_only = answer["valuesOnly"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, flag)| flag.as_bool() == Some(true))
            .map(|(service, _)| service.clone())
            .collect();
        let mut changed_class_properties = BTreeMap::new();
        if let Some(map) = answer["changedClassProps"].as_object() {
            for (service, class_map) in map {
                let Some(obj) = class_map.as_object() else {
                    continue;
                };
                let mut pairs = Vec::new();
                for (class_name, list) in obj {
                    let Some(arr) = list.as_array() else {
                        continue;
                    };
                    for value in arr {
                        if let Some(prop) = value.as_str() {
                            pairs.push((class_name.clone(), prop.to_string()));
                        }
                    }
                }
                if !pairs.is_empty() {
                    changed_class_properties.insert(service.clone(), pairs);
                }
            }
        }
        let expected_terrain_digest = answer["expectedTerrainDigest"]
            .as_str()
            .filter(|digest| !digest.is_empty())
            .map(str::to_string);
        let terrain_differs = answer["terrainDiffers"].as_bool().unwrap_or(false);
        let terrain_only_workspace = answer["terrainOnlyWorkspace"].as_bool().unwrap_or(false);
        Some(Self {
            services,
            values_only,
            changed_class_properties,
            expected_terrain_digest,
            terrain_differs,
            terrain_only_workspace,
        })
    }
}

impl ProofScope {
    pub(crate) fn parse(answer: &Value) -> Self {
        if let Some(reason) = answer["unknown"].as_str() {
            return Self::Unknown(reason.to_string());
        }
        let Some(services) = answer["services"].as_array().and_then(|services| {
            services
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
        }) else {
            return Self::Unknown("Studio gave no scoped answer".to_string());
        };
        let touched = answer["touched"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(service, entries)| (service.clone(), touched_instances(entries)))
            .collect();
        let values_only = answer["valuesOnly"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, flag)| flag.as_bool() == Some(true))
            .map(|(service, _)| service.clone())
            .collect();
        Self::Services {
            services: services.into_iter().map(str::to_string).collect(),
            touched,
            values_only,
        }
    }
}

/// A service's touched instances, or `None` for the whole service.
fn touched_instances(entries: &Value) -> Option<Vec<TouchedInstance>> {
    entries
        .as_array()?
        .iter()
        .map(|entry| {
            Some(TouchedInstance {
                path_segments: serde_json::from_value(entry["pathSegments"].clone()).ok()?,
                path_ordinals: serde_json::from_value(entry["pathOrdinals"].clone()).ok()?,
                kind: entry["kind"].as_str()?.to_string(),
                fields: touched_fields(entry),
                place: touched_place(entry),
                debug_ids: match &entry["debugIds"] {
                    Value::Null => Vec::new(),
                    ids => string_list(ids)?,
                },
            })
        })
        .collect()
}

/// A list of strings; Studio writes an empty one as an empty table.
fn string_list(list: &Value) -> Option<Vec<String>> {
    match list {
        Value::Object(empty) if empty.is_empty() => Some(Vec::new()),
        list => serde_json::from_value(list.clone()).ok(),
    }
}

fn touched_place(entry: &Value) -> Option<TouchedPlace> {
    Some(TouchedPlace {
        debug_id: entry["debugId"].as_str()?.to_string(),
        parent_debug_id: entry["parentDebugId"].as_str()?.to_string(),
        arrived: entry["arrived"].as_u64(),
    })
}

fn touched_fields(entry: &Value) -> Option<TouchedFields> {
    Some(TouchedFields {
        debug_id: entry["debugId"].as_str()?.to_string(),
        properties: string_list(&entry["properties"])?,
        attributes: entry["attributes"].as_bool()?,
        tags: entry["tags"].as_bool()?,
    })
}

fn log_touched(touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>) {
    for (service, instances) in touched {
        let Some(instances) = instances else {
            log_global(
                5,
                format_args!("[renium] baseline: touched {service}: whole"),
            );
            continue;
        };
        let count = |kind: &str| {
            instances
                .iter()
                .filter(|instance| instance.kind == kind)
                .count()
        };
        let members = |kind: &str| {
            (instances.iter())
                .filter(|instance| instance.kind == kind)
                .map(|instance| instance.debug_ids.len())
                .sum::<usize>()
        };
        log_global(
            5,
            format_args!(
                "[renium] baseline: touched {service}: {} values ({} named), {} subtree, {} children, {} came, {} gone, {} left",
                count("values"),
                instances
                    .iter()
                    .filter(|instance| instance.fields.is_some())
                    .count(),
                count("subtree"),
                count("children"),
                members("came"),
                members("gone"),
                members("left")
            ),
        );
    }
}

/// The stores a project holds, each with its service.
fn held_stores(project: &ProjectSnapshot) -> Vec<(String, &PathBuf, &SnapshotEntry)> {
    (project.entries.iter())
        .filter(|(path, _)| crate::snapshot::export::is_store_path(path))
        .filter_map(|(path, entry)| {
            let service = crate::project::storage::store_target(path)?.swap_remove(0);
            Some((service, path, entry))
        })
        .collect()
}

pub(crate) fn structural_changes_from_touched(
    paths_moved: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
) -> StructuralChanges {
    const LOCK: &str = "__Renium_SessionLock";
    let of_service = |service: &String| -> Option<Vec<StructuralPathChange>> {
        let mut changes = Vec::new();
        for entry in touched.get(service)?.as_ref()? {
            let path = entry.path_segments.as_slice();
            if path.first() != Some(service) {
                return None;
            }
            let (parent, child) = match entry.kind.as_str() {
                "values" => match path.iter().position(|segment| segment == LOCK) {
                    None => continue,
                    Some(0) => return None,
                    Some(at) => (&path[..at], Some(LOCK.to_string())),
                },
                "subtree" => match path.split_last()? {
                    (_, []) => return None,
                    (last, parent) => (parent, Some(last.clone())),
                },
                "children" => (path, None),
                "came" | "gone" => continue,
                _ => return None,
            };
            changes.push(StructuralPathChange::Children {
                parent: parent.to_vec(),
                child_names: child.map(|name| BTreeSet::from([name])),
            });
        }
        (!changes.is_empty()).then_some(changes)
    };
    (paths_moved.iter())
        .map(|service| {
            let changes = of_service(service).unwrap_or_else(StructuralPathChange::whole);
            (service.clone(), changes)
        })
        .collect()
}

pub(crate) fn merge_structural_changes(dst: &mut StructuralChanges, src: StructuralChanges) {
    for (service, changes) in src {
        let entry = dst.entry(service).or_default();
        if entry.contains(&StructuralPathChange::WholeService) {
            continue;
        }
        if changes.contains(&StructuralPathChange::WholeService) {
            *entry = StructuralPathChange::whole();
        } else {
            entry.extend(changes);
        }
    }
}

pub(crate) fn referring_services_for_changes(
    project: &ProjectSnapshot,
    changes: &StructuralChanges,
) -> Result<BTreeSet<String>> {
    let mut needles = Vec::new();
    for (service, service_changes) in changes {
        for change in service_changes {
            change.append_needles(service, &mut needles);
        }
    }
    if needles.is_empty() {
        return Ok(BTreeSet::new());
    }
    let referring = held_stores(project)
        .into_par_iter()
        .filter(|(service, ..)| !changes.contains_key(service))
        .map(|(service, _, entry)| {
            let SnapshotEntry::File(bytes) = entry else {
                return Ok(Some(service));
            };
            let refers =
                SettingsBytecode::has_reference_path_matching(bytes, &needles, |segments| {
                    let target = segments.first();
                    (target.zip(target.and_then(|service| changes.get(service)))).is_some_and(
                        |(service, changes)| {
                            (changes.iter())
                                .any(|change| change.matches_ref_path(service, segments))
                        },
                    )
                })?;
            Ok(refers.then_some(service))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(referring.into_iter().flatten().collect())
}

/// The tree of a store: its rows without their values, the children of
/// each, and the UniqueIds where the store gives them.
struct StoreTree {
    document: SettingsBytecode,
    unique_ids: Option<Vec<Option<Box<str>>>>,
    roots: Vec<usize>,
    children: Vec<Vec<usize>>,
}

impl StoreTree {
    fn of(bytes: &[u8]) -> Option<Self> {
        let mut document = SettingsBytecode::decode_structure(bytes).ok()?;
        let unique_ids = (crate::settings::bytecode::blocks::BlockStore::open(bytes).ok())
            .and_then(|store| {
                store
                    .extract_unique_ids_and_root_camera(&mut document.instances)
                    .ok()
            });
        let mut children = vec![Vec::new(); document.instances.len()];
        let mut roots = Vec::new();
        for (row, instance) in document.instances.iter().enumerate() {
            match instance
                .parent_index
                .filter(|&parent| parent < children.len())
            {
                Some(parent) => children[parent].push(row),
                None => roots.push(row),
            }
        }
        Some(Self {
            document,
            unique_ids,
            roots,
            children,
        })
    }

    /// `rows` by the names of their instances, each name's in their order.
    fn by_name(&self, rows: &[usize]) -> ahash::AHashMap<&str, Vec<usize>> {
        let mut named = ahash::AHashMap::<&str, Vec<usize>>::new();
        for &row in rows {
            let name = self.document.instances[row].name.as_str();
            named.entry(name).or_default().push(row);
        }
        named
    }

    /// Whether row `at` is the instance row `other_at` of `other` is.
    fn same(&self, at: usize, other: &Self, other_at: usize, with_unique_ids: bool) -> bool {
        let (left, right) = (
            &self.document.instances[at],
            &other.document.instances[other_at],
        );
        left.name == right.name
            && left.class_name == right.class_name
            && left.settings_id == right.settings_id
            && match (&self.unique_ids, &other.unique_ids) {
                (Some(ours), Some(theirs)) if with_unique_ids => {
                    ours.get(at) == theirs.get(other_at)
                }
                _ => true,
            }
    }

    /// Adds to `out` the children that came, went or changed places below
    /// the paired rows `(at, after_at)`, by the path of their parent.
    fn changed_below<'a>(
        &'a self,
        after: &Self,
        (at, after_at): (usize, usize),
        path: &mut Vec<&'a str>,
        out: &mut Vec<StructuralPathChange>,
    ) {
        let rows = &self.document.instances;
        let same = |&(row, after_row): &(usize, usize)| self.same(row, after, after_row, true);
        let (ours, theirs) = (&self.children[at], &after.children[after_at]);
        let mut pairs = (ours.iter().copied().zip(theirs.iter().copied())).collect::<Vec<_>>();
        if ours.len() != theirs.len() || !pairs.iter().all(same) {
            // Twins without ids pair by their order alone, which a store
            // that gives no UniqueIds cannot confirm.
            let told_apart = self.unique_ids.is_some() && after.unique_ids.is_some();
            let (before_named, after_named) = (self.by_name(ours), after.by_name(theirs));
            let mut changed = (after_named.keys())
                .filter(|name| !before_named.contains_key(*name))
                .map(|name| name.to_string())
                .collect::<BTreeSet<_>>();
            pairs.clear();
            for (name, held) in &before_named {
                let now = after_named.get(name).map_or(&[][..], Vec::as_slice);
                let named = (held.iter().copied().zip(now.iter().copied())).collect::<Vec<_>>();
                let unsafe_twins = held.len() > 1
                    && !told_apart
                    && held.iter().any(|&row| rows[row].settings_id.is_empty());
                if held.len() == now.len() && !unsafe_twins && named.iter().all(same) {
                    pairs.extend(named);
                } else {
                    changed.insert(name.to_string());
                }
            }
            if !changed.is_empty() {
                out.push(StructuralPathChange::Children {
                    parent: path.iter().map(|name| name.to_string()).collect(),
                    child_names: Some(changed),
                });
            }
        }
        for (row, after_row) in pairs {
            path.push(rows[row].name.as_str());
            self.changed_below(after, (row, after_row), path, out);
            path.pop();
        }
    }
}

/// Where the tree of `service` differs between two copies of its store, or
/// nothing where it cannot be told by path.
fn store_structure_changes(
    service: &str,
    before: &[u8],
    after: &[u8],
) -> Option<Vec<StructuralPathChange>> {
    let mut changes = Vec::new();
    if before == after || crate::settings::bytecode::blocks::same_structure_frame(before, after) {
        return Some(changes);
    }
    let (before, after) = rayon::join(|| StoreTree::of(before), || StoreTree::of(after));
    let (before, after) = (before?, after?);
    if before.roots.len() != after.roots.len() {
        return None;
    }
    for (&root, &after_root) in before.roots.iter().zip(&after.roots) {
        if !before.same(root, &after, after_root, false) {
            return None;
        }
        before.changed_below(&after, (root, after_root), &mut vec![service], &mut changes);
    }
    Some(changes)
}

pub(crate) fn structural_changes_between_snapshots(
    context: &BoundContext,
    services: &BTreeSet<String>,
    before: &ProjectSnapshot,
    after: &ProjectSnapshot,
    generated: Option<&ProjectSnapshot>,
) -> StructuralChanges {
    let root = Path::new(&context.root);
    let loaded = config::try_load_project(None, Some(root)).ok().flatten();
    let latest = |path: &PathBuf| {
        generated
            .and_then(|generated| generated.entries.get(path))
            .or_else(|| after.entries.get(path))
    };
    let of_service = |service: &String| -> Option<Vec<StructuralPathChange>> {
        // What the project maps into a service lies outside its folder.
        if (loaded.as_ref()).is_some_and(|loaded| config::maps_into_service(loaded, service)) {
            return None;
        }
        let folder = Path::new(&context.source).join(service);
        let store = service_settings_path(&folder)
            .strip_prefix(root)
            .ok()?
            .to_path_buf();
        let folder = folder.strip_prefix(root).ok()?;
        let mut changes = match (before.entries.get(&store), latest(&store)) {
            (held, now) if held == now => Vec::new(),
            (Some(SnapshotEntry::File(held)), Some(SnapshotEntry::File(now))) => {
                store_structure_changes(service, held, now)?
            }
            _ => return None,
        };
        // A file that came or went beside the store changes the children
        // of the instance its folder stands for.
        let moved = (before.entries.keys())
            .chain(after.entries.keys())
            .chain(
                generated
                    .into_iter()
                    .flat_map(|generated| generated.entries.keys()),
            )
            .filter(|path| path.starts_with(folder) && **path != store)
            .filter(|path| before.entries.contains_key(*path) != latest(path).is_some())
            .collect::<BTreeSet<_>>();
        for path in moved {
            let names = (path.strip_prefix(folder).ok()?.components())
                .filter_map(|part| part.as_os_str().to_str())
                .collect::<Vec<_>>();
            let Some(last) = names.last() else {
                continue;
            };
            let own = if last.starts_with("init.") && names.len() >= 2 {
                2
            } else {
                1
            };
            let parent = std::iter::once(service.as_str())
                .chain(names[..names.len() - own].iter().copied())
                .map(str::to_string)
                .collect();
            changes.push(StructuralPathChange::Children {
                parent,
                child_names: None,
            });
        }
        Some(changes)
    };
    (services.iter())
        .filter_map(|service| match of_service(service) {
            Some(changes) if changes.is_empty() => None,
            changes => Some((
                service.clone(),
                changes.unwrap_or_else(StructuralPathChange::whole),
            )),
        })
        .collect()
}

/// Puts what a scoped publish left under its paths in place of what the
/// held files hold there.
pub(crate) fn rescope(held: &mut ProjectSnapshot, written: ProjectSnapshot, paths: &[PathBuf]) {
    let scope = ScopeSet::new(paths);
    held.entries.retain(|path, _| !scope.contains(path));
    held.entries.extend(written.entries);
}

/// What Studio did since a scoped pull's proof, as its publication sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopedPremise {
    /// Studio still holds the proof.
    Held,
    /// Studio moved only where the pull captures, references to it
    /// included: the pull publishes and keeps no baseline.
    Inside,
    /// Studio moved elsewhere, or cannot say where: the pull publishes
    /// nothing and a whole pull runs instead.
    False,
}

/// The services among `services` where Studio may have moved what another
/// store refers to. A store writes a reference by its target's path, sibling
/// ordinals, export and identity; values alone (properties but a name, a
/// parent or Archivable, attributes, tags, script buffers, voxels) move none,
/// but for the attribute that makes a folder named as the session lock one,
/// which leaves it out of the export.
#[cfg(test)]
pub(crate) fn paths_moved_in(
    services: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
) -> BTreeSet<String> {
    paths_moved_in_with(services, touched, &BTreeSet::new())
}

pub(crate) fn paths_moved_in_with(
    services: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
    values_only: &BTreeSet<String>,
) -> BTreeSet<String> {
    services
        .iter()
        .filter(|service| {
            !values_only.contains(*service)
                && !touched
                    .get(*service)
                    .and_then(Option::as_ref)
                    .is_some_and(|instances| {
                        !instances.is_empty()
                            && instances.iter().all(|instance| {
                                instance.kind == "values"
                                    && !instance
                                        .path_segments
                                        .iter()
                                        .any(|segment| segment == "__Renium_SessionLock")
                            })
                    })
        })
        .cloned()
        .collect()
}

/// The premise of a pull scoped to `scope` once Studio moved as `now`
/// says since its proof.
pub(crate) fn scoped_premise(
    now: &ProofScope,
    scope: &BTreeSet<String>,
    project: &ProjectSnapshot,
) -> Result<ScopedPremise> {
    let ProofScope::Services {
        services,
        touched,
        values_only,
    } = now
    else {
        return Ok(ScopedPremise::False);
    };
    Ok(
        if services.is_subset(scope)
            && referring_services_for_changes(
                project,
                &structural_changes_from_touched(
                    &paths_moved_in_with(services, touched, values_only),
                    touched,
                ),
            )?
            .is_subset(scope)
        {
            ScopedPremise::Inside
        } else {
            ScopedPremise::False
        },
    )
}

/// The baseline a scoped pull keeps, from the files under its publish paths
/// as read back: the held files with those in their place. The capture came
/// after the pull's proof and Studio held that proof until the files were
/// written, so the scoped services' files hold what Studio holds at it; every
/// other service's files hold what Studio held at the old proof, which
/// differs from this one only in the scoped services.
pub(crate) fn scoped_baseline(
    mut held: ProjectSnapshot,
    written: ProjectSnapshot,
    (paths, settled): (&[PathBuf], &BTreeMap<PathBuf, PublishEntryState>),
    premise: ScopedPremise,
) -> std::result::Result<ProjectSnapshot, &'static str> {
    if premise != ScopedPremise::Held {
        return Err("Studio changed during the pull");
    }
    if !publish_settled(&written, settled) {
        return Err("the files changed after the pull wrote them");
    }
    rescope(&mut held, written, paths);
    Ok(held)
}

/// Captures and publishes the services `args` names, running `check` before
/// the publish.
fn export_scoped(
    args: &crate::cli::PullArgs,
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<crate::snapshot::export::PublishedProjectChanges> {
    #[cfg(test)]
    if let Some(exported) = super::push_flow_tests::export(check) {
        return exported;
    }
    crate::snapshot::export::export_pull_checked(args, bridge, info, check)
}

/// A pull of the services Studio moved in since the held baseline, with
/// those whose stores refer into them.
pub(crate) struct ScopedPull {
    held: VerifiedFullPush,
    /// The proof Studio took under the held one's observation before the
    /// capture, which the new baseline stands on.
    proof: Value,
    services: BTreeSet<String>,
    /// What Studio touched in each service between the two proofs.
    touched: BTreeMap<String, Option<Vec<TouchedInstance>>>,
}

fn plan_scoped_pull_after_push(held: &mut Option<VerifiedFullPush>) -> Result<Option<ScopedPull>> {
    let Some(entry) = held.as_ref() else {
        return Ok(None);
    };
    let Some(pushed) = entry.pushed_from_pull.as_ref() else {
        return Ok(None);
    };
    let referring = referring_services_for_changes(&entry.project, &pushed.structural)?;
    let services = pushed
        .services
        .union(&referring)
        .cloned()
        .collect::<BTreeSet<_>>();
    if services.len() >= sync_services().len() {
        log_global(
            5,
            format_args!("[renium] baseline: pull not scoped: it covers every service"),
        );
        return Ok(None);
    }
    let list =
        |services: &BTreeSet<String>| services.iter().cloned().collect::<Vec<_>>().join(", ");
    log_global(
        5,
        format_args!(
            "[renium] baseline: pull scoped to [{}]: pushed [{}], stores referring to the rest [{}]",
            list(&services),
            list(&pushed.services),
            list(&referring)
        ),
    );
    Ok(held.take().map(|held| {
        let proof = held.proof.clone();
        ScopedPull {
            held,
            proof,
            services,
            touched: BTreeMap::new(),
        }
    }))
}

/// Has Studio take a new proof under the held proof's observation and, where
/// it can say which services moved between the two, plans a pull of those.
pub(crate) fn plan_scoped_pull(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &mut Option<VerifiedFullPush>,
) -> Result<Option<ScopedPull>> {
    let (Some(entry), Some(runtime)) = (held.as_ref(), context.runtime_id.as_deref()) else {
        return Ok(None);
    };
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({"start": false, "capturePushProof": true, "scopeFrom": entry.proof}),
        BridgeTarget::Edit,
        runtime,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    let not_scoped = |reason: &str| {
        log_global(
            5,
            format_args!("[renium] baseline: pull not scoped: {reason}"),
        );
    };
    let (mut moved, mut paths_moved, mut touched) =
        match ProofScope::parse(&state["pushProofScope"]) {
            ProofScope::Unknown(reason) => {
                not_scoped(&reason);
                return Ok(None);
            }
            ProofScope::Services {
                services,
                touched,
                values_only,
            } => {
                log_touched(&touched);
                let paths_moved = paths_moved_in_with(&services, &touched, &values_only);
                (services, paths_moved, touched)
            }
        };
    let mut structural_changes = structural_changes_from_touched(&paths_moved, &touched);
    if let Some(pushed) = entry.pushed_from_pull.as_ref() {
        moved.extend(pushed.services.iter().cloned());
        paths_moved.extend(pushed.paths_moved.iter().cloned());
        merge_structural_changes(&mut structural_changes, pushed.structural.clone());
        for service in &pushed.services {
            touched.insert(service.clone(), None);
        }
    }
    let Some(proof) = state
        .get("verifiedPushProof")
        .filter(|value| !value.is_null())
        .cloned()
    else {
        not_scoped("Studio gave no new proof");
        return Ok(None);
    };
    let referring = referring_services_for_changes(&entry.project, &structural_changes)?;
    let services = moved.union(&referring).cloned().collect::<BTreeSet<_>>();
    if services.len() >= sync_services().len() {
        not_scoped("it covers every service");
        return Ok(None);
    }
    let list =
        |services: &BTreeSet<String>| services.iter().cloned().collect::<Vec<_>>().join(", ");
    log_global(
        5,
        format_args!(
            "[renium] baseline: pull scoped to [{}]: Studio moved [{}], values only in [{}], stores referring to the rest [{}]",
            list(&services),
            list(&moved),
            list(&moved.difference(&paths_moved).cloned().collect()),
            list(&referring)
        ),
    );
    Ok(held.take().map(|held| ScopedPull {
        held,
        proof,
        services,
        touched,
    }))
}

impl ScopedPull {
    /// Whether the held files hold a PackageLink in the store of a service
    /// the pull writes.
    pub(crate) fn holds_package_link(&self) -> Result<bool> {
        for (service, _, store) in held_stores(&self.held.project) {
            if self.services.contains(&service) && super::merge::holds_package_link(Some(store))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The baseline the pull was planned over, for a pull that does not run.
    pub(crate) fn into_held(self) -> VerifiedFullPush {
        self.held
    }

    /// Captures and publishes the scoped services, checking before the
    /// publish that Studio moved nowhere else since the proof; `None`, having
    /// written nothing, where it did. `files_held` checks the files under
    /// the services' folders and stores before a publish of services too; an
    /// error from it publishes nothing.
    pub(crate) fn run(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        info: &crate::studio::bridge::BridgeInfoPayload,
        args: &mut crate::cli::PullArgs,
        files_held: &mut dyn FnMut(&[PathBuf]) -> Result<()>,
    ) -> Result<Option<crate::snapshot::export::PublishedProjectChanges>> {
        let runtime = context
            .runtime_id
            .as_deref()
            .context("Studio context has no edit-mode runtime")?;
        let pulled = crate::snapshot::export::service_publish_paths(
            Path::new(&context.root),
            &bound_context::source_dir(context)?,
            &self.services.iter().cloned().collect::<Vec<_>>(),
        )?;
        if let Some((published, premise)) = self.pull_instances(bridge, runtime, args)? {
            if let Err(error) = self.keep(bridge, runtime, &args.project_root, &published, premise)
            {
                log_global(
                    5,
                    format_args!("[renium] baseline: not kept after instance pull: {error:#}"),
                );
            }
            return Ok(Some(published));
        }
        let mut premise = ScopedPremise::False;
        let mut check = || -> Result<()> {
            let state = bridge.call_for_runtime_with_timeout(
                "getStudioChangeState",
                json!({"start": false, "verifyPushProof": self.proof, "scopePushProof": true}),
                BridgeTarget::Edit,
                runtime,
                Some(Duration::from_secs(10)),
            )?;
            ensure_plugin_api_ok(&state)?;
            premise = if state["pushProofMatches"] == true {
                ScopedPremise::Held
            } else {
                scoped_premise(
                    &ProofScope::parse(&state["pushProofScope"]),
                    &self.services,
                    &self.held.project,
                )?
            };
            if premise == ScopedPremise::False {
                bail!("Studio moved outside the scoped services during the pull");
            }
            files_held(&pulled)
        };
        let result = if self.services.is_empty() {
            check().and_then(|()| {
                crate::snapshot::export::record_bridge_sync_completion(bridge)?;
                Ok(crate::snapshot::export::PublishedProjectChanges::default())
            })
        } else {
            let whole =
                std::mem::replace(&mut args.services, self.services.iter().cloned().collect());
            let result = export_scoped(args, bridge, info, &mut check);
            args.services = whole;
            result
        };
        let published = match result {
            Err(error) if premise == ScopedPremise::False => {
                log_global(
                    5,
                    format_args!(
                        "[renium] baseline: scoped pull wrote nothing; a whole pull follows: {error:#}"
                    ),
                );
                return Ok(None);
            }
            result => result?,
        };
        if let Err(error) = self.keep(bridge, runtime, &args.project_root, &published, premise) {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after scoped pull: {error:#}"),
            );
        }
        Ok(Some(published))
    }

    /// Keeps the held files with the scoped services' files as the publish
    /// left them as the baseline, on the proof taken before the capture,
    /// when Studio still holds that proof.
    fn keep(
        mut self,
        bridge: &BridgeServer,
        runtime: &str,
        root: &Path,
        published: &crate::snapshot::export::PublishedProjectChanges,
        premise: ScopedPremise,
    ) -> Result<()> {
        let not_kept = |reason: &str| {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after scoped pull: {reason}"),
            );
        };
        if !published.preserved.is_empty()
            || !published.read_only_links_restored.is_empty()
            || !published.studio_overrides.is_empty()
        {
            not_kept("the pull kept files back");
            return Ok(());
        }
        let held_paths = ScopeSet::new(&self.held.paths);
        if published
            .publish_paths
            .iter()
            .any(|path| !derived_project_path(path) && !held_paths.contains(path))
        {
            not_kept("the pull wrote outside the baseline's paths");
            return Ok(());
        }
        let expires = baseline_expiry(self.held.relay.as_ref());
        let retain = expires
            .saturating_duration_since(Instant::now())
            .min(BASELINE_IDLE);
        let (written, state) = rayon::join(
            || capture_snapshot(root, &published.publish_paths),
            || {
                bridge.call_for_runtime_with_timeout(
                    "getStudioChangeState",
                    json!({"start": false, "retainPushProof": self.proof, "retainSeconds": retain.as_secs()}),
                    BridgeTarget::Edit,
                    runtime,
                    Some(Duration::from_secs(10)),
                )
            },
        );
        let state = state?;
        ensure_plugin_api_ok(&state)?;
        if state.get("retainedPushProof") != Some(&self.proof) {
            not_kept("Studio changed during the pull");
            return Ok(());
        }
        if self.held.relay.is_none() && state["retainedPushProofLocal"] != true {
            not_kept("no native attribute guard");
            return Ok(());
        }
        let written = written?;
        let project = match scoped_baseline(
            std::mem::take(&mut self.held.project),
            written,
            (&published.publish_paths, &published.settled),
            premise,
        ) {
            Ok(project) => project,
            Err(reason) => {
                not_kept(reason);
                return Ok(());
            }
        };
        let prior_sourcemap = self
            .held
            .sourcemap
            .or_else(|| self.held.pushed_from_pull.map(|p| Box::new(p.sourcemap)));
        let entry = VerifiedFullPush {
            connections: bridge.runtime_connection_signature(runtime),
            input: self.held.input,
            project,
            paths: self.held.paths,
            proof: self.proof,
            expires,
            sourcemap: settled_sourcemap(published, prior_sourcemap),
            pushed_from_pull: None,
            left: LeftAlone::default(),
            relay: self.held.relay,
        };
        keep_baseline(bridge, runtime, entry, "scoped pull");
        Ok(())
    }
}

#[path = "instance_pull.rs"]
pub(super) mod instance_pull;
#[path = "structure_pull.rs"]
pub(super) mod structure_pull;
#[cfg(test)]
pub(crate) use instance_pull::*;

#[derive(Clone, Default)]
pub(crate) struct ReconcilePushPlan {
    /// How the same-named siblings stand in Studio after it.
    pub(crate) order: StudiosOrder,
    pub(crate) initial_native_services: HashSet<String>,
    pub(crate) changed_paths: Vec<PathBuf>,
    /// As `Service/ID`: the stores number their instances alike.
    pub(crate) target_settings_ids: Vec<String>,
    pub(crate) recreated_settings_ids: HashSet<String>,
    /// The recreated identities by service: identities repeat across stores,
    /// so an unchanged instance of another service that shares the string is
    /// not created anew.
    pub(crate) recreated_instances: HashSet<(String, String)>,
    pub(crate) previous_class_names: HashMap<(String, String), String>,
    pub(crate) previous_paths: HashMap<(String, String), EditorInstancePath>,
    /// The identity Studio's capture gave each instance a previous path names,
    /// by service and merged identity. Studio resolves it before the path, so
    /// a sibling group whose capture order differs from Studio's child order
    /// still finds the right instance.
    pub(crate) previous_identities: HashMap<(String, String), String>,
    pub(crate) instance_deletes: Vec<EditorInstanceChange>,
    pub(crate) property_removals: Vec<EditorPropertyChange>,
    pub(crate) geometry_properties: HashMap<(String, String), Vec<String>>,
    pub(crate) attribute_only_instances: HashSet<(String, String)>,
    pub(crate) in_place_instances: HashSet<(String, String)>,
    pub(crate) unchanged_native_root_properties: HashMap<(String, String), Vec<String>>,
    pub(crate) bulk_property_patches: Vec<crate::editor::types::EditorBulkPropertyPatch>,
    pub(crate) bulk_property_paths: Vec<PathBuf>,
    pub(crate) extra_property_changes: Vec<EditorPropertyChange>,
    pub(crate) capture_before_terrain: bool,
    pub(crate) before_terrain_smooth: Option<Vec<u8>>,
}

pub(crate) struct PreparedEditorSettingsChange {
    pub(crate) previous: SettingsBytecode,
    pub(crate) current: SettingsBytecode,
}

pub(crate) struct PreparedPushVerification {
    pub(crate) previous: SettingsBytecode,
    /// The files' document the push was made from. `None` for one that left
    /// instances in its store file, once the import has carried them to
    /// Studio: a verification reads that file.
    pub(crate) desired: Option<Arc<SettingsBytecode>>,
}

#[derive(Default)]
pub(crate) struct MergeChanges {
    pub(crate) editor: HashSet<PathBuf>,
    pub(crate) studio: HashSet<PathBuf>,
    /// Studio's settings documents with the identities the merge paired them
    /// to, for every path whose Studio side changed. The push plan compares
    /// against these so its previous locations follow the merge's pairing.
    pub(crate) aligned_studio: HashMap<PathBuf, SettingsBytecode>,
    /// Where each script of the files' side stands, by store and by the
    /// identity the merge gave it: a store may name another instance by an
    /// identity the merge had to give away.
    pub(crate) editor_script_paths: HashMap<PathBuf, HashMap<String, PathBuf>>,
    /// The decisions the merge took without effect.
    pub(crate) moot_decisions: Vec<MootDecision>,
    /// What the preference overwrote, as an answer says it.
    pub(crate) preferred: Option<String>,
}

pub(crate) struct MergedEntry {
    pub(crate) value: Option<SnapshotEntry>,
    pub(crate) editor_changed: bool,
    pub(crate) studio_changed: bool,
    pub(crate) aligned_studio: Option<SettingsBytecode>,
    pub(crate) editor_script_paths: Option<HashMap<String, PathBuf>>,
}

pub(crate) struct SnapshotSides<'a> {
    pub(crate) baseline: Option<&'a ProjectSnapshot>,
    pub(crate) editor: &'a ProjectSnapshot,
    pub(crate) studio: &'a ProjectSnapshot,
    /// The changes a push found, each with Studio's store under the ids of
    /// the files' (`previous`).
    pub(crate) paired: Option<&'a HashMap<PathBuf, PreparedEditorSettingsChange>>,
    /// Studio's stores with the ids of the files' (`with_the_files_ids`).
    pub(crate) aligned: Option<&'a ProjectSnapshot>,
}

impl PairRecord {
    pub(crate) fn note_setup(&mut self, setup: &PairSetup) {
        self.last_runtime_id.clone_from(&setup.runtime_id);
    }
}

impl ReconcilePushPlan {
    /// Adds what files that describe instances change. An instance both plans
    /// name takes only the shortcuts both allow it; one that only `other` has
    /// is made as a named file makes it.
    pub(crate) fn add(&mut self, other: Self) {
        let named = self.target_settings_ids.iter().collect::<HashSet<_>>();
        let both = |(service, id): &(String, String)| named.contains(&format!("{service}/{id}"));
        let changed = (other.target_settings_ids.iter())
            .filter_map(|target| target.split_once('/'))
            .map(|(service, id)| (service.to_string(), id.to_string()))
            .collect::<HashSet<_>>();
        for (mine, theirs) in [
            (&mut self.in_place_instances, other.in_place_instances),
            (
                &mut self.attribute_only_instances,
                other.attribute_only_instances,
            ),
        ] {
            mine.retain(|id| !changed.contains(id) || theirs.contains(id));
            mine.extend(theirs.into_iter().filter(|id| !both(id)));
        }
        let unchanged = &mut self.unchanged_native_root_properties;
        unchanged.retain(|id, _| {
            !changed.contains(id) || other.unchanged_native_root_properties.contains_key(id)
        });
        for (id, names) in other.unchanged_native_root_properties {
            match unchanged.get_mut(&id) {
                Some(mine) => mine.retain(|name| names.contains(name)),
                None if !both(&id) => drop(unchanged.insert(id, names)),
                None => {}
            }
        }
        for (id, path) in other.previous_paths {
            if !self.recreated_instances.contains(&id) {
                self.previous_paths.entry(id).or_insert(path);
            }
        }
        for (id, class) in other.previous_class_names {
            self.previous_class_names.entry(id).or_insert(class);
        }
        for (id, names) in other.geometry_properties {
            self.geometry_properties.entry(id).or_insert(names);
        }
        self.changed_paths.extend(other.changed_paths);
        self.target_settings_ids.extend(other.target_settings_ids);
        self.instance_deletes.extend(other.instance_deletes);
        self.property_removals.extend(other.property_removals);
        self.extra_property_changes
            .extend(other.extra_property_changes);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.changed_paths.is_empty()
            && self.target_settings_ids.is_empty()
            && self.recreated_settings_ids.is_empty()
            && self.previous_class_names.is_empty()
            && self.previous_paths.is_empty()
            && self.instance_deletes.is_empty()
            && self.property_removals.is_empty()
            && self.bulk_property_patches.is_empty()
            && self.extra_property_changes.is_empty()
    }
}

#[cfg(test)]
mod structural_diff_tests {
    use super::*;
    use crate::settings::bytecode::{
        SettingsBytecode, SettingsBytecodeInstance, encode_settings_bytecode,
    };

    #[test]
    fn structural_changes_between_snapshots_roots_renamed_service_at_canonical_key() {
        let root = crate::tests::support::temp_dir("r9-renamed-service-diff");
        let source = root.join("src");
        let context = BoundContext {
            id: 1,
            initialized: true,
            root: root.display().to_string(),
            project: root.join("renium.project.json").display().to_string(),
            experience: "test".into(),
            source: source.display().to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        let before_doc = SettingsBytecode {
            version: 12,
            instances: vec![SettingsBytecodeInstance::new(
                "ws-0".into(),
                "RenamedWorld".into(),
                "Workspace".into(),
                None,
            )],
        };
        let mut after_doc = before_doc.clone();
        after_doc.instances.push(SettingsBytecodeInstance::new(
            "part-1".into(),
            "Spawn".into(),
            "Part".into(),
            Some(0),
        ));
        let store_rel = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let before = ProjectSnapshot {
            entries: BTreeMap::from([(
                store_rel.clone(),
                SnapshotEntry::File(encode_settings_bytecode(&before_doc).unwrap()),
            )]),
        };
        let after = ProjectSnapshot {
            entries: BTreeMap::from([(
                store_rel,
                SnapshotEntry::File(encode_settings_bytecode(&after_doc).unwrap()),
            )]),
        };
        let services = BTreeSet::from(["Workspace".to_string()]);
        let diff = structural_changes_between_snapshots(&context, &services, &before, &after, None);
        let ws_changes = diff
            .get("Workspace")
            .expect("Workspace structural change must be recorded");
        let target_segments = vec!["Workspace".to_string(), "Spawn".to_string()];
        assert!(
            ws_changes
                .iter()
                .any(|change| change.matches_ref_path("Workspace", &target_segments)),
            "R9: renamed service diff must root at canonical service key 'Workspace', got {ws_changes:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_scoped_pull_after_push_scopes_to_pushed_and_referring_services() {
        let ws_doc = SettingsBytecode {
            version: 12,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "ws-0".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                ),
                SettingsBytecodeInstance::new("p-1".into(), "Spawn".into(), "Part".into(), Some(0)),
            ],
        };
        let mut rep_doc = SettingsBytecode {
            version: 12,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "rs-0".into(),
                    "ReplicatedStorage".into(),
                    "ReplicatedStorage".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "ov-1".into(),
                    "Link".into(),
                    "ObjectValue".into(),
                    Some(0),
                ),
            ],
        };
        rep_doc.instances[1].properties.insert(
            "Value".into(),
            json!({"_type": "Ref", "pathSegments": ["Workspace", "Spawn"], "pathOrdinals": [1, 1]}),
        );
        let ss_doc = SettingsBytecode {
            version: 12,
            instances: vec![SettingsBytecodeInstance::new(
                "ss-0".into(),
                "ServerStorage".into(),
                "ServerStorage".into(),
                None,
            )],
        };

        let ws_bytes = encode_settings_bytecode(&ws_doc).unwrap();
        let rep_bytes = encode_settings_bytecode(&rep_doc).unwrap();
        let ss_bytes = encode_settings_bytecode(&ss_doc).unwrap();
        let ws_rel = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let rep_rel = PathBuf::from("instances/ReplicatedStorage/Core/Links.renium");
        let ss_rel = PathBuf::from("instances/ServerStorage.renium");
        let entries = BTreeMap::from([
            (ws_rel, SnapshotEntry::File(ws_bytes)),
            (rep_rel, SnapshotEntry::File(rep_bytes)),
            (ss_rel, SnapshotEntry::File(ss_bytes)),
        ]);
        let mut structural = StructuralChanges::new();
        structural.insert(
            "Workspace".into(),
            vec![StructuralPathChange::Children {
                parent: vec!["Workspace".into()],
                child_names: Some(BTreeSet::from(["Spawn".into()])),
            }],
        );
        let entry = VerifiedFullPush {
            connections: Vec::new(),
            input: json!({}),
            project: ProjectSnapshot { entries },
            paths: vec![PathBuf::from("src")],
            proof: json!({"id": "proof-1"}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: None,
            left: LeftAlone::default(),
            pushed_from_pull: Some(Box::new(PushedFromPull {
                sourcemap: BTreeMap::new(),
                services: BTreeSet::from(["Workspace".into()]),
                paths_moved: BTreeSet::from(["Workspace".into()]),
                structural,
            })),
            relay: None,
        };
        let mut held = Some(entry);
        let scoped = plan_scoped_pull_after_push(&mut held)
            .unwrap()
            .expect("must return scoped pull plan");
        assert!(
            scoped.services.contains("Workspace"),
            "pushed service must be captured"
        );
        assert!(
            scoped.services.contains("ReplicatedStorage"),
            "service referring to moved Workspace.Spawn must be captured"
        );
        assert!(
            !scoped.services.contains("ServerStorage"),
            "unrelated ServerStorage must NOT be captured"
        );
    }
}
