use std::borrow::Cow;
use std::ops::ControlFlow;

use super::*;

/// A push the Studio review held (`heldForReview`) or skipped applied no
/// change, however many it listed.
pub(crate) fn push_applied_nothing(summary: &Map<String, Value>) -> bool {
    ["heldForReview", "skippedByReview", "verifyOnly"]
        .iter()
        .any(|key| summary.get(*key) == Some(&Value::Bool(true)))
}

/// Whether a push found nothing to send: Studio held all of it.
pub(crate) fn queued_nothing(summary: &Map<String, Value>) -> bool {
    (["instanceQueued", "sourceQueued", "propertyQueued"].iter())
        .all(|key| summary.get(*key).and_then(Value::as_f64) == Some(0.0))
}

/// Hands the previous push's native attribute observer over to the fresh
/// lease: the old one stops only once the proof check inside the lease has
/// passed, and the new relay starts from the path the state names.
pub(super) fn arm_native_attribute_relay(
    state: &Value,
    bridge: &BridgeServer,
    services: &[String],
    previous: &mut Option<NativeRelay>,
    current: &mut Option<NativeRelay>,
) -> Result<()> {
    if state["nativeRelayContinued"] == true {
        return Ok(());
    }
    drop(previous.take());
    let Some(path) = state
        .get("nativeAttributeRelay")
        .filter(|value| !value.is_null())
    else {
        return Ok(());
    };
    let path = serde_json::from_value::<Vec<String>>(path.clone())?;
    let pid = crate::editor::review::studio_pid_for_bridge(bridge)?;
    let title = crate::editor::review::studio_title_for_bridge(bridge, pid)?;
    match crate::studio::native::serializer::begin_attribute_relay(pid, &title, services, &path) {
        Ok(observation) => *current = Some(observation),
        Err(error) => log_global(
            5,
            format_args!("[renium] native attribute relay unavailable: {error:#}"),
        ),
    }
    Ok(())
}

/// Begins the native attribute observer that the plugin waits for before Live
/// Sync tracks Studio. Without it the plugin connects to every instance.
pub(crate) fn begin_live_relay(
    bridge: &BridgeServer,
    runtime_id: &str,
    services: &[String],
    state: &Value,
) {
    let mut relay = None;
    if let Err(error) = arm_native_attribute_relay(state, bridge, services, &mut None, &mut relay) {
        log_global(
            5,
            format_args!("[renium] native attribute relay unavailable: {error:#}"),
        );
    }
    if let Some(relay) = relay {
        (bridge.live_attribute_relays.lock_recover()).insert(runtime_id.to_string(), relay);
    }
}

enum VerifiedFullPushReuse {
    Unchanged(Map<String, Value>),
    Continue(Option<Box<VerifiedFullPushCandidate>>),
}

pub(super) fn is_whole_project_push(
    services: &[String],
    push_args: &PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
    replace: bool,
) -> Result<bool> {
    if guard.is_some() {
        return Ok(false);
    }
    if replace {
        return Ok(true);
    }
    let all_services = sync_services();
    if services.len() != all_services.len()
        || !services
            .iter()
            .all(|service| all_services.contains(service))
        || !push_args.changed_paths.is_empty()
        || !push_args.changed_paths_files.is_empty()
        || push_args.sends_parts_of_stores()
    {
        return Ok(false);
    }
    crate::editor::sync::project_files_say_all(push_args)
}

/// What the baseline of the whole project says of a push that names services.
enum NamedPush {
    Unchanged(Map<String, Value>),
    /// Nothing else changed either, so it is the push of the whole project.
    AllThatChanged,
    /// Studio is as held, so the whole project is compared and what the push
    /// does not name stays aside.
    Beside,
    Part,
}

/// The services a push goes through, whether it replaces them and whether they
/// are the whole project.
type PushScope<'a> = (&'a [String], bool, bool);

/// The scope of a push, unless it has its answer already.
fn push_scope<'a>(
    (context, bridge): (&BoundContext, &BridgeServer),
    (services, all_services): (&'a [String], &'a [String]),
    push_args: &mut PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
    (replace, lost, sent_again): (bool, &[PathBuf], bool),
) -> Result<ControlFlow<Map<String, Value>, PushScope<'a>>> {
    let whole = is_whole_project_push(services, push_args, guard, replace)?;
    if whole || guard.is_some() {
        return Ok(ControlFlow::Continue((services, replace, whole)));
    }
    let named = named_push(context, bridge, services, (push_args, sent_again))?;
    Ok(match named {
        NamedPush::Unchanged(answer) => ControlFlow::Break(answer),
        NamedPush::Part => ControlFlow::Continue((services, replace, whole)),
        NamedPush::AllThatChanged if push_args.sends_parts_of_stores() => {
            ControlFlow::Continue((all_services, false, true))
        }
        NamedPush::Beside => {
            name_only(push_args, services);
            ControlFlow::Continue((all_services, false, true))
        }
        NamedPush::AllThatChanged => {
            push_args.paths.clear();
            push_args.changed_paths.clear();
            push_args.changed_paths_files.clear();
            let replaces = lost.is_empty()
                && crate::editor::sync::native_editor_full_push_eligible(push_args)?;
            let whole = is_whole_project_push(all_services, push_args, guard, replaces)?;
            ControlFlow::Continue((all_services, replaces, whole))
        }
    })
}

/// Has a push that looks at all send what it names of `services` alone.
fn name_only(push_args: &mut PushEditorChangesArgs, services: &[String]) {
    if !push_args.only_named {
        push_args.services = services.to_vec();
        push_args.only_named = true;
    }
}

/// The push makes something anew, and looked at some services alone: what
/// leads to it can stand in the others.
#[derive(Debug)]
pub(super) struct LedToFromElsewhere;

impl std::error::Error for LedToFromElsewhere {}

impl std::fmt::Display for LedToFromElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Other services can refer to what this push makes anew")
    }
}

fn named_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    (push_args, sent_again): (&PushEditorChangesArgs, bool),
) -> Result<NamedPush> {
    if services.is_empty() {
        return Ok(NamedPush::Part);
    }
    let all_services = sync_services();
    if !services
        .iter()
        .all(|service| all_services.contains(service))
    {
        return Ok(NamedPush::Part);
    }
    if !crate::editor::sync::project_files_say_all(push_args).unwrap_or(false) {
        return Ok(NamedPush::Part);
    }
    let Ok(plain_input) = plain_push_input(push_args) else {
        return Ok(NamedPush::Part);
    };
    let followed = take_followed_baseline(context, bridge, &plain_input);
    let held = followed.and_then(FollowedBaseline::with_files);
    let Some(mut cached) = held.and_then(|held| held.beside_syncs(context, bridge)) else {
        return Ok(NamedPush::Part);
    };
    let mut check = || -> Result<NamedPush> {
        let root = &push_args.project.project_root;
        let named = crate::snapshot::export::service_publish_paths(
            root,
            &push_args.project.src_root,
            services,
        )?;
        let others = (cached.paths.iter())
            .filter(|path| !named.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        let mut same = |paths: &[PathBuf]| {
            cached.says_nothing_new(push_args.replace_studio, |project| {
                snapshot_matches_disk_subset(root, paths, project)
            })
        };
        let unchanged = !sent_again && same(&named)?;
        let names_part = push_args.only_named && !push_args.chooses_by_id();
        let all_that_changed =
            !unchanged && !push_args.replace_studio && !names_part && same(&others)?;
        let is_beside = !push_args.replace_studio
            && !push_args.sends_parts_of_stores()
            && push_args.merged_from.is_none()
            && !requires_temporary_stage(root)?;
        let is_known = unchanged || all_that_changed || is_beside;
        if !is_known || !held_proof_matches(context, bridge, &cached)? {
            return Ok(NamedPush::Part);
        }
        if all_that_changed {
            return Ok(NamedPush::AllThatChanged);
        }
        if !unchanged {
            return Ok(NamedPush::Beside);
        }
        cached.renew();
        cached.tell()?;
        own_changes::unchanged_answer(context, bridge, services, &cached.left)
            .map(NamedPush::Unchanged)
    };
    let check = check();
    if let Some(runtime) = context.runtime_id.as_deref() {
        bridge
            .verified_full_pushes
            .lock_recover()
            .insert(runtime.to_string(), cached);
    }
    Ok(check.unwrap_or_else(|error| {
        log_global(
            5,
            format_args!("[renium] baseline: scoped service pre-check skipped: {error:#}"),
        );
        NamedPush::Part
    }))
}

/// The folders without a file that the last push had and the project lost since.
pub(super) fn lost_folders(context: &BoundContext, bridge: &BridgeServer) -> HashSet<PathBuf> {
    let held = bridge.verified_full_pushes.lock_recover();
    let runtime = context.runtime_id.as_ref();
    let Some(held) = runtime.and_then(|runtime| held.get(runtime)) else {
        return HashSet::new();
    };
    let is_folder = |entry: &SnapshotEntry| *entry == SnapshotEntry::Directory;
    let entries = &held.project.entries;
    (entries.iter())
        .filter(|(path, entry)| {
            is_folder(entry)
                && entries
                    .at_and_below(path)
                    .all(|(_, entry)| is_folder(entry))
                && !matches!(held.left.files.get(*path), Some(None))
                && !Path::new(&context.root).join(path).exists()
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// Whether the last push left the folders that came and went in Studio since,
/// where that is held: no file tells which side an empty one is new to.
struct HadFolders(Option<HashMap<PathBuf, bool>>);

impl HadFolders {
    /// `moved` has what Studio held before wherever it changed.
    fn before(moved: Option<&HeldEntries>) -> Self {
        let was_there = |was: &Option<SnapshotEntry>| match was {
            None => Some(false),
            Some(SnapshotEntry::Directory) => Some(true),
            Some(_) => None,
        };
        Self(moved.map(|moved| {
            let folders = moved.iter();
            folders
                .filter_map(|(path, was)| Some((path.clone(), was_there(was)?)))
                .collect()
        }))
    }

    /// Those of the empty `folders` one side has that a push sends, which are all
    /// where it `keeps` nothing of Studio's own, and those that both had then.
    fn sent(
        &self,
        mut folders: Vec<PathBuf>,
        keeps: bool,
        (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
        left: &LeftAlone,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let had = |path: &&PathBuf| {
            let before = self.0.as_ref().is_some_and(|moved| {
                let before = moved.get(*path).copied();
                before.unwrap_or_else(|| studio.entries.contains_key(*path))
            });
            before && !matches!(left.files.get(*path), Some(None))
        };
        let had = folders.iter().filter(had).cloned().collect::<Vec<_>>();
        if keeps {
            folders.retain(|path| project.entries.contains_key(path) != had.contains(path));
        }
        (folders, had)
    }
}

/// A full push whose files match the last verified one answers "unchanged"
/// when Studio still carries that push's proof; otherwise the candidate is
/// handed on so the new push can continue its native observers.
fn reuse_verified_full_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    push_args: &PushEditorChangesArgs,
    (eligible, sent_again): (bool, bool),
) -> Result<VerifiedFullPushReuse> {
    let candidate = if eligible {
        take_verified_full_push(context, bridge, services, push_args)?
    } else {
        None
    };
    if let Some(candidate) = &candidate {
        write_lost_record(context, bridge, &candidate.cached)?;
    }
    if candidate
        .as_ref()
        .is_some_and(|candidate| candidate.files_unchanged && !sent_again)
        && held_proof_matches(
            context,
            bridge,
            &candidate.as_ref().expect("checked above").cached,
        )?
    {
        let mut candidate = candidate.expect("checked above");
        log_global(5, format_args!("[renium] baseline: full push unchanged"));
        candidate.cached.tell()?;
        let left = &candidate.cached.left;
        let answer = own_changes::unchanged_answer(context, bridge, services, left)?;
        if let Some(runtime) = context.runtime_id.as_deref() {
            candidate.cached.renew();
            bridge
                .verified_full_pushes
                .lock_recover()
                .insert(runtime.to_string(), candidate.cached);
        }
        return Ok(VerifiedFullPushReuse::Unchanged(answer));
    }
    let candidate = candidate.and_then(|candidate| {
        Some(VerifiedFullPushCandidate {
            cached: candidate.cached.settled()?,
            ..candidate
        })
    });
    Ok(VerifiedFullPushReuse::Continue(candidate.map(Box::new)))
}

/// Writes the record of the last sync again from what is `held` of it, where
/// that is gone (`git clean`).
pub(super) fn write_lost_record(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &VerifiedFullPush,
) -> Result<()> {
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let record = pull_state_path(Path::new(&context.root), &key);
    if !held.left.changed.is_empty()
        || record.exists()
        || !synced_files(context, bridge)?.hashes.is_empty()
    {
        return Ok(());
    }
    let (paths, mut files) = (&held.paths, held.project.clone());
    for (path, was) in &held.left.files {
        match was {
            Some(was) => files.entries.insert(path.clone(), was.clone()),
            None => files.entries.remove(path),
        };
    }
    let same = MergeChanges::default();
    let (same, sides) = (Some((&paths[..], &same)), (&files, &files));
    let learned = super::open_place::learn_studio(context, bridge, sides, same)?;
    remember_beside_edits(context, bridge, paths, &files)?;
    learned.keep(context, bridge)
}

type ReadForPush = (ExportProjectStage, Option<ProjectSnapshot>);

/// The stage of a push. In a project that maps files the push goes by one
/// read of the project, which it gives: what others write in the meantime goes
/// out with the next push. Where `held` says what Studio has, that is all it
/// needs so far; a capture of Studio goes over a copy of the files, which are
/// then what was read.
fn read_for_push(
    root: &Path,
    src_dir: &Path,
    services: &[String],
    held: bool,
) -> Result<ReadForPush> {
    let _listed = crate::system::listing::ListedOnce::begin();
    let maps = requires_temporary_stage(root)?;
    if maps && !held {
        let stage = ExportProjectStage::create(root, src_dir, services)?;
        let project = capture_snapshot(&stage.project_root, stage.publish_paths())?;
        return Ok((stage, Some(project)));
    }
    let stage = ExportProjectStage::create_for_comparison(root, src_dir, services)?;
    let project = maps.then(|| capture_snapshot(root, stage.publish_paths()));
    Ok((stage, project.transpose()?))
}

/// What `read` gives, or `begun` did, once more where a file was gone for a
/// moment.
fn stage_for_push(
    (context, bridge): (&BoundContext, &BridgeServer),
    root: &Path,
    read: impl Fn() -> Result<ReadForPush>,
    begun: Option<Result<ReadForPush>>,
) -> Result<ReadForPush> {
    let (stage, project) = begun.unwrap_or_else(&read)?;
    if FILES_GO_FOR_A_MOMENT && let Some(project) = &project {
        let scopes = ScopeSet::new(stage.publish_paths());
        let synced = synced_files(context, bridge)?;
        let before = synced.hashes.keys().filter(|path| scopes.contains(path));
        if misses_a_file(root, before, project) {
            list_again();
            return read();
        }
    }
    Ok((stage, project))
}

/// The services in which only a capture says what Studio has, where `held`
/// holds the rest: a file that moved since and is neither a script nor a
/// store describes instances no store holds.
fn described_services(
    context: &BoundContext,
    held: &ProjectSnapshot,
    files: &ProjectSnapshot,
) -> Vec<String> {
    let described = (held.entries.iter().chain(&files.entries))
        .filter(|(path, entry)| {
            **entry != SnapshotEntry::Directory
                && !super::merge::is_source_path(path)
                && !(path.file_name().and_then(|name| name.to_str()))
                    .is_some_and(is_service_settings_file_name)
                && held.entries.get(*path) != files.entries.get(*path)
        })
        .map(|(path, _)| path.clone())
        .collect();
    services_for_snapshot_paths(context, &described)
}

/// How a push reads its stores. Where no package is enforced and nothing
/// but stores and script files differs between the project and Studio, it
/// reads each store by its changed instances, and its plan says whether that
/// holds (`plan_reads_changed_alone`). A script is found among them by its
/// name and its place, which every instance keeps, and a script file that
/// adds an instance to its store or takes one away reads that store whole.
pub(super) fn stores_read_of(
    unenforced: bool,
    paths: &HashSet<PathBuf>,
    project: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> StoresRead {
    let only_stores_differ = paths.iter().all(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
            || super::merge::is_source_path(path)
            || project.entries.get(path) == studio.entries.get(path)
    });
    if unenforced && only_stores_differ {
        StoresRead::ChangedOfBoth
    } else {
        StoresRead::Changed
    }
}

/// How a push that replaces nothing reads its stores to compare them: by
/// their changed instances under the conditions of a push that replaces
/// (`stores_read_of`), where it takes every instance of a store as the files
/// hold it.
fn stores_compared_of(
    unenforced: bool,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    args: &crate::cli::PushEditorChangesArgs,
) -> Result<StoresRead> {
    let paths = unlike_paths(project, studio);
    Ok(match stores_read_of(unenforced, &paths, project, studio) {
        StoresRead::ChangedOfBoth if crate::editor::sync::project_pushes_stores_as_held(args)? => {
            StoresRead::ChangedOfBoth
        }
        _ => StoresRead::Changed,
    })
}

/// The import carried the instances these documents left in their store
/// files to Studio, and what verifies it reads those files. A document read
/// by its changed instances beside Studio's copy read the same way stays: it
/// is the proof that every other instance is the one Studio held.
fn leave_unread_documents(prepared: &mut HashMap<PathBuf, PreparedPushVerification>) {
    use crate::settings::equivalence::holds_unread_instances;
    for verified in prepared.values_mut() {
        if verified
            .desired
            .as_deref()
            .is_some_and(holds_unread_instances)
            && !holds_unread_instances(&verified.previous)
        {
            verified.desired = None;
        }
    }
}

/// Splits prepared settings changes into documents for the staged push and
/// entries retained for post-push verification. Large v12 block stores that
/// are not sparse on both sides are verified row-by-row from raw bytes, so
/// their `previous` documents are dropped immediately and `desired` is not
/// pinned across mutation and readback.
#[allow(clippy::type_complexity)]
pub(super) fn split_prepared_settings_for_push(
    prepared_settings: HashMap<PathBuf, PreparedEditorSettingsChange>,
    project: &ProjectSnapshot,
) -> Result<(
    HashMap<String, Arc<SettingsBytecode>>,
    HashMap<PathBuf, PreparedPushVerification>,
)> {
    let mut prepared_documents = HashMap::with_capacity(prepared_settings.len());
    let mut prepared_verification = HashMap::with_capacity(prepared_settings.len());
    for (path, change) in prepared_settings {
        let service = settings_service_name(&path, &change.current, &change.previous)?;
        let desired = Arc::new(change.current);
        prepared_documents.insert(service, Arc::clone(&desired));
        let is_large = matches!(
            project.entries.get(&path),
            Some(SnapshotEntry::File(_))
                if desired.instances.len() >= super::verify::rows::MIN_ROWS
        );
        let both_sparse = crate::settings::equivalence::holds_unread_instances(&desired)
            && crate::settings::equivalence::holds_unread_instances(&change.previous);
        let small_previous = change.previous.instances.len() < super::verify::rows::MIN_ROWS;
        if is_large && !both_sparse {
            if small_previous {
                prepared_verification.insert(
                    path,
                    PreparedPushVerification {
                        previous: change.previous,
                        desired: None,
                    },
                );
            } else {
                drop_settings_document(change.previous);
            }
        } else {
            prepared_verification.insert(
                path,
                PreparedPushVerification {
                    previous: change.previous,
                    desired: Some(desired),
                },
            );
        }
    }
    Ok((prepared_documents, prepared_verification))
}

/// The plan as it is carried out: one made from the changed instances of
/// both copies that the instances that differ do not carry out
/// (`plan_reads_changed_alone`) is made again from the whole copies of its
/// stores: of each of them, or for a move between stores of the ones where
/// an unread instance refers to what moved. `replace` says which comparison
/// prepared them.
pub(super) fn plan_from_whole_stores(
    (stores_read, replace, plan): (StoresRead, bool, ReconcilePushPlan),
    snapshots: (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<ReconcilePushPlan> {
    plan_from_whole_stores_with(
        (stores_read, replace, true, plan),
        snapshots,
        differences,
        prepared_settings,
    )
}

pub(super) fn plan_from_whole_stores_with(
    (stores_read, replace, include_reconciled_services, plan): (
        StoresRead,
        bool,
        bool,
        ReconcilePushPlan,
    ),
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<ReconcilePushPlan> {
    let service_of = |path: &Path, change: &PreparedEditorSettingsChange| {
        settings_service_name(path, &change.current, &change.previous).ok()
    };
    // The values of a new instance are the import's to read, and those that it
    // does not bring are read once it is built.
    let lacks_values = |path: &Path, change: &PreparedEditorSettingsChange| {
        let service = service_of(path, change);
        let created = service.and_then(|service| plan.recreated_instances.get(&service));
        crate::settings::equivalence::unread_ids(&change.current)
            .any(|id| !created.is_some_and(|created| created.contains(id)))
    };
    let has_unread_replacement = prepared_settings.iter().any(|(path, change)| {
        lacks_values(path, change)
            && !crate::settings::equivalence::holds_unread_instances(&change.previous)
            && (!service_has_only_native_containers(&change.previous)
                || !service_of(path, change)
                    .is_some_and(|service| plan.initial_native_services.contains(&service)))
    });
    let has_sparse_current =
        (prepared_settings.iter()).any(|(path, change)| lacks_values(path, change));
    if ((stores_read != StoresRead::ChangedOfBoth && !has_sparse_current)
        || plan_reads_changed_alone(&plan))
        && !has_unread_replacement
        && plan.unread_referrers.is_empty()
    {
        return Ok(plan);
    }
    let moved = super::replacement::moved_between_stores(&plan);
    let mut read_whole = Vec::new();
    for (path, change) in prepared_settings.iter() {
        let unread = lacks_values(path, change);
        let in_native = service_of(path, change)
            .is_some_and(|service| plan.initial_native_services.contains(&service));
        let whole = match &moved {
            Some(ids) => {
                unread
                    && super::replacement::unread_instance_refers(
                        project.entries.get(path),
                        &change.current,
                        ids,
                    )?
            }
            None if replace || in_native => !service_has_only_native_containers(&change.previous),
            None => unread,
        };
        if whole || plan.unread_referrers.contains(path) {
            read_whole.push(path.clone());
        }
    }
    if read_whole.is_empty() {
        return Ok(plan);
    }
    if !replace {
        for path in read_whole {
            if let Some(change) = prepared_settings.get_mut(&path) {
                let copies = (project.entries.get(&path), studio.entries.get(&path));
                super::unlike_rows::read_the_rest(change, copies)?;
            }
        }
        return reconciliation_push_plan_for_paths_with_prepared_settings(
            studio,
            project,
            differences,
            prepared_settings,
            include_reconciled_services,
            false,
        );
    }
    // A store that is imported is prepared the same way either time.
    let paths = read_whole.into_iter().collect::<HashSet<_>>();
    let mut whole = HashMap::new();
    prepare_project_replacement_from(project, studio, &paths, &mut whole, StoresRead::Changed)?;
    anyhow::ensure!(
        whole.len() == paths.len(),
        "The stores of this push differ another way when read whole; retry the push"
    );
    prepared_settings.extend(whole);
    reconciliation_push_plan_for_paths_with_prepared_settings(
        studio,
        project,
        differences,
        prepared_settings,
        include_reconciled_services,
        false,
    )
}

fn scoped_push_capture_services(
    services: &[String],
    described: Vec<String>,
    eligible: bool,
    scoped_baseline: Option<&ProjectSnapshot>,
    initial_state: &Value,
) -> Option<StudioMoved> {
    let held_project = scoped_baseline.filter(|_| eligible)?;
    let mut moved = StudioMoved::default();
    // A proof that matches says Studio moved nowhere.
    if initial_state["pushProofMatches"] != true {
        let scope = ProofScope::parse(&initial_state["pushProofScope"]);
        match super::coordinator::moved_services(StudioMoved::of(scope), held_project) {
            Ok(Ok(in_studio)) => moved = in_studio,
            Ok(Err(reason)) => {
                log_global(
                    5,
                    format_args!("[renium] scoped push capture unavailable: {reason}"),
                );
                return None;
            }
            Err(error) => {
                log_global(
                    5,
                    format_args!("[renium] scoped push capture error: {error:#}"),
                );
                return None;
            }
        }
    }
    for service in described {
        moved.services.insert(service.clone());
        moved.touched.insert(service, None);
    }
    for of in [&mut moved.services, &mut moved.referring] {
        of.retain(|service| services.contains(service));
    }
    Some(moved)
}

/// `baseline` as Studio holds it now, which `moved` since in `services`, with
/// what the baseline held there and those captured whole. Given what pushes
/// `sent` since, it is what a pull makes of the files.
pub(super) fn capture_scoped_push_baseline(
    context: &BoundContext,
    bridge: &BridgeServer,
    root: &Path,
    (services, moved): (&[String], &StudioMoved),
    (stage, requires_stage): (&ExportProjectStage, bool),
    (mut baseline, sent): (ProjectSnapshot, Option<&Sent>),
) -> Result<(ProjectSnapshot, HeldEntries, Vec<String>)> {
    let moved = &moved.clone().mapped_whole(root)?;
    let mut taken = match context.runtime_id.as_deref() {
        Some(runtime) => super::instance_pull::touched_stores(
            (bridge, runtime),
            (&baseline, sent.unwrap_or(&Sent::default())),
            (None, sent.is_some()),
            (moved, false),
        )?,
        None => TouchedStores::none(moved.captured()),
    };
    if sent.is_none() && !taken.stores.is_empty() {
        // The references of a store in another order name the files' places,
        // those of a captured instance Studio's.
        let places = studio_order::places_at_sync(&synced_files(context, bridge)?)?;
        for store in &taken.stores {
            if let Some(mut now) = store.now.clone()
                && places.refer(&mut now)?
            {
                taken.whole.insert(store.service.clone());
            }
        }
    }
    let whole = (taken.whole.into_iter())
        .filter(|service| services.contains(service))
        .collect::<Vec<_>>();
    let mut moved = (taken.stores.into_iter())
        .map(|store| (store.path, store.now.map(SnapshotEntry::File)))
        .collect::<HeldEntries>();
    if !whole.is_empty() {
        log_global(
            5,
            format_args!(
                "[renium] scoped push capture: services=[{}]",
                whole.join(", ")
            ),
        );
        let captured = if requires_stage {
            let src_dir = bound_context::source_dir(context)?;
            let mut part = ExportProjectStage::create(root, &src_dir, &whole)?;
            if matches!(*stage.unkept.lock_recover(), UnkeptValues::Replaced) {
                part.unkept = Mutex::new(UnkeptValues::Replaced);
            }
            let (part, captured) =
                capture_studio_services_with_stage(context, bridge, &whole, false, part)?;
            stage.take_unheld(&part);
            captured
        } else {
            capture_studio_services_in_memory_options(
                context, bridge, &whole, stage, false, true, None,
            )?
            .0
        };
        let scope_set = ScopeSet::new(&crate::snapshot::export::service_publish_paths(
            root,
            &bound_context::source_dir(context)?,
            &whole,
        )?);
        moved.extend(
            (baseline.entries.keys())
                .filter(|path| scope_set.contains(path))
                .map(|path| (path.clone(), None)),
        );
        moved.extend((captured.entries.into_iter()).map(|(path, entry)| (path, Some(entry))));
    }
    baseline.exchange(&mut moved);
    Ok((baseline, moved, whole))
}

pub(super) type BulkPatches = HashMap<PathBuf, crate::editor::types::EditorBulkPropertyPatch>;

/// Tells what a push sends for the stores `paths`: the plain property values
/// as one patch a store, and the instances that differ in more prepared one by
/// one. Answers the stores told that way; the others are for the caller.
pub(super) fn bulk_differences(
    paths: &[&PathBuf],
    snapshots: (&ProjectSnapshot, &ProjectSnapshot),
    aligned_studio: &HashMap<PathBuf, SettingsBytecode>,
    has_changed_sources: bool,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    bulk_patches: &mut BulkPatches,
) -> Result<HashSet<PathBuf>> {
    let found = paths
        .par_iter()
        .map(|path| {
            let paired = aligned_studio.get(*path);
            bulk_difference(path, snapshots, paired, has_changed_sources)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut told = HashSet::new();
    for (path, found) in paths.iter().zip(found) {
        let Some((patch, prepared)) = found else {
            continue;
        };
        if let Some(patch) = patch {
            bulk_patches.insert((*path).clone(), patch);
        }
        if let Some(prepared) = prepared {
            prepared_settings.insert((*path).clone(), prepared);
        }
        told.insert((*path).clone());
    }
    Ok(told)
}

type BulkDifference = (
    Option<crate::editor::types::EditorBulkPropertyPatch>,
    Option<PreparedEditorSettingsChange>,
);

fn bulk_difference(
    path: &Path,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    paired: Option<&SettingsBytecode>,
    has_changed_sources: bool,
) -> Result<Option<BulkDifference>> {
    use crate::settings::bytecode::blocks::bulk_diff::{BulkDiffOutcome, diff_v12_bulk_paired};
    let (
        Some(service_name),
        Some(SnapshotEntry::File(desired_bytes)),
        Some(SnapshotEntry::File(observed_bytes)),
    ) = (
        super::replacement::settings_path_service_name(path),
        project.entries.get(path),
        studio.entries.get(path),
    )
    else {
        return Ok(None);
    };
    let log = |outcome: std::fmt::Arguments<'_>| {
        crate::app::output::log_global(
            4,
            format_args!("[renium] delta bulk route ({service_name}): {outcome}"),
        );
    };
    let started = Instant::now();
    let outcome = diff_v12_bulk_paired(desired_bytes, observed_bytes, service_name, paired, &[])?;
    log_reconcile_timing("bulk property diff", started);
    Ok(match outcome {
        BulkDiffOutcome::Unchanged => {
            log(format_args!("unchanged ({})", path.display()));
            Some((None, None))
        }
        BulkDiffOutcome::Patch(patch) => {
            log(format_args!(
                "bulk patch instances={} fields={}",
                patch.instance_count, patch.field_count
            ));
            Some((Some(patch), None))
        }
        BulkDiffOutcome::Hybrid(mut hybrid) => {
            let patch = hybrid.patch.take();
            let Some(prepared) = super::replacement::prepare_hybrid_bulk_delta(
                desired_bytes,
                observed_bytes,
                *hybrid,
                has_changed_sources,
            )?
            else {
                log(format_args!("hybrid rejected, falling back to full diff"));
                return Ok(None);
            };
            log(format_args!(
                "hybrid bulk_instances={} delta={}",
                patch.as_ref().map_or(0, |patch| patch.instance_count),
                prepared.is_some()
            ));
            Some((patch, prepared))
        }
        BulkDiffOutcome::Fallback => {
            log(format_args!("fallback to full diff"));
            None
        }
    })
}

/// The stores among `paths` whose copies differ and that `bulk` takes.
fn differing_stores<'a>(
    paths: &'a HashSet<PathBuf>,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    bulk: &BulkStores,
) -> Vec<&'a PathBuf> {
    paths
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
                && project.entries.get(*path) != studio.entries.get(*path)
                && bulk.take(path)
        })
        .collect()
}

pub(super) fn changes_sources(
    paths: &HashSet<PathBuf>,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
) -> bool {
    paths.iter().any(|path| {
        super::merge::is_source_path(path) && project.entries.get(path) != studio.entries.get(path)
    })
}

fn collect_delta_bulk_differences(
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    bulk: &BulkStores,
    stores_read: StoresRead,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    bulk_patches: &mut BulkPatches,
) -> Result<HashSet<PathBuf>> {
    let paths = unlike_paths(project, studio);
    let told = bulk_differences(
        &differing_stores(&paths, (project, studio), bulk),
        (project, studio),
        &HashMap::new(),
        changes_sources(&paths, (project, studio)),
        prepared_settings,
        bulk_patches,
    )?;
    let without_told = |snapshot: &ProjectSnapshot| {
        let mut rest = snapshot.clone();
        rest.entries.retain(|path, _| !told.contains(path));
        rest
    };
    let mut diffs = snapshot_differences_prepared(
        &without_told(project),
        &without_told(studio),
        Some(prepared_settings),
        stores_read == StoresRead::ChangedOfBoth,
    )?;
    diffs
        .extend(told.into_iter().filter(|path| {
            bulk_patches.contains_key(path) || prepared_settings.contains_key(path)
        }));
    Ok(diffs)
}

/// The plan for `differences`, with the bulk patches of the stores that are
/// not read whole after all.
pub(super) fn plan_with_bulk_patches(
    (stores_read, replace, include_reconciled_services): (StoresRead, bool, bool),
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    mut bulk_patches: BulkPatches,
) -> Result<ReconcilePushPlan> {
    let non_bulk_differences = differences
        .iter()
        .filter(|path| !bulk_patches.contains_key(*path) || prepared_settings.contains_key(*path))
        .cloned()
        .collect::<HashSet<_>>();
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        studio,
        project,
        &non_bulk_differences,
        prepared_settings,
        include_reconciled_services,
        false,
    )?;
    let hybrid_sparse_paths = bulk_patches
        .keys()
        .filter(|path| {
            prepared_settings.get(*path).is_some_and(|change| {
                crate::settings::equivalence::holds_unread_instances(&change.current)
            })
        })
        .cloned()
        .collect::<HashSet<_>>();
    let mut plan = plan_from_whole_stores_with(
        (stores_read, replace, include_reconciled_services, plan),
        (project, studio),
        &non_bulk_differences,
        prepared_settings,
    )?;
    drop_promoted_bulk_patches(&mut bulk_patches, &hybrid_sparse_paths, prepared_settings);
    let mut bulk_entries = bulk_patches.into_iter().collect::<Vec<_>>();
    bulk_entries.sort_by(|left, right| left.0.cmp(&right.0));
    for (path, patch) in bulk_entries {
        plan.bulk_property_paths.push(path);
        plan.bulk_property_patches.push(patch);
    }
    Ok(plan)
}

pub(super) fn requires_temporary_stage(root: &Path) -> Result<bool> {
    Ok(config::try_load_project(None, Some(root))?
        .as_ref()
        .map(config::project_requires_temporary_stage)
        .transpose()?
        .unwrap_or(false))
}

/// The stores whose changed values go to Studio as one patch each.
pub(super) enum BulkStores {
    None,
    All,
    /// Those of the services with files of their own, in a project that
    /// composes others.
    Own(config::OwnFiles),
}

impl BulkStores {
    pub(super) fn of(
        bridge: &BridgeServer,
        root: &Path,
        (requires_stage, enforces_links): (bool, bool),
    ) -> Result<Self> {
        let takes_any = !enforces_links
            && crate::editor::sync::files_to_studio_filter_rules(root)?.is_none()
            && bridge
                .cached_bridge_info_for_target(BridgeTarget::Edit)
                .is_ok_and(|info| info.bulk_property_patch);
        if !takes_any || !requires_stage {
            return Ok(if takes_any { Self::All } else { Self::None });
        }
        let loaded = config::try_load_project(None, Some(root))?.filter(|loaded| {
            loaded.project.adapters.is_empty()
                && loaded.project.root.ignore_unknown_instances != Some(true)
        });
        Ok(match loaded {
            Some(loaded) => Self::Own(config::OwnFiles::of(&loaded)?),
            None => Self::None,
        })
    }

    pub(super) fn take(&self, store: &Path) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Own(own) => crate::project::storage::store_target(store)
                .is_some_and(|target| matches!(&target[..], [service] if own.hold(service))),
        }
    }
}

fn drop_promoted_bulk_patches(
    bulk_patches: &mut BulkPatches,
    hybrid_sparse_paths: &HashSet<PathBuf>,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) {
    bulk_patches.retain(|path, patch| {
        if hybrid_sparse_paths.contains(path)
            && prepared_settings.get(path).is_some_and(|change| {
                !crate::settings::equivalence::holds_unread_instances(&change.current)
            })
        {
            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] delta bulk route ({}): dropped bulk patch after whole-store re-plan",
                    patch.service
                ),
            );
            return false;
        }
        true
    });
}

/// What ends the tracking lease with the commit of a push of values or scripts
/// alone, beside what `request` asks of Studio then.
pub(super) fn inline_release_tracking(
    plan: &ReconcilePushPlan,
    request: Value,
    tracking_release: &StudioTrackingGuardRelease<'_>,
    transforms_files: bool,
    has_link_enforcement: bool,
) -> Option<Value> {
    let (scripts, values) = (&plan.changed_paths, &plan.bulk_property_patches);
    if scripts.is_empty() == values.is_empty()
        || !(scripts.iter()).all(|path| is_source_path(path))
        || !(values.iter()).all(|patch| patch.package_targets.is_empty())
        || !plan.target_settings_ids.is_empty()
        || !plan.initial_native_services.is_empty()
        || !plan.extra_property_changes.is_empty()
        || transforms_files
        || has_link_enforcement
        || tracking_release.guard_id.is_none()
    {
        return None;
    }
    Some(tracking_release.request(request))
}

pub(super) struct ZeroCaptureContext<'a> {
    pub(super) context: &'a BoundContext,
    pub(super) bridge: &'a BridgeServer,
    pub(super) services: &'a [String],
    pub(super) root: &'a Path,
    pub(super) src_dir: &'a Path,
    pub(super) source_paths: &'a [PathBuf],
    pub(super) stage: &'a ExportProjectStage,
    pub(super) guard: &'a StudioChangeGuard,
    pub(super) push_args: &'a PushEditorChangesArgs,
    pub(super) initial_state: &'a Value,
    pub(super) cache_input: Option<&'a Value>,
}

#[derive(Default)]
struct ExtractedZeroCapture {
    plan: ReconcilePushPlan,
    prepared_documents: HashMap<String, Arc<SettingsBytecode>>,
    service_rows: HashMap<String, (PathBuf, Vec<usize>)>,
    terrain_restore: Option<(PathBuf, usize)>,
    extra_before: PathMap<SnapshotEntry>,
    extra_mutation_paths: HashSet<PathBuf>,
    virtual_files: Option<Arc<crate::editor::types::VirtualStageFiles>>,
}

fn merge_zero_capture_scoped_services(
    zctx: &ZeroCaptureContext<'_>,
    held_project: &ProjectSnapshot,
    capture_services: &[String],
    extracted: &mut ExtractedZeroCapture,
) -> Result<bool> {
    let scope_set = ScopeSet::new(&crate::snapshot::export::service_publish_paths(
        zctx.root,
        zctx.src_dir,
        capture_services,
    )?);
    let scoped_desired = ProjectSnapshot {
        entries: held_project
            .entries
            .iter()
            .filter(|(path, _)| scope_set.contains(path))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect(),
    };
    let (scoped_studio, _, _) = capture_studio_services_in_memory_options(
        zctx.context,
        zctx.bridge,
        capture_services,
        zctx.stage,
        false,
        true,
        None,
    )?;
    let mut prepared_settings = HashMap::new();
    let (diff_paths, promoted, stores_read) = prepare_replace_push_differences(
        zctx.context,
        zctx.root,
        (&scoped_desired, &scoped_studio),
        (&BulkStores::None, true),
        &mut prepared_settings,
        &mut HashMap::new(),
    )?;
    if !promoted.is_empty() {
        return Ok(false);
    }
    if diff_paths.is_empty() {
        return Ok(true);
    }
    let mut scoped_plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        &scoped_studio,
        &scoped_desired,
        &diff_paths,
        &prepared_settings,
        false,
        true,
    )?;
    scoped_plan = plan_from_whole_stores(
        (stores_read, true, scoped_plan),
        (&scoped_desired, &scoped_studio),
        &diff_paths,
        &mut prepared_settings,
    )?;
    if !scoped_plan.initial_native_services.is_empty() {
        return Ok(false);
    }
    // What refers to a created instance from a store outside the scope is not
    // read here.
    let mut whole = scoped_plan.clone();
    super::append_recreated_reference_pushes(held_project, &prepared_settings, &mut whole)?;
    if (whole.changed_paths.iter()).any(|path| !scoped_desired.entries.contains_key(path)) {
        return Ok(false);
    }
    extracted.virtual_files = stage_replace_push_paths(
        (zctx.root, zctx.stage, false),
        Path::new(&zctx.context.source),
        &scoped_plan,
        &prepared_settings,
        &scoped_desired,
        &scoped_studio,
    )?;
    for (path, change) in prepared_settings {
        let svc = settings_service_name(&path, &change.current, &change.previous)?;
        (extracted.prepared_documents).insert(svc, Arc::new(change.current));
    }
    for path in &diff_paths {
        if let Some(entry) = scoped_studio.entries.get(path) {
            (extracted.extra_before).insert(path.clone(), entry.clone());
        }
        extracted.extra_mutation_paths.insert(path.clone());
    }
    let plan = &mut extracted.plan;
    let bulk_paths = std::mem::take(&mut plan.bulk_property_paths);
    let bulk_patches = std::mem::take(&mut plan.bulk_property_patches);
    let extra_props = std::mem::take(&mut plan.extra_property_changes);
    *plan = scoped_plan;
    plan.bulk_property_paths = bulk_paths;
    plan.bulk_property_patches = bulk_patches;
    plan.extra_property_changes.extend(extra_props);
    Ok(true)
}

fn plan_zero_capture_bulk_restore(
    zctx: &ZeroCaptureContext<'_>,
    held_project: &ProjectSnapshot,
) -> Result<Option<ExtractedZeroCapture>> {
    use crate::settings::bytecode::blocks::bulk_diff::{
        BulkExtractOutcome, extract_v12_bulk_properties_for_classes,
        extract_v12_workspace_terrain_voxels,
    };
    let Some(scope) = ProofBulkScope::parse(&zctx.initial_state["pushProofScope"]) else {
        log_global(
            5,
            format_args!("[renium] zero-capture skipped: pushProofScope unparseable or unknown"),
        );
        return Ok(None);
    };
    if scope.services.is_empty() {
        return Ok(None);
    }
    let service_set: HashSet<&str> = zctx.services.iter().map(String::as_str).collect();
    if scope
        .services
        .iter()
        .any(|svc| !service_set.contains(svc.as_str()))
    {
        return Ok(None);
    }
    if scope.services.contains("Workspace")
        && !scope.terrain_differs
        && scope.expected_terrain_digest.is_none()
    {
        log_global(
            5,
            format_args!("[renium] zero-capture skipped: missing expectedTerrainDigest"),
        );
        return Ok(None);
    }
    let stores = crate::project::structural::store_paths(Path::new(&zctx.context.source))?;
    let mut plan = ReconcilePushPlan::default();
    let mut service_rows = HashMap::new();
    let mut terrain_restore = None;
    let mut capture_services = Vec::new();
    let mut total_instances = 0_usize;
    for service in &scope.services {
        let has_terrain_class_prop = service == "Workspace"
            && scope
                .changed_class_properties
                .get(service)
                .is_some_and(|pairs| pairs.iter().any(|(cls, _)| cls == "Terrain"));
        let can_try_bulk = scope.values_only.contains(service)
            && scope.changed_class_properties.contains_key(service)
            && !(scope.terrain_differs && has_terrain_class_prop);
        let restore_terrain = service == "Workspace"
            && scope.terrain_differs
            && scope.values_only.contains(service)
            && !has_terrain_class_prop
            && (can_try_bulk || scope.terrain_only_workspace);
        let store_entry = stores
            .get(service)
            .and_then(|store_abs| store_abs.strip_prefix(zctx.root).ok())
            .and_then(|store_rel| {
                if let Some(SnapshotEntry::File(desired_bytes)) =
                    held_project.entries.get(store_rel)
                {
                    Some((store_rel, desired_bytes))
                } else {
                    None
                }
            });
        let is_heavy = store_entry.is_some_and(|(_, bytes)| bytes.len() >= 256 * 1024);
        if (can_try_bulk || restore_terrain)
            && let Some((store_rel, desired_bytes)) = store_entry
        {
            let extracted_terrain = if restore_terrain {
                match extract_v12_workspace_terrain_voxels(desired_bytes)? {
                    Some(terrain) => Some(terrain),
                    None => {
                        log_global(
                            5,
                            format_args!(
                                "[renium] zero-capture skipped (Workspace): terrain row unavailable"
                            ),
                        );
                        return Ok(None);
                    }
                }
            } else {
                None
            };
            let mut handled = false;
            if can_try_bulk {
                let class_props = &scope.changed_class_properties[service];
                let phase = Instant::now();
                let outcome =
                    extract_v12_bulk_properties_for_classes(desired_bytes, service, class_props)?;
                if let BulkExtractOutcome::Patch(mut extracted) = outcome {
                    log_reconcile_timing(
                        &format!(
                            "zero-capture bulk extract ({service}, {} instances, {} fields)",
                            extracted.patch.instance_count, extracted.patch.field_count
                        ),
                        phase,
                    );
                    total_instances += extracted.patch.instance_count;
                    if service == "Workspace" && extracted_terrain.is_none() {
                        extracted.patch.expected_terrain_digest =
                            scope.expected_terrain_digest.clone();
                    }
                    extracted.patch.return_old_values = true;
                    plan.bulk_property_paths.push(store_rel.to_path_buf());
                    plan.bulk_property_patches.push(extracted.patch);
                    service_rows.insert(
                        service.clone(),
                        (store_rel.to_path_buf(), extracted.node_to_row),
                    );
                    handled = true;
                }
            } else if extracted_terrain.is_some() {
                handled = true;
            }
            if handled {
                if let Some(terrain) = extracted_terrain {
                    let mut properties = Map::new();
                    properties.insert("SmoothGrid".to_string(), terrain.smooth_grid);
                    properties.insert("PhysicsGrid".to_string(), terrain.physics_grid);
                    plan.extra_property_changes.push(EditorPropertyChange {
                        service: "Workspace".to_string(),
                        settings_id: terrain.settings_id,
                        path_segments: terrain.path_segments,
                        path_ordinals: terrain.path_ordinals,
                        class_name: "Terrain".to_string(),
                        properties,
                        ..EditorPropertyChange::default()
                    });
                    plan.capture_before_terrain = true;
                    terrain_restore = Some((store_rel.to_path_buf(), terrain.row_index));
                    total_instances += 1;
                }
                continue;
            }
        }
        if is_heavy {
            log_global(
                5,
                format_args!(
                    "[renium] zero-capture skipped ({service}): values_only={} has_class_props={} terrain_differs={} terrain_only={}",
                    scope.values_only.contains(service),
                    scope.changed_class_properties.contains_key(service),
                    scope.terrain_differs,
                    scope.terrain_only_workspace,
                ),
            );
            return Ok(None);
        }
        capture_services.push(service.clone());
    }
    if total_instances == 0 {
        return Ok(None);
    }
    let mut extracted = ExtractedZeroCapture {
        plan,
        service_rows,
        terrain_restore,
        ..Default::default()
    };
    if !capture_services.is_empty()
        && !merge_zero_capture_scoped_services(
            zctx,
            held_project,
            &capture_services,
            &mut extracted,
        )?
    {
        return Ok(None);
    }
    Ok(Some(extracted))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BulkSourcemapPolicy {
    Deny,
    MetadataOnly,
    RequireExactRetained,
}

pub(crate) fn bulk_patches_sourcemap_policy(
    patches: &[crate::editor::types::EditorBulkPropertyPatch],
) -> BulkSourcemapPolicy {
    if patches.is_empty() || patches.iter().any(|patch| patch.other_ids) {
        return BulkSourcemapPolicy::Deny;
    }
    let mut has_property = false;
    for patch in patches {
        for col in &patch.columns {
            match col.kind {
                crate::editor::types::BulkColumnKind::Attribute
                | crate::editor::types::BulkColumnKind::AttributesReplace
                | crate::editor::types::BulkColumnKind::Tag
                | crate::editor::types::BulkColumnKind::AssertModelScale
                | crate::editor::types::BulkColumnKind::AssertModelPivot => {}
                crate::editor::types::BulkColumnKind::Property => {
                    if matches!(
                        col.property_name.as_str(),
                        "CFrame" | "Size" | "Position" | "Orientation" | "Rotation"
                    ) {
                        return BulkSourcemapPolicy::Deny;
                    }
                    has_property = true;
                }
            }
        }
    }
    if has_property {
        BulkSourcemapPolicy::RequireExactRetained
    } else {
        BulkSourcemapPolicy::MetadataOnly
    }
}

pub(crate) fn bulk_patches_allow_preserved_sourcemap(
    policy: BulkSourcemapPolicy,
    summary: &Map<String, Value>,
) -> bool {
    match policy {
        BulkSourcemapPolicy::Deny => false,
        BulkSourcemapPolicy::MetadataOnly => {
            summary.get("exactRetained") != Some(&Value::Bool(false))
        }
        BulkSourcemapPolicy::RequireExactRetained => {
            summary.get("exactRetained") == Some(&Value::Bool(true))
        }
    }
}

/// Whether a push sends values alone, and which.
pub(super) struct ValuesAlone(Option<BulkSourcemapPolicy>);

impl ValuesAlone {
    pub(super) fn of(
        plan: &ReconcilePushPlan,
        sides: (&ProjectSnapshot, &ProjectSnapshot),
    ) -> Self {
        let policy = || bulk_patches_sourcemap_policy(&plan.bulk_property_patches);
        Self(is_bulk_only_values_plan(plan, sides).then(policy))
    }

    /// Whether Studio said that it holds them as they were sent.
    pub(super) fn landed(&self, summary: &Map<String, Value>) -> bool {
        (self.0).is_some_and(|policy| bulk_patches_allow_preserved_sourcemap(policy, summary))
    }
}

/// Whether `plan` sends values alone, and the stores of the files that it
/// sends nothing of are Studio's.
fn is_bulk_only_values_plan(
    plan: &ReconcilePushPlan,
    (files, studio): (&ProjectSnapshot, &ProjectSnapshot),
) -> bool {
    let sent = |path: &PathBuf| plan.bulk_property_paths.contains(path);
    !plan.bulk_property_patches.is_empty()
        && plan.changed_paths.is_empty()
        && plan.target_settings_ids.is_empty()
        && plan.initial_native_services.is_empty()
        && plan.extra_property_changes.is_empty()
        && plan.instance_deletes.is_empty()
        && plan.property_removals.is_empty()
        && (files.unlike_stores(studio).into_iter()).all(|(path, _)| sent(path))
}

pub(super) fn summary_has_pending_or_unsupported(summary: &Map<String, Value>) -> bool {
    summary.contains_key("protectedPending")
        || summary.contains_key("supplementalImportPendingWrites")
        || summary.contains_key("unsupportedProperties")
        || summary.contains_key(unkept::LEFT_BY_FILTERS)
}

fn reconstruct_zero_capture_before(
    held_project: &ProjectSnapshot,
    service_rows: &HashMap<String, (PathBuf, Vec<usize>)>,
    old_columns_map: &Map<String, Value>,
    terrain_restore: Option<&(PathBuf, usize)>,
    before_terrain_grids: Option<&Value>,
    extra_before: PathMap<SnapshotEntry>,
    extra_mutation_paths: HashSet<PathBuf>,
) -> Result<(ProjectSnapshot, HashSet<PathBuf>)> {
    use crate::settings::bytecode::blocks::bulk_diff::{
        patch_v12_bulk_old_value_columns, patch_v12_terrain_voxels,
    };
    let phase = Instant::now();
    let mut before_entries = extra_before;
    let mut mutation_paths = extra_mutation_paths;
    for (service, (store_rel, node_to_row)) in service_rows {
        let Some(SnapshotEntry::File(desired_bytes)) = held_project.entries.get(store_rel) else {
            continue;
        };
        let before_bytes = match old_columns_map.get(service).and_then(Value::as_array) {
            Some(cols) if !cols.is_empty() => {
                patch_v12_bulk_old_value_columns(desired_bytes, cols, node_to_row)?
            }
            _ => desired_bytes.to_vec(),
        };
        before_entries.insert(store_rel.clone(), SnapshotEntry::file(before_bytes));
        mutation_paths.insert(store_rel.clone());
    }
    if let Some((store_rel, terrain_row)) = terrain_restore {
        let base_bytes = match before_entries.get(store_rel) {
            Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
            _ => match held_project.entries.get(store_rel) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
                _ => None,
            },
        };
        if let Some(base_bytes) = base_bytes {
            let smooth = before_terrain_grids
                .and_then(|grids| grids.get("SmoothGrid"))
                .cloned();
            let physics = before_terrain_grids
                .and_then(|grids| grids.get("PhysicsGrid"))
                .cloned();
            let patched = patch_v12_terrain_voxels(base_bytes, *terrain_row, smooth, physics)?;
            before_entries.insert(store_rel.clone(), SnapshotEntry::file(patched));
            mutation_paths.insert(store_rel.clone());
        }
    }
    log_reconcile_timing("zero-capture history reconstruct", phase);
    Ok((
        ProjectSnapshot {
            entries: before_entries,
        },
        mutation_paths,
    ))
}

pub(super) fn verified_push_services(summary: &Map<String, Value>) -> Option<HashSet<&str>> {
    if summary.get("ok") == Some(&Value::Bool(false))
        || summary.get("verified") == Some(&Value::Bool(false))
        || summary.get("sourceVerifyFailed").and_then(Value::as_u64) != Some(0)
        || summary_has_pending_or_unsupported(summary)
        || summary
            .get("supplementalImportPendingFields")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
    {
        return None;
    }
    Some(services_verified_by(summary).collect())
}

/// The services a push's summary says Studio verified as it wrote them: none
/// where Studio changed something along that the files hold otherwise.
fn services_verified_by(summary: &Map<String, Value>) -> impl Iterator<Item = &str> {
    let along = ["movedAlong", "changedAlong"].map(|key| summary.get(key));
    let unlike = (along.iter().flatten()).any(|along| along.get("notInFiles").is_some());
    ["nativeVerifiedServices", "fieldVerifiedServices"]
        .into_iter()
        .filter(move |_| !unlike)
        .filter_map(|name| summary.get(name).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn zero_capture_verification_paths(
    context: &BoundContext,
    summary: &Map<String, Value>,
    generated_paths: &HashSet<PathBuf>,
    mutation_paths: &HashSet<PathBuf>,
    current: Option<&ProjectSnapshot>,
    expected: Option<&ProjectSnapshot>,
    has_adapters: bool,
    replacement: bool,
) -> HashSet<PathBuf> {
    let mut verification_paths = mutation_paths.clone();
    verification_paths.extend(generated_paths.iter().cloned());
    if verification_paths.is_empty() || replacement || has_adapters {
        return verification_paths;
    }
    let Some(verified_services) = verified_push_services(summary) else {
        return verification_paths;
    };
    if !verified_services.is_empty() {
        let service_of = |path: &Path| {
            crate::editor::paths::service_from_changed_path(
                Path::new(&context.source),
                &Path::new(&context.root).join(path),
            )
        };
        // Those of folders that the project maps into a service.
        let mapped = verification_paths.iter();
        let mapped = mapped.filter(|path| service_of(path).is_none()).cloned();
        let mapped = mapped.collect::<HashSet<_>>();
        let mapped_verified = !mapped.is_empty()
            && all_paths_in_verified_services(context, &mapped, &verified_services);
        verification_paths.retain(|path| {
            let service_verified = service_of(path).map_or(mapped_verified, |service| {
                verified_services
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&service))
            });
            let disk_diverged = match (current, expected) {
                (Some(cur), Some(exp)) => {
                    !entries_equivalent(path, exp.entries.get(path), cur.entries.get(path))
                }
                _ => false,
            };
            !service_verified || generated_paths.contains(path) || disk_diverged
        });
    }
    if !verification_paths.is_empty()
        && generated_paths.is_empty()
        && exact_source_push_verified(summary, &verification_paths)
    {
        verification_paths.clear();
    }
    verification_paths
}

fn try_zero_capture_if_eligible(
    flags: [bool; 5],
    zctx: &ZeroCaptureContext<'_>,
    scoped_baseline: &mut Option<ProjectSnapshot>,
    (held_sourcemap_fallback, pulled): (&mut Option<Box<SourcemapState>>, &mut Option<Pulled>),
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    native_relay: &mut Option<NativeRelay>,
) -> Result<Option<Map<String, Value>>> {
    if !flags.into_iter().all(|flag| flag) || scoped_baseline.is_none() {
        return Ok(None);
    }
    try_zero_capture_bulk_restore(
        zctx,
        scoped_baseline,
        (held_sourcemap_fallback, pulled),
        tracking_release,
        native_relay,
    )
}

pub(super) fn try_zero_capture_bulk_restore(
    zctx: &ZeroCaptureContext<'_>,
    scoped_baseline: &mut Option<ProjectSnapshot>,
    (held_sourcemap_fallback, pulled): (&mut Option<Box<SourcemapState>>, &mut Option<Pulled>),
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    native_relay: &mut Option<NativeRelay>,
) -> Result<Option<Map<String, Value>>> {
    if !(zctx.push_args.no_review || zctx.push_args.yes || crate::app::output::global_yes()) {
        return Ok(None);
    }
    let Some(held_project) = scoped_baseline.as_ref() else {
        return Ok(None);
    };
    let Some(extracted) = plan_zero_capture_bulk_restore(zctx, held_project)? else {
        return Ok(None);
    };
    let sourcemap_policy =
        if extracted.plan.bulk_property_patches.is_empty() && extracted.terrain_restore.is_some() {
            BulkSourcemapPolicy::MetadataOnly
        } else {
            bulk_patches_sourcemap_policy(&extracted.plan.bulk_property_patches)
        };
    let phase = Instant::now();
    let mut args = zctx.push_args.clone();
    args.inline_release_tracking = if extracted.extra_mutation_paths.is_empty() {
        inline_release_tracking(
            &extracted.plan,
            acknowledgment(zctx.services, zctx.guard),
            tracking_release,
            false,
            false,
        )
    } else {
        None
    };
    let mut pushed = push_staged_project(
        zctx.context,
        zctx.stage,
        zctx.bridge,
        StagedPushRequest {
            plan: extracted.plan,
            studio: held_project,
            prepared_documents: extracted.prepared_documents,
            virtual_files: extracted.virtual_files,
            guard: Some(zctx.guard),
            args,
            expected_project: Some(held_project),
            kept_stores: HashSet::new(),
            merged: None,
        },
    )?;
    if pushed.summary.get("fallbackFullCapture") == Some(&Value::Bool(true)) {
        let reason = pushed
            .summary
            .get("fallbackReason")
            .and_then(Value::as_str)
            .unwrap_or("");
        log_global(
            5,
            format_args!(
                "[renium] zero-capture bulk restore fell back to full capture (reason={reason})"
            ),
        );
        return Ok(None);
    }
    if let Some(release_result) = pushed.summary.remove("_inlineReleaseResult") {
        apply_release_tracking_result(zctx.guard, tracking_release, &release_result);
    }
    let old_columns = pushed
        .summary
        .remove("_bulkOldValueColumns")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let before_terrain_grids = pushed.summary.remove("_beforeTerrainGrids");
    let any_mutated = crate::automation::runtime::changed_studio(&pushed.summary)
        || !extracted.extra_mutation_paths.is_empty()
        || extracted.terrain_restore.is_some();
    let has_adapters = zctx
        .stage
        .loaded
        .as_ref()
        .is_some_and(|loaded| !loaded.project.adapters.is_empty());
    let pending_fields = super::coordinator::deferred_fields(&pushed.summary)?;
    let has_pending_or_unsupported =
        !pending_fields.is_empty() || summary_has_pending_or_unsupported(&pushed.summary);
    let no_generated = pushed.generated.entries.is_empty();
    let has_extra_mutations = !extracted.extra_mutation_paths.is_empty();
    let (disk_check, before_and_history) = std::thread::scope(|scope| {
        let disk_check = scope.spawn(crate::studio::bridge::for_request(|| {
            snapshot_matches_disk(zctx.root, zctx.stage.publish_paths(), held_project)
        }));
        let before_and_history = reconstruct_zero_capture_before(
            held_project,
            &extracted.service_rows,
            &old_columns,
            extracted.terrain_restore.as_ref(),
            before_terrain_grids.as_ref(),
            extracted.extra_before,
            extracted.extra_mutation_paths,
        )
        .and_then(|(before, mutation_paths)| {
            let history_id = if any_mutated {
                let mut history =
                    history::SyncHistory::begin(zctx.root, zctx.src_dir, &before, &mutation_paths)?;
                Some(history.commit(held_project, &pushed.generated)?)
            } else {
                None
            };
            Ok((before, mutation_paths, history_id))
        });
        (
            disk_check
                .join()
                .expect("Post-push snapshot check worker panicked"),
            before_and_history,
        )
    });
    let (before_snapshot, all_mutation_paths, history_id) = before_and_history?;
    if let Some(history_id) = history_id {
        pushed
            .summary
            .insert("historyId".into(), Value::String(history_id));
    }
    log_reconcile_timing("full push mutation", phase);
    if awaits_recovery(&pushed.summary) {
        pushed.summary.insert("verified".into(), Value::Bool(false));
        return Ok(Some(pushed.summary));
    }
    let replacement = reopened_push_context(zctx.context, &pushed.summary)?;
    let _replacement_selection = replacement.as_ref().map(bound_context::select_for_thread);
    let active_context = replacement.as_ref().unwrap_or(zctx.context);
    let mut active_guard = zctx.guard.clone();
    if replacement.is_some() {
        tracking_release.guard_id = None;
        pin_edit_runtime(active_context, zctx.bridge)?;
        active_guard = current_studio_change_guard(active_context, zctx.bridge)?;
        tracking_release
            .runtime_id
            .clone_from(&active_guard.runtime_id);
        tracking_release
            .guard_id
            .clone_from(&active_guard.tracking_guard_id);
    }
    let disk_matches = disk_check?;
    let initial_verification_paths = zero_capture_verification_paths(
        active_context,
        &pushed.summary,
        &pushed.read,
        &all_mutation_paths,
        None,
        None,
        has_adapters,
        replacement.is_some(),
    );
    if !initial_verification_paths.is_empty()
        || !no_generated
        || (!disk_matches && (has_extra_mutations || has_pending_or_unsupported))
    {
        let current = capture_snapshot(zctx.root, zctx.stage.publish_paths())?;
        let mut expected_after_push = held_project.clone();
        expected_after_push
            .entries
            .extend(pushed.generated.entries.clone());
        let verification_paths = zero_capture_verification_paths(
            active_context,
            &pushed.summary,
            &pushed.read,
            &all_mutation_paths,
            Some(&current),
            Some(&expected_after_push),
            has_adapters,
            replacement.is_some(),
        );
        if !verification_paths.is_empty() {
            let verification_services =
                services_for_snapshot_paths(active_context, &verification_paths);
            let (readback_stage, mut readback, _) = capture_push_readback(
                active_context,
                zctx.bridge,
                &verification_services,
                zctx.src_dir,
                None,
                None,
                true,
            )?;
            let unkept = unkept::verified_push(
                active_context,
                (zctx.bridge, &readback_stage),
                (&before_snapshot, &expected_after_push),
                &mut readback,
                &verification_paths,
                &pending_fields,
            )?;
            unkept::settle(active_context, zctx.bridge, &mut pushed.summary, unkept)?;
        }
        if has_pending_or_unsupported {
            pushed.summary.insert("verified".into(), Value::Bool(false));
            pushed.summary.remove("verifiedPushProof");
            tracking_release.proof = None;
            if tracking_release.guard_id.is_some() {
                acknowledge_verified_push(
                    zctx.bridge,
                    zctx.services,
                    &active_guard,
                    tracking_release,
                )?;
            }
            return Ok(Some(pushed.summary));
        }
        let files_held = expected_after_push == current;
        if files_held && replacement.is_none() {
            tracking_release.proof = pushed.summary.remove("verifiedPushProof");
        } else {
            tracking_release.retained_proof = None;
        }
        if tracking_release.guard_id.is_some() {
            acknowledge_verified_push(zctx.bridge, zctx.services, &active_guard, tracking_release)?;
        }
        remember_pushed(
            active_context,
            zctx.bridge,
            zctx.source_paths,
            &expected_after_push,
        )?;
        let pulled =
            (pulled.take()).map(|pulled| pulled.follow_written(held_project, &pushed.generated));
        retain_full_push(
            zctx.bridge,
            zctx.cache_input,
            zctx.source_paths,
            RetainedPushScope::of(current, None, pulled, BTreeMap::new()),
            tracking_release,
            native_relay,
        );
        return Ok(Some(pushed.summary));
    }
    if disk_matches {
        tracking_release.proof = pushed.summary.remove("verifiedPushProof");
    } else {
        tracking_release.retained_proof = None;
    }
    if tracking_release.guard_id.is_some() {
        acknowledge_verified_push(zctx.bridge, zctx.services, &active_guard, tracking_release)?;
    }
    let retained_project = scoped_baseline.take().expect("scoped baseline held");
    let can_keep_pull_scope = zero_capture_can_keep_pull_scope(
        disk_matches,
        has_extra_mutations,
        no_generated,
        replacement.is_none(),
        has_pending_or_unsupported,
        &pushed.summary,
    );
    let preserved_sourcemap = preserved_sourcemap_for_bulk_push(
        can_keep_pull_scope,
        sourcemap_policy,
        &pushed.summary,
        held_sourcemap_fallback,
    );
    retain_full_push(
        zctx.bridge,
        zctx.cache_input,
        zctx.source_paths,
        RetainedPushScope::of(
            retained_project,
            preserved_sourcemap,
            pulled.take(),
            BTreeMap::new(),
        ),
        tracking_release,
        native_relay,
    );
    Ok(Some(pushed.summary))
}

fn prepare_replace_push_differences(
    context: &BoundContext,
    root: &Path,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    (bulk, unenforced): (&BulkStores, bool),
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    bulk_patches: &mut BulkPatches,
) -> Result<(HashSet<PathBuf>, HashSet<String>, StoresRead)> {
    let mut paths = unlike_paths(project, studio);
    let stores_read = stores_read_of(unenforced, &paths, project, studio);
    let imported = ImportedStores::default();
    let imports_heavy =
        super::staging::packing_link_enforcement(root, Path::new(&context.source))?.is_none();
    let told = if stores_read != StoresRead::Whole {
        bulk_differences(
            &differing_stores(&paths, (project, studio), bulk),
            (project, studio),
            &HashMap::new(),
            changes_sources(&paths, (project, studio)),
            prepared_settings,
            bulk_patches,
        )?
    } else {
        HashSet::new()
    };
    let mut unchanged_settings = prepare_project_replacement_importing(
        project,
        studio,
        &paths.difference(&told).cloned().collect(),
        prepared_settings,
        (stores_read, true),
        imports_heavy.then_some(&imported),
    )?;
    unchanged_settings.extend(
        told.into_iter()
            .filter(|path| !prepared_settings.contains_key(path)),
    );
    let native_services = prepared_settings
        .iter()
        .filter(|(_, change)| {
            !change.current.instances.is_empty()
                && service_has_only_native_containers(&change.previous)
                && !settings_documents_equivalent(&change.current, &change.previous)
        })
        .map(|(path, change)| settings_service_name(path, &change.current, &change.previous))
        .collect::<Result<HashSet<_>>>()?;
    // All that such a service holds goes along with it.
    let mut along = HashSet::new();
    if !native_services.is_empty() {
        along = project_replacement_paths(project, studio);
        along.retain(|path| {
            let services = services_for_snapshot_paths(context, &HashSet::from([path.clone()]));
            !crate::snapshot::export::is_store_path(path)
                && services
                    .iter()
                    .any(|service| native_services.contains(service))
        });
        paths.extend(along.iter().cloned());
    }
    let diff_paths = paths
        .iter()
        .filter(|path| {
            if bulk_patches.contains_key(*path) {
                return true;
            }
            if unchanged_settings.contains(*path) {
                return false;
            }
            if let Some(change) = prepared_settings.get(*path) {
                return !settings_documents_equivalent(&change.current, &change.previous);
            }
            along.contains(*path)
                || !entries_equivalent(path, studio.entries.get(*path), project.entries.get(*path))
        })
        .cloned()
        .collect::<HashSet<_>>();
    prepared_settings.retain(|path, _| diff_paths.contains(path));
    let promoted_services = imported_services(imported, prepared_settings)?;
    Ok((diff_paths, promoted_services, stores_read))
}

/// What differs between the project and Studio for a push that sends only
/// that, the services it replaces nevertheless and how the stores were read.
fn prepare_push_differences(
    context: &BoundContext,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    (bulk, unenforced): (&BulkStores, bool),
    push_args: &PushEditorChangesArgs,
    prepared_settings: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    bulk_patches: &mut HashMap<PathBuf, crate::editor::types::EditorBulkPropertyPatch>,
) -> Result<(HashSet<PathBuf>, HashSet<String>, StoresRead)> {
    let stores_read = stores_compared_of(unenforced, (project, studio), push_args)?;
    let takes_any = !matches!(bulk, BulkStores::None);
    let mut differences = if takes_any && stores_read != StoresRead::Whole {
        collect_delta_bulk_differences(
            (project, studio),
            bulk,
            stores_read,
            prepared_settings,
            bulk_patches,
        )?
    } else {
        snapshot_differences_prepared(
            project,
            studio,
            Some(prepared_settings),
            stores_read == StoresRead::ChangedOfBoth,
        )?
    };
    let promoted = promote_heavy_deltas_to_replacement(
        context,
        project,
        studio,
        &mut differences,
        prepared_settings,
    )?;
    Ok((differences, promoted, stores_read))
}

fn target_subtrees_contain_scripts(
    document: &SettingsBytecode,
    target_ids: &HashSet<&str>,
) -> bool {
    if target_ids.is_empty() {
        return document
            .instances
            .iter()
            .any(|inst| crate::editor::paths::script_file_names(&inst.class_name).is_some());
    }
    let mut children_by_parent: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots = Vec::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            children_by_parent.entry(parent).or_default().push(index);
        }
        if target_ids.contains(instance.settings_id.as_str()) {
            roots.push(index);
        }
    }
    let mut stack = roots;
    let mut visited = vec![false; document.instances.len()];
    while let Some(index) = stack.pop() {
        if visited[index] {
            continue;
        }
        visited[index] = true;
        if crate::editor::paths::script_file_names(&document.instances[index].class_name).is_some()
        {
            return true;
        }
        if let Some(children) = children_by_parent.get(&index) {
            stack.extend(children.iter().copied());
        }
    }
    false
}

/// Lays out in the stage what a replacing push reads of `project`. The import
/// reads a service without a store from its script files there.
pub(super) fn stage_replace_push_paths(
    (root, stage, composed): (&Path, &ExportProjectStage, bool),
    src_dir: &Path,
    plan: &ReconcilePushPlan,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    project: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<Option<Arc<crate::editor::types::VirtualStageFiles>>> {
    let stage_root = &stage.project_root;
    if plan.changed_paths.is_empty() {
        return Ok(None);
    }
    let has_symlinks = project
        .entries
        .values()
        .any(|entry| matches!(entry, SnapshotEntry::Symlink { .. }));
    let link_enforcement = if root.join("renium-link.json").exists() {
        Some(crate::project::package_links::build_link_enforcement(
            root, src_dir, None,
        )?)
    } else {
        None
    };
    if has_symlinks
        || crate::editor::sync::files_to_studio_filter_rules(root)?.is_some()
        || link_enforcement
            .as_ref()
            .is_some_and(|e| e.has_read_only_packages() || e.has_read_only_mirrors())
    {
        let all = project_replacement_paths(project, studio);
        stage_snapshot_paths(stage_root, &all, project)?;
        return Ok(None);
    }
    let src_rel = project_relative_source_root(root, src_dir)?;
    let mut needed: HashSet<PathBuf> = HashSet::new();
    for path in project.entries.keys() {
        let is_store = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(crate::system::files::is_service_settings_file_name);
        if is_store || !path.starts_with(&src_rel) {
            needed.insert(path.clone());
        }
    }
    let mut changed_dirs = Vec::new();
    for path in &plan.changed_paths {
        needed.insert(path.clone());
        if matches!(project.entries.get(path), Some(SnapshotEntry::Directory))
            || matches!(studio.entries.get(path), Some(SnapshotEntry::Directory))
        {
            changed_dirs.push(path.as_path());
        }
    }
    let mut full_script_services: HashSet<String> = plan.initial_native_services.clone();
    let changed_set: HashSet<&Path> = plan.changed_paths.iter().map(PathBuf::as_path).collect();
    for (path, change) in prepared_settings {
        if !changed_set.contains(path.as_path()) {
            continue;
        }
        let service = settings_service_name(path, &change.current, &change.previous)?;
        if full_script_services.contains(&service) {
            continue;
        }
        let targets = (plan.target_settings_ids.iter())
            .filter_map(|id| id.strip_prefix(&service)?.strip_prefix('/'))
            .collect::<HashSet<_>>();
        if target_subtrees_contain_scripts(&change.current, &targets) {
            full_script_services.insert(service);
        }
    }
    if !changed_dirs.is_empty() || !full_script_services.is_empty() {
        let service_prefixes: Vec<PathBuf> = full_script_services
            .iter()
            .map(|service| src_rel.join(service))
            .collect();
        for path in project.entries.keys() {
            if changed_dirs.iter().any(|dir| path.starts_with(dir))
                || service_prefixes
                    .iter()
                    .any(|prefix| path.starts_with(prefix))
            {
                needed.insert(path.clone());
            }
        }
    }
    let native = (plan.initial_native_services.iter()).map(|service| src_rel.join(service));
    let native = native.collect::<Vec<_>>();
    let stores =
        (project.entries.keys()).filter(|path| crate::snapshot::export::is_store_path(path));
    let stored = stores.filter_map(|store| super::merge::service_of(store));
    let stored = stored
        .map(|service| src_rel.join(service))
        .collect::<Vec<_>>();
    let within = |folders: &[PathBuf], path: &Path| folders.iter().any(|it| path.starts_with(it));
    let holds = |path: &Path| {
        !composed && super::merge::is_source_path(path) && within(&stored, path)
            || !crate::snapshot::export::is_store_path(path) && within(&native, path)
    };
    let held = hold_in_memory(stage_root, &mut needed, holds, project);
    stage_snapshot_paths(stage_root, &needed, project)?;
    Ok(held)
}

/// Lays out in the stage what a push sends of `project`, its scripts only in
/// memory: `paths` and the files its plan names, where both sides can hold the
/// same. One left out would be gone, and its script with it. The stage of a
/// `composed` project is read as a whole and gets all.
pub(super) fn stage_sent_paths(
    stage: &ExportProjectStage,
    (mut paths, planned): (HashSet<PathBuf>, &[PathBuf]),
    project: &ProjectSnapshot,
    composed: bool,
) -> Result<Option<Arc<crate::editor::types::VirtualStageFiles>>> {
    paths.extend(planned.iter().cloned());
    let holds = |path: &Path| !composed && super::merge::is_source_path(path);
    let held = hold_in_memory(&stage.project_root, &mut paths, holds, project);
    apply_snapshot_paths(&stage.project_root, &paths, project)?;
    Ok(held)
}

/// Takes out of `paths` what a push reads from memory instead of its staged
/// copy. Windows looks through each file that is written, and again as it is
/// read. A script called `.lua` stays a file: its name is found by looking for
/// it.
fn hold_in_memory(
    stage_root: &Path,
    paths: &mut HashSet<PathBuf>,
    holds: impl Fn(&Path) -> bool,
    project: &ProjectSnapshot,
) -> Option<Arc<crate::editor::types::VirtualStageFiles>> {
    let link = |entry: &SnapshotEntry| matches!(entry, SnapshotEntry::Symlink { .. });
    if project.entries.values().any(link) {
        return None;
    }
    let mut held = crate::editor::types::VirtualStageFiles::new(stage_root);
    paths.retain(|path| {
        let lua = |extension: &std::ffi::OsStr| extension.eq_ignore_ascii_case("lua");
        if path.extension().is_some_and(lua) || !holds(path) {
            return true;
        }
        match project.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => held.insert_file(path, bytes.clone()),
            Some(SnapshotEntry::Directory) => held.insert_dir(path),
            _ => return true,
        }
        false
    });
    (!held.is_empty()).then(|| Arc::new(held))
}

pub(super) fn collect_saved_field_differences(
    context: &BoundContext,
    guard: &StudioChangeGuard,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Option<Arc<crate::editor::types::PushSavedFields>> {
    let mut saved_fields = Vec::new();
    for field in prepared_settings.values().flat_map(|change| {
        crate::settings::equivalence::saved_field_differences(&change.current, &change.previous)
    }) {
        if !saved_fields.contains(&field) {
            saved_fields.push(field);
        }
    }
    (!saved_fields.is_empty()).then(|| {
        Arc::new(crate::editor::types::PushSavedFields {
            project: PathBuf::from(&context.root),
            runtime: guard.runtime_id.clone(),
            fields: saved_fields,
        })
    })
}

fn log_full_push_differences(differences: &HashSet<PathBuf>) {
    if !crate::app::output::global_log_enabled(5) {
        return;
    }
    let mut listed = differences
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    listed.sort();
    log_global(
        5,
        format_args!(
            "[renium] full push differences ({}): {}",
            listed.len(),
            listed.join(", ")
        ),
    );
}

fn log_full_push_plan(plan: &ReconcilePushPlan) {
    if !crate::app::output::global_log_enabled(5) {
        return;
    }
    log_global(
        5,
        format_args!(
            "[renium] full push plan: paths=[{}] targets=[{}] native=[{}]",
            plan.changed_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            plan.target_settings_ids.join(", "),
            plan.initial_native_services
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
}

fn pre_push_settlement_proof(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
    held_pull: Option<(Box<SourcemapState>, Value)>,
    held_sourcemap_fallback: Option<Box<SourcemapState>>,
    eligible: bool,
) -> Option<(Box<SourcemapState>, Value)> {
    if held_pull.is_some() || !eligible {
        return held_pull;
    }
    let sourcemap = held_sourcemap_fallback?;
    let pre_push_proof = capture_push_proof_for_settlement(bridge, guard).ok()??;
    Some((sourcemap, pre_push_proof))
}

type HeldPullProof = (Box<SourcemapState>, Value);

fn merge_held_pull_touched(
    context: &BoundContext,
    held_pull: Option<HeldPullProof>,
    replace: bool,
    plan: &ReconcilePushPlan,
    prior_differing_services: Vec<String>,
) -> Option<(HeldPullProof, Vec<String>)> {
    held_pull.filter(|_| replace).map(|held| {
        let mut touched = written_services(context, plan);
        for service in prior_differing_services {
            if !touched.contains(&service) {
                touched.push(service);
            }
        }
        (held, touched)
    })
}

fn collect_prior_differing_services(
    context: &BoundContext,
    scoped_moved: Option<BTreeSet<String>>,
    prior_pull_project: Option<ProjectSnapshot>,
    has_held_pull: bool,
    studio: &ProjectSnapshot,
) -> Vec<String> {
    if let Some(moved) = scoped_moved {
        drop(prior_pull_project);
        return Vec::from_iter(moved);
    }
    let Some(prior) = prior_pull_project else {
        return Vec::new();
    };
    if !has_held_pull {
        drop(prior);
        return Vec::new();
    }
    let differing = prior.unlike(studio).cloned().collect();
    let mut changed = services_for_snapshot_paths(context, &differing)
        .into_iter()
        .collect::<Vec<_>>();
    changed.sort();
    drop(prior);
    changed
}

fn all_paths_in_verified_services(
    context: &BoundContext,
    paths: &HashSet<PathBuf>,
    verified_services: &HashSet<&str>,
) -> bool {
    !verified_services.is_empty()
        && (services_for_snapshot_paths(context, paths).iter()).all(|service| {
            verified_services
                .iter()
                .any(|name| name.eq_ignore_ascii_case(service))
        })
}

fn finish_fast_verified_push(
    bridge: &BridgeServer,
    services: &[String],
    guard: &StudioChangeGuard,
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    prepared_verification: HashMap<PathBuf, PreparedPushVerification>,
    stage: ExportProjectStage,
) -> Result<()> {
    std::thread::scope(|scope| {
        // No remaining readback consumes these trees. Release their large
        // allocations on the existing parallel path while Studio closes the
        // observation lease; join cleanup before returning to the caller.
        scope.spawn(move || {
            prepared_verification
                .into_par_iter()
                .for_each(|(_, verified)| {
                    if let Some(desired) = verified.desired.and_then(Arc::into_inner) {
                        drop_settings_documents(verified.previous, desired);
                    } else {
                        drop_settings_document(verified.previous);
                    }
                });
            drop(stage);
        });
        if tracking_release.guard_id.is_some() {
            acknowledge_verified_push(bridge, services, guard, tracking_release)
        } else {
            Ok(())
        }
    })
}

/// Holds what Studio holds, which a push compared the files with and then
/// changed nothing of, or nothing more, for the commands after: under
/// `proof`, or under Studio's proof of now.
fn hold_studio(
    (bridge, guard): (&BridgeServer, &StudioChangeGuard),
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    (proof, cache_input): (Option<Value>, Option<&Value>),
    source_paths: &[PathBuf],
    studio: RetainedPushScope,
    native_relay: &mut Option<NativeRelay>,
) -> Result<()> {
    let is_leased = tracking_release.guard_id.is_some();
    if cache_input.is_none() || !is_leased && tracking_release.retained_proof.is_none() {
        return Ok(());
    }
    if is_leased {
        tracking_release.proof = match proof {
            Some(proof) => Some(proof),
            None => capture_push_proof(bridge, guard)?,
        };
        release_tracking_lease(bridge, guard, tracking_release, json!({}))?;
    }
    retain_full_push(
        bridge,
        cache_input,
        source_paths,
        studio,
        tracking_release,
        native_relay,
    );
    Ok(())
}

/// Pushes the files' edits beside Studio's own changes, and holds what Studio
/// holds after them.
fn push_edits_over_studio(
    (context, bridge): (&BoundContext, &BridgeServer),
    (edits, push): (
        super::file_edits::FileEdits,
        super::file_edits::EditsPush<'_>,
    ),
    (cache_input, source_paths): (Option<&Value>, &[PathBuf]),
    (pulled, were_as_pulled): (Option<Pulled>, bool),
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    native_relay: &mut Option<NativeRelay>,
) -> Result<Map<String, Value>> {
    let (guard, files) = (push.guard, push.project);
    let (mut summary, held) = edits.push(context, bridge, push, tracking_release)?;
    let proof = summary.remove("verifiedPushProof");
    if let Some((mut left, mut project, files_left)) = held {
        if matches!(files_left, super::file_edits::FilesLeft::Unsent) {
            // The next push or pull finds what this one did not send in all
            // that differs.
            left = LeftAlone::default();
        }
        project.exchange(&mut left.files);
        let pulled = pulled.map(|pulled| Pulled {
            exact: were_as_pulled && matches!(files_left, super::file_edits::FilesLeft::AsPulled),
            ..pulled.follow(files, &project)
        });
        project.exchange(&mut left.files);
        hold_studio(
            (bridge, guard),
            tracking_release,
            (proof, cache_input),
            source_paths,
            RetainedPushScope {
                left,
                ..RetainedPushScope::of(project, None, pulled, BTreeMap::new())
            },
            native_relay,
        )?;
    }
    Ok(summary)
}

struct BulkPushFallback<'a> {
    context: &'a BoundContext,
    stage: &'a ExportProjectStage,
    bridge: &'a BridgeServer,
    root: &'a Path,
    src_dir: &'a Path,
    project: &'a ProjectSnapshot,
    studio: &'a ProjectSnapshot,
    before: &'a ProjectSnapshot,
    differences: &'a HashSet<PathBuf>,
    mutation_paths: &'a HashSet<PathBuf>,
    stores_read: StoresRead,
    replace: bool,
    guard: &'a StudioChangeGuard,
    order: &'a StudiosOrder,
}

fn retry_full_push_without_bulk(
    input: BulkPushFallback<'_>,
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
    mut retry_args: PushEditorChangesArgs,
    reason: &str,
) -> Result<(
    history::SyncHistory,
    HashMap<PathBuf, PreparedPushVerification>,
    StagedPushResult,
)> {
    log_global(
        4,
        format_args!("[renium] full push bulk patch fell back to standard push (reason={reason})"),
    );
    let mut fallback_prepared = HashMap::new();
    let _ = prepare_project_replacement_from(
        input.project,
        input.studio,
        input.differences,
        &mut fallback_prepared,
        input.stores_read,
    )?;
    let fallback_plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        input.studio,
        input.project,
        input.differences,
        &fallback_prepared,
        true,
        false,
    )?;
    let mut fallback_plan = plan_from_whole_stores(
        (input.stores_read, input.replace, fallback_plan),
        (input.project, input.studio),
        input.differences,
        &mut fallback_prepared,
    )?;
    fallback_plan.order = fallback_plan.placed(input.context, input.order.clone());
    let history = history::SyncHistory::begin_push(
        input.root,
        input.src_dir,
        input.before,
        input.mutation_paths,
        &mut retry_args,
    )?;
    let fallback_virtual_files = if input.replace {
        stage_replace_push_paths(
            (input.root, input.stage, false),
            input.src_dir,
            &fallback_plan,
            &fallback_prepared,
            input.project,
            input.studio,
        )?
    } else {
        stage_sent_paths(
            input.stage,
            (input.mutation_paths.clone(), &fallback_plan.changed_paths),
            input.project,
            false,
        )?
    };
    let (fallback_documents, fallback_verification) =
        split_prepared_settings_for_push(fallback_prepared, input.project)?;
    let mut pushed = push_staged_project(
        input.context,
        input.stage,
        input.bridge,
        StagedPushRequest {
            plan: fallback_plan,
            studio: input.studio,
            prepared_documents: fallback_documents,
            virtual_files: fallback_virtual_files,
            guard: Some(input.guard),
            args: retry_args,
            expected_project: Some(input.project),
            kept_stores: HashSet::new(),
            merged: None,
        },
    )?;
    if let Some(release_result) = pushed.summary.remove("_inlineReleaseResult") {
        apply_release_tracking_result(input.guard, tracking_release, &release_result);
    }
    Ok((history, fallback_verification, pushed))
}

/// The baseline a push takes, in the parts that go their own ways.
#[derive(Default)]
struct TakenBaseline {
    /// The proof it was held at, and what the files held then.
    held: Option<(Value, ProjectSnapshot)>,
    files_unchanged: bool,
    relay: Option<NativeRelay>,
    pulled: Option<Pulled>,
    /// The sourcemap a pull left, where it wrote these files.
    sourcemap: Option<Box<SourcemapState>>,
    /// The same where that pull held something back.
    held_beside: Option<Box<SourcemapState>>,
    left: Option<LeftAlone>,
}

impl From<VerifiedFullPushCandidate> for TakenBaseline {
    fn from(candidate: VerifiedFullPushCandidate) -> Self {
        let VerifiedFullPushCandidate {
            mut cached,
            files_unchanged,
        } = candidate;
        let held_back = cached.held_back.is_some();
        let pulled = cached.take_pulled();
        Self {
            held_beside: pulled.as_ref().and_then(Pulled::sourcemap_beside),
            pulled,
            held: Some((cached.proof, cached.project)),
            files_unchanged,
            relay: cached.relay,
            sourcemap: cached.sourcemap.filter(|_| !held_back),
            left: Some(cached.left),
        }
    }
}

/// The project as a push leaves it: what it sent, with what it wrote to a store
/// itself.
fn expect_generated(
    mut project: ProjectSnapshot,
    generated: ProjectSnapshot,
    prepared: &mut HashMap<PathBuf, PreparedPushVerification>,
) -> ProjectSnapshot {
    // These documents were already aligned to the exact requested file bytes.
    // The values this push wrote to a store itself, from what Studio generated,
    // left every instance at its place: Studio's copy from before still says
    // what changed, and the files' is read as this push left it.
    for (path, verified) in prepared {
        let written = generated.entries.get(path);
        if written.is_some() && !entries_equivalent(path, project.entries.get(path), written) {
            verified.desired = None;
        }
    }
    project.entries.extend(generated.entries);
    project
}

pub(crate) fn push_project(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    push_args: PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
    (replace, lost): (bool, &[PathBuf]),
) -> Result<Map<String, Value>> {
    let (mut unheld, mut learned) = (Vec::new(), super::open_place::Learned::default());
    let root = Path::new(&context.root);
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let state = pull_state_path(root, &key);
    if guard.is_none() && !push_args.replace_studio {
        refuse_unmapped(bridge, (root, &state), services)?;
    }
    let mapped = config::mapped_places(root)?;
    let unkept = unkept::before_push(context, bridge, (&key, services))?;
    let mut push = |services: &[String], push_args| {
        push_compared_project(
            (context, bridge),
            services,
            push_args,
            guard,
            (replace, lost, unkept.is_some()),
            (&mut unheld, &mut learned),
        )
    };
    let mut all = push_args.clone();
    let pushed = match push(services, push_args) {
        Err(error) if error.is::<LedToFromElsewhere>() => {
            name_only(&mut all, services);
            push(&sync_services(), all)
        }
        pushed => pushed,
    };
    let mut summary = pushed?;
    if summary.get("ok") != Some(&Value::Bool(false)) && !push_applied_nothing(&summary) {
        learned.keep_synced(context, bridge)?;
        remember_mapped((root, mapped), &state, services)?;
    }
    if let Some(unkept) = unkept {
        unkept::after_push(unkept, services, &mut summary)?;
    }
    if let Some(note) = config::unheld_note(&unheld) {
        super::open_place::add_note(&mut summary, note);
        super::common_state::wait_until_settled(&state);
        told_aside(&state, root, &unheld)?;
    }
    Ok(summary)
}

/// What the push before `left` alone where that still stands, and the project
/// to compare with Studio: the files with that as Studio holds it.
fn still_left<'a>(
    context: &BoundContext,
    (project, studio): (&'a ProjectSnapshot, &ProjectSnapshot),
    left: Option<LeftAlone>,
) -> Result<(LeftAlone, std::borrow::Cow<'a, ProjectSnapshot>)> {
    let _span = crate::app::profile::span("files beside Studio's own changes");
    let files = std::borrow::Cow::Borrowed(project);
    let left = left.unwrap_or_default();
    if left.changed.is_empty() {
        return Ok((left, files));
    }
    Ok(match left.taken_into(context, (project, studio))? {
        Some(compared) => (left, std::borrow::Cow::Owned(compared)),
        None => (LeftAlone::default(), files),
    })
}

/// The held files as all that Studio holds, or as what holds where it did not
/// move. The proof was checked inside the request that armed tracking, so a
/// match means every later Studio edit is caught by the transaction's
/// generation checks and the last verified files are a complete baseline.
fn verified_or_scoped(
    held: Option<ProjectSnapshot>,
    state: &Value,
) -> (Option<ProjectSnapshot>, Option<ProjectSnapshot>) {
    if held.is_none() {
        return (None, None);
    }
    if state["pushProofMatches"] == true {
        log_global(
            5,
            format_args!("[renium] baseline: full push compared with the held files"),
        );
        return (held, None);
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
    (None, held)
}

/// Has the note of this sync tell again what Studio changes from now on in the
/// `edited` files, or in all of them if this push keeps nothing of Studio.
fn note_sent(
    (context, bridge): (&BoundContext, &BridgeServer),
    edited: Option<&BTreeSet<PathBuf>>,
) -> Result<()> {
    if edited.is_some_and(BTreeSet::is_empty) {
        return Ok(());
    }
    sent_aside(&pair_state(context, bridge)?.state, |path| {
        edited.is_none_or(|edited| edited.contains(path))
    })
}

/// Pushes what differs, also where the files are as held if values of them
/// are `sent_again`. `unheld` says what Studio changed and keeps, as no file
/// of the project can say it, and `learned` what Studio held before.
fn push_compared_project(
    (context, bridge): (&BoundContext, &BridgeServer),
    services: &[String],
    mut push_args: PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
    (replace, lost, sent_again): (bool, &[PathBuf], bool),
    (unheld, learned): (&mut Vec<config::Unheld>, &mut super::open_place::Learned),
) -> Result<Map<String, Value>> {
    let keeps_studio_changes = guard.is_none() && !push_args.replace_studio;
    let all_services = sync_services();
    let services = (services, all_services.as_slice());
    let sent = (replace, lost, sent_again);
    let scope = push_scope((context, bridge), services, &mut push_args, guard, sent)?;
    let (services, replace, whole_project_push) = match scope {
        ControlFlow::Break(answer) => return Ok(answer),
        ControlFlow::Continue(scope) => scope,
    };
    push_args.sees_part = guard.is_none()
        && services.len() < all_services.len()
        && !push_args.replace_studio
        && !push_args.sends_parts_of_stores()
        && push_args.merged_from.is_none();
    let held = (whole_project_push, sent_again);
    let verified_candidate =
        match reuse_verified_full_push(context, bridge, services, &push_args, held)? {
            VerifiedFullPushReuse::Unchanged(result) => return Ok(result),
            VerifiedFullPushReuse::Continue(candidate) => candidate,
        };
    let cache_input = whole_project_push
        .then(|| full_push_cache_input(&push_args, services))
        .transpose()?;
    let mut native_relay = None;
    let phase = Instant::now();
    // The previous push's native attribute observer must outlive the proof
    // check inside the lease request, yet stop before the new lease arms its
    // own observer: stopping it earlier retires the proof, stopping it later
    // disarms the fresh observer.
    let TakenBaseline {
        held: candidate_parts,
        files_unchanged: candidate_files_unchanged,
        relay: mut previous_attributes,
        mut pulled,
        sourcemap: held_sourcemap,
        held_beside,
        mut left,
    } = verified_candidate.map_or_else(TakenBaseline::default, |candidate| (*candidate).into());
    let candidate_proof = candidate_parts.as_ref().map(|(proof, _)| proof.clone());
    let continue_native_relay = previous_attributes.is_some();
    let src_dir = push_args.project.src_root.clone();
    let root = push_args.project.project_root.clone();
    let read = |held| read_for_push(&root, &src_dir, services, held);
    let mut take_guard = || {
        if let Some(guard) = guard {
            return Ok((guard.clone(), Value::Null));
        }
        current_studio_change_guard_verifying_continuing(
            context,
            bridge,
            Some(services),
            (whole_project_push, false),
            (
                candidate_proof.as_ref(),
                pulled.as_ref().map(|pulled| &pulled.proof),
            ),
            continue_native_relay,
            |state| {
                arm_native_attribute_relay(
                    state,
                    bridge,
                    services,
                    &mut previous_attributes,
                    &mut native_relay,
                )?;
                Ok(())
            },
        )
    };
    // Where nothing is held, the files are read while Studio takes the guard.
    let (taken, begun) = std::thread::scope(|scope| {
        let begun = (candidate_parts.is_none())
            .then(|| scope.spawn(crate::studio::bridge::for_request(|| read(false))));
        let taken = take_guard();
        let begun = begun.map(|begun| begun.join().expect("The read of the files panicked"));
        (taken, begun)
    });
    let (mut guard, initial_state) = taken?;
    log_reconcile_timing("full push guard", phase);
    let previous = previous_attributes.take();
    native_relay =
        (previous.filter(|_| initial_state["nativeRelayContinued"] == true)).or(native_relay);
    // The held proof the lease verified as it began, over files a pull wrote:
    // the import settlement may skip services only from such a baseline.
    let prior_proof = candidate_proof.clone();
    let (held_pull, mut held_sourcemap_fallback) = if initial_state["pushProofMatches"] == true {
        (held_sourcemap.zip(candidate_proof), None)
    } else {
        (None, held_sourcemap)
    };
    let held_beside = held_beside.filter(|_| initial_state["pushProofMatches"] == true);
    let candidate = candidate_parts.map(|(_, project)| project);
    let (mut verified_baseline, mut scoped_baseline) =
        verified_or_scoped(candidate, &initial_state);
    let phase = Instant::now();
    // Declared before the tracking lease so unwinding releases Lua tracking
    // before native observation. On cancellation the native guard can promote
    // surviving listeners before disconnecting its shared signal.
    let mut tracking_release =
        StudioTrackingGuardRelease::new(bridge, &guard.runtime_id, guard.tracking_guard_id.clone());
    let mut holds_files = verified_baseline.is_none() && scoped_baseline.is_none();
    let staged = |held, begun| stage_for_push((context, bridge), &root, || read(held), begun);
    let (mut stage, project) = staged(!holds_files, begun)?;
    if !keeps_studio_changes {
        stage.unkept = Mutex::new(UnkeptValues::Replaced);
    }
    let requires_stage = project.is_some();
    let source_paths = stage.publish_paths().to_vec();
    let has_adapters =
        (stage.loaded.as_ref()).is_some_and(|loaded| !loaded.project.adapters.is_empty());
    let can_capture_in_memory = !requires_stage && !has_adapters;
    let described = (verified_baseline.as_ref().or(scoped_baseline.as_ref()))
        .zip(project.as_ref())
        .map(|(held, files)| described_services(context, held, files))
        .unwrap_or_default();
    if !described.is_empty() && verified_baseline.is_some() {
        scoped_baseline = verified_baseline.take();
    }
    let link_enforcement = super::staging::packing_link_enforcement(
        Path::new(&context.root),
        Path::new(&context.source),
    )?;
    let bulk_stores = BulkStores::of(bridge, &root, (requires_stage, link_enforcement.is_some()))?;
    let zctx = ZeroCaptureContext {
        context,
        bridge,
        services,
        root: &root,
        src_dir: &src_dir,
        source_paths: &source_paths,
        stage: &stage,
        guard: &guard,
        push_args: &push_args,
        initial_state: &initial_state,
        cache_input: cache_input.as_ref(),
    };
    if let Some(summary) = try_zero_capture_if_eligible(
        [
            replace && !keeps_studio_changes,
            matches!(bulk_stores, BulkStores::All),
            verified_baseline.is_none(),
            candidate_files_unchanged,
            can_capture_in_memory,
        ],
        &zctx,
        &mut scoped_baseline,
        (&mut held_sourcemap_fallback, &mut pulled),
        &mut tracking_release,
        &mut native_relay,
    )? {
        return Ok(summary);
    }
    let scoped_capture_services = scoped_push_capture_services(
        services,
        described,
        verified_baseline.is_none() && !has_adapters,
        scoped_baseline.as_ref(),
        &initial_state,
    );
    let scoped_moved = (scoped_capture_services.as_ref()).map(StudioMoved::captured);
    let held_pull = pre_push_settlement_proof(
        bridge,
        &guard,
        held_pull,
        held_sourcemap_fallback,
        replace && verified_baseline.is_none() && scoped_baseline.is_some(),
    );
    let takes_held = verified_baseline.is_some();
    let mut project = project;
    let scoped = scoped_capture_services.is_some() && scoped_baseline.is_some();
    if requires_stage && !holds_files && !takes_held && !scoped {
        let unkept = std::mem::take(&mut stage.unkept);
        (stage, project) = staged(false, None)?;
        (stage.unkept, holds_files) = (unkept, true);
    }
    let capture_project = || project.map_or_else(|| capture_snapshot(&root, &source_paths), Ok);
    // Under another order the names of what was read are not those held.
    let left_counts = keeps_studio_changes
        && lost.is_empty()
        && (takes_held
            || studio_order::kept_namesakes(&pair_state(context, bridge)?.state)?.is_empty());
    // Source capture is read-only and independent of the private Studio stage.
    // Keep Studio calls on this thread, with its selected runtime and lease.
    let (captured, project) = if let Some(baseline) = verified_baseline {
        (
            Ok((stage, (baseline, Some((HeldEntries::new(), Vec::new()))))),
            capture_project(),
        )
    } else {
        std::thread::scope(|scope| {
            let project = scope.spawn(crate::studio::bridge::for_request(capture_project));
            let captured = if let (Some(moved), Some(baseline)) =
                (scoped_capture_services, scoped_baseline.take())
            {
                capture_scoped_push_baseline(
                    context,
                    bridge,
                    &root,
                    (services, &moved),
                    (&stage, requires_stage),
                    (baseline, None),
                )
                .map(|(studio, moved, whole)| (stage, (studio, Some((moved, whole)))))
            } else if can_capture_in_memory {
                capture_studio_services_in_memory(context, bridge, services, &stage, false)
                    .map(|studio| (stage, (studio, None)))
            } else {
                capture_studio_services_with_stage(context, bridge, services, false, stage)
                    .map(|(stage, studio)| (stage, (studio, None)))
            };
            (
                captured,
                project.join().expect("Source capture worker panicked"),
            )
        })
    };
    let (mut stage, (mut studio, moved)) = captured?;
    let captured_anew = moved.is_none();
    let (mut moved, captured_whole) = moved.unzip();
    let before = (!requires_stage).then(|| studio.entries.keys());
    let before = before.into_iter().flatten();
    let project = seen_whole(&root, &source_paths, before, project?)?.without(&push_args.gone);
    stop_listing();
    let pulled = (pulled.zip(moved.as_mut())).map(|(pulled, moved)| {
        pulled.follow_captured((&mut studio, moved), left.as_mut(), &project)
    });
    stage.settle_unheld(&mut studio, keeps_studio_changes.then_some(&project))?;
    let mut cache_input = cache_input;
    *unheld = stage.unheld();
    if !keeps_studio_changes {
        // The files went over all else that they cannot say.
        unheld.retain(|unheld| unheld.path.as_os_str().is_empty());
    } else {
        // A later push would take an edit of these files for one to send.
        cache_input = cache_input.filter(|_| unheld.is_empty());
    }
    let edited = keeps_studio_changes.then(|| stage.edited());
    note_sent((context, bridge), edited.as_ref())?;
    let prior_differing_services = collect_prior_differing_services(
        context,
        scoped_moved,
        scoped_baseline,
        held_pull.is_some(),
        &studio,
    );
    if let Some(enforcement) = &link_enforcement {
        super::staging::pack_read_only_link_scripts_with(
            enforcement,
            Path::new(&context.root),
            &project,
            &mut studio,
        )?;
    }
    let replaced = (push_args.replace_studio)
        .then(|| super::open_place::replaced_in_studio([&project, &studio]));
    let compared = replaced
        .as_ref()
        .map(|changes| (&source_paths[..], changes));
    *learned = super::open_place::learn_studio(context, bridge, (&studio, &project), compared)?;
    learned.replaced = push_args.replace_studio;
    let _structures = super::unlike_rows::structures_apart(&project, &studio);
    let captured = |path: &Path| {
        let service = super::replacement::settings_path_service_name(path);
        (captured_whole.as_ref()).is_none_or(|services| {
            service.is_some_and(|service| services.iter().any(|captured| captured == service))
        })
    };
    let read_anew = moved.iter().flatten().filter(|(path, _)| captured(path));
    let held_names = read_anew
        .chain(left.iter().flat_map(|left| &left.files))
        .filter(|(path, _)| crate::snapshot::export::is_store_path(path))
        .filter_map(|(path, was)| match was {
            Some(SnapshotEntry::File(was)) => Some((path.clone(), was.clone())),
            _ => None,
        })
        .chain(left.iter().flat_map(|left| left.named.clone()))
        .collect::<studio_order::HeldNames>();
    let last = synced_files(context, bridge)?;
    let is_synced = |path: &Path, entry: Option<&SnapshotEntry>| {
        super::file_edits::held_at_last_sync(&last, path, entry)
    };
    let had_folders = HadFolders::before(moved.as_ref());
    let left = (left.filter(|_| left_counts).zip(moved))
        .map(|(left, moved)| left.since(&moved, &mut studio, captured, is_synced))
        .transpose()?
        .flatten();
    let (mut left, compared) = still_left(context, (&project, &studio), left)?;
    let (compared, told, unsaid) =
        super::silence::with_defaults_told(&last, (&project, compared), &mut studio)?;
    log_reconcile_timing("full push capture", phase);
    let phase = Instant::now();
    let before = |path: &Path| {
        push_args
            .merged_from
            .as_ref()?
            .get(path)?
            .clone()
            .map(FileBytes::from)
    };
    let held = |path: &Path| last.kept(path).or_else(|| before(path));
    // Before any sync the files' own store tells which instance is which.
    let own = |path: &Path| match compared.entries.get(path) {
        Some(SnapshotEntry::File(store)) => Some(store.clone()),
        _ => None,
    };
    let synced = |path: &Path| {
        let is_captured = captured(path);
        is_captured.then(|| held(path).or_else(|| own(path)))?
    };
    let beside = studio_order::stores_beside(&root, &last, &compared)?;
    let apart = kept_order(&last.path)?;
    let kept_ids = studio_order::ids_in_kept_order(&compared, &studio, &last, (captured, held))?;
    let (aligned, moved) = studio_order::aligned_as_the_files(
        &compared,
        &mut studio,
        |path| kept_ids.get(path).cloned(),
        synced,
        (captured, &held_names),
        &beside,
    )?;
    let mut pulled = pulled.or_else(|| {
        let whole = whole_project_push && captured_anew;
        whole.then(|| Pulled::captured(&aligned, &project))
    });
    let is_moved = |path: &PathBuf| moved.iter().flatten().any(|moved| moved == path);
    left.files.retain(|path, _| !is_moved(path));
    let sides = (&*compared, &aligned);
    let bulk = (&bulk_stores, link_enforcement.is_none());
    let (mut prepared_settings, mut bulk_patches) = (HashMap::new(), HashMap::new());
    let (prepared, patches) = (&mut prepared_settings, &mut bulk_patches);
    let (differences, promoted_services, stores_read) = if replace {
        prepare_replace_push_differences(context, &root, sides, bulk, prepared, patches)?
    } else {
        prepare_push_differences(context, sides, bulk, &push_args, prepared, patches)?
    };
    let externally_managed_only = prepared_settings
        .iter()
        .filter_map(|(path, change)| {
            super::verify::differs_only_in_externally_managed_fields(
                &change.current,
                &change.previous,
            )
            .then_some(path.clone())
        })
        .collect::<HashSet<_>>();
    prepared_settings.retain(|path, _| !externally_managed_only.contains(path));
    let folders = empty_folders_apart(&root, &differences, (&project, &studio))?;
    let (folders, had) =
        had_folders.sent(folders, keeps_studio_changes, (&project, &studio), &left);
    let differences = differences
        .into_iter()
        .filter(|path| bulk_patches.contains_key(path) || !externally_managed_only.contains(path))
        .filter(|path| {
            folders.contains(path) || !super::verify::only_a_folder(&compared, &studio, path)
        })
        .collect::<HashSet<_>>();
    prepared_settings.retain(|path, _| differences.contains(path));
    log_reconcile_timing(
        if replace {
            "full replacement preparation"
        } else {
            "full push comparison"
        },
        phase,
    );
    log_full_push_differences(&differences);
    let as_synced = |paths: &mut HashSet<PathBuf>, parts: &BTreeMap<PathBuf, FileBytes>| {
        // The files get the ids they know back with what Studio held.
        let mut held = Cow::Borrowed(&studio);
        let known = kept_ids.keys().chain(parts.keys());
        for (path, store) in known.filter_map(|path| aligned.entries.get_key_value(path)) {
            let entries = &mut held.to_mut().entries;
            entries.insert(path.clone(), store.clone());
        }
        let before = studio_order::as_last_synced(
            (&last, &apart, &unsaid),
            [&compared, &aligned, &held],
            captured,
            paths,
        )?;
        Ok(before.map_or(held, Cow::Owned))
    };
    let differs =
        !(differences.is_empty() && lost.is_empty() && left.changed.is_empty() && told.is_empty());
    let edits = differs.then(|| {
        super::file_edits::edits_over_studio(
            context,
            &last,
            [&project, &compared, &studio, &aligned],
            &differences,
            &mut prepared_settings,
            (!keeps_studio_changes, lost, &left, &told, &had),
            &push_args,
        )
    });
    let edits = edits.transpose()?.flatten();
    let edits = edits.map(|edits| edits.beside(&bulk_patches));
    let hold = |stage: &mut ExportProjectStage, paths: &HashSet<PathBuf>| {
        let services = services_for_snapshot_paths(context, paths);
        stage.hold((&root, &src_dir), &services, &project)
    };
    if let Some(edits) = edits {
        if let super::file_edits::FileEdits::Merged(edits) = &edits
            && requires_stage
            && !holds_files
        {
            hold(&mut stage, edits.sent())?;
        }
        let push = super::file_edits::EditsPush {
            stage: &stage,
            project: &project,
            studio: &studio,
            aligned: &aligned,
            held: moved.is_none().then_some(&studio),
            beside,
            as_synced: &as_synced,
            left,
            guard: &guard,
            link_enforcement: link_enforcement.as_ref(),
            bulk_stores: &bulk_stores,
            takes_as_held: replace || stores_read == StoresRead::ChangedOfBoth,
            composed: requires_stage,
            args: push_args,
        };
        return push_edits_over_studio(
            (context, bridge),
            (edits, push),
            (cache_input.as_ref(), &source_paths),
            (pulled, held_beside.is_some()),
            &mut tracking_release,
            &mut native_relay,
        );
    }
    push_args.saved_fields = collect_saved_field_differences(context, &guard, &prepared_settings);
    let order = studios_order(&project, &aligned, &prepared_settings)?;
    let phase = Instant::now();
    let mut plan = plan_with_bulk_patches(
        (stores_read, replace, !requires_stage),
        (&project, &studio),
        &differences,
        &mut prepared_settings,
        bulk_patches,
    )?;
    plan.changed_paths.extend(folders);
    extend_replaced_service_references(
        (&project, &studio),
        &mut prepared_settings,
        &promoted_services,
        &mut plan,
    )?;
    let folders = stage.lacked_folders(&studio, &project)?;
    plan.changed_paths.extend(folders.iter().cloned());
    log_reconcile_timing("full push plan", phase);
    log_full_push_plan(&plan);
    let mut order = plan.placed(context, order);
    if plan.is_empty() {
        let (state, sides) = (&last.path, [&project, &aligned]);
        let order = studio_order::keep_order_taken(state, order, sides, Took::PUSH)?;
        tracking_release.proof = capture_push_proof(bridge, &guard)?;
        acknowledge_verified_push(bridge, services, &guard, &mut tracking_release)?;
        remember_pushed(context, bridge, &source_paths, &project)?;
        retain_full_push(
            bridge,
            cache_input.as_ref(),
            &source_paths,
            RetainedPushScope::of(project, None, pulled, order),
            &tracking_release,
            &mut native_relay,
        );
        return Ok(Map::from_iter([("ok".to_string(), Value::Bool(true))]));
    }
    order.extend(beside);
    plan.order.clone_from(&order);
    let pushed_services_for_scope: BTreeSet<String> =
        services_for_snapshot_paths(context, &(&differences | &folders))
            .into_iter()
            .chain(
                plan.bulk_property_patches
                    .iter()
                    .map(|patch| patch.service.clone()),
            )
            .chain(prior_differing_services.iter().cloned())
            .collect();
    let mutation_paths = differences.clone();
    let phase = Instant::now();
    let mut kept = mutation_paths.clone();
    let before = as_synced(&mut kept, &BTreeMap::new())?;
    let mut history =
        history::SyncHistory::begin_push(&root, &src_dir, &before, &kept, &mut push_args)?;
    let settle_native_import = replace && !plan.initial_native_services.is_empty();
    // All of Studio was read right before: what the push changes is told to the
    // import that settles by it and to the next pull.
    prove_pulled(bridge, &guard, pulled.as_mut(), settle_native_import)?;
    let held_pull =
        merge_held_pull_touched(context, held_pull, replace, &plan, prior_differing_services);
    let virtual_files = if requires_stage && !holds_files {
        let mut sent = mutation_paths.clone();
        sent.extend(prepared_settings.keys().chain(&plan.changed_paths).cloned());
        hold(&mut stage, &sent)?;
        None
    } else if replace {
        stage_replace_push_paths(
            (&root, &stage, requires_stage),
            &src_dir,
            &plan,
            &prepared_settings,
            &project,
            &studio,
        )?
    } else {
        let mut staged_paths = mutation_paths.clone();
        staged_paths.extend(supporting_settings_scopes(context, &mutation_paths)?);
        let sent = (staged_paths, &*plan.changed_paths);
        stage_sent_paths(&stage, sent, &project, requires_stage)?
    };
    let (prepared_documents, mut prepared_verification) =
        split_prepared_settings_for_push(prepared_settings, &project)?;
    if !plan.bulk_property_paths.is_empty() {
        let bulk_paths = plan.bulk_property_paths.iter().collect::<HashSet<_>>();
        prepared_verification.retain(|path, _| !bulk_paths.contains(path));
    }
    let can_settle_in_background = replace && import_settle::can_continue(&stage, requires_stage);
    push_args.inline_release_tracking = inline_release_tracking(
        &plan,
        acknowledgment(services, &guard),
        &tracking_release,
        requires_stage && has_adapters,
        link_enforcement.is_some(),
    );
    let saved_fields = push_args.saved_fields.clone();
    let had_bulk_patches = !plan.bulk_property_patches.is_empty();
    let mut fallback_push_args = had_bulk_patches.then(|| {
        let mut fallback = push_args.clone();
        fallback.inline_release_tracking = None;
        fallback
    });
    let mut is_bulk_only_values_push = is_bulk_only_values_plan(&plan, (&project, &aligned));
    let sourcemap_policy = bulk_patches_sourcemap_policy(&plan.bulk_property_patches);
    let mut pushed = push_staged_project(
        context,
        &stage,
        bridge,
        StagedPushRequest {
            plan,
            studio: &studio,
            prepared_documents,
            virtual_files,
            guard: Some(&guard),
            args: push_args,
            expected_project: Some(&project),
            kept_stores: HashSet::new(),
            merged: None,
        },
    )?;
    if let Some(release_result) = pushed.summary.remove("_inlineReleaseResult") {
        apply_release_tracking_result(&guard, &mut tracking_release, &release_result);
    }
    if should_retry_full_push_without_bulk(&pushed.summary, had_bulk_patches)
        && let Some(retry_args) = fallback_push_args.take()
    {
        let reason = pushed
            .summary
            .get("fallbackReason")
            .and_then(Value::as_str)
            .unwrap_or("");
        is_bulk_only_values_push = false;
        drop(history);
        (history, prepared_verification, pushed) = retry_full_push_without_bulk(
            BulkPushFallback {
                context,
                stage: &stage,
                bridge,
                root: &root,
                src_dir: &src_dir,
                project: &project,
                studio: &studio,
                before: &before,
                differences: &differences,
                mutation_paths: &kept,
                stores_read,
                replace,
                guard: &guard,
                order: &order,
            },
            &mut tracking_release,
            retry_args,
            reason,
        )?;
    }
    if push_applied_nothing(&pushed.summary) {
        // Studio holds or skipped the whole push, so there is nothing to
        // record or read back; the summary carries the hold and its next step.
        let held = prior_proof.filter(|_| initial_state["pushProofMatches"] == true);
        let as_pulled = held.is_some();
        let pulled = pulled.map(|pulled| pulled.follow(&project, &studio));
        hold_studio(
            (bridge, &guard),
            &mut tracking_release,
            (held, cache_input.as_ref()),
            &source_paths,
            RetainedPushScope::of(
                studio,
                held_pull.map(|((sm, _), _)| sm).filter(|_| as_pulled),
                pulled,
                BTreeMap::new(),
            ),
            &mut native_relay,
        )?;
        return Ok(pushed.summary);
    }
    leave_unread_documents(&mut prepared_verification);
    let took = Took::told(false, Some(&mut pushed.summary));
    let mut order = studio_order::keep_order_taken(&last.path, order, [&project, &aligned], &took)?;
    history.commit_push(&project, &pushed.generated, &mut pushed.summary)?;
    crate::editor::sync::finish_committed_saved_fields(
        saved_fields.as_deref(),
        &root,
        bridge,
        &mut pushed.summary,
    );
    log_reconcile_timing("full push mutation", phase);

    let pending_fields = super::coordinator::deferred_fields(&pushed.summary)?;

    if awaits_recovery(&pushed.summary) {
        // The committed snapshot and undo record survive a disconnected
        // successor. Reading the retired runtime cannot verify this push.
        pushed.summary.insert("verified".into(), Value::Bool(false));
        return Ok(pushed.summary);
    }

    let replacement = reopened_push_context(context, &pushed.summary)?;
    let _replacement_selection = replacement.as_ref().map(bound_context::select_for_thread);
    let context = replacement.as_ref().unwrap_or(context);
    if replacement.is_some() {
        // The old process and its observation epoch ended intentionally. Never
        // route readback or acknowledge its sequence on the replacement runtime.
        tracking_release.guard_id = None;
        pin_edit_runtime(context, bridge)?;
        guard = current_studio_change_guard(context, bridge)?;
        tracking_release.runtime_id.clone_from(&guard.runtime_id);
        tracking_release
            .guard_id
            .clone_from(&guard.tracking_guard_id);
    }

    let settle_linked_added_roots = !settle_native_import
        && link_enforcement.is_some()
        && !pushed_services_for_scope.is_empty()
        && pushed
            .summary
            .get("binaryInstances")
            .and_then(Value::as_f64)
            .is_some_and(|count| count > 0.0)
        && pushed
            .summary
            .get("nativeVerifiedServices")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
    let narrowable = held_pull.as_ref().filter(|((sourcemap, _), written)| {
        services.iter().any(|service| !written.contains(service))
            && (settle_native_import
                || settle_linked_added_roots
                    && import_settle::holds_sourcemap(Path::new(&context.root), sourcemap))
    });
    // Files the push wrote itself are read back to be verified.
    let generated = pushed.generated.entries.keys().cloned();
    let generated = generated.collect::<HashSet<_>>();
    let pulled = pulled.map(|pulled| pulled.follow_written(&project, &pushed.generated));
    let project = expect_generated(project, pushed.generated, &mut prepared_verification);
    let left = VerifiedFullPush::unproven(project, pulled);
    let names_changes = replacement.is_none() && !has_adapters && link_enforcement.is_none();
    let changed = |left: &VerifiedFullPush, services: &[String]| match names_changes {
        true => read_back_changed((context, bridge), services, left),
        false => Ok(None),
    };
    // An import settles by the instances it changed where Studio names them.
    let import_changed = settle_native_import
        .then(|| changed(&left, services))
        .transpose()?
        .flatten();
    if let Some((proof, settled)) = (can_settle_in_background
        && import_changed.is_none()
        && (settle_native_import || settle_linked_added_roots))
        .then_some(())
        .filter(|_| replacement.is_none())
        .and_then(|()| {
            committed_import_proof(
                context,
                &pushed.summary,
                &mutation_paths,
                services,
                settle_native_import,
            )
        })
        .map(|proof| {
            // Only a settlement the commit proof fences until publication
            // skips services: the held proof covers what changed before it.
            let settled = if let Some(((_, held), written)) = narrowable {
                settled_services(
                    context,
                    bridge,
                    (services, written.clone()),
                    held,
                    (&studio, &left.project),
                )
            } else if settle_linked_added_roots {
                pushed_services_for_scope.iter().cloned().collect()
            } else {
                services.to_vec()
            };
            (proof, settled)
        })
        // A Studio that changed since the commit gets the full readback below
        // before the push answers.
        .filter(|(proof, _)| {
            verified_full_push_proof_matches_with_options(context, bridge, proof, true, None)
                .unwrap_or(false)
        })
        // A journal records only a verified Studio commit whose caller can
        // leave before publication. Failed/review-held pushes and synchronous
        // readback never create recovery obligations.
        && import_settle::journal(
            context,
            import_settle::ImportStart {
                services,
                paths: &source_paths,
                verification_paths: &mutation_paths,
                before: &studio,
                expected: &left.project,
                input: cache_input.as_ref(),
                history_id: history.id()?,
                optional: settle_linked_added_roots,
            },
            &pushed.summary,
        )?
    {
        let narrowed = (settled.len() < services.len()).then(|| import_settle::Narrowed {
            services: &settled,
            sourcemap: narrowable.map(|((sourcemap, _), _)| &**sourcemap),
        });
        let VerifiedFullPush {
            project: expected,
            pulled,
            ..
        } = left;
        import_settle::continue_request(context, bridge)?;
        crate::automation::runtime::respond_to_verified_import(context, bridge, &pushed.summary);
        let mut work = import_settle::ImportWork {
            before: studio,
            expected,
            paths: source_paths.clone(),
            verification_paths: mutation_paths,
            prepared: prepared_verification,
            history,
            summary: pushed.summary,
        };
        let settlement =
            import_settle::settle(context, bridge, (services, narrowed), &mut work, &proof)?;
        tracking_release.proof = Some(proof);
        acknowledge_verified_push(bridge, services, &guard, &mut tracking_release)?;
        anyhow::ensure!(
            tracking_release.retained_proof.is_some(),
            "Studio changed before import settlement was acknowledged"
        );
        let (kept, pulled) = match settlement {
            import_settle::Settlement::Published(published) => {
                let expected = &work.expected.entries;
                order.retain(|path, _| published.0.entries.get(path) == expected.get(path));
                (published, None)
            }
            // Files a settlement of added roots left as the push wrote them
            // stand for the Studio that holds its commit, as after a push
            import_settle::Settlement::Unwritten
                if settle_linked_added_roots && generated.is_empty() =>
            {
                ((work.expected, None), pulled)
            }
            _ => {
                remember_beside_edits(context, bridge, &source_paths, &work.expected)?;
                return Ok(work.summary);
            }
        };
        remember_pushed(context, bridge, &source_paths, &kept.0)?;
        retain_full_push(
            bridge,
            cache_input.as_ref(),
            &source_paths,
            RetainedPushScope::of(kept.0, kept.1, pulled, order),
            &tracking_release,
            &mut native_relay,
        );
        return Ok(work.summary);
    }

    let verified_services = services_verified_by(&pushed.summary).collect::<HashSet<_>>();
    let allow_fast_verify_skip = !settle_native_import
        && pushed
            .summary
            .get("sourceVerifyFailed")
            .and_then(Value::as_u64)
            == Some(0);
    let mut verification_paths = differences;
    verification_paths.extend(mutation_paths);
    verification_paths.extend(generated.iter().cloned());
    let fast_verified_paths = allow_fast_verify_skip
        && replacement.is_none()
        && pushed.read.is_empty()
        && pending_fields.is_empty()
        && !summary_has_pending_or_unsupported(&pushed.summary)
        && !has_adapters
        && all_paths_in_verified_services(context, &verification_paths, &verified_services);
    if fast_verified_paths && snapshot_matches_disk(&root, stage.publish_paths(), &left.project)? {
        let VerifiedFullPush {
            project, pulled, ..
        } = left;
        tracking_release.proof = pushed.summary.remove("verifiedPushProof");
        finish_fast_verified_push(
            bridge,
            services,
            &guard,
            &mut tracking_release,
            prepared_verification,
            stage,
        )?;
        remember_pushed(context, bridge, &source_paths, &project)?;
        let mut candidate_sourcemap = held_pull
            .as_ref()
            .map(|((sourcemap, _), _)| sourcemap.clone())
            .or_else(|| held_beside.clone());
        let preserved_sourcemap = preserved_sourcemap_for_bulk_push(
            is_bulk_only_values_push,
            sourcemap_policy,
            &pushed.summary,
            &mut candidate_sourcemap,
        )
        .or_else(|| {
            candidate_sourcemap
                .filter(|_| sources_alone_as_pulled(&studio, &project, &pushed.summary))
        });
        let kept = as_a_pull_leaves(preserved_sourcemap, pulled, held_beside.is_some());
        retain_full_push(
            bridge,
            cache_input.as_ref(),
            &source_paths,
            RetainedPushScope::of(project, kept.0, kept.1, order),
            &tracking_release,
            &mut native_relay,
        );
        return Ok(pushed.summary);
    }
    let mut current = capture_snapshot(&root, stage.publish_paths())?;
    // Native replacement validates the loader receipt, retained settings,
    // supplemental writes and script buffers before committing. Re-export only
    // services outside that contract or transformed outputs.
    if allow_fast_verify_skip
        && can_capture_in_memory
        && replacement.is_none()
        && !verified_services.is_empty()
    {
        verification_paths.retain(|path| {
            let service = crate::editor::paths::service_from_changed_path(
                Path::new(&context.source),
                &Path::new(&context.root).join(path),
            );
            !service.is_some_and(|service| {
                verified_services
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&service))
            }) || pushed.read.contains(path)
        });
    }
    if verification_paths.is_empty()
        || (generated.is_empty()
            && exact_source_push_verified(&pushed.summary, &verification_paths))
    {
        let VerifiedFullPush {
            project, pulled, ..
        } = left;
        if project == current && !has_adapters && replacement.is_none() {
            tracking_release.proof = pushed.summary.remove("verifiedPushProof");
        } else {
            tracking_release.retained_proof = None;
        }
        finish_fast_verified_push(
            bridge,
            services,
            &guard,
            &mut tracking_release,
            prepared_verification,
            stage,
        )?;
        remember_pushed(context, bridge, &source_paths, &project)?;
        let kept_sourcemap = held_pull
            .as_ref()
            .map(|((sourcemap, _), _)| sourcemap)
            .or(held_beside.as_ref())
            .filter(|_| {
                generated.is_empty() && sources_alone_as_pulled(&studio, &project, &pushed.summary)
            })
            .cloned();
        let kept = as_a_pull_leaves(kept_sourcemap, pulled, held_beside.is_some());
        retain_full_push(
            bridge,
            cache_input.as_ref(),
            &source_paths,
            RetainedPushScope::of(project, kept.0, kept.1, order),
            &tracking_release,
            &mut native_relay,
        );
        return Ok(pushed.summary);
    }
    if requires_stage {
        apply_snapshot_paths(&stage.project_root, &generated, &left.project)?;
    }
    let phase = Instant::now();
    let read_back = || {
        let sent = services_for_snapshot_paths(context, &verification_paths);
        let changed = match settle_native_import {
            true => import_changed,
            false => changed(&left, &sent)?,
        };
        if let Some(changed) = changed {
            return Ok((None, changed, false));
        }
        // A full import allocates new native identities and settles service state.
        // Reuse its verification capture to publish that accepted representation,
        // with the files read above as its baseline so newer editor work is safe.
        let import = settle_native_import.then(|| {
            log_native_settlement_fallbacks(services, &verified_services);
            let covered = ScopeSet::new(&source_paths);
            stage_of_unanswered_import(
                (context, bridge),
                (&src_dir, services),
                narrowable,
                (&studio, &left.project),
                &|paths| publish_baseline(&root, &current, &covered, paths),
            )
        });
        let (import, settled) = import.transpose()?.unzip();
        capture_push_readback(
            context,
            bridge,
            settled.as_ref().unwrap_or(&sent),
            &src_dir,
            requires_stage.then_some(&stage),
            import,
            link_enforcement.is_none(),
        )
        .map(|(stage, readback, settles)| (Some(stage), readback, settles))
    };
    let (mut readback_stage, mut readback, settle_verified_capture) = read_back()?;
    let publishes_import = settle_native_import && readback_stage.is_some();
    let VerifiedFullPush {
        project, pulled, ..
    } = left;
    if let Some(enforcement) = &link_enforcement {
        super::staging::pack_read_only_link_scripts_with(
            enforcement,
            Path::new(&context.root),
            &project,
            &mut readback,
        )?;
    }
    studio_order::refer_as_sent(&order, &project, &mut readback)?;
    log_reconcile_timing("full push readback", phase);
    let phase = Instant::now();
    let values = verify::NewInstanceValues::of(bridge, context.runtime_id.as_deref());
    let policy = verify::Verification::of(settle_verified_capture, &pending_fields, &values);
    let sides = (&studio, &project);
    let known = (pending_fields.as_slice(), &values);
    let mut unkept = unkept::verified(&root, sides, &mut readback, known, |readback| {
        verify::verify_committed_push_readback(
            &studio,
            &project,
            readback,
            &verification_paths,
            &mut prepared_verification,
            policy,
        )
    })?;
    let found = readback_stage.iter();
    unkept.extend(found.flat_map(|stage| stage.found_unkept(&verification_paths)));
    unkept::settle(context, bridge, &mut pushed.summary, unkept)?;
    log_reconcile_timing("full push verification", phase);
    if !pending_fields.is_empty() {
        // Keep desired pending values in the files for the retry. Publishing the
        // actual readback would erase them; caching equality would hide them.
        pushed.summary.insert("verified".into(), Value::Bool(false));
        pushed.summary.remove("verifiedPushProof");
        tracking_release.proof = None;
        acknowledge_verified_push(bridge, services, &guard, &mut tracking_release)?;
        return Ok(pushed.summary);
    }
    if let Some(stage) = readback_stage.as_mut().filter(|_| settle_verified_capture) {
        let phase = Instant::now();
        stage_verified_import_readback(stage, &readback, current.entries.keys())?;
        log_reconcile_timing("full push stage verified readback", phase);
    }
    let files_held = project == current;
    let published = (readback_stage.filter(|_| files_held && publishes_import))
        .map(|stage| {
            settle_native_import_files(
                stage,
                (&root, &source_paths),
                &mut history,
                &mut current,
                &mut pushed.summary,
            )
        })
        .transpose()?
        .flatten();
    let files_unchanged = files_held && (!publishes_import || published.is_some());
    if files_unchanged && !has_adapters && replacement.is_none() {
        // Readback verified the remaining fields. The commit proof predates
        // that readback, so retaining it still requires Studio to have remained
        // unchanged throughout verification (including its asynchronous reads).
        // Accepted generated settings are also verified by readback; only file
        // changes outside that exact result invalidate the source snapshot.
        tracking_release.proof = pushed.summary.remove("verifiedPushProof");
    }
    acknowledge_verified_push(bridge, services, &guard, &mut tracking_release)?;
    remember_pushed(
        context,
        bridge,
        &source_paths,
        published.as_ref().map_or(&project, |_| &current),
    )?;
    let kept_sourcemap = published.as_ref().and_then(import_settle::pulled_sourcemap);
    let pulled = pulled.filter(|_| published.is_none());
    retain_full_push(
        bridge,
        cache_input.as_ref(),
        &source_paths,
        RetainedPushScope::of(current, kept_sourcemap, pulled, order),
        &tracking_release,
        &mut native_relay,
    );
    Ok(pushed.summary)
}

/// The `sourcemap` a push kept with the pull before it: `beside` what that pull
/// held back, the push only tells that it left the files as another would.
fn as_a_pull_leaves(
    sourcemap: Option<Box<SourcemapState>>,
    pulled: Option<Pulled>,
    beside: bool,
) -> (Option<Box<SourcemapState>>, Option<Pulled>) {
    if !beside {
        return (sourcemap, pulled);
    }
    let exact = sourcemap.is_some();
    (None, pulled.map(|pulled| Pulled { exact, ..pulled }))
}

pub(super) fn preserved_sourcemap_for_bulk_push(
    allow: bool,
    policy: BulkSourcemapPolicy,
    summary: &Map<String, Value>,
    held: &mut Option<Box<SourcemapState>>,
) -> Option<Box<SourcemapState>> {
    if allow && bulk_patches_allow_preserved_sourcemap(policy, summary) {
        held.take()
    } else {
        None
    }
}

pub(super) fn should_retry_full_push_without_bulk(
    summary: &Map<String, Value>,
    had_bulk_patches: bool,
) -> bool {
    had_bulk_patches && summary.get("fallbackFullCapture") == Some(&Value::Bool(true))
}

pub(super) fn zero_capture_can_keep_pull_scope(
    disk_matches: bool,
    has_extra_mutations: bool,
    generated_empty: bool,
    replacement_none: bool,
    has_pending_or_unsupported: bool,
    summary: &Map<String, Value>,
) -> bool {
    disk_matches
        && !has_extra_mutations
        && generated_empty
        && replacement_none
        && !has_pending_or_unsupported
        && summary.get("exactRetained") != Some(&Value::Bool(false))
}

/// A push of chosen paths or instances, and of what holds them where Studio
/// never had that.
pub(crate) fn push_targeted(
    context: &BoundContext,
    bridge: &BridgeServer,
    mut args: PushEditorChangesArgs,
) -> Result<Map<String, Value>> {
    let mut holders = BTreeSet::new();
    loop {
        let lacks = match push_named(context, bridge, args.clone()) {
            Err(error) => error.downcast::<crate::editor::sync::StudioLacks>()?,
            Ok(mut summary) => {
                if !holders.is_empty() {
                    let note = format!(
                        "This push also sends what holds the named files, as Studio did not have it: {}.",
                        super::conflict::named_paths(&Vec::from_iter(holders))
                    );
                    super::add_note(&mut summary, note);
                }
                return Ok(summary);
            }
        };
        args.changed_paths.extend(lacks.files);
        args.target_settings_ids.extend(lacks.ids);
        (args.exact_target_ids, args.targets_extend_paths) = (true, true);
        holders.extend(lacks.holders);
    }
}

/// The files a push of chosen paths or instances sends, and the last sync of
/// the project.
struct ChosenPush<'a> {
    root: &'a Path,
    paths: &'a [PathBuf],
    sent: &'a PathMap<PublishEntryState>,
    /// The stores of which it sends a part.
    partly_sent: &'a [PathBuf],
    synced: &'a SyncedFiles,
}

impl ChosenPush<'_> {
    /// Sends it, and gives beside its summary what both sides hold after it.
    /// Where the baseline was not `leased` yet its lease goes with the first
    /// question, on the assumption that Studio changed nothing itself: a push
    /// that this does not hold for ends before it changes anything.
    fn send<'a>(
        &self,
        context: &BoundContext,
        bridge: &'a BridgeServer,
        mut args: PushEditorChangesArgs,
        leased: &mut Option<LeasedBaseline<'a>>,
    ) -> Result<(Map<String, Value>, Option<common_state::Settled>)> {
        let Self {
            root,
            partly_sent,
            synced,
            ..
        } = *self;
        let (tell, told) = std::sync::mpsc::channel();
        args.told = Some(tell);
        let push = SentPush::of((self.paths, self.sent), partly_sent, told);
        let edit = args.sent_edit.clone();
        let is_patch = instances_in(&args.edited_values) >= EDITED_IN_ONE_PATCH;
        let is_unchanged = leased.as_ref().is_some_and(LeasedBaseline::is_unchanged);
        let sends_parts =
            edit.is_none() && args.edited_values.is_empty() && !partly_sent.is_empty();
        let (mut is_known, mut found) = (false, crate::editor::types::FoundValues::default());
        if let Some(leased) = leased
            && (sends_parts || is_unchanged && is_patch)
        {
            leased.wait_for_files();
            if sends_parts {
                found.own_places = leased.own_places(root, synced, partly_sent);
                is_known = is_unchanged && leased.hold_last_sync(synced, partly_sent);
            }
        }
        let stores = synced.hashes.keys();
        for path in stores.filter(|path| crate::snapshot::export::is_store_path(path)) {
            let target = crate::project::storage::store_target(path).unwrap_or_default();
            if let Some(service) = target.first() {
                let parents = leased.as_ref().and_then(|leased| leased.reordered(path));
                let held = found.reordered.entry(service.clone());
                let held = held.or_insert_with(|| Some(Vec::new()));
                *held = (held.take().zip(parents)).map(|(held, parents)| [held, parents].concat());
            }
        }
        let unplaced = match &edit {
            Some(edit) => edit
                .names_untold(root, synced, |path| leased.as_ref()?.reordered(path))?
                .then(NamesakesNotPlaced::default),
            None if args.replace_studio || found.own_places.is_some() => None,
            None => chose_unplaced(root, &args, (partly_sent, synced), is_known)?,
        };
        if let Some(unplaced) = unplaced {
            return Err(unplaced.into());
        }
        if let Some(held) = &args.found {
            *held.lock_recover() = found;
        }
        args.inline_release_tracking = match leased {
            Some(leased) => leased.release_request(context, bridge)?,
            None => None,
        };
        let unchanged = leased.as_ref().filter(|_| is_unchanged);
        let send = || push_chosen(context, bridge, args, unchanged);
        settled_while(context, synced, (edit.as_ref(), Some(push)), send)
    }
}

/// One push of chosen paths or instances. With a held baseline it runs under
/// a lease that continues the baseline's observation, and keeps a baseline of
/// the files where it can say Studio holds them after the push.
fn push_named(
    context: &BoundContext,
    bridge: &BridgeServer,
    mut args: PushEditorChangesArgs,
) -> Result<Map<String, Value>> {
    let root = Path::new(&context.root);
    let paths = args
        .changed_paths
        .iter()
        .filter_map(|path| {
            absolutize_under(root, path)
                .strip_prefix(root)
                .ok()
                .map(Path::to_path_buf)
        })
        .collect::<Vec<_>>();
    let reading = crate::app::profile::span("chosen files read");
    let stamped = stamps(root, &paths)?;
    let sent = crate::snapshot::export::collect_publish_hashes(root, &paths)?;
    let sends_part_of_a_store = args.sends_parts_of_stores()
        || crate::editor::sync::files_to_studio_filter_rules(root)?.is_some();
    let partly_sent = paths
        .iter()
        .filter(|path| sends_part_of_a_store && crate::snapshot::export::is_store_path(path))
        .cloned()
        .collect::<Vec<_>>();
    let synced = synced_files(context, bridge)?;
    studio_order::refuse_alike_sent(root, sent.keys().map(PathBuf::as_path), |path| {
        synced.hashes.contains_key(path)
    })?;
    let written = Arc::default();
    args.written_stores = Some(Arc::clone(&written));
    let replaced = Arc::default();
    args.replaced = Some(Arc::clone(&replaced));
    args.lost_stores = (lost_stores::lost_beside(context, &synced, &paths).iter())
        .map(|store| root.join(store))
        .collect();
    if !args.replace_studio {
        args.last_sync = Some(Arc::clone(&synced.hashes));
    }
    let last = LastSync::with(synced.path.clone(), bridge);
    _ = last.files.set(Some(synced.clone()));
    args.pair_state = Some(last);
    args.dropped = dropped_since_last_sync(context, &synced, &args, &paths)?.map(Arc::new);
    drop(reading);
    let edit = args.sent_edit.clone();
    let edited = args.edited_values.clone();
    let found = Arc::default();
    args.found = Some(Arc::clone(&found));
    let replaces = args.replace_studio;
    let taking = crate::app::profile::span("held state taken");
    // Many values are sent as what differs from what Studio holds.
    let is_patch = instances_in(&edited) >= EDITED_IN_ONE_PATCH;
    let mut leased = LeasedBaseline::unasked(context, bridge, &args)?;
    if is_patch
        && leased
            .as_mut()
            .is_some_and(|leased| !leased.ask(context, bridge))
    {
        leased = None;
    }
    drop(taking);
    let chosen = ChosenPush {
        root,
        paths: &paths,
        sent: &sent,
        partly_sent: &partly_sent,
        synced: &synced,
    };
    let sending = crate::app::profile::span("push sent");
    let mut pushed = chosen.send(context, bridge, args.clone(), &mut leased);
    let asked = (leased.as_mut()).map(|leased| leased.settle_beside(context, bridge));
    let has_ended = match asked {
        None | Some(Ok(true)) => false,
        Some(Ok(false)) => true,
        Some(Err(error)) => {
            baseline_not_kept(&error);
            leased = None;
            true
        }
    };
    if has_ended && pushed.is_err() {
        pushed = chosen.send(context, bridge, args, &mut leased);
    }
    if let Err(error) = &pushed
        && error.is::<NamesakesNotPlaced>()
        && let Some(leased) = leased.take()
    {
        leased.follow(context, bridge, (None, &Map::new()), None);
    }
    let (mut summary, mut settled) = pushed?;
    drop(sending);
    if let Some(released) = summary.remove("_inlineReleaseResult")
        && let Some(Ok((guard, release))) = leased.as_mut().map(|leased| &mut leased.lease)
    {
        apply_release_tracking_result(guard, release, &released);
    }
    let _span = crate::app::profile::span("push recorded");
    if let Some(store) = paths.first().filter(|_| !edited.is_empty()) {
        let known = settled.as_mut();
        let before = match known.and_then(|settled| settled.edited.remove(store)) {
            Some(before) => before,
            None => common_state::StoreBefore::read(&synced, (root, store), edit.as_ref())?,
        };
        let own = (&*edited, &*found.lock_recover());
        let own = common_state::own_values(&before, own)?;
        match edit.as_ref().filter(|_| before.in_file) {
            Some(edit) if own != Default::default() => {
                history::SyncHistory::note_own(root, &edit.entry, store, own)?;
            }
            // The command changed Studio alone.
            None if !own.values.is_empty() => {
                let mut replaced = replaced.lock_recover();
                let at = root.join(store);
                let held = replaced.remove(&at).flatten();
                let held = held.as_deref().unwrap_or(&before.held.bytes);
                let held = common_state::with_values(held, &own.values)?;
                replaced.insert(at, Some(held));
            }
            _ => {}
        }
    }
    if !push_applied_nothing(&summary) {
        let created = summary.get("instanceCreated").and_then(Value::as_f64);
        let sent = settled.as_mut().filter(|_| edited.is_empty());
        let before = sent.map(|settled| {
            let is_new = created == Some(settled.parts.instances.len() as f64);
            let mut before = std::mem::take(&mut settled.before);
            before.retain(|_, parts| is_new || parts.is_synced());
            before
        });
        let edit = edit.as_ref().map(|edit| edit.entry.as_str());
        let mut replaced = replaced.lock_recover();
        let sent = (before.unwrap_or_default(), &*found.lock_recover());
        keep_named_push(context, (edit, sent), (&mut replaced, &mut summary))?;
    }
    let took_it = took_the_push(&summary);
    let took = Took::told(edit.is_some(), Some(&mut summary));
    let scripts = sent.keys().filter(|path| is_source_path(path)).count();
    let verified = Some(VerifiedPush::told(&summary, scripts));
    let mut taken = None;
    if let Some(mut settled) = settled
        && !push_applied_nothing(&summary)
        && summary.get("verified") != Some(&Value::Bool(false))
    {
        let synced = synced_files(context, bridge)?;
        let written = written.lock_recover();
        let own = common_state::settle_written(
            (&synced, root),
            &sent,
            (&written, &replaced.lock_recover()),
            &mut settled.files,
        )?;
        let is_leased = || leased.as_ref().is_some_and(|held| held.guard().is_some());
        let told = own.is_some()
            && !settled.untold
            && (!replaces || partly_sent.is_empty() && is_leased())
            && hold_what_was_sent((root, &paths), (&stamped, &sent), &written)?;
        let own = own.unwrap_or_default();
        let state = synced.path.clone();
        let scripts = sent.iter().filter(|(path, now)| {
            is_source_path(path)
                && publish_digest(Some(now)) != synced.hashes.get(*path).map(String::as_str)
        });
        taken = Some(TakenFiles {
            before: synced.clone(),
            scripts: scripts.map(|(path, _)| path.clone()).collect(),
            took: took.clone(),
            replaced: match replaces {
                true => paths.clone(),
                false => Vec::new(),
            },
            after: settle_beside(synced, move |synced| {
                studio_order::keep_order_after(&state, &settled.order, &took)?;
                sent_aside(&state, |aside| {
                    paths.iter().any(|path| path.starts_with(aside))
                })?;
                let mut files = settled.files;
                common_state::settle_beside_work(&synced, own, &settled.parts, &mut files)?;
                let after = synced.remember(&paths, &partly_sent, &sent, files)?;
                Ok(told.then_some(after))
            }),
            verified,
        });
    }
    if let Some(leased) = leased {
        let proof = summary.get("verifiedPushProof");
        let proof = proof.filter(|value| !value.is_null()).cloned();
        match (took_it, taken) {
            (Ok(false), _) => leased.follow(context, bridge, (None, &summary), None),
            (Ok(true), Some(taken)) => {
                leased.follow(context, bridge, (proof, &summary), Some(taken));
            }
            (Ok(true), None) => baseline_not_kept(&"what Studio took is not known"),
            (Err(reason), _) => baseline_not_kept(&reason),
        }
    }
    Ok(summary)
}

/// The push chose instances of which several have the same name, or that the
/// files moved, and nothing says yet where Studio has them: only a comparison
/// can send them.
#[derive(Debug, Default)]
pub(crate) struct NamesakesNotPlaced {
    /// The files that the last sync had for those that came from another
    /// service, and their ids with that service.
    pub(crate) files: Vec<PathBuf>,
    pub(crate) ids: Vec<String>,
}

impl std::error::Error for NamesakesNotPlaced {}

impl std::fmt::Display for NamesakesNotPlaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Studio may have the chosen instances at other places")
    }
}

/// Those that the push `args` chose of the `stores` by their ids, where one has
/// same-named siblings or another name, parent or service than at the last
/// sync, or something in it or above it has. New ones come behind their
/// siblings where `is_known` that Studio holds the last sync.
pub(super) fn chose_unplaced(
    root: &Path,
    args: &PushEditorChangesArgs,
    (stores, synced): (&[PathBuf], &SyncedFiles),
    is_known: bool,
) -> Result<Option<NamesakesNotPlaced>> {
    use crate::editor::diff::expand_ambiguous_editor_siblings;
    use crate::settings::bytecode::blocks::{decode_rows_with_structure, same_structure_frame};
    use crate::settings::instance::rows_by_id;
    let edits = !args.edited_values.is_empty();
    if !args.chooses_by_id() || args.exact_target_ids && !edits {
        return Ok(None);
    }
    let (mut unplaced, mut came) = (false, Vec::new());
    for path in stores {
        let Ok(store) = fs::read(root.join(path)) else {
            continue;
        };
        let last = synced.kept(path);
        let is_alike = (last.as_ref()).is_some_and(|last| same_structure_frame(last, &store));
        // An edit finds its instance among the namesakes itself.
        if edits && is_alike {
            continue;
        }
        let document = SettingsBytecode::decode_structure(&store)?;
        let [chosen, mut rows] = common_state::chosen_rows(&document, args)?;
        rows.extend(&chosen);
        if !is_alike {
            let last = last.map(|last| SettingsBytecode::held_structure(&last));
            let last = last.transpose()?.unwrap_or_default();
            let was = rows_by_id(&document.instances, &last.instances);
            let is_moved = |row: &usize| {
                let named = |was| studio_order::named_in(&last, was);
                was[*row].is_some_and(|was| named(was) != studio_order::named_in(&document, *row))
            };
            unplaced |= rows.iter().any(is_moved);
            let new = (chosen.into_iter()).filter(|row| was[*row].is_none());
            let new = new.collect::<Vec<_>>();
            if is_known {
                rows.retain(|row| was[*row].is_some());
            }
            came.extend(decode_rows_with_structure(
                &store,
                &document.instances,
                &new,
            )?);
        }
        if !unplaced && !edits {
            let siblings = expand_ambiguous_editor_siblings(&document, &mut rows);
            unplaced = siblings.values().any(|siblings| siblings.len() > 1);
        }
    }
    let left = left_behind(root, &came, synced)?;
    Ok((unplaced || !left.ids.is_empty()).then_some(left))
}

/// What the last sync had of the instances that `came` to a store since, in
/// the services that the files moved them from.
pub(super) fn left_behind(
    root: &Path,
    came: &[SettingsBytecodeInstance],
    synced: &SyncedFiles,
) -> Result<NamesakesNotPlaced> {
    use crate::bytecode::edit::{bytecode_service_name, collect_settings_subtree_preorder};
    use crate::settings::bytecode::blocks::{decode_rows_with_structure, same_structure_frame};
    use crate::settings::instance::rows_by_id;
    use crate::settings::tree::settings_children_by_parent;
    let mut left = NamesakesNotPlaced::default();
    if came.is_empty() {
        return Ok(left);
    }
    // One whose id the other store had taken is told by its UniqueId.
    let told = |row: &SettingsBytecodeInstance| {
        let own = row.properties.get("UniqueId").map(Value::to_string);
        [Some(row.settings_id.clone()), own].map(|id| Some((row.class_name.clone(), id?)))
    };
    let came = came.iter().flat_map(told).flatten().collect::<HashSet<_>>();
    let changed = (synced.hashes.par_iter())
        .filter(|(path, _)| crate::snapshot::export::is_store_path(path))
        .filter_map(|(path, digest)| {
            let now = fs::read(root.join(path)).ok()?;
            let is_changed = crate::system::files::sha256_hex(&now) != *digest;
            is_changed.then_some((path, now))
        })
        .collect::<Vec<_>>();
    for (path, now) in changed {
        let last = synced.kept(path);
        let Some(last) = last.filter(|last| !same_structure_frame(last, &now)) else {
            continue;
        };
        let was = SettingsBytecode::held_structure(&last)?;
        let now = SettingsBytecode::held_structure(&now)?;
        let stays = rows_by_id(&was.instances, &now.instances);
        let gone = (0..stays.len()).filter(|row| stays[*row].is_none());
        let gone = gone.collect::<Vec<_>>();
        let rows = decode_rows_with_structure(&last, &was.instances, &gone)?;
        let children = settings_children_by_parent(&was);
        let mut below = Vec::new();
        for (row, _) in (gone.iter().zip(&rows))
            .filter(|(_, held)| told(held).iter().flatten().any(|id| came.contains(id)))
        {
            collect_settings_subtree_preorder(&children, *row, &mut below);
        }
        below.retain(|row| stays[*row].is_none());
        below.sort_unstable();
        below.dedup();
        if below.is_empty() {
            continue;
        }
        let service = bytecode_service_name(&was, path, "");
        let id = |row: &usize| format!("{service}/{}", was.instances[*row].settings_id);
        left.ids.extend(below.iter().map(id));
        let scripts = scripts_document(Some(&SnapshotEntry::File(last)))?;
        let files = source_paths_by_settings_index(&scripts, path)?;
        let files = below.iter().filter_map(|row| files[*row].as_ref());
        let files = files
            .map(|file| root.join(file))
            .filter(|file| !file.exists());
        left.files
            .extend(std::iter::once(root.join(path)).chain(files));
    }
    Ok(left)
}

/// The stores a push sent parts of as they were before those, and what Studio
/// held of them.
type SentOfStores<'a> = (
    BTreeMap<PathBuf, common_state::BeforeParts>,
    &'a crate::editor::types::FoundValues,
);

/// The history entry of a push of named files: `replaced` has what it wrote
/// over. Of the stores that it sent parts of it takes those back, from what they
/// were `before`, to the values `found` in Studio.
pub(super) fn keep_named_push(
    context: &BoundContext,
    (edit, (before, found)): (Option<&str>, SentOfStores<'_>),
    (replaced, summary): (
        &mut crate::editor::types::ReplacedFiles,
        &mut Map<String, Value>,
    ),
) -> Result<()> {
    let _span = crate::app::profile::span("undo of the push kept");
    let root = Path::new(&context.root);
    let (mut own, mut places) = (Vec::new(), Vec::new());
    for (store, parts) in before {
        let (held, of_store, otherwise) = parts.with_own(found)?;
        places.extend(otherwise);
        replaced.insert(root.join(&store), Some(held));
        own.push((store, of_store));
    }
    let id = history::keep_pushed(root, Path::new(&context.source), edit, replaced)?;
    let Some(id) = id else {
        return Ok(());
    };
    for (store, own) in own
        .into_iter()
        .filter(|(_, own)| *own != Default::default())
    {
        history::SyncHistory::note_own(root, &id, &store, own)?;
    }
    summary.insert("historyId".into(), json!(id));
    if let Some(note) = replaced_note(&places) {
        super::add_note(summary, note);
    }
    Ok(())
}

/// Says that a push went over what Studio had changed itself at `places`.
pub(super) fn replaced_note(places: &[String]) -> Option<String> {
    (!places.is_empty()).then(|| {
        format!(
            "Studio had changed {} itself; this push replaced that, and its undo brings it back.",
            super::conflict::named_paths(places)
        )
    })
}

/// Whether the files at `paths` hold what a push `sent`, which had these
/// stamps, or what it wrote over that itself.
pub(super) fn hold_what_was_sent(
    (root, paths): (&Path, &[PathBuf]),
    (stamped, sent): (&[Option<LocalFileStamp>], &PathMap<PublishEntryState>),
    written: &[crate::editor::types::StoreWrite],
) -> Result<bool> {
    let now = stamps(root, paths)?;
    let touched = (paths.iter().zip(now.iter().zip(stamped)))
        .filter(|(_, (now, was))| now != was)
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    if touched.is_empty() {
        return Ok(true);
    }
    let now = crate::snapshot::export::collect_publish_hashes(root, &touched)?;
    let digest = |files: &PathMap<_>, path| publish_digest(files.get(path)).map(str::to_owned);
    Ok(touched.iter().all(|path| {
        let at = root.join(path);
        let writes = written.iter().filter(|write| write.path == at);
        let writes = writes.map(|write| write.digests()).collect::<Vec<_>>();
        writes
            .first()
            .zip(writes.last())
            .is_some_and(|(first, last)| {
                first[0] == digest(sent, path) && last[1] == digest(&now, path)
            })
    }))
}

/// What those of `paths` that describe instances gave or made at the last
/// sync and no longer do.
fn dropped_since_last_sync(
    context: &BoundContext,
    files: &SyncedFiles,
    args: &PushEditorChangesArgs,
    paths: &[PathBuf],
) -> Result<Option<ReconcilePushPlan>> {
    let root = Path::new(&context.root);
    let mut described = super::push_plan::described_paths(root, paths)?;
    if described.is_empty() {
        return Ok(None);
    }
    let named = described.iter().cloned().collect::<Vec<_>>();
    let now = capture_snapshot(root, &named)?;
    let mut held = ProjectSnapshot::default();
    for path in named {
        let current = now.entries.get(&path);
        let kept = files.kept(&path);
        if current.is_none() && kept.is_none() {
            bail!(
                "{} is not there, and no sync knows what it made; `rbx ps` compares the whole project",
                path.display()
            );
        }
        match kept.filter(|_| !super::file_edits::held_at_last_sync(files, &path, current)) {
            Some(kept) => drop(held.entries.insert(path, SnapshotEntry::file(kept))),
            None => drop(described.remove(&path)),
        }
    }
    if described.is_empty() {
        return Ok(None);
    }
    let source = project_relative_source_root(root, &args.project.src_root)?;
    let services = services_for_snapshot_paths(context, &described);
    let stage = ExportProjectStage::create_to_send(root, &source, &services)?;
    let files = (&described, &HashSet::new());
    let changes = super::push_plan::described_changes(context, (&stage, &source), &held, files)?;
    Ok(Some(ReconcilePushPlan {
        instance_deletes: changes.instance_deletes,
        property_removals: changes.property_removals,
        extra_property_changes: changes.extra_property_changes,
        previous_class_names: changes.previous_class_names,
        ..ReconcilePushPlan::default()
    }))
}

/// An edit gives at least so many instances values for one patch to be quicker
/// than their rows, and an eighth of their store where Studio has to be read
/// for it.
const EDITED_IN_ONE_PATCH: usize = if cfg!(test) { 64 } else { 1024 };

fn instances_in(edited: &[crate::editor::types::EditedValues]) -> usize {
    edited.iter().map(|edit| edit.ids.len()).sum()
}

/// Studio's stores of these services.
fn captured_stores(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
) -> Result<ProjectSnapshot> {
    let stage = super::guards::project_comparison_stage(context, services)?;
    let (captured, ..) = capture_studio_services_in_memory_options(
        context, bridge, services, &stage, false, true, None,
    )?;
    Ok(captured)
}

/// The service of a store and the patch that gives Studio the `edited` values
/// as its `bytes` hold them, empty where it has them, made against `held`,
/// Studio's copy of the store, or a capture. None for few values, for a project
/// whose stores go another way, and where a value needs more than a patch.
pub(super) fn edited_values_patch(
    context: &BoundContext,
    bridge: &BridgeServer,
    args: &PushEditorChangesArgs,
    (store, bytes): (&Path, &[u8]),
    edited: &[crate::editor::types::EditedValues],
    held: Option<&[u8]>,
) -> Result<Option<(String, Vec<crate::editor::types::EditorBulkPropertyPatch>)>> {
    use crate::settings::bytecode::blocks::bulk_diff::{BulkDiffOutcome, diff_v12_bulk_paired};
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let store = absolutize_under(root, store);
    let count = instances_in(edited);
    let all = crate::settings::bytecode::blocks::instance_count(bytes);
    let Some(service) = crate::editor::paths::service_from_changed_path(source, &store) else {
        return Ok(None);
    };
    let is_much = held.is_some() || all.is_some_and(|all| all <= count * 8);
    if count < EDITED_IN_ONE_PATCH || !is_much {
        return Ok(None);
    }
    let staged = !crate::editor::sync::project_pushes_stores_as_held(args)?;
    let links = super::staging::packing_link_enforcement(root, source)?.is_some();
    if !BulkStores::of(bridge, root, (staged, links))?.take(store.strip_prefix(root)?) {
        return Ok(None);
    }
    let captured;
    let held = if let Some(held) = held {
        held
    } else {
        captured = captured_stores(context, bridge, std::slice::from_ref(&service))?;
        let Some(SnapshotEntry::File(held)) = captured.entries.get(store.strip_prefix(root)?)
        else {
            return Ok(None);
        };
        &held[..]
    };
    let patches = match diff_v12_bulk_paired(bytes, held, &service, None, edited)? {
        BulkDiffOutcome::Unchanged => Vec::new(),
        BulkDiffOutcome::Patch(patch) => vec![patch],
        BulkDiffOutcome::Hybrid(_) | BulkDiffOutcome::Fallback => return Ok(None),
    };
    if let Some(found) = &args.found {
        found.lock_recover().store = Some(held.to_vec());
    }
    Ok(Some((service, patches)))
}

/// Pushes what `args` chooses. Many values of one edit go as one patch, against
/// Studio's copy in the `leased` baseline where there is one and Studio still
/// holds that.
fn push_chosen(
    context: &BoundContext,
    bridge: &BridgeServer,
    args: PushEditorChangesArgs,
    leased: Option<&LeasedBaseline<'_>>,
) -> Result<Map<String, Value>> {
    let root = Path::new(&context.root);
    if let [store] = args.changed_paths.as_slice()
        && args.exact_target_ids
        && !args.edited_values.is_empty()
        && crate::snapshot::export::is_store_path(store)
        && let store = absolutize_under(root, store)
        && let bytes = reach(&store, |at| fs::read(at))?
        && let edited = &args.edited_values
        && let held = leased.and_then(|leased| leased.store(store.strip_prefix(root).ok()?))
        && let Some((service, patches)) =
            edited_values_patch(context, bridge, &args, (&store, &bytes), edited, held)?
    {
        let mut patched = args.clone();
        if let Some(told) = patched.told.take() {
            _ = told.send(crate::editor::types::SentParts::edited(&service, edited));
        }
        patched.changed_paths.clear();
        patched.target_settings_ids.clear();
        let sent = push_reconciled_editor_changes_with_warm_bridge(
            patched,
            bridge,
            leased.and_then(LeasedBaseline::guard),
            PreparedEditorDocuments::default(),
            |changes| {
                changes.bulk_property_patches = patches;
                Ok(())
            },
            |_| Ok(()),
        );
        let summary = match sent {
            Err(error)
                if leased.is_some()
                    && error.is::<crate::editor::sync::StudioChangedBeforePush>() =>
            {
                return push_chosen(context, bridge, args, None);
            }
            sent => sent?,
        };
        if summary.get("fallbackFullCapture") != Some(&Value::Bool(true)) {
            return Ok(summary);
        }
    }
    crate::editor::sync::push_editor_changes_with_warm_bridge(args, bridge)
}

/// Whether Studio took what a push sent, as its `summary` says, or why the
/// place is not known after it.
fn took_the_push(summary: &Map<String, Value>) -> std::result::Result<bool, &'static str> {
    let failed = summary.get("ok") == Some(&Value::Bool(false));
    if push_applied_nothing(summary) && !(failed && summary.contains_key("verifyOnly")) {
        return Ok(false);
    }
    let unwritten = [
        "protectedPending",
        "supplementalImportPendingWrites",
        "protectedOfflineApply",
    ];
    if failed
        || summary.get("verified") == Some(&Value::Bool(false))
        || unwritten.iter().any(|key| summary.contains_key(*key))
        || !unkept::lacks_targets_alone(summary)
    {
        return Err("the push left changes unwritten or unverified");
    }
    Ok(true)
}

/// What Studio took of the files, to have a baseline follow it.
pub(crate) struct TakenFiles {
    /// The last sync before.
    before: SyncedFiles,
    /// Scripts that were sent, which somebody may edit before `after` is known.
    scripts: Vec<PathBuf>,
    /// How Studio took them.
    took: Took,
    /// Where they replaced whatever Studio had.
    pub(super) replaced: Vec<PathBuf>,
    /// Gives the one after.
    after: std::sync::mpsc::Receiver<SyncedFiles>,
    /// `None` where the request sent no values.
    verified: Option<VerifiedPush>,
}

/// What a push read back in Studio.
struct VerifiedPush {
    services: HashSet<String>,
    /// Every script, also those that Studio held already.
    scripts: bool,
}

impl VerifiedPush {
    /// What the `summary` of a push of so many `scripts` says of it.
    fn told(summary: &Map<String, Value>, scripts: usize) -> Self {
        let count = |name| summary.get(name).and_then(Value::as_u64);
        Self {
            services: (services_verified_by(summary).map(str::to_lowercase)).collect(),
            scripts: count("sourceVerifyFailed") == Some(0)
                && count("sourceVerified") == Some(scripts as u64),
        }
    }
}

impl TakenFiles {
    /// Has `before`, the last sync, know that Studio `took` an edit.
    pub(crate) fn by_edit(
        context: &BoundContext,
        before: SyncedFiles,
        (edit, took): (SentEdit, Took),
    ) -> Self {
        Self {
            scripts: Vec::new(),
            took: took.clone(),
            replaced: Vec::new(),
            after: settle_edit_beside(context, before.clone(), (edit, took)),
            before,
            verified: None,
        }
    }
}

/// A held baseline while Studio takes something from Renium.
pub(crate) struct LeasedBaseline<'a> {
    pub(super) followed: FollowedBaseline,
    /// Until Studio was asked for it, that it changed nothing itself.
    pub(super) lease: Lease<'a>,
    is_asked: bool,
    beside: Option<LeaseBeside<'a>>,
}

/// A lease that goes with the next question of a push.
struct LeaseBeside<'a> {
    release: StudioTrackingGuardRelease<'a>,
    answer: Arc<Mutex<Option<Result<Value>>>>,
    _step: crate::studio::bridge::WaitingStep,
}

/// The tracking lease, by which Studio tells what Renium changes meanwhile
/// from every other change, or where Studio changed something itself since the
/// baseline.
type Lease<'a> =
    std::result::Result<(StudioChangeGuard, StudioTrackingGuardRelease<'a>), ProofScope>;

impl<'a> LeasedBaseline<'a> {
    /// The one that a whole push of the project `args` reads would use. The
    /// request needs neither it nor the lease: without them it runs as it does
    /// with no baseline held.
    #[cfg(test)]
    pub(crate) fn take(
        context: &BoundContext,
        bridge: &'a BridgeServer,
        args: &PushEditorChangesArgs,
    ) -> Result<Option<Self>> {
        let leased = Self::unasked(context, bridge, args)?;
        Ok(leased.and_then(|mut leased| leased.ask(context, bridge).then_some(leased)))
    }

    /// Asks Studio for the lease alone. False where it cannot tell: nothing is
    /// known of the place then.
    fn ask(&mut self, context: &BoundContext, bridge: &'a BridgeServer) -> bool {
        let _span = crate::app::profile::span("held state: lease");
        let lease = baseline_lease(context, bridge, &self.followed.held);
        self.is_asked = true;
        match lease {
            Ok(lease) => self.lease = lease,
            Err(error) => {
                baseline_not_kept(&error);
                return false;
            }
        }
        true
    }

    /// As far as is known, Studio changed nothing itself.
    fn is_unchanged(&self) -> bool {
        !self.is_asked || self.guard().is_some()
    }

    /// Takes the answer to the lease that `release_request` had go with a
    /// question. False where that ended the push, since Studio changed
    /// something itself.
    fn settle_beside(&mut self, context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
        let Some(LeaseBeside {
            mut release,
            answer,
            ..
        }) = self.beside.take()
        else {
            return Ok(true);
        };
        let guard_id = release.guard_id.take();
        // The push had nothing to ask or to send.
        let Some(state) = answer.lock_recover().take() else {
            return Ok(true);
        };
        let state = state?;
        observe_offered_terrain(bridge, edit_runtime(context)?, &state);
        release.guard_id = guard_id;
        (self.lease, self.is_asked) = (lease_granted(context, &state, release)?, true);
        Ok(self.guard().is_some())
    }

    /// The one that a whole push of the project `args` reads would use, for a
    /// request that has the lease go with what it asks Studio anyway. The
    /// request needs neither: without them it runs as it does with no baseline
    /// held.
    pub(crate) fn unasked(
        context: &BoundContext,
        bridge: &BridgeServer,
        args: &PushEditorChangesArgs,
    ) -> Result<Option<Self>> {
        let input = plain_push_input(args)?;
        let followed = take_followed_baseline(context, bridge, &input);
        Ok(followed.map(|followed| Self {
            followed,
            lease: Err(ProofScope::nowhere()),
            is_asked: false,
            beside: None,
        }))
    }

    /// Has `run` make an edit in Studio, which takes the lease in the same
    /// request and gives it back once Studio has the edit: each request takes a
    /// frame of Studio. `run` gets what `executeLuau` needs for that. `None`
    /// where Studio changed something itself since the baseline: nothing ran.
    pub(crate) fn run(
        &mut self,
        context: &BoundContext,
        bridge: &'a BridgeServer,
        run: &dyn Fn(Option<Value>) -> Result<Value>,
    ) -> Result<Option<Value>> {
        let runtime_id = edit_runtime(context)?;
        let was = std::mem::replace(&mut self.lease, Err(ProofScope::nowhere()));
        let (guard, release, request) = match was {
            Ok((guard, release)) => (Some(guard), release, Value::Null),
            Err(_) if !self.is_asked => {
                pin_edit_runtime(context, bridge)?;
                let (release, request) = lease_request(bridge, runtime_id, &self.followed.held);
                (None, release, request)
            }
            moved => {
                self.lease = moved;
                return Ok(None);
            }
        };
        self.is_asked = true;
        let end = release.request(json!({"retainPushProof": true, "attachTerrainRelay": true}));
        let mut answer = run(Some(json!({"lease": request, "release": end})))?;
        let mut take = |key: &str| answer.as_object_mut()?.remove(key);
        let (granted, ended) = (take("lease").unwrap_or_default(), take("releaseResult"));
        let lease = match guard {
            Some(guard) => Ok((guard, release)),
            None => lease_granted(context, &granted, release)?,
        };
        self.lease = lease;
        let Ok((guard, release)) = &mut self.lease else {
            // The plugin of an older Renium runs it without a lease.
            return Ok(answer["results"].is_array().then_some(answer));
        };
        if let Some(ended) = ended {
            apply_release_tracking_result(guard, release, &ended);
            observe_offered_terrain(bridge, runtime_id, &ended);
        }
        Ok(Some(answer))
    }

    /// The proof that `run` left of the place with the edit.
    pub(crate) fn proof_left(&self) -> Option<Value> {
        let (_, release) = self.lease.as_ref().ok()?;
        release.retained_proof.clone()
    }

    pub(crate) fn guard(&self) -> Option<&StudioChangeGuard> {
        self.lease.as_ref().ok().map(|(guard, _)| guard)
    }

    /// Whether Studio changed something itself, or may have, in what `edit`
    /// removes.
    pub(crate) fn studio_changed_what_goes(
        &self,
        context: &BoundContext,
        edit: &SentEdit,
    ) -> Result<bool> {
        let Err(moved) = &self.lease else {
            return Ok(false);
        };
        let removed = edit.removed(Path::new(&context.root))?;
        if removed.is_empty() {
            return Ok(false);
        }
        let ProofScope::Services { touched, .. } = moved else {
            return Ok(true);
        };
        Ok(removed.iter().any(|gone| match touched.get(&gone[0]) {
            Some(Some(touched)) => (touched.iter()).any(|at| at.path_segments.starts_with(gone)),
            whole => whole.is_some(),
        }))
    }

    /// Where Studio may have reordered the children in the store at `path`
    /// itself since the last sync.
    pub(crate) fn reordered(&self, path: &Path) -> common_state::Reordered {
        use crate::settings::bytecode::blocks::same_structure_frame;
        let left = &self.followed.held.left;
        if left.changed.contains(path) {
            let files = left.files.get(path)?.as_ref()?;
            let SnapshotEntry::File(files) = files else {
                return None;
            };
            if !same_structure_frame(self.store(path)?, files) {
                return None;
            }
        }
        let touched = match &self.lease {
            Ok(_) => return Some(Vec::new()),
            Err(ProofScope::Unknown(_)) => return None,
            Err(ProofScope::Services { touched, .. }) => touched,
        };
        let service = crate::project::storage::store_target(path)?.swap_remove(0);
        let Some(touched) = touched.get(&service) else {
            return Some(Vec::new());
        };
        let touched = touched.as_ref()?.iter();
        let parents = touched.filter_map(|at| match at.kind.as_str() {
            "values" | "subtree" | "came" | "gone" => None,
            "children" => Some(Some(at.path_segments.clone())),
            _ => Some(None),
        });
        parents.collect()
    }

    /// Where alone Studio may hold other values than the last sync `synced` in
    /// the `stores`, by paths that the files have too. `None` where that is not
    /// known.
    pub(super) fn own_places(
        &self,
        root: &Path,
        synced: &SyncedFiles,
        stores: &[PathBuf],
    ) -> Option<HashSet<Vec<String>>> {
        use crate::settings::bytecode::blocks::same_structure_frame;
        let is_placed_alike = |path: &PathBuf| {
            let file = fs::read(root.join(path)).ok();
            let sides = self.store_of_files(path).zip(file.as_deref());
            sides.is_some_and(|(held, file)| same_structure_frame(held, file))
        };
        if !stores.iter().all(is_placed_alike) || !self.hold_last_sync(synced, stores) {
            return None;
        }
        let (services, touched) = match &self.lease {
            Ok(_) => return Some(HashSet::new()),
            Err(ProofScope::Unknown(_)) => return None,
            Err(ProofScope::Services {
                services, touched, ..
            }) => (services, touched),
        };
        let mut places = HashSet::new();
        for service in services {
            let touched = touched.get(service)?.as_ref()?;
            if touched.iter().any(|at| at.kind != "values") {
                return None;
            }
            places.extend(touched.iter().map(|at| at.path_segments.clone()));
        }
        Some(places)
    }

    /// Whether the `stores` are those of the last sync `synced`, which Studio may
    /// hold in another order.
    pub(super) fn hold_last_sync(&self, synced: &SyncedFiles, stores: &[PathBuf]) -> bool {
        stores.iter().all(|path| {
            let held = self.store_of_files(path);
            held.is_some_and(|held| synced.kept(path).is_some_and(|last| *last == *held))
        })
    }

    /// The store at `path` as the files had it, where Studio holds no values of
    /// its own there.
    fn store_of_files(&self, path: &Path) -> Option<&[u8]> {
        let studio = self.store(path)?;
        let left = &self.followed.held.left;
        match left.files.get(path) {
            Some(Some(SnapshotEntry::File(files))) if !left.changed.contains(path) => Some(files),
            _ => Some(studio),
        }
    }

    /// Waits for its files, as Studio holds them, where they are known. The
    /// lease stays either way: the plugin would track the whole place anew.
    pub(super) fn wait_for_files(&mut self) {
        let held = &mut self.followed;
        if held.wait_for_files()
            && let Err(error) = held.held.left.settle(&mut held.held.project)
        {
            baseline_not_kept(&error);
            held.files = Some(std::thread::spawn(|| None));
        }
    }

    /// Studio's copy of the store at `path`, where it is known.
    pub(super) fn store(&self, path: &Path) -> Option<&[u8]> {
        let known = self
            .followed
            .files
            .is_none()
            .then_some(&self.followed.held)?;
        match known.project.entries.get(path)? {
            SnapshotEntry::File(store) => Some(store),
            _ => None,
        }
    }

    /// What ends the lease with the commit of a push. One that Studio was not
    /// asked for goes with the first question of the push, which ends there if
    /// it is refused.
    fn release_request(
        &mut self,
        context: &BoundContext,
        bridge: &'a BridgeServer,
    ) -> Result<Option<Value>> {
        if self.is_asked {
            let lease = self.lease.as_ref().ok();
            return Ok(lease.map(|(_, release)| release.request(json!({}))));
        }
        let runtime_id = edit_runtime(context)?;
        pin_edit_runtime(context, bridge)?;
        let (release, mut request) = lease_request(bridge, runtime_id, &self.followed.held);
        request["attachTerrainRelay"] = json!(true);
        let end = release.request(json!({}));
        let answer = Arc::<Mutex<_>>::default();
        let told = Arc::clone(&answer);
        let step = BridgeServer::ask_beside("getStudioChangeState", request, move |state| {
            let state = state.and_then(|state| {
                ensure_plugin_api_ok(&state)?;
                Ok(state)
            });
            let is_granted = (state.as_ref()).is_ok_and(|state| state["pushProofMatches"] == true);
            *told.lock_recover() = Some(state);
            anyhow::ensure!(is_granted, "Studio changed something itself");
            Ok(())
        });
        self.beside = Some(LeaseBeside {
            release,
            answer,
            _step: step,
        });
        Ok(Some(end))
    }

    /// Ends the lease and holds the baseline as the request left the place:
    /// Studio gave `proof` of it, and `taken` tells what it is; without that,
    /// and where a push sent nothing as its `summary` says, the request changed
    /// nothing. With no lease
    /// it stays the baseline of its own proof, which has what the request did
    /// there too, so that this is not taken for a change of Studio's own.
    pub(crate) fn follow(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        (proof, summary): (Option<Value>, &Map<String, Value>),
        taken: Option<TakenFiles>,
    ) {
        let Self {
            mut followed,
            lease,
            ..
        } = self;
        let Some(runtime) = context.runtime_id.as_deref() else {
            return;
        };
        let held = &mut followed.held;
        let before = held.proof.clone();
        if let Ok((guard, mut release)) = lease {
            let changed_nothing = taken.is_none() || queued_nothing(summary);
            release.proof = proof.or_else(|| changed_nothing.then(|| before.clone()));
            // The commit of a push may have ended it already.
            if release.guard_id.is_some()
                && let Err(error) = release_tracking_lease(bridge, &guard, &mut release, json!({}))
            {
                return baseline_not_kept(&error);
            }
            let Some(proof) = (release.proof.take())
                .filter(|proof| release.retained_proof.as_ref() == Some(proof))
            else {
                return baseline_not_kept(&"Studio holds no proof of it");
            };
            if !release.studio_unchanged || !release.proof_continues {
                return baseline_not_kept(&"Studio changed meanwhile");
            }
            held.connections = bridge.runtime_connection_signature(runtime);
            held.proof = proof;
            held.renew();
        }
        let Some(taken) = taken else {
            return followed.keep(bridge, runtime, "an unchanged place");
        };
        let mut known = VerifiedFullPush {
            connections: Vec::new(),
            input: Value::Null,
            project: std::mem::take(&mut held.project),
            paths: held.paths.clone(),
            proof: before,
            expires: held.expires,
            sourcemap: held.sourcemap.take(),
            pulled: held.pulled.take(),
            left: std::mem::take(&mut held.left),
            held_back: held.held_back.take(),
            relay: None,
        };
        known.pulled = known.take_pulled();
        // The next lease names its proof, and the next edit asks what Studio
        // changed, before the files are known.
        held.pulled = known.pulled.as_ref().map(Pulled::without_files);
        held.left.changed.clone_from(&known.left.changed);
        let before = followed.files.take();
        let (context, summary) = (context.clone(), summary.clone());
        followed.files = Some(std::thread::spawn(move || {
            let root = Path::new(&context.root);
            // Read before the next request, or somebody else, changes them.
            let texts = taken.scripts.into_par_iter().filter_map(|path| {
                let text = std::fs::read(root.join(&path)).ok()?;
                Some((path, text))
            });
            let texts = texts.collect::<HashMap<_, _>>();
            let after = taken.after.recv().ok()?;
            let syncs = [&taken.before, &after];
            let changed = files_after((root, &known.paths), syncs, texts);
            let mut held = match before {
                Some(before) => before.join().ok()??,
                None => known,
            };
            let replaced = ScopeSet::new(&taken.replaced);
            if let Some(path) = (held.left.changed.iter()).find(|path| replaced.contains(path)) {
                let path = path.display();
                baseline_not_kept(&format_args!(
                    "{path}: a change of Studio's own is replaced"
                ));
                return None;
            }
            let is_verified = |path: &Path| {
                let Some(verified) = &taken.verified else {
                    return true;
                };
                let is_store = crate::snapshot::export::is_store_path(path);
                if !is_store {
                    return verified.scripts;
                }
                let service = crate::editor::paths::service_from_changed_path(
                    Path::new(&context.source),
                    &Path::new(&context.root).join(path),
                );
                service.is_some_and(|service| verified.services.contains(&service.to_lowercase()))
            };
            let _span = crate::app::profile::span("held state: what Studio took");
            let beside = held.pulled.as_ref().and_then(Pulled::sourcemap_beside);
            held.exchange_left();
            let within = (Path::new(&context.root), &held.paths[..]);
            let files = changed.and_then(|changed| {
                baseline_after(held.project.clone(), within, syncs, changed, is_verified)
            });
            if let Ok((after, _)) = &files {
                held.pulled =
                    (held.pulled.take()).map(|pulled| pulled.follow(&held.project, after));
            }
            held.exchange_left();
            let project =
                files.and_then(|files| held.left.follow(&held.project, files, &taken.took));
            let project = project.map_err(|error| baseline_not_kept(&error)).ok()?;
            let sourcemap = sourcemap_after_push(&held, &project, &summary);
            if let (Some(_), Some(pulled)) = (beside, &mut held.pulled) {
                pulled.exact = sources_alone_as_pulled(&held.project, &project, &summary);
            }
            log_global(5, format_args!("[renium] baseline: kept after the change"));
            Some(VerifiedFullPush {
                project,
                sourcemap,
                ..held
            })
        }));
        followed.keep(bridge, runtime, "the change");
    }
}

pub(super) fn baseline_not_kept(reason: &dyn std::fmt::Display) {
    log_global(
        5,
        format_args!("[renium] baseline: not kept after the change: {reason:#}"),
    );
}

fn edit_runtime(context: &BoundContext) -> Result<&str> {
    (context.runtime_id.as_deref()).context("Studio context has no edit-mode runtime")
}

/// A tracking lease that continues the held baseline's observation.
fn baseline_lease<'a>(
    context: &BoundContext,
    bridge: &'a BridgeServer,
    held: &VerifiedFullPush,
) -> Result<Lease<'a>> {
    let runtime_id = edit_runtime(context)?;
    pin_edit_runtime(context, bridge)?;
    let (mut release, request) = lease_request(bridge, runtime_id, held);
    let guard_id = release.guard_id.take();
    let state = studio_change_state(bridge, runtime_id, request)?;
    release.guard_id = guard_id;
    lease_granted(context, &state, release)
}

/// What asks Studio for a lease that continues the observation of the `held`
/// baseline, which it grants only while the baseline's proof holds and
/// tracking runs, with what gives the lease back.
fn lease_request<'a>(
    bridge: &'a BridgeServer,
    runtime_id: &str,
    held: &VerifiedFullPush,
) -> (StudioTrackingGuardRelease<'a>, Value) {
    let guard_id = format!(
        "push-{}-{}-{}",
        std::process::id(),
        runtime_id,
        crate::app::timing::current_millis()
    );
    let request = json!({
        "start": true,
        "trackingGuardId": guard_id,
        "includeGenerations": true,
        "services": sync_services(),
        "lazyTracking": true,
        "captureLocalPushProof": true,
        "verifyPushProof": held.proof,
        "pulledPushProof": held.pulled_proof(),
        "requirePushProof": true,
        "scopePushProof": true,
    });
    let mut release = StudioTrackingGuardRelease::new(bridge, runtime_id, Some(guard_id));
    release.continues = Some(held.proof.clone());
    (release, request)
}

/// The lease that Studio's answer `state` grants, which `release` gives back.
fn lease_granted<'a>(
    context: &BoundContext,
    state: &Value,
    mut release: StudioTrackingGuardRelease<'a>,
) -> Result<Lease<'a>> {
    if state["pushProofMatches"] != true {
        release.guard_id = None;
        log_global(
            5,
            format_args!(
                "[renium] full push cache miss: {}",
                state["pushProofMismatch"]
                    .as_str()
                    .unwrap_or("Studio proof unavailable")
            ),
        );
        return Ok(Err(ProofScope::parse(&state["pushProofScope"])));
    }
    let mut guard = studio_change_guard_from_state(context, state)?;
    guard.tracking_guard_id.clone_from(&release.guard_id);
    Ok(Ok((guard, release)))
}

fn committed_import_proof(
    context: &BoundContext,
    summary: &Map<String, Value>,
    paths: &HashSet<PathBuf>,
    services: &[String],
    native: bool,
) -> Option<Value> {
    let verified = services_verified_by(summary).collect::<HashSet<_>>();
    let covered = services_for_snapshot_paths(context, paths)
        .iter()
        .all(|service| verified.contains(service.as_str()));
    let proof = summary
        .get("verifiedPushProof")
        .filter(|value| !value.is_null())
        .cloned()
        .filter(|_| {
            covered && summary.get("sourceVerifyFailed").and_then(Value::as_u64) == Some(0)
        });
    if !native {
        return proof;
    }
    if proof.is_some() {
        log_native_settlement_fallbacks(services, &verified);
    } else {
        log_global(
            5,
            format_args!(
                "[renium] import settlement stays synchronous: incomplete commit proof or receipt coverage"
            ),
        );
    }
    proof
}

fn log_native_settlement_fallbacks(services: &[String], verified: &HashSet<&str>) {
    for service in services {
        let reason = if verified.contains(service.as_str()) {
            "loader receipt proves creation and applied fields, but does not attest every accepted saved value or generated identity"
        } else {
            "service has no complete native loader verification receipt"
        };
        log_global(
            5,
            format_args!(
                "[renium] native import settlement: service={service} full_readback=true reason={reason}"
            ),
        );
    }
}

/// The stage for the readback of an import that settles before its push
/// answers, and the services it reads. It skips the ones that no change
/// reached since the `held` proof: Studio keeps the proof of the commit
/// after it only where nothing moved since.
fn stage_of_unanswered_import(
    (context, bridge): (&BoundContext, &BridgeServer),
    (src_dir, services): (&Path, &[String]),
    held: Option<&(HeldPullProof, Vec<String>)>,
    (studio, expected): (&ProjectSnapshot, &ProjectSnapshot),
    baseline: crate::snapshot::export::PublishBaseline<'_>,
) -> Result<(ExportProjectStage, Vec<String>)> {
    let settled = held.map(|((sourcemap, proof), written)| {
        let written = (services, written.clone());
        let settled = settled_services(context, bridge, written, proof, (studio, expected));
        (settled, &**sourcemap)
    });
    let narrowed = (settled.as_ref())
        .filter(|(settled, _)| settled.len() < services.len())
        .map(|(services, sourcemap)| import_settle::Narrowed {
            services,
            sourcemap: Some(*sourcemap),
        });
    let paths = (Path::new(&context.root), src_dir);
    let (stage, settled) =
        import_settle::stage_of_settlement(paths, (services, narrowed.as_ref()), baseline)?
            .context("A settlement without a journal left the files as pushed")?;
    Ok((stage, settled.to_vec()))
}

/// What Studio has of `services` after a push, read where something changed
/// since the pull that the files `left` go back to. `None` where that pull is
/// not known or only whole services tell.
fn read_back_changed(
    (context, bridge): (&BoundContext, &BridgeServer),
    services: &[String],
    left: &VerifiedFullPush,
) -> Result<Option<ProjectSnapshot>> {
    match &left.pulled {
        Some(pulled) if !pulled.proof.is_null() => {
            let phase = Instant::now();
            let changed = super::coordinator::read_back_changed(context, bridge, services, left);
            log_reconcile_timing("full push readback of what changed", phase);
            changed
        }
        _ => Ok(None),
    }
}

/// What Studio has after a push. `staged` is the stage of a push that needs
/// one: the copy of the project it sent, which the files may have left since.
pub(super) fn capture_push_readback(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    src_dir: &Path,
    staged: Option<&ExportProjectStage>,
    import_readback: Option<ExportProjectStage>,
    allow_memory_settle: bool,
) -> Result<(ExportProjectStage, ProjectSnapshot, bool)> {
    let settle_import = import_readback.is_some();
    let root = Path::new(&context.root);
    let mut stage = if let Some(stage) = import_readback {
        stage
    } else if let Some(staged) = staged {
        let src_dir = project_relative_source_root(root, src_dir)?;
        ExportProjectStage::create(&staged.project_root, &src_dir, services)?
    } else {
        ExportProjectStage::create_for_comparison(root, src_dir, services)?
    };
    stage.unkept = UnkeptValues::sent(BTreeMap::new());
    if (!settle_import || allow_memory_settle)
        && staged.is_none()
        && stage
            .loaded
            .as_ref()
            .is_none_or(|loaded| loaded.project.adapters.is_empty())
    {
        let snapshot =
            capture_studio_services_in_memory(context, bridge, services, &stage, settle_import)?;
        Ok((stage, snapshot, settle_import))
    } else {
        let (stage, mut snapshot) =
            capture_studio_services_with_stage(context, bridge, services, settle_import, stage)?;
        stage.settle_unheld(&mut snapshot, None)?;
        Ok((stage, snapshot, false))
    }
}

/// Writes `readback` over the stage, whose copy of the project's `files`
/// under its publish paths is all it held besides what the capture staged.
pub(super) fn stage_verified_import_readback<'a>(
    stage: &mut ExportProjectStage,
    readback: &ProjectSnapshot,
    files: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<()> {
    stage.wait_for_copy()?;
    let scopes = ScopeSet::new(stage.publish_paths());
    let mut paths = project_replacement_paths(readback, &ProjectSnapshot::default());
    paths.extend(
        files
            .into_iter()
            .filter(|path| scopes.contains(path) && !derived_project_path(path))
            .cloned(),
    );
    if let Some(vs) = stage.virtual_scripts().cloned() {
        let src_prefix = stage.import_src_dir.clone();
        let mut non_virtual_paths = HashSet::new();
        let mut virtual_dirs = BTreeSet::new();
        let mut virtual_files = Vec::new();
        for path in &paths {
            let is_store = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name);
            if !is_store
                && scopes.contains(path)
                && path != &src_prefix
                && path.starts_with(&src_prefix)
            {
                if let Ok(after_src) = path.strip_prefix(&src_prefix)
                    && let Some(first) = after_src.components().next()
                {
                    let service_root = src_prefix.join(first.as_os_str());
                    virtual_dirs.insert(service_root);
                }
                match readback.entries.get(path) {
                    Some(SnapshotEntry::Directory) => {
                        virtual_dirs.insert(path.clone());
                    }
                    Some(SnapshotEntry::File(bytes)) => {
                        virtual_files.push((path.clone(), bytes.as_slice()));
                    }
                    Some(SnapshotEntry::Symlink { .. }) => {
                        non_virtual_paths.insert(path.clone());
                    }
                    None => {}
                }
            } else {
                non_virtual_paths.insert(path.clone());
            }
        }
        {
            let mut roots = vs.virtual_roots.lock_recover();
            let mut staged_entries = vs.staged_entries.lock_recover();
            for dir in &virtual_dirs {
                if dir.parent() == Some(src_prefix.as_path()) {
                    roots.insert(dir.clone());
                }
                if vs.baseline.get(dir) != Some(&PublishEntryState::Directory) {
                    make_folder(stage.project_root.join(dir))?;
                }
                staged_entries.insert(dir.clone(), PublishEntryState::Directory);
            }
        }
        let processed: Vec<(PathBuf, PublishEntryState, bool)> = virtual_files
            .par_iter()
            .map(
                |(rel, bytes)| -> Result<(PathBuf, PublishEntryState, bool)> {
                    let state = crate::snapshot::export::file_publish_state(bytes);
                    if vs.baseline.get(rel) == Some(&state) {
                        return Ok((rel.clone(), state, true));
                    }
                    let full = stage.project_root.join(rel);
                    if let Some(parent) = full.parent() {
                        make_folder(parent)?;
                    }
                    reach(&full, |at| fs::write(at, bytes))?;
                    Ok((rel.clone(), state, false))
                },
            )
            .collect::<Result<Vec<_>>>()?;
        {
            let mut staged_entries = vs.staged_entries.lock_recover();
            let mut skipped = vs.skipped_paths.lock_recover();
            for (rel, state, is_skipped) in processed {
                if is_skipped {
                    skipped.insert(rel.clone());
                }
                staged_entries.insert(rel, state);
            }
        }
        apply_snapshot_paths(&stage.project_root, &non_virtual_paths, readback)?;
    } else {
        apply_snapshot_paths(&stage.project_root, &paths, readback)?;
    }
    // Capture already built the map from its hierarchy. Rebuilding it from
    // stores here would decode the whole place again.
    stage.finish_projection(false)?;
    stage.mark_settings_aligned();
    Ok(())
}

/// The publication baseline of `paths` from `files`, a read of the paths
/// `covered` holds. Paths that read did not cover, or reached through a
/// link, are hashed from disk.
pub(super) fn publish_baseline(
    root: &Path,
    files: &ProjectSnapshot,
    covered: &ScopeSet,
    paths: &[PathBuf],
) -> Result<PathMap<PublishEntryState>> {
    let (read, unread): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|path| {
        !derived_project_path(path)
            && covered.contains(path)
            && path.ancestors().skip(1).all(|ancestor| {
                !matches!(
                    files.entries.get(ancestor),
                    Some(SnapshotEntry::Symlink { .. })
                )
            })
    });
    let mut baseline = crate::snapshot::export::collect_publish_hashes(root, &unread)?;
    let read = ScopeSet::new(&read);
    let hashed = files
        .entries
        .par_iter()
        .filter(|(path, _)| read.contains(path))
        .map(|(path, entry)| (path.clone(), entry_publish_state(entry)))
        .collect::<Vec<_>>();
    baseline.extend(hashed);
    Ok(baseline)
}

pub(crate) fn entry_publish_state(entry: &SnapshotEntry) -> PublishEntryState {
    match entry {
        SnapshotEntry::Directory => PublishEntryState::Directory,
        SnapshotEntry::File(bytes) => PublishEntryState::File {
            sha256: bytes.sha256().to_owned(),
            length: bytes.len() as u64,
        },
        SnapshotEntry::Symlink { target, .. } => PublishEntryState::Symlink(target.clone()),
    }
}

/// Writes a verified import's state to the files, which `current` has as
/// the push left them, and refreshes its undo entry; None when the files
/// are not that state alone. Studio holds the import by now, so a file
/// saved while it was read back or written is newer work and stays: the
/// next pull brings the import's identities into the files. A publication
/// that could not put back all it moved aside is an error.
fn settle_native_import_files(
    stage: ExportProjectStage,
    (root, paths): (&Path, &[PathBuf]),
    history: &mut history::SyncHistory,
    current: &mut ProjectSnapshot,
    summary: &mut Map<String, Value>,
) -> Result<Option<crate::snapshot::export::PublishedProjectChanges>> {
    match publish_native_import_readback(stage, root, (paths, current)) {
        Ok((files, published)) => {
            let id = history.commit_settled(current, &files)?;
            *current = files;
            summary.insert("historyId".into(), Value::String(id));
            Ok(Some(published))
        }
        Err(error) if error.is::<crate::snapshot::export::IncompleteRollback>() => Err(error),
        Err(error) => {
            log_global(
                3,
                format_args!("[renium] the files are not the import's state alone: {error:#}"),
            );
            Ok(None)
        }
    }
}

/// Publishes the stage over the files `held` has under `paths`. Fails where
/// one of them was saved since, before it writes any, and where a file it
/// left alone was saved while it wrote: that belongs to no baseline of what
/// Studio holds.
fn publish_native_import_readback(
    stage: ExportProjectStage,
    root: &Path,
    (paths, held): (&[PathBuf], &ProjectSnapshot),
) -> Result<(
    ProjectSnapshot,
    crate::snapshot::export::PublishedProjectChanges,
)> {
    let unsaved = || {
        let unlike = super::push_plan::unlike_on_disk(root, paths, held, |_| true)?;
        match unlike.keys().find(|path| !derived_project_path(path)) {
            Some(path) => bail!("{} was saved while Studio was read back", path.display()),
            None => Ok(()),
        }
    };
    let published =
        crate::snapshot::export::finish_export_publication(Some(stage), root, false, None, unsaved)
            .context("the import's state was not written")?;
    let current = capture_snapshot(root, paths)?;
    history::ensure_published_state(&published, &current)?;
    let written = ScopeSet::new(&published.changed_roots);
    let saved =
        (held.unlike(&current)).find(|path| !written.contains(path) && !derived_project_path(path));
    if let Some(path) = saved {
        bail!(
            "{} was saved while the import's state was written",
            path.display()
        );
    }
    Ok((current, published))
}

#[test]
fn native_import_readback_publishes_once_and_protects_newer_files() -> Result<()> {
    let root = crate::tests::support::temp_dir("native-import-readback");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let document = |identity: &str| {
        let mut instance = SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        );
        instance.properties.insert(
            "UniqueId".into(),
            json!({"_type": "UniqueId", "value": identity}),
        );
        encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![instance],
        })
        .unwrap()
    };
    let original = document("00000000000000000000000000000001");
    let accepted = document("00000000000000000000000000000002");
    fs::create_dir_all(root.join(path.parent().unwrap()))?;
    fs::write(root.join(&path), &original)?;
    let prepare = || -> Result<ExportProjectStage> {
        let stage = ExportProjectStage::create(&root, Path::new("src"), &["Workspace".into()])?;
        fs::write(stage.project_root.join(&path), &accepted)?;
        Ok(stage)
    };
    let mut stage = prepare()?;
    crate::project::sourcemap::generate_project_sourcemap(&stage.project_root)?;
    let paths = stage.publish_paths().to_vec();
    let checked = capture_snapshot(&stage.project_root, &paths)?;
    stage_verified_import_readback(&mut stage, &checked, checked.entries.keys())?;
    let map = fs::read(stage.project_root.join("sourcemap.json"))?;
    assert!(!map.is_empty(), "The verified capture must publish its map");
    let held = capture_snapshot(&root, &paths)?;
    let (after, _) = publish_native_import_readback(stage, &root, (&paths, &held))?;
    assert_eq!(fs::read(root.join("sourcemap.json"))?, map);
    assert!(after.entries[&path] == SnapshotEntry::file(accepted.clone()));
    let modified = fs::metadata(root.join(&path))?.modified()?;
    assert!(publish_native_import_readback(prepare()?, &root, (&paths, &after))?.0 == after);
    assert_eq!(fs::metadata(root.join(&path))?.modified()?, modified);
    let mut stage = prepare()?;
    stage_verified_import_readback(&mut stage, &checked, checked.entries.keys())?;
    fs::write(root.join(&path), &original)?;
    assert!(publish_native_import_readback(stage, &root, (&paths, &after)).is_err());
    assert_eq!(fs::read(root.join(&path))?, original);
    // A file the publication would leave alone, saved once the push had read
    // the files and before the stage did, is in no baseline the stage checks.
    let held = capture_snapshot(&root, &paths)?;
    let outside = PathBuf::from("src/Workspace/Saved.luau");
    fs::write(root.join(&outside), "saved meanwhile")?;
    let mut stage = prepare()?;
    stage_verified_import_readback(&mut stage, &checked, checked.entries.keys())?;
    let error = publish_native_import_readback(stage, &root, (&paths, &held))
        .err()
        .context("a file saved outside the written paths went unseen")?;
    assert!(
        format!("{error:#}").contains("Saved.luau was saved while"),
        "{error:#}"
    );
    assert_eq!(fs::read(root.join(path))?, original);
    assert_eq!(fs::read_to_string(root.join(outside))?, "saved meanwhile");
    Ok(())
}

/// A synchronous settlement whose publication cannot put back all it moved
/// aside fails and names the stage that holds the files; one that files
/// saved meanwhile stopped, and that put everything back, settles nothing. One
/// that nothing stopped names its undo entry.
#[test]
fn a_synchronous_settlement_fails_on_an_incomplete_rollback() -> Result<()> {
    use crate::snapshot::export::{IncompleteRollback, PublicationStep, hook_publication_steps};
    for (meanwhile, incomplete) in [(false, false), (true, false), (true, true)] {
        let root = crate::tests::support::temp_dir("native-import-rollback");
        let first = Path::new("src/Workspace/A.luau");
        let second = Path::new("src/Workspace/B.luau");
        fs::create_dir_all(root.join(first.parent().unwrap()))?;
        for path in [first, second, Path::new("src/Workspace/Kept.luau")] {
            fs::write(root.join(path), "pushed")?;
        }
        let stage = ExportProjectStage::create(&root, Path::new("src"), &["Workspace".into()])?;
        for path in [first, second] {
            fs::write(stage.project_root.join(path), "accepted")?;
        }
        let container = stage.container().to_path_buf();
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
            let _ = fs::remove_dir_all(&container);
        });
        let paths = stage.publish_paths().to_vec();
        let mut current = capture_snapshot(&root, &paths)?;
        let mut history =
            history::SyncHistory::begin(&root, &root.join("src"), &current, &HashSet::new())?;
        let (saved, moved_aside) = (root.join(second), container.join("previous").join(first));
        let hook = hook_publication_steps(move |step| {
            if meanwhile && *step == PublicationStep::MoveAside(second.into()) {
                fs::write(&saved, "saved meanwhile").unwrap();
                if incomplete {
                    fs::remove_file(&moved_aside).unwrap();
                }
            }
        });
        let mut summary = Map::new();
        let settled = settle_native_import_files(
            stage,
            (&root, &paths),
            &mut history,
            &mut current,
            &mut summary,
        );
        drop(hook);
        if !meanwhile {
            assert!(settled?.is_some());
            assert_eq!(fs::read_to_string(root.join(second))?, "accepted");
            let entry = summary["historyId"].as_str().context("no undo entry")?;
            history::SyncHistory::of_id(&root, entry)?;
            continue;
        }
        assert_eq!(fs::read_to_string(root.join(second))?, "saved meanwhile");
        if !incomplete {
            assert!(settled?.is_none());
            assert_eq!(fs::read_to_string(root.join(first))?, "pushed");
            continue;
        }
        let error = settled.err().context("the push answered success")?;
        assert!(error.is::<IncompleteRollback>(), "{error:#}");
        assert!(
            format!("{error:#}").contains(&container.display().to_string()),
            "{error:#}"
        );
        assert!(container.join("previous").exists());
    }
    Ok(())
}

/// The place file has what was pushed, and no Studio came back with it.
pub(crate) fn awaits_recovery(summary: &Map<String, Value>) -> bool {
    (summary.get("protectedOfflineApply")).is_some_and(|receipt| receipt["recoveryPending"] == true)
}

pub(crate) fn reopened_push_context(
    context: &BoundContext,
    summary: &Map<String, Value>,
) -> Result<Option<BoundContext>> {
    let Some(reopened) = summary.get("protectedOfflineApply") else {
        return Ok(None);
    };
    let runtime = crate::editor::review::snapshot_replacement_runtime(
        context.runtime_id.as_deref(),
        reopened,
    )?;
    let mut replacement = context.clone();
    replacement.runtime_id = Some(runtime.to_owned());
    Ok(Some(replacement))
}

pub(crate) fn exact_source_push_verified(
    summary: &Map<String, Value>,
    verification_paths: &HashSet<PathBuf>,
) -> bool {
    !verification_paths.is_empty()
        && verification_paths.iter().all(|path| is_source_path(path))
        && summary.get("sourceVerifyFailed").and_then(Value::as_u64) == Some(0)
        && summary.get("sourceVerified").and_then(Value::as_u64)
            == u64::try_from(verification_paths.len()).ok()
}

pub(crate) fn service_has_only_native_containers(document: &SettingsBytecode) -> bool {
    (0..document.instances.len()).all(|row| is_native_container(document, row))
}

/// Whether the instance at `row` is the service or one Studio always has there.
pub(super) fn is_native_container(document: &SettingsBytecode, row: usize) -> bool {
    let instance = &document.instances[row];
    let Some(parent) = instance.parent_index else {
        return true;
    };
    if is_reconciliation_protected_workspace_camera(document, row) {
        return true;
    }
    let root = &document.instances[parent];
    root.parent_index.is_none()
        && crate::roblox::services::is_engine_managed_container(
            &root.class_name,
            &instance.class_name,
        )
}

pub(crate) fn capture_studio_services(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    generate_sourcemap: bool,
) -> Result<(ExportProjectStage, ProjectSnapshot)> {
    let src_dir = bound_context::source_dir(context)?;
    let stage = ExportProjectStage::create(Path::new(&context.root), &src_dir, services)?;
    capture_studio_services_with_stage(context, bridge, services, generate_sourcemap, stage)
}

/// What Studio holds of `services` after a push, as the files it sent say it:
/// those of `project` at `paths`, and the project's own beside them.
pub(super) fn capture_sent_services(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    (paths, project): (&HashSet<PathBuf>, &ProjectSnapshot),
) -> Result<(ExportProjectStage, ProjectSnapshot)> {
    let root = Path::new(&context.root);
    let src_dir = bound_context::source_dir(context)?;
    let mut stage = ExportProjectStage::create(root, &src_dir, services)?;
    let sent = super::push_plan::described_paths(root, paths)?
        .into_iter()
        .map(|path| match project.entries.get(&path) {
            Some(SnapshotEntry::File(bytes)) => (path, Some(bytes.to_vec())),
            _ => (path, None),
        });
    stage.unkept = UnkeptValues::sent(sent.collect());
    capture_studio_services_with_stage(context, bridge, services, false, stage)
}

pub(crate) fn capture_studio_services_with_stage(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    generate_sourcemap: bool,
    stage: ExportProjectStage,
) -> Result<(ExportProjectStage, ProjectSnapshot)> {
    #[cfg(test)]
    if let Some(snapshot) = super::push_flow_tests::capture(context, services, &stage.project_root)
    {
        return Ok((stage, snapshot?));
    }
    let stage =
        import_studio_services_into_stage(context, bridge, services, generate_sourcemap, stage)?;
    let snapshot = capture_snapshot(&stage.project_root, stage.publish_paths())?;
    Ok((stage, snapshot))
}

pub(crate) fn import_studio_services_into_stage(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    generate_sourcemap: bool,
    mut stage: ExportProjectStage,
) -> Result<ExportProjectStage> {
    let mut args = automation_pull_args(context, &json!({ "services": services }))?;
    if matches!(stage.unkept.get_mut(), Ok(UnkeptValues::Sent { .. })) {
        args.pair_state = Some(LastSync {
            sent: true,
            ..pair_state(context, bridge)?
        });
    } else {
        let files = synced_files(context, bridge)?;
        args.pair_state = Some(LastSync::with(files.path.clone(), bridge));
        if matches!(stage.unkept.get_mut(), Ok(UnkeptValues::Unread)) {
            let known = KnownUnkept::read(files.unkept_path())?;
            stage.unkept = Mutex::new(UnkeptValues::Known(known));
        }
        stage.last_sync = Some(files);
    }
    let capture_dir = create_unique_directory(
        &Path::new(&context.root).join(".renium"),
        "reconcile-capture-",
    )?;
    let cleanup_path = capture_dir.clone();
    let _cleanup = OnDrop::new(move || {
        let _ = fs::remove_dir_all(cleanup_path);
    });
    pin_edit_runtime(context, bridge)?;
    args.project_root.clone_from(&stage.import_project_root);
    args.src_dir.clone_from(&stage.import_src_dir);
    args.layout_src_root = stage.layout_src_root(Path::new(&context.root));
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Main)?;
    export_snapshots_with_warm_bridge(
        args,
        bridge,
        &info,
        0.0,
        false,
        crate::snapshot::export::ExportPurpose::Readback,
    )?;
    for service in services {
        let staged = stage.import_project_root.join(&stage.import_src_dir);
        config::lent::name_scripts_of_rows(&staged.join(service), Default::default());
    }
    let regenerate_sourcemap = generate_sourcemap && stage.capture_sourcemap_needs_regeneration();
    stage.finish_projection(regenerate_sourcemap)?;
    Ok(stage)
}

pub(crate) fn capture_studio_services_in_memory(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    stage: &ExportProjectStage,
    stages_sourcemap: bool,
) -> Result<ProjectSnapshot> {
    let (snapshot, _, sourcemap) = capture_studio_services_in_memory_options(
        context,
        bridge,
        services,
        stage,
        stages_sourcemap,
        false,
        None,
    )?;
    if let Some(writer) = sourcemap {
        writer.join()?;
    }
    Ok(snapshot)
}

pub(crate) fn capture_studio_services_in_memory_options(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    stage: &ExportProjectStage,
    stages_sourcemap: bool,
    known_changed: bool,
    document_below_rows: Option<usize>,
) -> Result<(
    ProjectSnapshot,
    HashMap<PathBuf, SettingsBytecode>,
    Option<crate::snapshot::import::SourcemapWriter>,
)> {
    #[cfg(test)]
    if let Some(result) = super::push_flow_tests::capture(context, services, &stage.project_root) {
        return result.map(|snapshot| (snapshot, HashMap::new(), None));
    }
    pin_edit_runtime(context, bridge)?;
    let mut args = automation_pull_args(context, &json!({"services": services}))?;
    args.project_root.clone_from(&stage.import_project_root);
    args.src_dir.clone_from(&stage.import_src_dir);
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Main)?;
    let src_root = stage.import_project_root.join(&stage.import_src_dir);
    let layout_src_root = stage.layout_src_root(Path::new(&context.root));
    let sourcemap = stages_sourcemap.then(|| {
        crate::snapshot::import::SourcemapWriter::start(stage.project_root.clone(), false, None)
    });
    let projections = capture_exported_services(&args, bridge, &info, |service, parts| {
        let unread_from = parts.unread_from(
            service,
            || pair_state(context, bridge).map(Some),
            &service_settings_path(&src_root.join(service)),
        )?;
        let state =
            &crate::snapshot::export::exported_parts_to_service_state(service, parts, unread_from)?;
        let (projection, settings_path, store) =
            crate::snapshot::import::service_projection_in_memory_options(
                state,
                &src_root,
                layout_src_root.as_deref(),
                service,
                known_changed,
                document_below_rows,
            )?;
        if let Some(writer) = &sourcemap {
            stage_captured_service_map(stage, service, state, &projection, writer)?;
        }
        Ok((projection, settings_path, store))
    })?;
    if let Some(writer) = &sourcemap {
        writer.request_finish();
    }
    let mut entries = PathMap::new();
    let mut documents = HashMap::new();
    for (projection, settings_path, store) in projections {
        for (path, bytes) in projection {
            let relative = path.strip_prefix(&stage.project_root)?.to_path_buf();
            if !derived_project_path(&relative) {
                let entry = bytes.map_or(SnapshotEntry::Directory, SnapshotEntry::file);
                anyhow::ensure!(
                    entries.insert(relative, entry).is_none(),
                    "Native verification projected overlapping paths"
                );
            }
        }
        let relative = settings_path
            .strip_prefix(&stage.project_root)?
            .to_path_buf();
        if !derived_project_path(&relative) {
            match store {
                crate::snapshot::import::CapturedStore::Bytes(bytes) => {
                    anyhow::ensure!(
                        entries
                            .insert(relative, SnapshotEntry::file(bytes))
                            .is_none(),
                        "Native verification projected overlapping paths"
                    );
                }
                crate::snapshot::import::CapturedStore::Document(document) => {
                    anyhow::ensure!(
                        !entries.contains_key(&relative)
                            && documents.insert(relative, document).is_none(),
                        "Native verification projected overlapping paths"
                    );
                }
            }
        }
    }
    Ok((ProjectSnapshot { entries }, documents, sourcemap))
}

fn stage_captured_service_map(
    stage: &ExportProjectStage,
    service: &str,
    state: &crate::snapshot::types::ServiceState,
    projection: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    writer: &crate::snapshot::import::SourcemapWriter,
) -> Result<()> {
    let existing_files: HashSet<PathBuf> = projection
        .iter()
        .filter_map(|(path, bytes)| {
            bytes
                .as_ref()
                .filter(|_| is_source_path(path))
                .and_then(|_| path.strip_prefix(&stage.project_root).ok())
                .map(Path::to_path_buf)
        })
        .collect();
    let service_dir = stage
        .import_project_root
        .join(&stage.import_src_dir)
        .join(service);
    let node = crate::project::sourcemap::build_service_sourcemap_from_state_with_files(
        state,
        &stage.project_root,
        &service_dir,
        &existing_files,
    );
    writer
        .sender()
        .send(crate::snapshot::import::SourcemapWriterMessage::Service(
            service.to_string(),
            node,
        ))?;
    Ok(())
}

pub(crate) fn services_for_snapshot_paths(
    context: &BoundContext,
    paths: &HashSet<PathBuf>,
) -> Vec<String> {
    services_with_places(context, paths, &std::cell::OnceCell::new(), &mut None)
}

/// `services_for_snapshot_paths` with what it `loaded` of the project and the
/// `places` of its files, for one that asks for many paths in turn.
fn services_with_places<'a>(
    context: &BoundContext,
    paths: &HashSet<PathBuf>,
    loaded: &'a std::cell::OnceCell<Option<config::LoadedProject>>,
    places: &mut Option<config::StagedPlaces<'a>>,
) -> Vec<String> {
    let root = Path::new(&context.root);
    let source = Path::new(&context.source);
    let Some(source) = source.strip_prefix(root).ok() else {
        return sync_services();
    };
    let mut services = HashSet::new();
    for path in paths {
        if let Some(service) = config::project_part(path)
            .map(|(_, service)| service.to_string())
            .or_else(|| {
                let source = Path::new(&context.source);
                crate::project::storage::service_for_store(source, &root.join(path))
            })
        {
            services.insert(service);
            continue;
        }
        let Some(service) = path
            .strip_prefix(source)
            .ok()
            .and_then(|path| path.components().next())
            .and_then(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .and_then(|name| {
                DEFAULT_SYNC_SERVICES
                    .iter()
                    .find(|service| service.eq_ignore_ascii_case(name))
            })
        else {
            let Some(project) = loaded
                .get_or_init(|| config::load_project(Some(Path::new(&context.project)), None).ok())
            else {
                return sync_services();
            };
            if places.is_none() {
                *places = config::StagedPlaces::of(project).ok();
            }
            let mapped = (places.as_mut()).and_then(|it| it.of_source(&root.join(path)).ok());
            let Some(mapped) = mapped else {
                return sync_services();
            };
            if mapped.is_empty() {
                return sync_services();
            }
            for mapped in mapped {
                let Some(service) = mapped
                    .components()
                    .next()
                    .and_then(|component| component.as_os_str().to_str())
                    .and_then(|name| {
                        DEFAULT_SYNC_SERVICES
                            .iter()
                            .find(|service| service.eq_ignore_ascii_case(name))
                    })
                else {
                    return sync_services();
                };
                services.insert((*service).to_string());
            }
            continue;
        };
        services.insert((*service).to_string());
    }
    let mut services = services.into_iter().collect::<Vec<_>>();
    services.sort();
    services
}

/// The services whose first push would copy many scripts, that with the most
/// last, of the `files` of a project that is built before it goes to Studio.
pub(crate) fn services_to_make_ready<'a>(
    context: &BoundContext,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Result<Vec<String>> {
    const MANY: usize = 32;
    const AT_MOST: usize = 4000;
    if !requires_temporary_stage(Path::new(&context.root))? {
        return Ok(Vec::new());
    }
    let mut folders = HashMap::<&Path, (HashSet<PathBuf>, usize)>::new();
    for file in files.filter(|path| is_source_path(path)) {
        let folder = folders.entry(file.parent().unwrap_or(file)).or_default();
        folder.0 = HashSet::from([file.clone()]);
        folder.1 += 1;
    }
    let (loaded, mut places) = (std::cell::OnceCell::new(), None);
    let mut counts = BTreeMap::<String, usize>::new();
    for (file, count) in folders.values() {
        for service in services_with_places(context, file, &loaded, &mut places) {
            *counts.entry(service).or_default() += count;
        }
    }
    let services = counts.into_iter().map(|(service, count)| (count, service));
    let mut services = services.collect::<Vec<_>>();
    services.retain(|(count, _)| (MANY..=AT_MOST).contains(count));
    services.sort_unstable();
    Ok(services.into_iter().map(|(_, service)| service).collect())
}

/// Has the copies there that a push of `service` puts together.
pub(crate) fn make_ready_to_send(context: &BoundContext, service: &str) -> Result<()> {
    let _span = crate::app::profile::span("push made ready");
    let root = Path::new(&context.root);
    let source = bound_context::source_dir(context)?;
    let services = [service.to_string()];
    let stage = ExportProjectStage::create_to_send(root, &source, &services)?;
    if let Some(loaded) = config::try_load_project(None, Some(&stage.project_root))? {
        config::stage_pushed(&loaded, root, || Ok(Some(BTreeSet::from(services))))?;
    }
    Ok(())
}

pub(crate) fn staged_context(
    context: &BoundContext,
    stage: &ExportProjectStage,
    source_root: &Path,
) -> Result<BoundContext> {
    let project_relative = Path::new(&context.project).strip_prefix(&context.root)?;
    let source_relative = project_relative_source_root(Path::new(&context.root), source_root)?;
    let mut staged = context.clone();
    staged.root = stage.project_root.display().to_string();
    staged.project = stage
        .project_root
        .join(project_relative)
        .display()
        .to_string();
    staged.source = stage
        .project_root
        .join(source_relative)
        .display()
        .to_string();
    Ok(staged)
}

pub(crate) fn project_relative_source_root(
    project_root: &Path,
    source_root: &Path,
) -> Result<PathBuf> {
    absolutize_under(project_root, source_root)
        .strip_prefix(project_root)
        .with_context(|| {
            format!(
                "Source root {} is outside project {}",
                source_root.display(),
                project_root.display()
            )
        })
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod stores_read_tests {
    use super::*;

    #[test]
    fn same_size_and_mtime_replacement_is_detected_by_snapshot_checks() {
        let root = crate::tests::support::temp_dir("reconcile1-same-mtime-size");
        let script_rel = PathBuf::from("src/ServerScriptService/Main.server.luau");
        let script_abs = root.join(&script_rel);
        fs::create_dir_all(script_abs.parent().unwrap()).unwrap();
        fs::write(&script_abs, "return 1\n").unwrap();
        let fixed_time = std::time::SystemTime::now() - Duration::from_secs(10);
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&script_abs)
            .unwrap();
        f.set_modified(fixed_time).unwrap();
        drop(f);

        let publish_paths = vec![PathBuf::from("src")];
        let held = capture_snapshot(&root, &publish_paths).unwrap();
        assert!(snapshot_matches_disk(&root, &publish_paths, &held).unwrap());
        assert!(
            snapshot_matches_disk_subset(&root, std::slice::from_ref(&script_rel), &held).unwrap()
        );

        fs::write(&script_abs, "return 2\n").unwrap();
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&script_abs)
            .unwrap();
        f.set_modified(fixed_time).unwrap();
        drop(f);

        assert!(
            !snapshot_matches_disk(&root, &publish_paths, &held).unwrap(),
            "same-size same-mtime replacement must not match disk"
        );
        assert!(
            !snapshot_matches_disk_subset(&root, std::slice::from_ref(&script_rel), &held).unwrap(),
            "subset check must detect same-size same-mtime replacement"
        );
        let recaptured = capture_snapshot(&root, &publish_paths).unwrap();
        assert!(
            matches!(
                recaptured.entries.get(&script_rel),
                Some(SnapshotEntry::File(bytes)) if **bytes == b"return 2\n"
            ),
            "capture_snapshot must read replaced bytes"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bulk_patches_allow_preserved_sourcemap_fails_closed_on_spatial_or_unproved_properties() {
        use crate::editor::types::{
            BulkColumnKind, BulkPropertyColumn, BulkPropertyValues, EditorBulkPropertyPatch,
        };
        let make_patch = |kind: BulkColumnKind, prop: &str| EditorBulkPropertyPatch {
            service: "Workspace".into(),
            strings: Vec::new(),
            nodes: Vec::new(),
            columns: vec![BulkPropertyColumn {
                kind,
                property_name: prop.into(),
                rows: vec![1],
                values: BulkPropertyValues::F32Const(0.5),
            }],
            field_count: 1,
            instance_count: 1,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets: Vec::new(),
            other_ids: false,
        };
        let mut proved = Map::new();
        proved.insert("exactRetained".into(), Value::Bool(true));
        let mut failed = Map::new();
        failed.insert("exactRetained".into(), Value::Bool(false));
        let empty = Map::new();

        for prop in ["CFrame", "Position", "Size", "Orientation", "Rotation"] {
            let policy =
                bulk_patches_sourcemap_policy(&[make_patch(BulkColumnKind::Property, prop)]);
            assert_eq!(policy, BulkSourcemapPolicy::Deny);
            assert!(
                !bulk_patches_allow_preserved_sourcemap(policy, &proved),
                "R8/Reconcile-6: spatial property {prop} must never preserve prior pull sourcemap"
            );
        }
        for prop in [
            "MaxValue",
            "MinValue",
            "MaxHealth",
            "CanvasSize",
            "Transparency",
            "Color",
        ] {
            let policy =
                bulk_patches_sourcemap_policy(&[make_patch(BulkColumnKind::Property, prop)]);
            assert_eq!(policy, BulkSourcemapPolicy::RequireExactRetained);
            assert!(
                !bulk_patches_allow_preserved_sourcemap(policy, &empty),
                "R8/Reconcile-6: {prop} must fail closed when exactRetained is absent"
            );
            assert!(
                !bulk_patches_allow_preserved_sourcemap(policy, &failed),
                "R8/Reconcile-6: {prop} must fail closed when Studio observed a side effect"
            );
            assert!(
                bulk_patches_allow_preserved_sourcemap(policy, &proved),
                "R8/Reconcile-6: {prop} may preserve sourcemap when Studio proved exactRetained=true"
            );
        }
        let attr_policy =
            bulk_patches_sourcemap_policy(&[make_patch(BulkColumnKind::Attribute, "@attributes")]);
        assert_eq!(attr_policy, BulkSourcemapPolicy::MetadataOnly);
        assert!(bulk_patches_allow_preserved_sourcemap(attr_policy, &empty));
        assert!(!bulk_patches_allow_preserved_sourcemap(
            attr_policy,
            &failed
        ));
        let tag_policy = bulk_patches_sourcemap_policy(&[make_patch(BulkColumnKind::Tag, "Tags")]);
        assert_eq!(tag_policy, BulkSourcemapPolicy::MetadataOnly);
        assert!(bulk_patches_allow_preserved_sourcemap(tag_policy, &empty));
        assert_eq!(
            bulk_patches_sourcemap_policy(&[]),
            BulkSourcemapPolicy::Deny
        );
        let mut with_assertions = make_patch(BulkColumnKind::Attribute, "@attributes");
        with_assertions.columns.insert(
            0,
            BulkPropertyColumn {
                kind: BulkColumnKind::AssertModelScale,
                property_name: "Scale".into(),
                rows: vec![1],
                values: BulkPropertyValues::F32Const(1.0),
            },
        );
        with_assertions.columns.insert(
            1,
            BulkPropertyColumn {
                kind: BulkColumnKind::AssertModelPivot,
                property_name: "WorldPivot".into(),
                rows: vec![1],
                values: BulkPropertyValues::CFrame(vec![[
                    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
                ]]),
            },
        );
        assert!(
            bulk_patches_allow_preserved_sourcemap(
                bulk_patches_sourcemap_policy(&[with_assertions]),
                &empty
            ),
            "metadata and read-only model assertion columns may preserve sourcemap"
        );
    }

    #[test]
    fn zero_capture_plans_terrain_voxels_alone_and_beside_bulk_and_reconstructs_history() {
        use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
        use crate::settings::bytecode::{
            SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
            decode_settings_bytecode, encode_settings_bytecode,
        };
        let root = crate::tests::support::temp_dir("zero-capture-terrain");
        let src_dir = root.join("src");
        let store_rel = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        fs::create_dir_all(root.join("src/Workspace")).unwrap();
        let mut terrain = SettingsBytecodeInstance::new(
            "terrain-1".into(),
            "Terrain".into(),
            "Terrain".into(),
            Some(0),
        );
        let desired_smooth = json!({ "_type": "BinaryString", "base64": "AQU=" });
        let desired_physics = json!({ "_type": "BinaryString", "base64": "AQ==" });
        terrain
            .properties
            .insert("SmoothGrid".into(), desired_smooth.clone());
        terrain
            .properties
            .insert("PhysicsGrid".into(), desired_physics.clone());
        let mut part =
            SettingsBytecodeInstance::new("part-1".into(), "Block".into(), "Part".into(), Some(0));
        part.properties.insert("Transparency".into(), json!(0.25));
        let doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "ws-0".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                ),
                terrain,
                part,
            ],
        };
        let desired_bytes = encode_settings_bytecode(&doc).unwrap();
        fs::write(root.join(&store_rel), &desired_bytes).unwrap();
        let held_project = ProjectSnapshot {
            entries: PathMap::from([(store_rel.clone(), SnapshotEntry::file(desired_bytes))]),
        };
        let context = BoundContext {
            id: 1,
            initialized: true,
            root: root.display().to_string(),
            project: root.join("renium.project.json").display().to_string(),
            experience: "test".into(),
            source: src_dir.display().to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: Some("rt-terrain".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let stage =
            ExportProjectStage::create(&root, Path::new("src"), &["Workspace".into()]).unwrap();
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let guard = StudioChangeGuard {
            runtime_id: "rt-terrain".into(),
            change_seq: 0,
            tracking_guard_id: None,
            service_generations: BTreeMap::new(),
        };
        let push_args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::default_connection(),
        );
        let services = vec!["Workspace".to_string()];
        let source_paths = vec![PathBuf::from("src")];
        let plan_with = |initial_state: &Value| {
            let zctx = ZeroCaptureContext {
                context: &context,
                bridge: &bridge,
                root: &root,
                src_dir: &src_dir,
                services: &services,
                stage: &stage,
                guard: &guard,
                initial_state,
                push_args: &push_args,
                cache_input: None,
                source_paths: &source_paths,
            };
            plan_zero_capture_bulk_restore(&zctx, &held_project)
        };

        let alone_state = json!({
            "pushProofScope": {
                "services": ["Workspace"],
                "valuesOnly": { "Workspace": true },
                "terrainDiffers": true,
                "terrainOnlyWorkspace": true,
                "expectedTerrainDigest": "digest-1"
            }
        });
        let alone = plan_with(&alone_state)
            .unwrap()
            .expect("terrain-only Workspace scope must plan zero-capture restore");
        assert!(alone.plan.bulk_property_patches.is_empty());
        assert_eq!(alone.plan.extra_property_changes.len(), 1);
        assert_eq!(alone.plan.extra_property_changes[0].class_name, "Terrain");
        assert!(alone.plan.capture_before_terrain);
        assert_eq!(alone.terrain_restore, Some((store_rel.clone(), 1)));

        let studio_smooth = json!({ "_type": "BinaryString", "base64": "AQV4" });
        let before_grids = json!({
            "SmoothGrid": studio_smooth,
            "PhysicsGrid": desired_physics,
        });
        let (before, mutation_paths) = reconstruct_zero_capture_before(
            &held_project,
            &alone.service_rows,
            &Map::new(),
            alone.terrain_restore.as_ref(),
            Some(&before_grids),
            PathMap::new(),
            HashSet::new(),
        )
        .unwrap();
        assert!(mutation_paths.contains(&store_rel));
        let SnapshotEntry::File(before_bytes) = before.entries.get(&store_rel).unwrap() else {
            panic!("before store must be a file");
        };
        let before_doc = decode_settings_bytecode(before_bytes).unwrap();
        assert_eq!(
            before_doc.instances[1].properties.get("SmoothGrid"),
            Some(&studio_smooth)
        );

        let mixed_state = json!({
            "pushProofScope": {
                "services": ["Workspace"],
                "valuesOnly": { "Workspace": true },
                "changedClassProps": {
                    "Workspace": { "Part": ["Transparency"] }
                },
                "terrainDiffers": true,
                "terrainOnlyWorkspace": false,
                "expectedTerrainDigest": "digest-1"
            }
        });
        let mixed = plan_with(&mixed_state)
            .unwrap()
            .expect("mass edit + terrain voxels must plan combined zero-capture restore");
        assert_eq!(mixed.plan.bulk_property_patches.len(), 1);
        assert!(
            mixed.plan.bulk_property_patches[0]
                .expected_terrain_digest
                .is_none()
        );
        assert_eq!(mixed.plan.extra_property_changes.len(), 1);

        let unsafe_state = json!({
            "pushProofScope": {
                "services": ["Workspace"],
                "valuesOnly": { "Workspace": true },
                "terrainDiffers": true,
                "terrainOnlyWorkspace": false,
                "expectedTerrainDigest": "digest-1"
            }
        });
        assert!(plan_with(&unsafe_state).unwrap().is_none());
        let terrain_prop_and_voxels = json!({
            "pushProofScope": {
                "services": ["Workspace"],
                "valuesOnly": { "Workspace": true },
                "changedClassProps": {
                    "Workspace": { "Terrain": ["WaterTransparency"] }
                },
                "terrainDiffers": true,
                "terrainOnlyWorkspace": false,
                "expectedTerrainDigest": "digest-1"
            }
        });
        assert!(plan_with(&terrain_prop_and_voxels).unwrap().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_push_captures_what_studio_moved_of_the_services_it_sends() {
        let held = ProjectSnapshot::default();
        let services = ["Workspace".to_string()];
        let captured = |scope: Value| {
            let state = json!({ "pushProofMatches": false, "pushProofScope": scope });
            scoped_push_capture_services(&services, Vec::new(), true, Some(&held), &state)
                .map(|moved| Vec::from_iter(moved.captured()))
        };
        assert_eq!(captured(json!({ "services": [] })), Some(Vec::new()));
        assert_eq!(
            captured(json!({ "services": ["Lighting"] })),
            Some(Vec::new())
        );
        assert_eq!(
            captured(json!({ "services": ["Lighting", "Workspace"] })),
            Some(services.to_vec())
        );
        assert_eq!(captured(json!({ "unknown": "observation ended" })), None);
    }

    #[test]
    fn a_project_that_maps_folders_patches_the_stores_of_its_other_services() {
        let root = crate::tests::support::temp_dir("bulk-stores");
        for (path, text) in [
            (
                "renium.project.jsonc",
                r#"{"schemaVersion":1,"mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]}"#,
            ),
            ("lib/Main.luau", "return 1"),
            ("src/Workspace/Main.server.luau", "return 1"),
        ] {
            crate::system::files::atomic_write_file(&root.join(path), text.as_bytes()).unwrap();
        }
        let loaded = config::try_load_project(None, Some(&root))
            .unwrap()
            .unwrap();
        let own = BulkStores::Own(config::OwnFiles::of(&loaded).unwrap());
        for (store, is_taken) in [
            ("instances/Workspace.renium", true),
            ("instances/ReplicatedStorage.renium", false),
            ("instances/ReplicatedStorage/Lib.renium", false),
        ] {
            assert_eq!(own.take(Path::new(store)), is_taken, "{store}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hybrid_route_plans_delta_beside_bulk_and_drops_bulk_on_whole_replan() {
        use crate::settings::bytecode::{
            SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
            encode_settings_bytecode,
        };

        let store_rel = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let part_count = 72;
        let mut desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )],
        };
        for i in 0..part_count {
            let mut p = SettingsBytecodeInstance::new(
                format!("p-{i}"),
                format!("Part{i}"),
                "Part".into(),
                Some(0),
            );
            p.properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{:032x}", i + 10)}),
            );
            p.properties.insert("Transparency".into(), json!(0.0));
            desired.instances.push(p);
        }
        let mut observed = desired.clone();
        for inst in observed.instances.iter_mut().skip(1) {
            inst.properties.insert("Transparency".into(), json!(0.5));
        }
        observed.instances[1].name = "Part0Renamed".into();
        let mut last_sync = observed.clone();
        last_sync.instances[1].name = "Part0".into();
        let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
            entries: PathMap::from([(
                store_rel.clone(),
                SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
            )]),
        };
        let (project, studio) = (snapshot(&desired), snapshot(&observed));
        let root = crate::tests::support::temp_dir("bulk-routes");
        let context = BoundContext {
            id: 1,
            initialized: true,
            root: root.display().to_string(),
            project: root.join("renium.project.json").display().to_string(),
            experience: "test".into(),
            source: root.join("src").display().to_string(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };

        let with_twins = |document: &SettingsBytecode, ids: u32| {
            let mut document = document.clone();
            document.instances[1].name = "Part0".into();
            for (place, twin) in [30, 31].into_iter().zip(ids..) {
                let twin = json!({"_type": "UniqueId", "value": format!("{twin:032x}")});
                document.instances[place].name = "Twin".into();
                document.instances[place]
                    .properties
                    .insert("UniqueId".into(), twin);
            }
            snapshot(&document)
        };
        for (last_sync, project, studio) in [
            (Some(snapshot(&last_sync)), project.clone(), studio.clone()),
            (None, with_twins(&desired, 800), with_twins(&observed, 900)),
        ] {
            let (merged, conflicts, mut changes) = merge_snapshots_with_changes(
                last_sync.as_ref(),
                &project,
                &studio,
                ConflictPreference::Editor,
                None,
            )
            .unwrap();
            assert!(conflicts.is_empty(), "{conflicts:?}");
            let (beside_studio, documents) =
                crate::automation::reconcile::coordinator::build_reconcile_push_plan(
                    &context,
                    (&project, [&studio; 2], &merged),
                    &mut changes,
                    (None, &BulkStores::All, false),
                    &mut HashMap::new(),
                    &mut PushEditorChangesArgs::new(
                        crate::cli::ProjectSourceArgs {
                            project_root: root.clone(),
                            src_root: PathBuf::from("src"),
                        },
                        crate::cli::BridgeConnectionArgs::default_connection(),
                    ),
                    None,
                )
                .unwrap();
            assert_eq!(
                beside_studio.bulk_property_patches[0].instance_count,
                part_count
            );
            assert!(beside_studio.target_settings_ids.is_empty() && documents.is_empty());
        }

        let (mut replaced, mut replaced_in_bulk) = (HashMap::new(), HashMap::new());
        let (differences, imported, _) = prepare_replace_push_differences(
            &context,
            &root,
            (&project, &studio),
            (&BulkStores::All, true),
            &mut replaced,
            &mut replaced_in_bulk,
        )
        .unwrap();
        assert!(differences.contains(&store_rel) && imported.is_empty());
        assert!(replaced_in_bulk.contains_key(&store_rel) && replaced.contains_key(&store_rel));

        // An import replaces a service whole. A push beside changes of
        // Studio's own names each instance that goes.
        let mut other = desired.clone();
        other.instances.truncate(3);
        for (index, instance) in other.instances.iter_mut().enumerate().skip(1) {
            let unique = json!({"_type": "UniqueId", "value": format!("{:032x}", index + 900)});
            instance.settings_id = format!("other-{index}");
            instance.name = format!("Other{index}");
            instance.properties.insert("UniqueId".into(), unique);
        }
        let other = snapshot(&other);
        for told in [true, false] {
            let mut prepared = HashMap::new();
            let differences = HashSet::from([store_rel.clone()]);
            if told {
                let copies = (&project, &other);
                let bulk = &mut HashMap::new();
                let push = (&BulkStores::None, true);
                prepare_replace_push_differences(
                    &context,
                    &root,
                    copies,
                    push,
                    &mut prepared,
                    bulk,
                )
                .unwrap();
            }
            let mut changes = MergeChanges {
                studio: differences,
                ..Default::default()
            };
            let source = crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            };
            let bridge = crate::cli::BridgeConnectionArgs::default_connection();
            let (plan, _) = crate::automation::reconcile::coordinator::build_reconcile_push_plan(
                &context,
                (&project, [&other; 2], &project),
                &mut changes,
                (None, &BulkStores::None, false),
                &mut prepared,
                &mut PushEditorChangesArgs::new(source, bridge),
                None,
            )
            .unwrap();
            let gone = plan.instance_deletes.iter().flat_map(|of| &of.instances);
            assert_eq!(gone.count(), 2, "{told}");
        }
        let _ = fs::remove_dir_all(&root);

        let mut prepared_settings = HashMap::new();
        let mut bulk_patches = HashMap::new();
        let differences = collect_delta_bulk_differences(
            (&project, &studio),
            &BulkStores::All,
            StoresRead::ChangedOfBoth,
            &mut prepared_settings,
            &mut bulk_patches,
        )
        .unwrap();
        assert!(differences.contains(&store_rel));
        assert!(bulk_patches.contains_key(&store_rel));
        assert!(prepared_settings.contains_key(&store_rel));
        assert!(crate::settings::equivalence::holds_unread_instances(
            &prepared_settings[&store_rel].current
        ));

        let sparse = HashSet::from([store_rel.clone()]);
        let plan = plan_with_bulk_patches(
            (StoresRead::ChangedOfBoth, false, true),
            (&project, &studio),
            &differences,
            &mut prepared_settings,
            bulk_patches.clone(),
        )
        .unwrap();
        assert!(plan.bulk_property_paths.contains(&store_rel));
        assert!(
            plan.target_settings_ids
                .contains(&"Workspace/p-0".to_string())
        );
        assert!(
            plan.target_settings_ids.len() < part_count / 2,
            "hybrid plan should target only delta rows, got {}",
            plan.target_settings_ids.len()
        );

        let mut forced_plan = plan;
        forced_plan
            .initial_native_services
            .insert("ReplicatedStorage".into());
        let mut bulk_dropped = bulk_patches;
        let _replanned = plan_from_whole_stores(
            (StoresRead::ChangedOfBoth, false, forced_plan),
            (&project, &studio),
            &differences,
            &mut prepared_settings,
        )
        .unwrap();
        drop_promoted_bulk_patches(&mut bulk_dropped, &sparse, &prepared_settings);
        assert!(!crate::settings::equivalence::holds_unread_instances(
            &prepared_settings[&store_rel].current
        ));
        assert!(
            !bulk_dropped.contains_key(&store_rel),
            "bulk patch must be dropped when hybrid store is swapped for whole documents"
        );
    }

    #[test]
    fn changed_mode_hybrid_replans_whole_store_for_cross_service_class_change_referrer() {
        use crate::settings::bytecode::{
            SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
            encode_settings_bytecode,
        };

        let ws_rel = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let rs_rel = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
        let extra_rel = PathBuf::from("renium.project.jsonc");
        let part_count = 72;

        let mut ws_desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )],
        };
        for i in 0..part_count {
            let mut p = SettingsBytecodeInstance::new(
                format!("p-{i}"),
                format!("Part{i}"),
                "Part".into(),
                Some(0),
            );
            p.properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{:032x}", i + 10)}),
            );
            p.properties.insert("Transparency".into(), json!(0.0));
            ws_desired.instances.push(p);
        }
        let mut referrer = SettingsBytecodeInstance::new(
            "ws-ref".into(),
            "RefHolder".into(),
            "ObjectValue".into(),
            Some(0),
        );
        referrer.properties.insert(
            "UniqueId".into(),
            json!({"_type": "UniqueId", "value": format!("{:032x}", 9999)}),
        );
        referrer.properties.insert(
            "Value".into(),
            json!({"_type": "Ref", "settingsId": "rs-target", "service": "ReplicatedStorage"}),
        );
        ws_desired.instances.push(referrer);

        let mut ws_observed = ws_desired.clone();
        for inst in ws_observed.instances.iter_mut().skip(1).take(part_count) {
            inst.properties.insert("Transparency".into(), json!(0.5));
        }
        ws_observed.instances[1].name = "Part0Renamed".into();

        let rs_desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "rs".into(),
                    "ReplicatedStorage".into(),
                    "ReplicatedStorage".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "rs-target".into(),
                    "Target".into(),
                    "Model".into(),
                    Some(0),
                ),
            ],
        };
        let rs_observed = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "rs".into(),
                    "ReplicatedStorage".into(),
                    "ReplicatedStorage".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "rs-target".into(),
                    "Target".into(),
                    "Folder".into(),
                    Some(0),
                ),
            ],
        };

        let project = ProjectSnapshot {
            entries: PathMap::from([
                (
                    ws_rel.clone(),
                    SnapshotEntry::file(encode_settings_bytecode(&ws_desired).unwrap()),
                ),
                (
                    rs_rel.clone(),
                    SnapshotEntry::file(encode_settings_bytecode(&rs_desired).unwrap()),
                ),
                (extra_rel.clone(), SnapshotEntry::file(b"{}\n")),
            ]),
        };
        let studio = ProjectSnapshot {
            entries: PathMap::from([
                (
                    ws_rel.clone(),
                    SnapshotEntry::file(encode_settings_bytecode(&ws_observed).unwrap()),
                ),
                (
                    rs_rel.clone(),
                    SnapshotEntry::file(encode_settings_bytecode(&rs_observed).unwrap()),
                ),
            ]),
        };

        let all_paths = project_replacement_paths(&project, &studio);
        let stores_read = stores_read_of(true, &all_paths, &project, &studio);
        assert!(stores_read == StoresRead::Changed);

        let mut prepared_settings = HashMap::new();
        let mut bulk_patches = HashMap::new();
        let differences = collect_delta_bulk_differences(
            (&project, &studio),
            &BulkStores::All,
            stores_read,
            &mut prepared_settings,
            &mut bulk_patches,
        )
        .unwrap();
        assert!(bulk_patches.contains_key(&ws_rel));
        assert!(crate::settings::equivalence::holds_unread_instances(
            &prepared_settings[&ws_rel].current
        ));

        let replanned = plan_with_bulk_patches(
            (stores_read, false, true),
            (&project, &studio),
            &differences,
            &mut prepared_settings,
            bulk_patches,
        )
        .unwrap();

        assert!(!crate::settings::equivalence::holds_unread_instances(
            &prepared_settings[&ws_rel].current
        ));
        assert!(replanned.bulk_property_patches.is_empty());
        assert!(
            replanned
                .target_settings_ids
                .iter()
                .any(|id| id == "Workspace/ws-ref")
                || replanned
                    .extra_property_changes
                    .iter()
                    .any(|row| row.settings_id.as_deref() == Some("ws-ref")),
            "unchanged Workspace ObjectValue referring to class-changed ReplicatedStorage target must be resent"
        );
    }

    /// No push sends the UniqueIds of the files, so where they are not Studio's
    /// the next pull still has to bring those.
    #[test]
    fn a_push_of_values_beside_other_ids_leaves_the_pull_something_to_do() {
        use crate::settings::bytecode::{
            SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
            encode_settings_bytecode,
        };
        let store = |service: &str, (id, transparency): (u32, f64)| {
            let root =
                SettingsBytecodeInstance::new("root".into(), service.into(), service.into(), None);
            let (name, class) = ("Part".into(), "Part".into());
            let mut part = SettingsBytecodeInstance::new("part".into(), name, class, Some(0));
            let id = json!({"_type": "UniqueId", "value": format!("{id:032x}")});
            part.properties.insert("UniqueId".into(), id);
            (part.properties).insert("Transparency".into(), json!(transparency));
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![root, part],
            };
            let path = PathBuf::from(format!("instances/{service}.renium"));
            let store = encode_settings_bytecode(&document).unwrap();
            (path, SnapshotEntry::file(store))
        };
        let snapshot = |workspace, storage| ProjectSnapshot {
            entries: PathMap::from([
                store("Workspace", workspace),
                store("ReplicatedStorage", storage),
            ]),
        };
        let studio = snapshot((1, 0.5), (2, 0.0));
        let leaves_as_pulled = |workspace, storage| {
            let files = snapshot(workspace, storage);
            let (mut prepared, mut patches) = (HashMap::new(), BulkPatches::new());
            let differences = collect_delta_bulk_differences(
                (&files, &studio),
                &BulkStores::All,
                StoresRead::Changed,
                &mut prepared,
                &mut patches,
            )
            .unwrap();
            let plan = plan_with_bulk_patches(
                (StoresRead::Changed, false, true),
                (&files, &studio),
                &differences,
                &mut prepared,
                patches,
            )
            .unwrap();
            assert_eq!(plan.bulk_property_paths.len(), 1);
            let landed = Map::from_iter([("exactRetained".into(), json!(true))]);
            ValuesAlone::of(&plan, (&files, &studio)).landed(&landed)
        };
        assert!(leaves_as_pulled((1, 0.0), (2, 0.0)));
        assert!(
            !leaves_as_pulled((9, 0.0), (2, 0.0)),
            "the store it writes a value of has another id"
        );
        assert!(
            !leaves_as_pulled((1, 0.0), (9, 0.0)),
            "a store it sends nothing of has another id"
        );
    }
}

#[cfg(test)]
mod review_hold_tests {
    use super::{VerifiedPush, push_applied_nothing};
    use serde_json::{Map, Value, json};

    fn summary(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn a_push_read_every_script_back_that_studio_holds_after_it() {
        for (summary, scripts, all) in [
            // One came in with its new instance.
            (
                json!({"sourceQueued": 1, "sourceSent": 0, "sourceVerified": 1}),
                1,
                true,
            ),
            // Studio held seven of them.
            (
                json!({"sourceQueued": 1, "sourceSent": 1, "sourceUnchanged": 7, "sourceVerified": 8}),
                8,
                true,
            ),
            (
                json!({"sourceQueued": 0, "sourceUnchanged": 1, "sourceVerified": 1}),
                1,
                true,
            ),
            // A filter kept one from Studio.
            (
                json!({"sourceQueued": 1, "sourceSent": 1, "sourceVerified": 1}),
                2,
                false,
            ),
            (json!({"sourceQueued": 1, "sourceSent": 1}), 1, false),
        ] {
            let mut summary = summary.as_object().unwrap().clone();
            summary.insert("sourceVerifyFailed".into(), json!(0));
            let told = |summary: &Map<_, _>| VerifiedPush::told(summary, scripts).scripts;
            assert_eq!(told(&summary), all, "{summary:?}");
            summary.insert("sourceVerifyFailed".into(), json!(1));
            assert!(!told(&summary));
        }
    }

    #[test]
    fn a_held_or_skipped_push_applied_nothing() {
        assert!(push_applied_nothing(&summary(
            json!({ "ok": false, "heldForReview": true, "effectiveChanges": 8 })
        )));
        assert!(push_applied_nothing(&summary(
            json!({ "ok": false, "skippedByReview": true })
        )));
        assert!(push_applied_nothing(&summary(
            json!({ "ok": true, "verifyOnly": true })
        )));
        assert!(!push_applied_nothing(&summary(
            json!({ "ok": true, "instances": { "created": 8 } })
        )));
        assert!(!push_applied_nothing(&summary(
            json!({ "ok": true, "heldForReview": false })
        )));
    }

    #[test]
    fn a_held_push_leaves_the_baseline() {
        let took = |push: Value| super::took_the_push(&summary(push)).ok();
        let held = json!({ "ok": false, "heldForReview": true });
        assert_eq!(took(held), Some(false));
        assert_eq!(took(json!({ "ok": true, "verifyOnly": true })), Some(false));
        assert_eq!(took(json!({ "ok": false, "verifyOnly": true })), None);
        assert_eq!(took(json!({ "ok": false })), None);
        assert_eq!(took(json!({ "ok": true })), Some(true));
    }
}
