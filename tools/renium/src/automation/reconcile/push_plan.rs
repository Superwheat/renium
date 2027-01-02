use super::common_state::studio_store_after;
use super::*;
use crate::editor::types::EditorSettingsWrite;
use crate::settings::bytecode::blocks::{bulk_diff::changed_along, same_structure_frame};
use crate::settings::instance::rows_by_id;
use crate::snapshot::export::is_store_path;
use std::borrow::Cow;

pub(crate) struct StagedPushResult {
    /// The stores the push wrote itself.
    pub(crate) generated: ProjectSnapshot,
    /// Those of them with values it read from Studio. The others hold what the
    /// files say alone, such as a new script.
    pub(crate) read: HashSet<PathBuf>,
    pub(crate) summary: Map<String, Value>,
}

impl StagedPushResult {
    /// Values that Studio itself reported to the push need no second look.
    pub(super) fn of(
        (generated, mut read): (ProjectSnapshot, HashSet<PathBuf>),
        mut summary: Map<String, Value>,
    ) -> Self {
        if summary.remove(crate::editor::followers::REPORTED).is_some() {
            read.clear();
        }
        Self {
            generated,
            read,
            summary,
        }
    }
}

#[derive(Debug)]
pub(crate) struct SkippedPushReview;

impl std::fmt::Display for SkippedPushReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The push was skipped at the Studio review (rbx rv skip, or no answer within 90 s); nothing was applied. Run the push again and answer with rbx rv apply, or pass --yes")
    }
}
impl std::error::Error for SkippedPushReview {}

#[derive(Default)]
pub(crate) struct AppliedEditorChanges {
    pub(crate) accepted: PathMap<Option<PublishEntryState>>,
    pub(crate) summary: Map<String, Value>,
    /// The project paths at which Studio holds other than the files after
    /// the push: it deferred fields of instances the push imported there.
    /// The last sync holds them as Studio does, and no file of them is
    /// accepted.
    pub(crate) deferred: Vec<PathBuf>,
    pub(crate) left: Option<LeftByPush>,
}

/// What a push left in Studio: the proof its commit took, and the stores it
/// changed there, each as it was and as it is. And the files it put into the
/// last sync.
pub(crate) struct LeftByPush {
    pub(super) proof: Value,
    pub(super) stores: Vec<(PathBuf, [SnapshotEntry; 2])>,
    pub(super) synced: ProjectSnapshot,
}

impl LeftByPush {
    /// Of the stores at `paths` in Studio's files `before` and `after`; `None`
    /// where the `summary` names no proof or one of them is not in both.
    pub(super) fn of<'p>(
        summary: &Map<String, Value>,
        paths: impl Iterator<Item = &'p PathBuf>,
        before: &ProjectSnapshot,
        after: impl Fn(&Path) -> Option<SnapshotEntry>,
    ) -> Option<Self> {
        let proof = summary.get("verifiedPushProof")?.clone();
        let stores = paths.filter(|path| is_store_path(path)).map(|path| {
            let sides = [before.entries.get(path)?.clone(), after(path)?];
            Some((path.clone(), sides))
        });
        let stores = stores.collect::<Option<Vec<_>>>()?;
        (!proof.is_null()).then(|| Self {
            proof,
            stores,
            synced: ProjectSnapshot::default(),
        })
    }
}

pub(crate) fn accepted_editor_entries(
    root: &Path,
    previous: &ProjectSnapshot,
    current: &ProjectSnapshot,
    generated: &ProjectSnapshot,
) -> PathMap<Option<PublishEntryState>> {
    together([previous, current, generated].map(|files| &files.entries))
        .map(|(path, [_, current, generated])| {
            let entry = generated.or(current);
            (root.join(path), entry.map(entry_publish_state))
        })
        .collect()
}

#[test]
fn editor_acknowledgment_uses_captured_and_generated_bytes_including_deletions() {
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let removed = PathBuf::from("src/removed.luau");
    let previous = ProjectSnapshot {
        entries: PathMap::from([
            (path.clone(), SnapshotEntry::file(b"old")),
            (removed.clone(), SnapshotEntry::file(b"removed")),
        ]),
    };
    let current = ProjectSnapshot {
        entries: PathMap::from([(path.clone(), SnapshotEntry::file(b"captured"))]),
    };
    let generated = ProjectSnapshot {
        entries: PathMap::from([(path.clone(), SnapshotEntry::file(b"generated"))]),
    };
    let root = Path::new("project");
    let accepted = accepted_editor_entries(root, &previous, &current, &generated);
    assert!(matches!(accepted.get(root.join(removed)), Some(None)));
    assert!(
        matches!(accepted.get(root.join(path)), Some(Some(PublishEntryState::File { length: 9, sha256 })) if *sha256 == crate::system::files::sha256_hex(b"generated"))
    );
}

pub(crate) struct StagedPushRequest<'a> {
    pub(crate) plan: ReconcilePushPlan,
    /// What Studio holds, as files.
    pub(crate) studio: &'a ProjectSnapshot,
    pub(crate) prepared_documents: HashMap<String, Arc<SettingsBytecode>>,
    pub(crate) virtual_files: Option<Arc<crate::editor::types::VirtualStageFiles>>,
    pub(crate) guard: Option<&'a StudioChangeGuard>,
    pub(crate) args: PushEditorChangesArgs,
    pub(crate) expected_project: Option<&'a ProjectSnapshot>,
    /// The stores the push does not write in the project as it stages them.
    pub(crate) kept_stores: HashSet<PathBuf>,
    /// The stage's content where the kept stores have Studio's own changes: the
    /// files take what the push changes in these without them, and this has it
    /// too then.
    pub(crate) merged: Option<&'a mut ProjectSnapshot>,
}

pub(crate) fn push_staged_project(
    context: &BoundContext,
    stage: &ExportProjectStage,
    bridge: &BridgeServer,
    request: StagedPushRequest<'_>,
) -> Result<StagedPushResult> {
    let StagedPushRequest {
        mut plan,
        studio,
        prepared_documents,
        virtual_files,
        guard,
        args: mut push_args,
        expected_project,
        kept_stores,
        mut merged,
    } = request;
    if push_args.sees_part && plan.makes_anew() {
        return Err(LedToFromElsewhere.into());
    }
    let source_relative =
        project_relative_source_root(&push_args.project.project_root, &push_args.project.src_root)?;
    remove_emptied_folders(Path::new(&context.root), stage, studio)?;
    append_described_changes(context, (stage, &source_relative), studio, &mut plan)?;
    if plan.is_empty() {
        return Ok(StagedPushResult {
            generated: ProjectSnapshot::default(),
            read: HashSet::new(),
            summary: Map::from_iter([
                ("ok".to_string(), Value::Bool(true)),
                ("unchanged".to_string(), Value::Bool(true)),
            ]),
        });
    }
    let staged = staged_context(context, stage, &push_args.project.src_root)?;
    let _selection = bound_context::select_for_thread(&staged);
    pin_edit_runtime(&staged, bridge)?;
    push_args
        .project
        .project_root
        .clone_from(&stage.project_root);
    push_args.project.src_root = stage.project_root.join(source_relative);
    let stores_root = push_args.project.src_root.clone();
    push_args.paths.clear();
    push_args.changed_paths.clone_from(&plan.changed_paths);
    push_args.changed_paths_files.clear();
    push_args
        .target_settings_ids
        .clone_from(&plan.target_settings_ids);
    push_args.exact_target_ids = true;
    push_args.targets_extend_paths = true;
    push_args.link_project_root = Some(PathBuf::from(&context.root));
    push_args.pair_state = Some(pair_state(context, bridge)?);
    push_args.target_properties.clear();
    push_args.verify_sources = true;
    push_args.upsert_instances_only = false;
    let initial_documents = prepared_documents
        .iter()
        .filter(|(service, _)| plan.initial_native_services.contains(*service))
        .map(|(service, document)| (service.clone(), Arc::clone(document)))
        .collect::<HashMap<_, _>>();
    stop_listing();
    #[cfg(test)]
    if let Some(result) = super::push_flow_tests::mutation(
        context,
        &push_args,
        &plan,
        &prepared_documents,
        expected_project,
        (&kept_stores, merged.as_deref_mut()),
        &virtual_files,
    ) {
        return result;
    }
    // The push sends the project as it was captured. Files edited since stay
    // as they are and go out with the next one.
    let written = Arc::clone(push_args.written_stores.get_or_insert_default());
    let sent = plan.changed_paths.clone();
    let (mut generated, mut read) = (ProjectSnapshot::default(), HashSet::new());
    let summary = push_reconciled_editor_changes_with_warm_bridge(
        push_args,
        bridge,
        guard,
        PreparedEditorDocuments {
            documents: prepared_documents,
            native_services: plan.initial_native_services.clone(),
            replaced_services: plan.replaced_services.clone(),
            created: Arc::clone(&plan.recreated_instances),
            virtual_files,
            ..PreparedEditorDocuments::default()
        },
        |changes| {
            amend_reconciled_changes(changes, plan)?;
            if let Some(files) = expected_project {
                let files = (Path::new(&context.root), files);
                super::reference_settlement::mark_lost_references(changes, files)?;
            }
            stage_native_bootstrap_services(changes, &initial_documents, &stores_root)
        },
        |changes| {
            let _span = crate::app::profile::span("staged settings writes redirected");
            (generated, read) = redirect_staged_settings_writes(
                changes,
                &stage.project_root,
                Path::new(&context.root),
                (expected_project, &sent),
                (&kept_stores, merged.as_deref_mut()),
            )?;
            Ok(())
        },
    )?;
    if summary.get("skippedByReview").and_then(Value::as_bool) == Some(true) {
        return Err(SkippedPushReview.into());
    }
    let written = (written.lock_recover().iter())
        .map(|write| write.path.clone())
        .collect::<HashSet<_>>();
    generated.entries.retain(|path, _| {
        kept_stores.contains(path) || written.contains(&Path::new(&context.root).join(path))
    });
    let _span = crate::app::profile::span("imported documents released");
    rayon::spawn(move || {
        for document in initial_documents.into_values() {
            if let Some(document) = Arc::into_inner(document) {
                drop_settings_document(document);
            }
        }
    });
    Ok(StagedPushResult::of((generated, read), summary))
}

/// Adds to `plan` what its files that describe instances change of those
/// Studio holds: a value one no longer gives, a class, an instance it no
/// longer makes. The stage has the files as they are sent and `studio` as
/// Studio holds them.
fn append_described_changes(
    context: &BoundContext,
    (stage, source): (&ExportProjectStage, &Path),
    studio: &ProjectSnapshot,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let root = &stage.project_root;
    let mut described = described_paths(root, &plan.changed_paths)?;
    let lacked = stage.lacked_by(studio)?;
    let folders = (lacked.into_iter())
        .filter(|path| plan.changed_paths.contains(path) && root.join(path).is_dir());
    described.extend(folders);
    described.extend(projects_made_scripts(root, studio, &plan.changed_paths));
    // A folder that is gone and held nothing is an instance less.
    let is_folder = |entry: &SnapshotEntry| *entry == SnapshotEntry::Directory;
    let gone = (plan.changed_paths.iter()).filter(|path| {
        let mut held = studio.entries.at_and_below(path).peekable();
        held.peek().is_some()
            && held.all(|(_, entry)| is_folder(entry))
            && !root.join(path).exists()
    });
    described.extend(gone.cloned());
    if described.is_empty() {
        return Ok(());
    }
    let changed = plan.changed_paths.iter().cloned().collect();
    let mut changes = described_changes(context, (stage, source), studio, (&described, &changed))?;
    if !changes.instance_deletes.is_empty() {
        let scripts = scripts_gone(stage, &plan.changed_paths)?;
        leave_out_told(
            &plan.instance_deletes,
            &mut changes.instance_deletes,
            scripts,
        );
    }
    plan.add(changes);
    plan.changed_paths.retain(|path| {
        !described.contains(path) || root.join(path).is_file() && !config::only_gives_values(path)
    });
    plan.changed_paths.sort();
    plan.changed_paths.dedup();
    plan.target_settings_ids.sort();
    plan.target_settings_ids.dedup();
    Ok(())
}

/// The project files `studio` has whose own script is new among `paths`: Studio has
/// a folder in the place of that.
fn projects_made_scripts(root: &Path, studio: &ProjectSnapshot, paths: &[PathBuf]) -> Vec<PathBuf> {
    let held = |path: &Path| studio.entries.contains_key(path);
    (paths.iter())
        .filter(|path| is_source_path(path) && !held(path) && root.join(path).is_file())
        .filter_map(|script| {
            let name = script.file_name()?.to_str()?;
            let source = match name.starts_with("init.") {
                true => script.parent()?,
                false => script,
            };
            let mut projects = (script.ancestors().skip(1)).flat_map(config::default_projects_of);
            let project = projects.find(|project| held(project))?;
            let (mapped, _) = super::studio_order::source_of_project(studio, &project)?;
            (mapped == source).then_some(project)
        })
        .collect()
}

/// The service of an instance, its path and its class.
type NamedRow = (String, Vec<String>, String);

/// How many script files of `paths` each kind of instance lost in the stage.
fn scripts_gone(stage: &ExportProjectStage, paths: &[PathBuf]) -> Result<HashMap<NamedRow, usize>> {
    use crate::editor::paths::{class_in_place, kind_in_place, name_in_place, script_place};
    let mut gone = HashMap::new();
    let Some(loaded) = &stage.loaded else {
        return Ok(gone);
    };
    let source = loaded.root.join(&loaded.project.source_root);
    let files = paths.iter().filter(|path| is_source_path(path));
    let mut places = config::StagedPlaces::of(loaded)?;
    for file in files.map(|path| stage.project_root.join(path)) {
        if file.exists() {
            continue;
        }
        for staged in places.of_source(&file)? {
            let place = script_place(&source, &source.join(staged)).unwrap_or_default();
            let class = place.last().and_then(|part| {
                class_in_place(part).or_else(|| kind_in_place(part).map(|(class, _)| class))
            });
            if let Some(class) = class {
                let path = place.iter().map(|part| name_in_place(part).to_string());
                let kind = (place[0].clone(), path.collect(), class.to_string());
                *gone.entry(kind).or_default() += 1;
            }
        }
    }
    Ok(gone)
}

/// Takes out of `more` the removals that `told` has, which may know an instance
/// by another id: once it is gone, its place is that of another one of its
/// name. Those of the `scripts` whose files are gone are in `told` alone.
pub(super) fn leave_out_told(
    told: &[EditorInstanceChange],
    more: &mut Vec<EditorInstanceChange>,
    mut scripts: HashMap<NamedRow, usize>,
) {
    let row = |service: &str, gone: &crate::editor::types::EditorInstanceDescriptor| {
        let path = gone.path_segments.clone();
        (service.to_string(), path, gone.class_name.clone())
    };
    let mut rows = HashMap::<_, Vec<&str>>::new();
    // One known by the same id is the same, also where only one of them still has the
    // file that made it a script.
    let mut classes = HashMap::new();
    for change in told {
        for gone in &change.instances {
            let ids = rows.entry(row(&change.service, gone)).or_default();
            ids.push(&gone.settings_id);
            let place = (&*change.service, &*gone.path_segments, &*gone.settings_id);
            classes.insert(place, &*gone.class_name);
        }
    }
    for by_id in [true, false] {
        for change in more.iter_mut() {
            change.instances.retain(|gone| {
                let mut kind = row(&change.service, gone);
                let place = (&*change.service, &*gone.path_segments, &*gone.settings_id);
                if let Some(class) = classes.get(&place) {
                    (*class).clone_into(&mut kind.2);
                }
                let Some(ids) = rows.get_mut(&kind) else {
                    return true;
                };
                let alone = scripts.entry(kind).or_default();
                if !by_id {
                    return ids.len() <= *alone || ids.pop().is_none();
                }
                let told = ids.iter().position(|id| **id == *gone.settings_id);
                if told.map(|at| ids.swap_remove(at)).is_some() {
                    *alone = alone.saturating_sub(1);
                }
                told.is_none()
            });
        }
    }
    more.retain(|change| !change.instances.is_empty());
}

/// Those of `paths` that are folders without a file that makes an instance,
/// where the project at `root` makes instances of folders and one side alone
/// has them. No file tells of these.
pub(crate) fn empty_folders_apart(
    root: &Path,
    paths: &HashSet<PathBuf>,
    (files, studio): (&ProjectSnapshot, &ProjectSnapshot),
) -> Result<Vec<PathBuf>> {
    let is_folder = |entry: &SnapshotEntry| *entry == SnapshotEntry::Directory;
    let is_apart = |path: &&PathBuf| {
        let sides = [files, studio].map(|side| side.entries.get(*path));
        matches!(sides, [Some(folder), None] | [None, Some(folder)] if is_folder(folder))
    };
    let mut folders = paths.iter().filter(is_apart).cloned().collect::<Vec<_>>();
    if folders.is_empty() {
        return Ok(folders);
    }
    let described = config::DescribedFiles::of(root)?;
    let is_empty = |snapshot: &ProjectSnapshot, folder: &PathBuf| {
        (snapshot.entries.at_and_below(folder)).all(|(path, entry)| {
            is_folder(entry)
                || !crate::snapshot::export::holds_instances(path) && !described.holds(path)
        })
    };
    folders.retain(|folder| is_empty(files, folder) && is_empty(studio, folder));
    if folders.is_empty() {
        return Ok(folders);
    }
    let loaded = config::load_project(None, Some(root))?;
    let mut mapped = config::projection_source_owner_paths(&loaded);
    if loaded.shares_with_rojo() && config::project_requires_temporary_stage(&loaded)? {
        let source = loaded.root.join(&loaded.project.source_root);
        // The stage of a push may have none of them.
        let services = folders.iter().filter_map(|folder| {
            let folder = loaded.root.join(folder);
            let name = folder.strip_prefix(&source).ok()?.iter().next()?;
            Some(source.join(name))
        });
        let services = services.collect::<HashSet<_>>().into_iter();
        mapped.extend(services.filter(|service| crate::project::storage::holds_service(service)));
    }
    folders.retain(|folder| {
        let is_new = files.entries.contains_key(folder);
        let folder = loaded.root.join(folder);
        let of = |source: &PathBuf| folder.starts_with(source) && (is_new || folder != *source);
        mapped.iter().any(of)
    });
    Ok(folders)
}

/// Removes the folders `studio` had scripts in that hold nothing in the stage
/// any more: in one the project maps, an empty folder is an instance. One that
/// the project at `root` has stays.
fn remove_emptied_folders(
    root: &Path,
    stage: &ExportProjectStage,
    studio: &ProjectSnapshot,
) -> Result<()> {
    let composed = (stage.loaded.as_ref()).map(config::project_requires_temporary_stage);
    if !composed.transpose()?.unwrap_or(false) {
        return Ok(());
    }
    for (path, entry) in studio.entries.iter().rev() {
        if matches!(entry, SnapshotEntry::Directory) && !root.join(path).exists() {
            // One that still holds something cannot be removed.
            let _ = fs::remove_dir(stage.project_root.join(path));
        }
    }
    Ok(())
}

/// Those of `paths` that describe instances without being a script or a store.
pub(super) fn described_paths<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<HashSet<PathBuf>> {
    let mut described = (paths.into_iter())
        .filter(|path| !crate::snapshot::export::is_store_path(path) && !is_source_path(path))
        .cloned()
        .collect::<HashSet<_>>();
    if !described.is_empty() {
        let files = config::DescribedFiles::of(root)?;
        described.retain(|path| files.holds(path));
    }
    Ok(described)
}

/// The folders and scripts of the stage that are new since `held`, which has
/// of the `changed` files what they were, the ones in a new folder left out. Studio
/// has nothing of the `lacked`, whatever else stands in them.
fn new_since(
    stage: &ExportProjectStage,
    held: &ProjectSnapshot,
    (changed, services): (&HashSet<PathBuf>, &[String]),
    lacked: &[PathBuf],
) -> BTreeSet<PathBuf> {
    let Some(loaded) = &stage.loaded else {
        return BTreeSet::new();
    };
    let source = loaded.root.join(&loaded.project.source_root);
    let mut mapped = config::projection_source_owner_paths(loaded);
    mapped.extend(services.iter().map(|service| source.join(service)));
    // One that holds a file which did not change was there before.
    let is_new = |folder: &Path| {
        let path = loaded.root.join(folder);
        let was_there = |file: &Path| {
            let below = file.strip_prefix(&loaded.root);
            !below.is_ok_and(|below| changed.contains(below))
        };
        if !path.is_dir() || mapped.iter().any(|source| source.starts_with(&path)) {
            return false;
        }
        lacked.iter().any(|lacked| lacked == folder)
            || held.entries.at_and_below(folder).next().is_none()
                && !(walkdir::WalkDir::new(&path).into_iter()).any(|entry| {
                    entry.is_ok_and(|it| it.file_type().is_file() && was_there(it.path()))
                })
    };
    let mut folders = HashMap::new();
    let mut new = BTreeSet::new();
    for path in changed {
        if held.entries.contains_key(path) {
            continue;
        }
        let is_file = !loaded.root.join(path).is_dir();
        let above = path.ancestors().skip(usize::from(is_file));
        let above = above.take_while(|folder| {
            *(folders.entry(folder.to_path_buf())).or_insert_with(|| is_new(folder))
        });
        let script = || {
            let is_there = is_source_path(path) && loaded.root.join(path).is_file();
            is_there.then_some(path.as_path())
        };
        new.extend(
            above
                .last()
                .or_else(script)
                .map(|new| loaded.root.join(new)),
        );
    }
    new
}

/// The services as the last push sent them, where the stage has nothing else
/// than that and `held` but the `described` files, scripts and what holds those.
fn last_sent(
    stage: &ExportProjectStage,
    folders: (&Path, &Path),
    held: &ProjectSnapshot,
    (described, changed): (&HashSet<PathBuf>, &HashSet<PathBuf>),
    services: &[String],
) -> Result<Option<HashMap<String, SettingsBytecode>>> {
    let root = &stage.project_root;
    let is_new_folder = |path: &PathBuf| {
        !is_source_path(path) && !held.entries.contains_key(path) && root.join(path).is_dir()
    };
    let is_lacked = !stage.lacked_by(held)?.is_empty() || !stage.absent().is_empty();
    if is_lacked || changed.iter().any(is_new_folder) {
        return Ok(None);
    }
    let scripts = (changed.iter()).filter(|path| is_source_path(path) && root.join(path).is_file());
    let before = (described.iter().chain(scripts)).map(|path| match held.entries.get(path) {
        Some(SnapshotEntry::File(bytes)) => Some((path.as_path(), Some(bytes.as_slice()))),
        Some(_) => None,
        None => Some((path.as_path(), None)),
    });
    match before.collect::<Option<BTreeMap<_, _>>>() {
        Some(before) => config::services_last_sent(folders, services, &before),
        None => Ok(None),
    }
}

/// The stores of the stage with the class that each folder in them had of a file among
/// `described`, as `held` has it, that is gone.
fn stores_as_classed(
    root: &Path,
    described: &HashSet<PathBuf>,
    held: &ProjectSnapshot,
) -> Result<Vec<(PathBuf, SettingsBytecode)>> {
    let gone = (described.iter())
        .filter(|path| config::names_its_folder(path) && !root.join(path).exists());
    let classes = gone.filter_map(|path| match held.entries.get(path)? {
        SnapshotEntry::File(text) => {
            let folder = path.parent().filter(|folder| root.join(folder).is_dir())?;
            Some((folder.to_path_buf(), config::class_in_sidecar(text)?))
        }
        _ => None,
    });
    let classes = classes.collect::<BTreeMap<_, _>>();
    if classes.is_empty() {
        return Ok(Vec::new());
    }
    let stores = (held.entries.keys())
        .filter(|path| crate::snapshot::export::is_store_path(path) && root.join(path).is_file());
    let stores = capture_snapshot(root, &stores.cloned().collect::<Vec<_>>())?;
    super::gone_folders::stores_with_classes(stores.entries.iter(), &classes, true)
}

/// The services as the files of the stage make them where the `described` ones
/// are as in `held`, which they are for so long, and without its new scripts. A
/// store with its instances elsewhere is as in `held` too: these files stood there.
fn services_as_held(
    stage: &ExportProjectStage,
    folders: (&Path, &Path),
    held: &ProjectSnapshot,
    (described, changed): (&HashSet<PathBuf>, &HashSet<PathBuf>),
    services: &[String],
) -> Result<HashMap<String, SettingsBytecode>> {
    let root = folders.0;
    let moved = |path: &&PathBuf| match held.entries.get(*path) {
        Some(SnapshotEntry::File(was)) if is_store_path(path) => {
            fs::read(root.join(path)).is_ok_and(|now| !same_structure_frame(was, &now))
        }
        _ => false,
    };
    // What a library is known by is in its own files: its store, or the script that is
    // all of it.
    let libraries = (described.iter())
        .filter(|path| config::is_nested_project_path(path) && !root.join(path).exists())
        .filter_map(|project| project.parent());
    let files = libraries.flat_map(|folder| held.entries.at_and_below(folder));
    let files = files.filter(|(path, entry)| {
        !matches!(entry, SnapshotEntry::Directory) && !root.join(path).exists()
    });
    let files = files.map(|(path, _)| path);
    let mut classes = stores_as_classed(root, described, held)?;
    let described = described.iter().chain(changed.iter().filter(moved));
    let described = described.chain(files).cloned().collect::<HashSet<_>>();
    classes.retain(|(store, _)| !described.contains(store));
    let described = &(described.into_iter())
        .chain(classes.iter().map(|(store, _)| store.clone()))
        .collect::<HashSet<_>>();
    let paths = described.iter().cloned().collect::<Vec<_>>();
    let sent = capture_snapshot(root, &paths)?;
    let files = paths.iter().map(|path| root.join(path)).collect::<Vec<_>>();
    let absent = config::absent_folders(files.iter().map(PathBuf::as_path));
    apply_snapshot_paths(root, described, held)?;
    for (store, document) in classes {
        document.write_file(&root.join(store))?;
    }
    let aside = create_unique_directory(&root.join(".renium"), "aside-")?;
    let changed = changed.union(described).cloned().collect();
    let lacked = stage.lacked_by(held)?;
    let missing = [&lacked[..], &stage.absent()].concat();
    let new = new_since(stage, held, (&changed, services), &missing);
    for (index, folder) in new.iter().enumerate() {
        reach(folder, |at| fs::rename(at, aside.join(index.to_string())))?;
    }
    let documents = config::services_to_send(folders, services, &lacked);
    for (index, folder) in new.iter().enumerate() {
        reach(aside.join(index.to_string()), |at| fs::rename(at, folder))?;
    }
    remove_path(&aside)?;
    apply_snapshot_paths(root, described, &sent)?;
    for folder in absent {
        remove_path(&folder)?;
    }
    documents
}

/// What the `described` files of the stage change of the instances that the
/// same files made in `held`, which has them and others that `changed` too.
pub(super) fn described_changes(
    context: &BoundContext,
    (stage, source): (&ExportProjectStage, &Path),
    held: &ProjectSnapshot,
    (described, changed): (&HashSet<PathBuf>, &HashSet<PathBuf>),
) -> Result<ReconcilePushPlan> {
    let root = &stage.project_root;
    let mut plan = ReconcilePushPlan::default();
    let services = services_for_snapshot_paths(context, described);
    // A mapped folder gives what is in it for as long as it is mapped.
    let described = &(described.iter())
        .filter(|path| !root.join(path).is_dir())
        .cloned()
        .collect::<HashSet<_>>();
    let folders = (root.as_path(), Path::new(&context.root));
    let studio = held;
    let mut held = match last_sent(stage, folders, held, (described, changed), &services)? {
        Some(documents) => documents,
        None => services_as_held(stage, folders, held, (described, changed), &services)?,
    };
    let mut given = config::services_to_send(folders, &services, &[])?;
    let source = root.join(source);
    let mut makes_scripts = false;
    for service in services {
        let root_alone = |document: Option<&SettingsBytecode>| {
            let mut document = document?.clone();
            document.instances.truncate(1);
            document.instances[0].properties.clear();
            document.instances[0].attributes.clear();
            Some(document)
        };
        let (given, held) = match (given.remove(&service), held.remove(&service)) {
            (None, None) => continue,
            (given, held) => (
                given.clone().or_else(|| root_alone(held.as_ref())),
                held.or_else(|| root_alone(given.as_ref())),
            ),
        };
        let (Some(mut given), Some(held)) = (given, held) else {
            continue;
        };
        super::gone_folders::keep_what_holds_more(&mut given, (&held, &service), studio, changed)?;
        let store = crate::project::storage::service_store(&source.join(&service));
        let store = store.strip_prefix(root)?.to_path_buf();
        let mut changes = ReconcilePushPlan::default();
        append_settings_push_plan(&store, &given, &held, &mut changes)?;
        append_dropped_service_values(&service, &given, &held, &mut changes)?;
        append_places_moved_along(&service, &given, &held, &mut changes);
        if !changes.target_settings_ids.is_empty() {
            plan.changed_paths.push(store);
        }
        makes_scripts |= given.instances.iter().any(|row| {
            is_lua_source_class(&row.class_name) && changes.recreates(&service, &row.settings_id)
        });
        plan.add(changes);
    }
    if makes_scripts {
        plan.changed_paths
            .extend(scripts_of_projects(root, studio, described)?);
    }
    Ok(plan)
}

/// The scripts in the folders of the projects among `described`, and in those that
/// these map: with such a file their instances come and go, and a new one has no text.
fn scripts_of_projects(
    root: &Path,
    studio: &ProjectSnapshot,
    described: &HashSet<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let projects = described
        .iter()
        .filter(|path| config::is_nested_project_path(path));
    let projects = projects.cloned().collect::<Vec<_>>();
    let files = capture_snapshot(root, &projects)?;
    let mut folders = Vec::new();
    for project in &projects {
        let mapped = super::studio_order::source_of_project(&files, project);
        folders.extend(mapped.map(|(source, _)| source));
        folders.extend(project.parent().map(Path::to_path_buf));
    }
    let held = (folders.iter()).flat_map(|folder| studio.entries.at_and_below(folder));
    let scripts = held.filter(|(path, _)| is_source_path(path) && root.join(path).is_file());
    Ok(scripts.map(|(path, _)| path.clone()).collect())
}

/// Adds where the instances stood that moved with one they stand in: a push names
/// that of a file by its new place, which Studio does not have yet.
fn append_places_moved_along(
    service: &str,
    given: &SettingsBytecode,
    held: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) {
    let were = rows_by_id(&given.instances, &held.instances);
    let is_moved = |(row, was): (usize, &Option<usize>)| {
        was.is_some_and(|was| {
            given.instances[row].name != held.instances[was].name
                || settings_parent_id(given, row) != settings_parent_id(held, was)
        })
    };
    let moved = were.iter().enumerate().map(is_moved).collect::<Vec<_>>();
    if !moved.contains(&true) {
        return;
    }
    let above = |row: &usize| given.instances[*row].parent_index;
    let along = (0..moved.len())
        .filter(|row| std::iter::successors(above(row), above).any(|row| moved[row]))
        .filter_map(|row| were[row])
        .collect::<Vec<_>>();
    for (row, place) in build_editor_instance_paths_for_indices(held, service, &along) {
        let id = held.instances[row].settings_id.clone();
        (plan.previous_paths)
            .entry((service.to_string(), id))
            .or_insert(place);
    }
}

/// A service has no other of its class to read a default from: what a file no
/// longer gives of it is sent as the default Roblox documents.
fn append_dropped_service_values(
    service: &str,
    given: &SettingsBytecode,
    held: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let root = |document: &SettingsBytecode| {
        (document.instances.iter()).position(|instance| instance.parent_index.is_none())
    };
    let (Some(index), Some(held_index)) = (root(given), root(held)) else {
        return Ok(());
    };
    let mut paths = build_editor_instance_paths_for_indices(given, service, &[index]);
    let place = paths.remove(&index).context("A service has no path")?;
    let (given, held) = (&given.instances[index], &held.instances[held_index]);
    let database = rbx_reflection_database::get()?;
    let defaults =
        (database.classes.get(given.class_name.as_str())).map(|class| &class.default_properties);
    let mut change = EditorPropertyChange {
        service: service.to_string(),
        settings_id: Some(given.settings_id.clone()),
        path_segments: place.path_segments,
        path_ordinals: place.path_ordinals,
        class_name: given.class_name.clone(),
        ..EditorPropertyChange::default()
    };
    for name in held.properties.keys() {
        if given.properties.contains_key(name) {
            continue;
        }
        if name == "Tags" {
            change.reset_properties.push(name.clone());
            continue;
        }
        let descriptor =
            crate::rbx::encode::rbx_property_descriptor(database, &given.class_name, name);
        let value = (defaults.and_then(|defaults| defaults.get(name.as_str()))).and_then(|value| {
            crate::rbx::decode::rbx_variant_to_settings_json(
                value,
                descriptor,
                database,
                &crate::rbx::model::BytecodeModelImportRefs::default(),
            )
        });
        if let Some(value) = value {
            change.properties.insert(name.clone(), value);
        }
    }
    if !change.properties.is_empty() || !change.reset_properties.is_empty() {
        plan.extra_property_changes.push(change);
    }
    Ok(())
}

pub(crate) fn stage_native_bootstrap_services(
    changes: &mut EditorChangeSet,
    documents: &HashMap<String, Arc<SettingsBytecode>>,
    stores_root: &Path,
) -> Result<()> {
    changes
        .instance_changes
        .retain(|change| !documents.contains_key(&change.service));
    for (service, document) in documents {
        if changes.native_property_documents.contains_key(service) {
            changes.instance_changes.push(EditorInstanceChange {
                service: service.clone(),
                mode: "reconcileService".into(),
                allow_deletes: true,
                instances: Vec::new(),
                preserve_instances: Vec::new(),
            });
        } else {
            let mut document = Arc::clone(document);
            crate::editor::sync::read_whole_for_edit(Some(&mut document), stores_root, service)?;
            crate::editor::diff::append_editor_instance_reconcile(changes, &document, service);
        }
    }
    Ok(())
}

/// Has the push write its stores into the project, and answers them with those
/// that hold values read from Studio. The scripts it takes out leave their stores
/// with their files, also where it only finds them in Studio's, and so does what is
/// left there of a folder that it takes out.
pub(crate) fn redirect_staged_settings_writes(
    changes: &mut EditorChangeSet,
    staged_root: &Path,
    project_root: &Path,
    (expected_project, sent): (Option<&ProjectSnapshot>, &[PathBuf]),
    (kept_stores, mut merged): (&HashSet<PathBuf>, Option<&mut ProjectSnapshot>),
) -> Result<(ProjectSnapshot, HashSet<PathBuf>)> {
    let (mut generated, mut read) = (ProjectSnapshot::default(), HashSet::new());
    let gone = expected_project.map_or_else(HashSet::new, |project| gone_scripts(project, sent));
    let deleted = ids_deleted(changes);
    let without_gone = |path: &Path| match expected_project {
        Some(project) if !gone.is_empty() || !deleted.is_empty() => {
            store_without_gone(project, path, (&gone, &deleted))
        }
        _ => Ok(None),
    };
    let mut seen = HashSet::new();
    for mut write in std::mem::take(&mut changes.settings_writes) {
        let relative = write
            .path
            .strip_prefix(staged_root)
            .with_context(|| {
                format!(
                    "Generated settings path {} is outside its reconciliation stage",
                    write.path.display()
                )
            })?
            .to_path_buf();
        let destination = project_root.join(&relative);
        // The staged document may already contain merged Studio data or aligned IDs.
        // Its hash guards the stage, not the original project we will publish into.
        let staged_hash = write.expected_hash;
        let expected_hash = if let Some(project) = expected_project {
            match project.entries.get(&relative) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes.digest()),
                None => None,
                Some(_) => bail!("Settings path {} was not a file", destination.display()),
            }
        } else {
            write.expected_hash
        };
        write.path = destination;
        write.expected_hash = expected_hash;
        let mut store = write.store_bytes()?.to_vec();
        let is_kept = kept_stores.contains(&relative);
        let files = expected_project.and_then(|project| project.entries.get(&relative));
        seen.insert(relative.clone());
        if let Some(merged) = merged.as_deref_mut().filter(|_| is_kept) {
            let left = without_gone(&relative)?.map(|(_, store)| store);
            let (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(staged))) =
                (left.as_ref().or(files), merged.entries.get(&relative))
            else {
                continue;
            };
            let took = (&*relative, Took::PUSH);
            let after = studio_store_after(files, [staged, &store], took)?;
            let both = match staged_hash == Some(staged.digest()) {
                true => store,
                false => studio_store_after(staged, [files, &after], took)?,
            };
            (merged.entries).insert(relative.clone(), SnapshotEntry::file(both));
            store = after;
            write.take_store(store.clone());
        }
        let store = SnapshotEntry::file(store);
        if files == Some(&store) {
            continue;
        }
        if write.reads_studio {
            read.insert(relative.clone());
        }
        if !is_kept || merged.is_some() {
            changes.settings_writes.push(write);
        }
        generated.entries.insert(relative, store);
    }
    // A store that the push does not write itself may have them still.
    for (path, files) in expected_project
        .iter()
        .flat_map(|files| files.entries.iter())
    {
        let is_written = !kept_stores.contains(path) || merged.is_some();
        if !is_store_path(path) || !is_written || seen.contains(path) {
            continue;
        }
        let Some((document, store)) = without_gone(path)? else {
            continue;
        };
        let hash = match files {
            SnapshotEntry::File(bytes) => Some(bytes.digest()),
            _ => None,
        };
        let write = EditorSettingsWrite::whole(project_root.join(path), hash, Arc::new(document));
        changes.settings_writes.push(write);
        generated.entries.insert(path.clone(), store);
    }
    Ok((generated, read))
}

/// The scripts among those `sent` whose files the `project` has no more.
fn gone_scripts<'a>(project: &ProjectSnapshot, sent: &'a [PathBuf]) -> HashSet<&'a PathBuf> {
    let stands = |path: &Path| project.entries.contains_key(path);
    (sent.iter())
        .filter(|path| is_source_path(path) && !stands(path))
        .collect()
}

/// What the `changes` take out of Studio for good, in a project whose folders say what
/// is there: its stores can have it still.
fn ids_deleted(changes: &EditorChangeSet) -> HashSet<String> {
    if crate::app::context::project_override().is_none() {
        return HashSet::new();
    }
    let (deletes, others) = (changes.instance_changes.iter())
        .partition::<Vec<_>, _>(|change| change.mode == "deleteInstances");
    let ids = |changes: Vec<&EditorInstanceChange>| {
        let rows = changes.into_iter().flat_map(|change| &change.instances);
        rows.map(|row| row.settings_id.clone())
            .collect::<HashSet<_>>()
    };
    let (mut deleted, stays) = (ids(deletes), ids(others));
    deleted.retain(|id| !stays.contains(id));
    deleted
}

/// The store of the `project` at `path` without the scripts that are `gone` and the
/// instances that are `deleted`, where it still has some.
fn store_without_gone(
    project: &ProjectSnapshot,
    path: &Path,
    (gone, deleted): (&HashSet<&PathBuf>, &HashSet<String>),
) -> Result<Option<(SettingsBytecode, SnapshotEntry)>> {
    let Some(store) = project.entries.get(path) else {
        return Ok(None);
    };
    let mut document =
        super::merge::store_without_scripts((path, store), &project.entries, (gone, None))?;
    let has_some = |rows: &SettingsBytecode| {
        let mut rows = rows.instances.iter();
        rows.any(|row| deleted.contains(&row.settings_id))
    };
    if let SnapshotEntry::File(bytes) = store
        && !deleted.is_empty()
        && has_some(&SettingsBytecode::decode_structure(bytes)?)
    {
        let mut left = document.map_or_else(|| settings_document(Some(store)), Ok)?;
        let mut goes = (left.instances.iter())
            .map(|row| deleted.contains(&row.settings_id) && row.class_name != "Folder")
            .collect::<Vec<_>>();
        // One that still holds something of the files' stays.
        for row in 0..goes.len() {
            let mut above = left.instances[row].parent_index.filter(|_| !goes[row]);
            while let Some(row) = above {
                goes[row] = false;
                above = left.instances[row].parent_index;
            }
        }
        let rows = (0..goes.len()).filter(|row| goes[*row]).collect::<Vec<_>>();
        if !rows.is_empty() {
            crate::settings::instance::remove_instances_at_indices(&mut left, &rows, true)?;
        }
        document = Some(left);
    }
    (document.map(|document| {
        let store = SnapshotEntry::file(encode_settings_bytecode(&document)?);
        Ok((document, store))
    }))
    .transpose()
}

pub(crate) fn amend_reconciled_changes(
    changes: &mut EditorChangeSet,
    mut plan: ReconcilePushPlan,
) -> Result<()> {
    if changes
        .instance_changes
        .iter()
        .any(|change| change.mode == "reconcileService")
    {
        bail!("Reconciliation cannot replace an entire Studio service");
    }
    plan.instance_deletes.append(&mut changes.instance_changes);
    changes.instance_changes = std::mem::take(&mut plan.instance_deletes);
    for change in &mut changes.instance_changes {
        for instance in &mut change.instances {
            if plan
                .in_place_instances
                .contains(&(change.service.clone(), instance.settings_id.clone()))
            {
                // This identity, class, name and parent already matched the
                // captured target. Keep its lookup anchor without an upsert.
                instance.anchor_only = true;
            }
            // Only an upsert creates; a removal of the same identity (a
            // replaced solid operation) must still find the old instance.
            if change.mode == "upsertInstances"
                && plan.recreates(&change.service, &instance.settings_id)
            {
                instance.recreate = true;
            }
            if let Some(previous) = plan
                .previous_class_names
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_class_name = Some(previous.clone());
            }
            if let Some(previous) = plan
                .previous_paths
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_path_segments = previous.path_segments.clone();
                instance.previous_path_ordinals = previous.path_ordinals.clone();
            }
            if let Some(identity) = plan
                .previous_identities
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_settings_id = Some(identity.clone());
            }
        }
    }
    move_escaping_instances_before_deletes(&mut changes.instance_changes);
    let deleted = (changes.instance_changes.iter())
        .filter(|change| change.mode == "deleteInstances")
        .flat_map(|change| change.instances.iter().map(|gone| (&change.service, gone)))
        .map(|(service, gone)| (service.as_str(), gone.settings_id.as_str()))
        .collect::<HashSet<_>>();
    plan.property_removals.retain(|removal| {
        let id = removal.settings_id.as_deref();
        !id.is_some_and(|id| deleted.contains(&(removal.service.as_str(), id)))
    });
    for removal in plan.property_removals {
        if let Some(change) = changes.property_changes.iter_mut().find(|change| {
            change.service == removal.service
                && change.settings_id == removal.settings_id
                && change.path_segments == removal.path_segments
                && change.path_ordinals == removal.path_ordinals
        }) {
            change.reset_properties.extend(removal.reset_properties);
            change.deleted_attributes.extend(removal.deleted_attributes);
            change.reset_properties.sort();
            change.reset_properties.dedup();
            change.deleted_attributes.sort();
            change.deleted_attributes.dedup();
        } else {
            changes.property_changes.push(removal);
        }
    }
    for change in &mut changes.property_changes {
        if change.settings_id.as_ref().is_some_and(|id| {
            plan.attribute_only_instances
                .contains(&(change.service.clone(), id.clone()))
        }) {
            // These values already matched the captured Studio instance. An
            // attribute edit must not replay every property setter on that object.
            change.properties.clear();
            change.reset_properties.clear();
        }
    }
    changes.drop_empty_rows();
    changes
        .unchanged_native_root_properties
        .extend(plan.unchanged_native_root_properties);
    changes.strip_unchanged_native_root_properties();
    for change in &changes.property_changes {
        if let Some(id) = &change.settings_id
            && let Some(properties) = plan
                .geometry_properties
                .remove(&(change.service.clone(), id.clone()))
        {
            changes
                .geometry_readbacks
                .push(crate::editor::native_geometry::GeometryReadback {
                    service: change.service.clone(),
                    settings_id: id.clone(),
                    path_segments: change.path_segments.clone(),
                    path_ordinals: change.path_ordinals.clone(),
                    properties,
                });
        }
    }
    changes
        .property_changes
        .append(&mut plan.extra_property_changes);
    changes
        .bulk_property_patches
        .append(&mut plan.bulk_property_patches);
    changes.removed_joints.append(&mut plan.removed_joints);
    changes.capture_before_terrain |= plan.capture_before_terrain;
    if changes.before_terrain_smooth.is_none() {
        changes.before_terrain_smooth = plan.before_terrain_smooth.take();
    }
    super::studio_order::name_in_order(changes, &plan.order);
    Ok(())
}

#[cfg(test)]
pub(crate) fn reconciliation_push_plan(
    studio: &ProjectSnapshot,
    merged: &ProjectSnapshot,
) -> Result<ReconcilePushPlan> {
    let mut paths = studio
        .entries
        .keys()
        .chain(merged.entries.keys())
        .cloned()
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();

    let paths = paths.into_iter().collect::<HashSet<_>>();
    reconciliation_push_plan_for_paths_with_prepared_settings(
        studio,
        merged,
        &paths,
        &HashMap::new(),
        false,
        false,
    )
}

pub(crate) fn reconciliation_push_plan_for_paths_with_prepared_settings(
    studio: &ProjectSnapshot,
    merged: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    bootstrap: bool,
    replace: bool,
) -> Result<ReconcilePushPlan> {
    let mut paths = paths.iter().cloned().collect::<Vec<_>>();
    paths.sort();

    // Select full-service imports before constructing individual insertion and
    // recreated-reference records that the import would immediately discard.
    let mut plan = ReconcilePushPlan {
        initial_native_services: if bootstrap {
            prepared_settings
                .iter()
                .filter(|(_, change)| {
                    !change.current.instances.is_empty()
                        && (replace || service_has_only_native_containers(&change.previous))
                })
                .map(|(path, change)| {
                    settings_service_name(path, &change.current, &change.previous)
                })
                .collect::<Result<_>>()?
        } else {
            HashSet::new()
        },
        ..Default::default()
    };
    for path in paths {
        let studio_entry = studio.entries.get(&path);
        let merged_entry = merged.entries.get(&path);
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
        {
            if let Some(prepared) = prepared_settings.get(&path) {
                if plan.before_terrain_smooth.is_none() {
                    plan.before_terrain_smooth = prepared.previous.instances.iter().find_map(|i| {
                        (i.class_name == "Terrain"
                            && !crate::settings::held::stands_unchanged(&i.properties))
                        .then(|| i.properties.get("SmoothGrid"))
                        .flatten()
                        .and_then(|v| {
                            base64::decode(
                                crate::settings::held::resolve(v).get("base64")?.as_str()?,
                            )
                            .ok()
                        })
                    });
                }
                let targets_before = plan.target_settings_ids.len();
                let phase = Instant::now();
                let service = settings_service_name(&path, &prepared.current, &prepared.previous)?;
                let previous = match plan.initial_native_services.contains(&service) {
                    true => None,
                    false => with_rows_of_files(&path, prepared, studio)?,
                };
                append_aligned_settings_push_plan(
                    &path,
                    &prepared.current,
                    previous.as_ref().unwrap_or(&prepared.previous),
                    &mut plan,
                )?;
                log_reconcile_timing("incremental settings delta", phase);
                if plan.target_settings_ids.len() > targets_before {
                    let (texts, unread) = moved_script_texts(
                        &path,
                        prepared,
                        (studio, merged),
                        (&plan, targets_before),
                    )?;
                    plan.changed_paths.extend(texts);
                    plan.unread.extend(unread);
                    plan.changed_paths.push(path);
                }
                continue;
            }
            let desired = settings_document(merged_entry)?;
            let observed = settings_document(studio_entry)?;
            if settings_documents_equivalent(&desired, &observed) {
                continue;
            }
            let targets_before = plan.target_settings_ids.len();
            append_settings_push_plan(&path, &desired, &observed, &mut plan)?;
            if plan.target_settings_ids.len() > targets_before {
                plan.changed_paths.push(path);
            }
        } else if !matches!(merged_entry, Some(SnapshotEntry::Directory))
            && (replace || !entries_equivalent(&path, studio_entry, merged_entry))
        {
            plan.changed_paths.push(path);
        }
    }
    append_recreated_reference_pushes(merged, prepared_settings, &mut plan)?;
    plan.changed_paths.sort();
    plan.changed_paths.dedup();
    plan.target_settings_ids.sort();
    plan.target_settings_ids.dedup();
    Ok(plan)
}

/// What Studio has of the store at `path`, with the instances of the script files
/// that `studio` holds and its store doesn't name, as those of a project in a folder,
/// which makes other instances of them. They have no values here. `None` where there
/// are none.
fn with_rows_of_files(
    path: &Path,
    change: &PreparedEditorSettingsChange,
    studio: &ProjectSnapshot,
) -> Result<Option<SettingsBytecode>> {
    let (current, previous) = (&change.current, &change.previous);
    let scripts = |store: &SettingsBytecode| {
        let rows = store.instances.iter().enumerate();
        let scripts = rows.filter(|(_, row)| is_lua_source_class(&row.class_name));
        scripts.map(|(row, _)| row).collect::<Vec<_>>()
    };
    let (had, mut new) = (scripts(previous), scripts(current));
    let ids = had.iter().map(|row| &previous.instances[*row].settings_id);
    let ids = ids.collect::<ahash::AHashSet<_>>();
    new.retain(|row| !ids.contains(&current.instances[*row].settings_id));
    let files = |store: &SettingsBytecode, rows: &[usize]| {
        let places = source_paths_of_rows(store, path, rows)?.into_iter();
        let places = (rows.iter().zip(places))
            .filter_map(|(row, place)| Some((store.instances[*row].settings_id.clone(), place?)));
        let held = |file: &Path| studio.entries.contains_key(file);
        let mut files = paths_as_held(places.collect(), held);
        files.retain(|_, file| held(file));
        Ok::<_, anyhow::Error>(files)
    };
    let mut made = files(current, &new)?;
    if made.is_empty() {
        return Ok(None);
    }
    let named = files(previous, &had)?.into_values().collect::<HashSet<_>>();
    made.retain(|_, file| !named.contains(file));
    new.retain(|row| made.contains_key(&current.instances[*row].settings_id));
    if new.is_empty() {
        return Ok(None);
    }
    let mut whole = previous.clone();
    let mut rows = (previous.instances.iter().enumerate())
        .map(|(row, instance)| (instance.settings_id.as_str(), row))
        .collect::<AHashMap<_, _>>();
    for script in new {
        let above = |row: &usize| current.instances[*row].parent_index;
        let mut line = std::iter::successors(Some(script), above).collect::<Vec<_>>();
        line.reverse();
        let mut parent = None;
        for instance in line.into_iter().map(|row| &current.instances[row]) {
            let row = rows.entry(&instance.settings_id).or_insert_with(|| {
                whole.instances.push(SettingsBytecodeInstance::new(
                    instance.settings_id.clone(),
                    instance.name.clone(),
                    instance.class_name.clone(),
                    parent,
                ));
                whole.instances.len() - 1
            });
            parent = Some(*row);
        }
    }
    Ok(Some(whole))
}

/// The files of the scripts that `plan`, from its target `from` on, makes,
/// moves or renames in the store at `path`, itself or with what they are in,
/// and that hold another text than the script has in Studio or are of one that
/// is made anew, and the files that
/// still stand where one of them was: where one goes or comes, Studio can hold
/// another script with the same text, and the path alone does not tell. Then
/// those of all these files that neither side has.
fn moved_script_texts(
    path: &Path,
    change: &PreparedEditorSettingsChange,
    (studio, merged): (&ProjectSnapshot, &ProjectSnapshot),
    (plan, from): (&ReconcilePushPlan, usize),
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let service = settings_service_name(path, &change.current, &change.previous)?;
    if plan.initial_native_services.contains(&service) {
        return Ok(Default::default());
    }
    let moved = (plan.target_settings_ids[from..].iter())
        .filter_map(|target| Some(target.split_once('/')?.1))
        .filter(|id| !(plan.in_place_instances).contains(&(service.clone(), id.to_string())))
        .collect::<HashSet<_>>();
    let instances = &change.current.instances;
    let goes = |script: &SettingsBytecodeInstance| {
        let above = |at: &&SettingsBytecodeInstance| at.parent_index.map(|at| &instances[at]);
        let mut above = std::iter::successors(Some(script), above);
        above.any(|at| moved.contains(at.settings_id.as_str()))
    };
    let scripts = (instances.iter())
        .filter(|instance| !moved.is_empty() && is_lua_source_class(&instance.class_name))
        .filter(|script| goes(script))
        .map(|script| script.settings_id.as_str())
        .collect::<HashSet<_>>();
    if scripts.is_empty() {
        return Ok(Default::default());
    }
    let paths = |store: &SettingsBytecode, holds: &ProjectSnapshot| {
        let rows = (store.instances.iter().enumerate())
            .filter(|(_, instance)| scripts.contains(instance.settings_id.as_str()))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        let paths = source_paths_of_rows(store, path, &rows)?.into_iter();
        let paths = (rows.iter().zip(paths))
            .filter_map(|(row, path)| Some((store.instances[*row].settings_id.clone(), path?)));
        Ok::<_, anyhow::Error>(paths_as_held(paths.collect(), |path| {
            holds.entries.contains_key(path)
        }))
    };
    let was = paths(&change.previous, studio)?;
    let now = paths(&change.current, merged)?;
    let taken = now.values().collect::<HashSet<_>>();
    let stays = |path: &&PathBuf| !taken.contains(path) && merged.entries.contains_key(*path);
    let stay = was.values().filter(stays).cloned();
    let differ = now.iter().filter_map(|(script, now)| {
        let was = was
            .get(script)
            .filter(|_| !plan.recreates(&service, script));
        let held = was.and_then(|was| studio.entries.get(was));
        let text = merged.entries.get(now)?;
        (!entries_equivalent(now, held, Some(text))).then(|| now.clone())
    });
    let is_unread = |path: &&PathBuf| {
        ![studio, merged]
            .iter()
            .any(|side| side.entries.contains_key(*path))
    };
    let unread = now.values().chain(was.values()).filter(is_unread).cloned();
    Ok((differ.chain(stay).collect(), unread.collect()))
}

pub(crate) fn value_references_any<S: std::borrow::Borrow<str> + Eq + std::hash::Hash>(
    value: &Value,
    settings_ids: &HashSet<S>,
) -> bool {
    match value {
        Value::Array(values) => values
            .iter()
            .any(|value| value_references_any(value, settings_ids)),
        Value::Object(object) => {
            let direct = object.get("_type").and_then(Value::as_str) == Some("Ref")
                && object
                    .get("settingsId")
                    .or_else(|| object.get("instanceId"))
                    .and_then(Value::as_str)
                    .is_some_and(|settings_id| settings_ids.contains(settings_id));
            direct
                || object
                    .values()
                    .any(|value| value_references_any(value, settings_ids))
        }
        _ => false,
    }
}

pub(crate) fn append_settings_push_plan(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let mut observed = observed.clone();
    let service = settings_service_name(path, desired, &observed)?;
    if !align_settings_ids_to_reference(desired, &mut observed) {
        bail!("Could not align Studio identities in {service}; Studio was not changed");
    }
    align_equivalent_values(desired, &mut observed);
    append_aligned_settings_push_plan(path, desired, &observed, plan)
}

/// A solid-model operation's geometry (its CSG tree, mesh, hull and the asset
/// it was built from) is engine data the plugin cannot write, so an operation
/// paired with one of different geometry cannot be edited into it in place.
fn solid_geometry_replaced(
    desired: &SettingsBytecode,
    desired_index: usize,
    observed: &SettingsBytecode,
    observed_index: usize,
) -> bool {
    let instance = &desired.instances[desired_index];
    let existing = &observed.instances[observed_index];
    // A direct child of the service root is re-imported through the additive
    // root path, which needs its name absent from Studio; such an operation
    // keeps the in-place path until that import can replace by identity.
    let nested = instance
        .parent_index
        .is_some_and(|parent| desired.instances[parent].parent_index.is_some());
    if !nested
        || instance.class_name != existing.class_name
        || !crate::rbx::encode::is_solid_model_operation(&instance.class_name)
    {
        return false;
    }
    crate::rbx::encode::engine_geometry_properties(&instance.class_name)
        .iter()
        .copied()
        .chain(["AssetId"])
        .any(|name| instance.properties.get(name) != existing.properties.get(name))
}

/// `store_target` of a store that holds one folder of a service.
pub(super) fn mapped_store_target(path: &Path) -> Option<Vec<String>> {
    crate::project::storage::store_target(path).filter(|target| target.len() > 1)
}

/// How the ids of the instances a mapped folder stands in begin.
const ABOVE_MAPPED: &str = "above:";

/// A store's document as its service holds it: the one of a mapped folder
/// under the instances its folder stands in.
fn in_its_service<'a>(path: &Path, document: &'a SettingsBytecode) -> Cow<'a, SettingsBytecode> {
    let Some(target) = mapped_store_target(path) else {
        return Cow::Borrowed(document);
    };
    let mut document = document.clone();
    let mapped = document.instances.len();
    let mut parent = None;
    for (depth, name) in target[..target.len() - 1].iter().enumerate() {
        let class_name = if depth == 0 { name.as_str() } else { "Folder" };
        document.instances.push(SettingsBytecodeInstance::new(
            format!("{ABOVE_MAPPED}{depth}"),
            name.clone(),
            class_name.to_string(),
            parent,
        ));
        parent = Some(document.instances.len() - 1);
    }
    for instance in &mut document.instances[..mapped] {
        instance.parent_index = instance.parent_index.or(parent);
    }
    Cow::Owned(document)
}

pub(crate) fn settings_service_name(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Result<String> {
    if let Some(target) = mapped_store_target(path) {
        return Ok(target[0].clone());
    }
    desired
        .instances
        .iter()
        .chain(&observed.instances)
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .with_context(|| format!("{} has no service root", path.display()))
}

fn collect_unchanged_native_properties(
    instance: &crate::settings::bytecode::SettingsBytecodeInstance,
    observed: &crate::settings::bytecode::SettingsBytecodeInstance,
    database: &rbx_reflection::ReflectionDatabase,
) -> Vec<String> {
    let mut unchanged = instance
        .properties
        .iter()
        .filter(|(name, value)| {
            let unreadable = !matches!(name.as_str(), "Tags" | "Attributes")
                && crate::rbx::encode::rbx_property_descriptor(
                    database,
                    &instance.class_name,
                    name,
                )
                .is_some_and(|d| matches!(d.scriptability, rbx_reflection::Scriptability::None));
            (unreadable
                || crate::editor::native_roots::is_property(&instance.class_name, name)
                || crate::editor::native_geometry::is_mesh_geometry_property(
                    &instance.class_name,
                    name,
                ))
                && reconciliation_property_values_equal(
                    &instance.class_name,
                    name,
                    Some(value),
                    observed.properties.get(name.as_str()),
                )
        })
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let fidelity = crate::rbx::encode::stated_collision_fidelity;
    if !unchanged.iter().any(|name| name == "CollisionFidelity")
        && fidelity(&instance.properties) == fidelity(&observed.properties)
    {
        unchanged.push("CollisionFidelity".to_string());
    }
    unchanged
}

/// The joints among the `removed` instances, as changes that unfasten them.
fn joints_among(
    observed: &SettingsBytecode,
    service: &str,
    removed: &HashSet<usize>,
) -> Vec<EditorPropertyChange> {
    let holds_parts =
        |index: &usize| crate::editor::types::joins_parts(&observed.instances[*index].class_name);
    let joints = (removed.iter().copied())
        .filter(holds_parts)
        .collect::<Vec<_>>();
    if joints.is_empty() {
        return Vec::new();
    }
    let places = build_editor_instance_paths_for_indices(observed, service, &joints);
    let unfastened = places.into_iter().map(|(index, place)| {
        let joint = &observed.instances[index];
        EditorPropertyChange {
            service: service.to_string(),
            settings_id: Some(joint.settings_id.clone()),
            path_segments: place.path_segments,
            path_ordinals: place.path_ordinals,
            class_name: joint.class_name.clone(),
            reset_properties: vec!["Part1".into()],
            ..Default::default()
        }
    });
    unfastened.collect()
}

pub(crate) fn append_aligned_settings_push_plan(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let service = settings_service_name(path, desired, observed)?;
    let (desired, observed) = (
        in_its_service(path, desired),
        in_its_service(path, observed),
    );
    let (desired, observed) = (desired.as_ref(), observed.as_ref());
    let bootstrap = plan.initial_native_services.contains(&service);
    if bootstrap
        && let Some(root) = desired
            .instances
            .iter()
            .find(|instance| instance.parent_index.is_none())
    {
        // Keep collection explicitly targeted even when no retained field differs.
        // Newly inserted descendants are already covered by the binary import.
        (plan.target_settings_ids).push(format!("{service}/{}", root.settings_id));
    }
    let database = rbx_reflection_database::get()?;
    let (in_observed, in_desired) = rayon::join(
        || rows_by_id(&desired.instances, &observed.instances),
        || rows_by_id(&observed.instances, &desired.instances),
    );
    let mut pending_property_removals = Vec::new();

    struct InstanceDelta {
        desired_index: usize,
        observed_index: Option<usize>,
        reset_properties: Vec<String>,
        deleted_attributes: Vec<String>,
    }

    let mut instance_deltas = desired
        .instances
        .par_iter()
        .enumerate()
        .filter_map(|(desired_index, instance)| {
            if instance.class_name == "PackageLink" {
                return None;
            }
            let observed_index = in_observed[desired_index];
            if observed_index.is_some_and(|observed_index| {
                is_reconciliation_protected_workspace_camera(observed, observed_index)
                    || store_instances_equal(
                        Some(&service),
                        desired,
                        desired_index,
                        observed,
                        observed_index,
                    )
            }) {
                return None;
            }
            if !bootstrap
                && let Some(observed_index) = observed_index
                && solid_geometry_replaced(desired, desired_index, observed, observed_index)
            {
                return Some(InstanceDelta {
                    desired_index,
                    observed_index: None,
                    reset_properties: Vec::new(),
                    deleted_attributes: Vec::new(),
                });
            }
            let Some(observed_index) = observed_index else {
                if bootstrap {
                    return None;
                }
                return Some(InstanceDelta {
                    desired_index,
                    observed_index: None,
                    reset_properties: Vec::new(),
                    deleted_attributes: Vec::new(),
                });
            };
            let observed_instance = &observed.instances[observed_index];
            let (reset_properties, deleted_attributes) = if observed_instance.class_name
                == instance.class_name
            {
                (
                    observed_instance
                        .properties
                        .keys()
                        .filter(|name| {
                            instance.parent_index.is_some()
                                && takes_default(
                                    database,
                                    &instance.class_name,
                                    name,
                                    &instance.properties,
                                )
                        })
                        .cloned()
                        .collect(),
                    observed_instance
                        .attributes
                        .keys()
                        .filter(|name| {
                            !instance.attributes.contains_key(*name)
                                && !crate::settings::equivalence::is_engine_managed_attribute(name)
                        })
                        .cloned()
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            Some(InstanceDelta {
                desired_index,
                observed_index: Some(observed_index),
                reset_properties,
                deleted_attributes,
            })
        })
        .collect::<Vec<_>>();
    // A solid-model operation whose geometry changed is imported anew: its
    // Studio instance is removed below and the new one carries no previous
    // location, so Studio creates it instead of editing the old one.
    let replaced_of = |deltas: &[InstanceDelta]| {
        let new = deltas.iter().filter(|delta| delta.observed_index.is_none());
        new.filter_map(|delta| Some((delta.desired_index, in_observed[delta.desired_index]?)))
            .collect::<HashMap<_, _>>()
    };
    let mut replaced_geometry = replaced_of(&instance_deltas);
    // What stands in it goes with it, also what is the same on both sides.
    if !replaced_geometry.is_empty() {
        let below = |document: &SettingsBytecode, row: usize, tops: &HashSet<usize>| {
            let above = |row: &usize| document.instances[*row].parent_index;
            std::iter::successors(above(&row), above).any(|row| tops.contains(&row))
        };
        let gone = replaced_geometry.values().copied().collect::<HashSet<_>>();
        let made = replaced_geometry.keys().copied().collect::<HashSet<_>>();
        let inside = (desired.instances.par_iter().enumerate())
            .filter(|(row, instance)| {
                instance.class_name != "PackageLink"
                    && below(desired, *row, &made)
                    && in_observed[*row].is_some_and(|row| below(observed, row, &gone))
            })
            .map(|(row, _)| row)
            .collect::<HashSet<_>>();
        instance_deltas.retain(|delta| !inside.contains(&delta.desired_index));
        instance_deltas.extend(inside.into_iter().map(|desired_index| InstanceDelta {
            desired_index,
            observed_index: None,
            reset_properties: Vec::new(),
            deleted_attributes: Vec::new(),
        }));
        instance_deltas.sort_unstable_by_key(|delta| delta.desired_index);
        replaced_geometry = replaced_of(&instance_deltas);
    }
    // The aligned identity can have a different ordinal, even when its own
    // name and parent identity are unchanged. Preserve the observed paths for
    // exactly the upsert selection, including lookup-only ancestors/siblings.
    let previous_indices = if instance_deltas.is_empty() {
        Vec::new()
    } else {
        let mut is_new = vec![false; desired.instances.len()];
        for delta in &instance_deltas {
            is_new[delta.desired_index] = delta.observed_index.is_none();
        }
        // All around a new instance below another is new or has its own delta.
        let below_new = |delta: &&InstanceDelta| {
            let above = desired.instances[delta.desired_index].parent_index;
            is_new[delta.desired_index] && above.is_some_and(|above| is_new[above])
        };
        let filter = crate::editor::types::EditorPropertyFilter {
            settings_ids: instance_deltas
                .iter()
                .filter(|delta| !below_new(delta))
                .map(|delta| desired.instances[delta.desired_index].settings_id.clone())
                .collect(),
            ..Default::default()
        };
        let (_, mut selected) =
            crate::editor::diff::editor_target_indices(desired, &service, &filter, &[]);
        crate::editor::diff::expand_ambiguous_editor_siblings(desired, &mut selected);
        selected
            .iter()
            .filter_map(|index| match replaced_geometry.contains_key(index) {
                true => None,
                false => in_observed[*index],
            })
            .collect()
    };
    let mut recreated = HashSet::new();
    for delta in instance_deltas {
        let instance = &desired.instances[delta.desired_index];
        (plan.target_settings_ids).push(format!("{service}/{}", instance.settings_id));
        let Some(observed_index) = delta.observed_index else {
            // Studio always has these, also where the last sync had none.
            if is_protected_engine_container(desired, delta.desired_index)
                || is_reconciliation_protected_workspace_camera(desired, delta.desired_index)
            {
                continue;
            }
            plan.recreated_settings_ids
                .insert(instance.settings_id.clone());
            recreated.insert(instance.settings_id.clone());
            continue;
        };
        let observed_instance = &observed.instances[observed_index];
        // Studio's instance keeps its values under another name or parent too.
        let stays = !bootstrap && instance.class_name == observed_instance.class_name;
        if stays
            && instance.name == observed_instance.name
            && settings_parent_id(desired, delta.desired_index)
                == settings_parent_id(observed, observed_index)
        {
            plan.in_place_instances
                .insert((service.clone(), instance.settings_id.clone()));
        }
        if stays
            && reconciliation_store_maps_equal(
                Some(&service),
                &instance.class_name,
                &instance.properties,
                &observed_instance.properties,
            )
        {
            plan.attribute_only_instances
                .insert((service.clone(), instance.settings_id.clone()));
        } else if stays {
            let unchanged =
                collect_unchanged_native_properties(instance, observed_instance, database);
            if !unchanged.is_empty() {
                plan.unchanged_native_root_properties
                    .insert((service.clone(), instance.settings_id.clone()), unchanged);
            }
        }
        let geometry =
            crate::editor::native_geometry::generated_properties(observed_instance, instance);
        if !geometry.is_empty() {
            plan.geometry_properties
                .insert((service.clone(), instance.settings_id.clone()), geometry);
        }
        if observed_instance.class_name != instance.class_name {
            plan.previous_class_names.insert(
                (service.clone(), instance.settings_id.clone()),
                observed_instance.class_name.clone(),
            );
        } else if !delta.reset_properties.is_empty() || !delta.deleted_attributes.is_empty() {
            pending_property_removals.push((
                delta.desired_index,
                delta.reset_properties,
                delta.deleted_attributes,
            ));
        }
    }

    if !recreated.is_empty() {
        let created = Arc::make_mut(&mut plan.recreated_instances);
        (created.entry(service.clone()).or_default()).extend(recreated);
    }
    if bootstrap {
        for (i, inst) in desired.instances.iter().enumerate() {
            let retained = inst.parent_index.is_none_or(|p| {
                let root = &desired.instances[p];
                root.parent_index.is_none()
                    && crate::roblox::services::is_engine_managed_container(
                        &root.class_name,
                        &inst.class_name,
                    )
            });
            if retained
                && let Some(o) = in_observed[i]
                && inst.name == observed.instances[o].name
                && inst.class_name == observed.instances[o].class_name
                && settings_parent_id(desired, i) == settings_parent_id(observed, o)
            {
                let unchanged =
                    collect_unchanged_native_properties(inst, &observed.instances[o], database);
                if !unchanged.is_empty() {
                    plan.unchanged_native_root_properties
                        .insert((service.clone(), inst.settings_id.clone()), unchanged);
                }
            }
        }
    }

    if !previous_indices.is_empty() {
        let previous_paths =
            build_editor_instance_paths_for_indices(observed, &service, &previous_indices);
        for index in previous_indices {
            if let Some(path) = previous_paths.get(&index).cloned() {
                plan.previous_paths.insert(
                    (
                        service.clone(),
                        observed.instances[index].settings_id.clone(),
                    ),
                    path,
                );
            }
        }
    }

    if !pending_property_removals.is_empty() {
        let removal_indices = pending_property_removals
            .iter()
            .map(|(index, _, _)| *index)
            .collect::<Vec<_>>();
        let desired_paths =
            build_editor_instance_paths_for_indices(desired, &service, &removal_indices);
        for (desired_index, reset_properties, deleted_attributes) in pending_property_removals {
            let instance = &desired.instances[desired_index];
            let path_info = desired_paths
                .get(&desired_index)
                .cloned()
                .with_context(|| format!("Could not locate {} in {}", instance.name, service))?;
            plan.property_removals.push(EditorPropertyChange {
                service: service.clone(),
                settings_id: Some(instance.settings_id.clone()),
                path_segments: path_info.path_segments,
                path_ordinals: path_info.path_ordinals,
                class_name: instance.class_name.clone(),
                properties: Map::new(),
                reset_properties,
                attributes: Map::new(),
                deleted_attributes,
                ..Default::default()
            });
        }
    }

    let replaced_observed = replaced_geometry.values().copied().collect::<HashSet<_>>();
    let removed = (observed.instances.par_iter().enumerate())
        .filter(|(index, instance)| {
            // A service stays, and so does the folder the project maps.
            (instance.parent_index).is_some_and(|parent| {
                !(observed.instances[parent].settings_id).starts_with(ABOVE_MAPPED)
            }) && (in_desired[*index].is_none() || replaced_observed.contains(index))
                && !is_reconciliation_protected_workspace_camera(observed, *index)
                && !is_protected_engine_container(observed, *index)
        })
        .map(|(index, _)| index)
        .collect::<HashSet<_>>();
    if removed.is_empty() {
        return Ok(());
    }
    let root_removals = removed
        .iter()
        .copied()
        .filter(|index| {
            observed.instances[*index]
                .parent_index
                .is_none_or(|parent| !removed.contains(&parent))
        })
        .collect::<Vec<_>>();
    if root_removals.is_empty() {
        return Ok(());
    }
    (plan.removed_joints).extend(joints_among(observed, &service, &removed));
    let observed_paths =
        build_editor_instance_paths_for_indices(observed, &service, &root_removals);
    let mut descriptors = Vec::with_capacity(root_removals.len());
    let sibling_counts = editor_sibling_group_counts(observed);
    for index in root_removals {
        if observed.instances[index].class_name == "PackageLink" {
            bail!(
                "Reconciliation would remove PackageLink {} directly; Studio was not changed",
                observed.instances[index].name
            );
        }
        let path_info = observed_paths.get(&index).cloned().with_context(|| {
            format!(
                "Could not locate removed instance {} in {}",
                observed.instances[index].name, service
            )
        })?;
        descriptors.push(
            editor_instance_descriptor_from_path(
                observed,
                index,
                path_info.path_segments,
                path_info.path_ordinals,
                &sibling_counts,
            )
            .context("Failed to describe a reconciled instance removal")?,
        );
    }
    plan.instance_deletes.push(EditorInstanceChange {
        mode: "deleteInstances".to_string(),
        service,
        allow_deletes: false,
        instances: descriptors,
        preserve_instances: Vec::new(),
    });
    Ok(())
}

/// Records, for every previous path and every removal the plan names, the
/// identity Studio's capture gave that instance. The merge renames the
/// capture's identities to the files' but keeps its instance order, so the
/// capture is read beside the aligned document index by index. A capture
/// whose shape differs is skipped: the paths then stand alone.
pub(crate) fn attach_capture_identities(
    plan: &mut ReconcilePushPlan,
    studio: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<()> {
    for (path, change) in prepared {
        let Some(entry) = studio.entries.get(path) else {
            continue;
        };
        let aligned = &change.previous;
        let service = settings_service_name(path, &change.current, aligned)?;
        let needs_identities = plan
            .previous_paths
            .keys()
            .any(|(path_service, _)| *path_service == service)
            || plan
                .instance_deletes
                .iter()
                .any(|delete| delete.service == service && !delete.instances.is_empty());
        if !needs_identities {
            continue;
        }
        let capture = match entry {
            SnapshotEntry::File(bytes) => SettingsBytecode::decode_structure(bytes)?,
            _ => settings_document(Some(entry))?,
        };
        let same_shape = capture.instances.len() == aligned.instances.len()
            && capture
                .instances
                .iter()
                .zip(&aligned.instances)
                .all(|(captured, aligned)| {
                    captured.class_name == aligned.class_name
                        && captured.name == aligned.name
                        && captured.parent_index == aligned.parent_index
                });
        if !same_shape {
            crate::app::output::log_global(
                3,
                format_args!(
                    "[renium] capture identities skipped for {}: capture shape differs from the aligned document",
                    path.display()
                ),
            );
            continue;
        }
        let index_by_id = aligned
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.settings_id.as_str(), index))
            .collect::<HashMap<_, _>>();
        let identities = plan
            .previous_paths
            .keys()
            .filter(|(path_service, _)| *path_service == service)
            .filter_map(|key| {
                index_by_id
                    .get(key.1.as_str())
                    .map(|index| (key.clone(), capture.instances[*index].settings_id.clone()))
            })
            .collect::<Vec<_>>();
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] capture identities for {}: {} previous locations",
                path.display(),
                identities.len()
            ),
        );
        plan.previous_identities.extend(identities);
        for delete in plan
            .instance_deletes
            .iter_mut()
            .filter(|delete| delete.service == service)
        {
            for descriptor in &mut delete.instances {
                if let Some(index) = index_by_id.get(descriptor.settings_id.as_str()) {
                    descriptor.previous_settings_id =
                        Some(capture.instances[*index].settings_id.clone());
                }
            }
        }
    }
    Ok(())
}

/// A delete detaches the whole subtree, so an instance moving out of a
/// deleted subtree must move first or Studio can no longer identify it.
pub(crate) fn move_escaping_instances_before_deletes(
    instance_changes: &mut Vec<EditorInstanceChange>,
) {
    let mut deleted = HashMap::<String, HashMap<Vec<String>, Vec<Vec<usize>>>>::new();
    for change in instance_changes.iter() {
        if change.mode == "deleteInstances" && !change.instances.is_empty() {
            let paths = deleted.entry(change.service.clone()).or_default();
            for instance in &change.instances {
                let beside = paths.entry(instance.path_segments.clone()).or_default();
                beside.push(instance.path_ordinals.clone());
            }
        }
    }
    if deleted.is_empty() {
        return;
    }
    // Every path a proper prefix of `path`, the shortest first.
    fn above(path: &[String]) -> impl Iterator<Item = &[String]> {
        (0..path.len()).map(move |length| &path[..length])
    }
    let mut escapes = Vec::new();
    for change in instance_changes.iter_mut() {
        if change.mode != "upsertInstances" {
            continue;
        }
        let Some(deleted) = deleted.get(&change.service) else {
            continue;
        };
        let leaving = change
            .instances
            .iter()
            .filter(|instance| {
                // Another of the same name may be the one that is deleted.
                let ordinals = &instance.previous_path_ordinals;
                above(&instance.previous_path_segments).any(|path| {
                    deleted.get(path).is_some_and(|gone| {
                        let above = ordinals.get(..path.len());
                        gone.iter().any(|gone| {
                            above.is_none_or(|above| gone.len() != above.len() || gone == above)
                        })
                    })
                })
            })
            .map(|instance| instance.settings_id.clone())
            .collect::<HashSet<_>>();
        if leaving.is_empty() {
            continue;
        }
        let mut at_path = HashMap::<&[String], Vec<&String>>::new();
        for instance in &change.instances {
            let at = at_path.entry(instance.path_segments.as_slice());
            at.or_default().push(&instance.settings_id);
        }
        let ancestors = change
            .instances
            .iter()
            .filter(|instance| leaving.contains(&instance.settings_id))
            .flat_map(|instance| above(&instance.path_segments))
            .filter_map(|path| at_path.get(path))
            .flatten()
            .map(|ancestor| (*ancestor).clone())
            .collect::<HashSet<_>>();
        let (escaping, mut staying): (Vec<_>, Vec<_>) =
            change.instances.drain(..).partition(|instance| {
                leaving.contains(&instance.settings_id) || ancestors.contains(&instance.settings_id)
            });
        // The entries that stay still place their own children under those
        // ancestors; a lookup-only copy keeps them resolvable by identity
        // instead of by a desired ordinal Studio may not share.
        staying.extend(
            escaping
                .iter()
                .filter(|instance| !leaving.contains(&instance.settings_id))
                .cloned()
                .map(|mut anchor| {
                    anchor.anchor_only = true;
                    anchor.recreate = false;
                    anchor
                }),
        );
        change.instances = staying;
        escapes.push(EditorInstanceChange {
            mode: "upsertInstances".to_string(),
            service: change.service.clone(),
            allow_deletes: false,
            instances: escaping,
            preserve_instances: Vec::new(),
        });
    }
    if escapes.is_empty() {
        return;
    }
    instance_changes
        .retain(|change| !change.instances.is_empty() || !change.preserve_instances.is_empty());
    escapes.append(instance_changes);
    *instance_changes = escapes;
}

pub(crate) fn snapshot_matches_disk(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
) -> Result<bool> {
    unlike_on_disk(root, roots, expected, |_| true).map(|unlike| unlike.is_empty())
}

pub(crate) fn snapshot_matches_disk_subset(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
) -> Result<bool> {
    let scope = ScopeSet::new(roots);
    unlike_on_disk(root, roots, expected, |path| scope.contains(path))
        .map(|unlike| unlike.is_empty())
}

/// Where the project at `root` holds at and below `roots` something else than
/// `expected` does, of whose paths those `in_scope` have to be there, and what
/// stands there.
pub(super) fn unlike_on_disk(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
    in_scope: impl Fn(&Path) -> bool,
) -> Result<PathMap<Option<Kind>>> {
    let _span = crate::app::profile::span("files compared with a snapshot");
    let (parts, standing) = parts_and_places(root, roots)?;
    let as_expected = |(path, kind): &(PathBuf, Kind)| -> Result<bool> {
        let at = root.join(path);
        match (expected.entries.get(path), kind) {
            (Some(SnapshotEntry::File(held)), Kind::File) => {
                unless_gone(contents::holds(&at, held))
                    .map(|held| held == Some(true))
                    .with_context(|| format!("Failed to read {}", at.display()))
            }
            (held, Kind::Link) => Ok(held == Some(&link_at(&at)?)),
            (held, Kind::Folder) => Ok(held == Some(&SnapshotEntry::Directory)),
            _ => Ok(false),
        }
    };
    let alike = (standing.par_iter().map(as_expected)).collect::<Result<Vec<_>>>()?;
    let unlike = (standing.iter().zip(alike)).filter(|(_, alike)| !alike);
    let mut unlike = unlike
        .map(|((path, kind), _)| (path, Some(*kind)))
        .collect::<BTreeMap<_, _>>();
    let other_parts =
        (parts.iter()).filter(|(path, part)| expected.entries.get(*path) != Some(part));
    unlike.extend(other_parts.map(|(path, _)| (path, Some(Kind::File))));
    let named = (expected.entries.keys()).filter(|path| in_scope(path));
    let found = parts.len() + standing.len();
    if !unlike.is_empty() || named.clone().count() != found {
        let found = (standing.iter().map(|(path, _)| path)).chain(parts.keys());
        let found = found.collect::<HashSet<_>>();
        unlike.extend(
            named
                .filter(|path| !found.contains(path))
                .map(|path| (path, None)),
        );
    }
    let unlike = unlike.into_iter();
    Ok(unlike.map(|(path, kind)| (path.clone(), kind)).collect())
}

/// The parts of project files among `roots`, and what stands at and below the
/// others, without what is made from the files and without `init` files that
/// another one of their folder goes before.
#[allow(clippy::type_complexity)]
fn parts_and_places(
    root: &Path,
    roots: &[PathBuf],
) -> Result<(PathMap<SnapshotEntry>, Vec<(PathBuf, Kind)>)> {
    let mut read = config::ProjectParts::default();
    let (mut parts, mut paths) = (PathMap::new(), Vec::new());
    for path in roots.iter().filter(|path| !derived_project_path(path)) {
        match read.read(root, path)? {
            Some(part) => _ = parts.insert(path.clone(), SnapshotEntry::file(part)),
            None => paths.push(path),
        }
    }
    let mut standing = standing_at(root, paths)?;
    standing.retain(|(path, kind)| {
        let is_unread = || *kind == Kind::File && crate::editor::twins::is_unread(&root.join(path));
        !derived_project_path(path) && !is_unread()
    });
    Ok((parts, standing))
}

fn link_at(path: &Path) -> Result<SnapshotEntry> {
    Ok(SnapshotEntry::Symlink {
        target: reach(path, |at| fs::read_link(at))?,
        directory: fs::metadata(path).is_ok_and(|target| target.is_dir()),
    })
}

/// `now`, the `roots` of a project that had the files `before`, in order. They
/// are read once more where one it lacks is there after all.
pub(crate) fn seen_whole<'a>(
    root: &Path,
    roots: &[PathBuf],
    before: impl Iterator<Item = &'a PathBuf>,
    now: ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    if misses_a_file(root, before, &now) {
        list_again();
        return capture_snapshot(root, roots);
    }
    Ok(now)
}

/// Whether one of the files `before`, in order, that `now` lacks is in the
/// project at `root` after all.
pub(crate) fn misses_a_file<'a>(
    root: &Path,
    before: impl Iterator<Item = &'a PathBuf>,
    now: &ProjectSnapshot,
) -> bool {
    if !FILES_GO_FOR_A_MOMENT {
        return false;
    }
    let mut held = now.entries.keys().peekable();
    let gone = before.filter(|path| {
        while held.next_if(|held| held < path).is_some() {}
        held.peek() != Some(path)
    });
    let gone = gone.collect::<Vec<_>>();
    let missing = gone.len();
    still_gone(root, gone).len() < missing
}

pub(crate) fn capture_snapshot(root: &Path, roots: &[PathBuf]) -> Result<ProjectSnapshot> {
    let (captured, whole) = captured_as_listed(root, roots)?;
    if whole {
        return Ok(captured);
    }
    list_again();
    captured_as_listed(root, roots).map(|(captured, _)| captured)
}

/// The project at and below `roots`, and whether every file the folders were
/// listed with was still there to be read: one that moved has another path by
/// now.
fn captured_as_listed(root: &Path, roots: &[PathBuf]) -> Result<(ProjectSnapshot, bool)> {
    let _span = crate::app::profile::span("files read");
    let (parts, standing) = parts_and_places(root, roots)?;
    let read = |(path, kind): (PathBuf, Kind)| -> Result<_> {
        check_utf8_name(&path)?;
        let at = root.join(&path);
        let entry = match kind {
            Kind::Folder => Some(SnapshotEntry::Directory),
            Kind::Link => Some(link_at(&at)?),
            Kind::File => unless_gone(contents::read(&at))
                .with_context(|| format!("Failed to read {}", at.display()))?
                .map(SnapshotEntry::file),
        };
        Ok(entry.map(|entry| (path, entry)))
    };
    let read = (standing.into_par_iter().map(read)).collect::<Result<Vec<_>>>()?;
    let whole = read.iter().all(Option::is_some);
    let mut entries = (read.into_iter().flatten()).collect::<PathMap<_>>();
    entries.extend(parts);
    Ok((ProjectSnapshot { entries }, whole))
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn a_name_that_is_not_utf8_is_refused_as_a_file_and_in_its_folder() {
    use std::os::unix::ffi::OsStringExt;
    let root = crate::tests::support::temp_dir("names-not-utf8");
    let file = PathBuf::from("src").join(std::ffi::OsString::from_vec(b"bad\xff.luau".to_vec()));
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join(&file), "return 1").unwrap();
    for scope in ["src".into(), file.clone()] {
        let refused = capture_snapshot(&root, &[scope]).err().unwrap().to_string();
        assert!(refused.contains("is not UTF-8"), "{refused}");
    }
    fs::remove_file(root.join(&file)).unwrap();
    capture_snapshot(&root, &[file]).unwrap();
}

/// Says which of the symbolic links at `links` lead to what is no part of the
/// project, so its text is not sent. An editor's lock leads nowhere.
pub(crate) fn link_message<'a>(
    root: &Path,
    links: impl Iterator<Item = &'a Path>,
) -> Option<String> {
    let mut links = links.filter_map(|link| link_refusal(&root.join(link)));
    let first = links.next()?;
    Some(match links.count() {
        0 => format!("{first}."),
        more => format!("{first}. Symlinks beside it: {more}."),
    })
}

/// Whether an instance of `class` that Studio has takes the default of the
/// property `name` where the files, which give it `properties`, leave that out.
pub(super) fn takes_default(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class: &str,
    name: &str,
    properties: &Map<String, Value>,
) -> bool {
    // The text of a script that data gave before is in its own file now.
    name != "ScriptGuid"
        && name != "Source"
        && crate::rbx::decode::property_has_serialized_form(database, class, name)
        && !reconciliation_property_is_derived(name)
        // A field the files may leave out without saying anything
        // (InputSinkEnabled, the newer Lighting fields) is never reset to a
        // default.
        && !crate::settings::equivalence::capture_may_omit(class, name)
        // Lighting states its clock through TimeOfDay; a reset of ClockTime is
        // answered with the same value and fails verification.
        && (class, name) != ("Lighting", "ClockTime")
        // A union's triangle count is the engine's; Studio refuses the write.
        && !(name == "TriangleCount" && crate::rbx::encode::is_solid_model_operation(class))
        // Studio packs the textures of a decal itself and takes no write of
        // that.
        && (name != crate::roblox::schema::TEXTURE_PACK_PROPERTY
            || crate::editor::native_roots::is_property(class, name))
        // Resets obey the same capability rules as writes. Engine-derived
        // fields (for example cooked mesh data after switching to Box) still
        // participate in the complete post-push verification.
        && !crate::editor::review::is_engine_managed_editor_property(class, name, database)
        && !properties.contains_key(name)
        && !crate::rbx::encode::states_other_content_uri(class, name, properties)
        // A store written with the legacy spelling still states the script's
        // enabled flag.
        && !(name == "Enabled" && properties.contains_key("Disabled"))
        // Of two that change each other the files may give one.
        && !changed_along(name).is_some_and(|other| {
            changed_along(other) == Some(name) && properties.contains_key(other)
        })
}

#[cfg(test)]
mod review_threshold_tests {
    use super::*;
    use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
    use crate::tests::support::bound_to as context;
    use std::thread;
    use tungstenite::{Message, WebSocket, protocol::Role};

    #[test]
    fn a_staged_push_reviews_against_the_authored_projects_threshold() {
        let root = crate::tests::support::temp_dir("staged-review-threshold");
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        let script = PathBuf::from("src/ServerScriptService/Main.server.luau");
        fs::create_dir_all(root.join("src/ServerScriptService")).unwrap();
        fs::write(root.join(&script), "return 1").unwrap();
        fs::create_dir_all(root.join(".renium")).unwrap();
        fs::write(
            root.join(".renium").join("config.json"),
            r#"{"schemaVersion":1,"liveSync":{"changesThreshold":0}}"#,
        )
        .unwrap();
        let studio = capture_snapshot(&root, &[PathBuf::from("src")]).unwrap();
        fs::write(root.join(&script), "return 2").unwrap();
        let merged = capture_snapshot(&root, &[PathBuf::from("src")]).unwrap();
        let plan = reconciliation_push_plan(&studio, &merged).unwrap();
        assert_eq!(plan.changed_paths, std::slice::from_ref(&script));
        let stage = ExportProjectStage::create(
            &root,
            &root.join("src"),
            &["ServerScriptService".to_string()],
        )
        .unwrap();
        apply_snapshot_paths(
            &stage.project_root,
            &plan.changed_paths.iter().cloned().collect(),
            &merged,
        )
        .unwrap();
        assert!(
            !stage
                .project_root
                .join(".renium")
                .join("config.json")
                .exists(),
            "the stage carries no place configuration"
        );
        let context = context(&root);
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("staged-review", 20));
        let reviews = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&reviews);
        let plugin = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "getLiveSourceBatch" => json!({
                        "rows": [{ "index": 0, "source": "return 1", "className": "Script" }]
                    }),
                    "getEditorMutationPackages" => json!({ "packages": [] }),
                    "getEditorServiceChangeGenerations" => json!({
                        "generations": { "ServerScriptService": 1 },
                        "hasPackageLinks": { "ServerScriptService": false },
                        "absentRoots": [[]],
                    }),
                    "requestEditorPushReview" => {
                        seen.lock().unwrap().push(request["params"].clone());
                        json!({ "required": true, "reviewId": "studio-1" })
                    }
                    "getEditorPushReviewDecision" => {
                        json!({ "decided": true, "decision": "skip" })
                    }
                    _ => json!({}),
                };
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if socket
                    .send(Message::Text(answer.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });
        let args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let skipped = push_staged_project(
            &context,
            &stage,
            &bridge,
            StagedPushRequest {
                plan,
                studio: &ProjectSnapshot::default(),
                prepared_documents: HashMap::new(),
                virtual_files: None,
                guard: None,
                args,
                expected_project: None,
                kept_stores: HashSet::new(),
                merged: None,
            },
        );
        let Err(skipped) = skipped else {
            panic!("a skipped review must not apply the staged push")
        };
        assert!(skipped.is::<SkippedPushReview>(), "{skipped:#}");
        assert!(
            format!("{skipped:#}").contains("skipped at the Studio review"),
            "{skipped:#}"
        );
        {
            let reviews = reviews.lock().unwrap();
            assert_eq!(reviews.len(), 1, "{reviews:?}");
            assert!(
                reviews[0]["changeCount"]
                    .as_u64()
                    .is_some_and(|count| count >= 1)
            );
            assert_eq!(
                reviews[0]["changesThreshold"],
                json!(0),
                "the authored place configuration decides the review: {}",
                reviews[0]
            );
        }
        drop(stage);
        drop(bridge);
        plugin.join().unwrap();
        let _ = fs::remove_dir_all(root);
    }

    /// What a push takes out of Studio, each row with a file as the last sync
    /// had it and as it is now.
    #[test]
    fn what_a_file_no_longer_gives_leaves_studio() -> Result<()> {
        let rows = [
            (
                "renium.project.jsonc/Lighting",
                r#"{"$attributes":{"Mood":"calm"},"$properties":{"ClockTime":3,"FogEnd":9}}"#,
                Some(r#"{"$properties":{"FogEnd":9}}"#),
                r#"Lighting -@Mood; Lighting TimeOfDay="14:00:00""#,
            ),
            (
                "src/shared/init.meta.json",
                r#"{"attributes":{"A":1,"B":2},"tags":["T"]}"#,
                Some(r#"{"attributes":{"A":1}}"#),
                "Shared -Tags -@B",
            ),
            (
                "src/shared/Main.meta.json",
                r#"{"attributes":{"A":1}}"#,
                None,
                "Main -@A",
            ),
            ("src/shared/Note.txt", "a", None, "delete Note"),
            ("src/shared/New/Data.json", "[1]", None, "delete New"),
            ("src/shared/New/Data.json", "", Some("[1]"), ""),
            (
                "src/shared/Kit.model.json",
                r#"{"className":"Folder","children":[{"name":"A","className":"Folder"},{"name":"B","className":"Part","properties":{"Transparency":1}}]}"#,
                Some(r#"{"className":"Folder","children":[{"name":"B","className":"Part"}]}"#),
                "delete A; B -Transparency",
            ),
        ];
        for (path, before, now, expected) in rows {
            let root = crate::tests::support::temp_dir("described-file-changes");
            let _cleanup = crate::system::files::OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            fs::create_dir_all(config::remembered_files(&root))?;
            fs::create_dir_all(root.join("src/shared"))?;
            fs::write(root.join("src/shared/Main.luau"), "return 1")?;
            fs::write(
                root.join("renium.project.jsonc"),
                r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}},"syncRules":[
                    {"pattern":"**/*.txt","suffix":".txt","use":"txt"},{"pattern":"**/*.json","suffix":".json","use":"json"},
                    {"pattern":"**/*.model.json","suffix":".model.json","use":"model-json"}]}"#,
            )?;
            let described = HashSet::from([PathBuf::from(path)]);
            let with = |text: Option<&str>| ProjectSnapshot {
                entries: (text.iter())
                    .map(|text| (path.into(), SnapshotEntry::file(text.as_bytes().to_vec())))
                    .collect(),
            };
            apply_snapshot_paths(&root, &described, &with(now))?;
            let context = context(&root);
            let services = services_for_snapshot_paths(&context, &described);
            let source = Path::new("src");
            let stage = ExportProjectStage::create(&root, source, &services)?;
            let before = Some(before).filter(|before| !before.is_empty());
            let held = with(before);
            let files = (&described, &described);
            let plan = described_changes(&context, (&stage, source), &held, files)?;
            // The same once the last push sent the files as they were.
            apply_snapshot_paths(&root, &described, &held)?;
            let _ = fs::remove_dir(root.join("src/shared/New"));
            let sent = ExportProjectStage::create(&root, source, &services)?;
            config::services_to_send((&sent.project_root, &root), &services, &[])?;
            let folders = (stage.project_root.as_path(), root.as_path());
            let known = last_sent(&stage, folders, &held, files, &services)?;
            let left = known.with_context(|| format!("{path} composes its service again"))?;
            let again = services_as_held(&stage, folders, &held, files, &services)?;
            for service in &services {
                let rows = |documents: &HashMap<String, SettingsBytecode>| {
                    (documents.get(service)).map(|it| format!("{:?}", it.instances))
                };
                assert!(rows(&left) == rows(&again), "{path}");
            }
            if before.is_none() {
                let new = |place: &EditorInstancePath| place.path_segments.contains(&"New".into());
                assert!(!plan.previous_paths.values().any(new));
            }
            let deleted = (plan
                .instance_deletes
                .iter()
                .flat_map(|change| &change.instances))
            .map(|gone| format!("delete {}", gone.path_segments.last().unwrap()));
            let changed = (plan
                .property_removals
                .iter()
                .chain(&plan.extra_property_changes))
            .map(|change| {
                let mut said = change.path_segments.last().unwrap().clone();
                for name in &change.reset_properties {
                    said.push_str(&format!(" -{name}"));
                }
                for name in &change.deleted_attributes {
                    said.push_str(&format!(" -@{name}"));
                }
                for (name, value) in &change.properties {
                    said.push_str(&format!(" {name}={value}"));
                }
                said
            });
            let said = deleted.chain(changed).collect::<Vec<_>>().join("; ");
            assert_eq!(said, expected, "{path}");
            let mut recreated = HashMap::<_, HashSet<_>>::new();
            for (service, id) in plan.previous_paths.keys().cloned() {
                recreated.entry(service).or_default().insert(id);
            }
            let mut created = ReconcilePushPlan {
                recreated_instances: recreated.into(),
                ..ReconcilePushPlan::default()
            };
            created.add(plan);
            assert!(created.previous_paths.is_empty(), "{path}");
        }
        Ok(())
    }

    /// The plugin cannot write the geometry of a union, and a push can only
    /// import one anew that stands below another instance of its service.
    #[test]
    fn a_union_of_another_shape_is_made_anew_where_it_can_be() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let text = |value: &str| json!({"_type": "BinaryString", "base64": value});
        for (class, geometry, parent, is_new) in [
            ("UnionOperation", "MeshData2", 1, true),
            ("NegateOperation", "ChildData2", 1, true),
            ("UnionOperation", "MeshData2", 0, false),
            ("MeshPart", "AeroMeshData", 1, false),
        ] {
            let side = |shape: &str, shown: f64| {
                let mut row = settings_instance("solid", "Solid", class, Some(parent));
                row.properties.insert(geometry.into(), text(shape));
                row.properties.insert("Transparency".into(), json!(shown));
                settings_document(vec![
                    settings_instance("root", "Workspace", "Workspace", None),
                    settings_instance("kit", "Kit", "Folder", Some(0)),
                    row,
                ])
            };
            let mut plan = ReconcilePushPlan::default();
            let path = Path::new("instances/Workspace.renium");
            let sides = [side("AAAA", 0.5), side("BBBB", 0.25)];
            append_settings_push_plan(path, &sides[0], &sides[1], &mut plan)?;
            let what = format!("{class} below {parent}");
            assert_eq!(plan.target_settings_ids, ["Workspace/solid"], "{what}");
            let recreated = plan.recreated_settings_ids.contains("solid");
            assert_eq!(recreated, is_new, "{what}");
        }
        Ok(())
    }

    /// A push names what went along with the folder it stands in by where Studio
    /// still has it, and nothing else.
    #[test]
    fn what_goes_along_with_its_folder_is_named_by_its_old_place() {
        use crate::tests::support::{settings_document, settings_instance};
        let store = |name: &str, above: usize| {
            settings_document(vec![
                settings_instance("root", "Workspace", "Workspace", None),
                settings_instance("still", "Still", "Folder", Some(0)),
                settings_instance("beside", "Beside", "Folder", Some(1)),
                settings_instance("moved", name, "Folder", Some(above)),
                settings_instance("inside", "Inside", "Folder", Some(3)),
            ])
        };
        let held = store("Old", 0);
        for (name, above, is_told) in [("Old", 0, false), ("New", 0, true), ("Old", 1, true)] {
            let mut plan = ReconcilePushPlan::default();
            append_places_moved_along("Workspace", &store(name, above), &held, &mut plan);
            let told = (plan.previous_paths.iter())
                .map(|((_, id), place)| (id.as_str(), place.path_segments.join("/")));
            let inside = is_told.then(|| ("inside", "Workspace/Old/Inside".to_string()));
            assert_eq!(
                told.collect::<Vec<_>>(),
                Vec::from_iter(inside),
                "{name} {above}"
            );
        }
    }

    /// What the last push sent is not what Studio has where that lacks something of
    /// it, and not what the files had where a folder is new.
    #[test]
    fn the_last_push_tells_what_was_there_only_where_all_of_it_stands() -> Result<()> {
        use config::UnheldKind::{Absent, Gone};
        let root = crate::tests::support::temp_dir("last-push-stands");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(config::remembered_files(&root))?;
        fs::create_dir_all(root.join("src/shared/Kept"))?;
        fs::write(root.join("src/shared/Main.luau"), "return 1")?;
        fs::write(root.join("src/shared/Note.txt"), "a")?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )?;
        let services = ["ReplicatedStorage".to_string()];
        let create = || ExportProjectStage::create(&root, Path::new("src"), &services);
        config::services_to_send((&create()?.project_root, &root), &services, &[])?;
        let held = capture_snapshot(&root, &["src".into()])?;
        fs::write(root.join("src/shared/Note.txt"), "b")?;
        let described = HashSet::from([PathBuf::from("src/shared/Note.txt")]);
        let is_known = |lacks, new: Option<&str>| -> Result<bool> {
            let stage = create()?;
            if let Some(kind) = lacks {
                stage.note_unheld(kind, "src/shared/Gone");
            }
            let mut changed = described.clone();
            if let Some(new) = new {
                fs::create_dir_all(root.join(new))?;
                fs::create_dir_all(stage.project_root.join(new))?;
                changed.insert(new.into());
            }
            let folders = (stage.project_root.as_path(), root.as_path());
            let files = (&described, &changed);
            Ok(last_sent(&stage, folders, &held, files, &services)?.is_some())
        };
        assert!(is_known(None, None)?);
        assert!(!is_known(Some(Gone), None)?);
        assert!(!is_known(Some(Absent), None)?);
        assert!(!is_known(None, Some("src/shared/New"))?);
        Ok(())
    }

    /// Only the files that describe instances are taken back to what they were to
    /// tell what these change: what a store holds now is no change of theirs.
    #[test]
    fn a_described_file_tells_nothing_of_what_changed_beside_it() -> Result<()> {
        const SERVICE: &str = "ReplicatedStorage";
        let root = crate::tests::support::temp_dir("described-beside");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(config::remembered_files(&root))?;
        fs::create_dir_all(root.join("src/shared"))?;
        fs::create_dir_all(root.join("instances"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )?;
        fs::write(root.join("src/shared/Main.luau"), "return 1")?;
        let services = [SERVICE.to_string()];
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let note = PathBuf::from("src/shared/Note.txt");
        let mut made = config::composed_services(&root, &services, &[])?[SERVICE].clone();
        let mut write = |value: u8| -> Result<()> {
            let row = made.instances.iter_mut().find(|row| row.name == "Main");
            let attributes = &mut row.context("No Main")?.attributes;
            attributes.insert("N".into(), json!(value));
            made.write_file(&root.join(&store))?;
            Ok(fs::write(root.join(&note), value.to_string())?)
        };
        write(1)?;
        let held = capture_snapshot(&root, &["src".into(), "instances".into()])?;
        write(2)?;
        let described = HashSet::from([note]);
        let changed = described.iter().cloned().chain([store]).collect();
        let stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
        let folders = (stage.project_root.as_path(), root.as_path());
        let was = services_as_held(&stage, folders, &held, (&described, &changed), &services)?;
        let value = |name: &str| {
            let rows = was[SERVICE].instances.iter();
            let row = rows.clone().find(|row| row.name == name);
            row.and_then(|row| {
                row.attributes
                    .get("N")
                    .or(row.properties.get("Value"))
                    .cloned()
            })
        };
        assert_eq!(
            [value("Note"), value("Main")],
            [Some(json!("1")), Some(json!(2))]
        );
        Ok(())
    }

    /// A folder without files is an instance where the project maps it alone.
    #[test]
    fn an_empty_folder_that_is_mapped_is_sent() -> Result<()> {
        let root = crate::tests::support::temp_dir("mapped-empty-folders");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        for folder in [
            "box",
            "shared/Sub/Deep",
            "shared/Kit",
            "shared/Kept",
            "docs",
        ] {
            fs::create_dir_all(root.join(folder))?;
        }
        fs::write(root.join("shared/Kit/A.luau"), "return 1")?;
        fs::write(root.join("shared/Kept/.gitkeep"), "")?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Box":{"$path":"box"},"Shared":{"$path":"shared"}}}}"#,
        )?;
        let paths = ["box", "shared", "docs"].map(PathBuf::from);
        let files = capture_snapshot(&root, &paths)?;
        let paths = files.entries.keys().cloned().collect::<HashSet<_>>();
        let new = |studio: &ProjectSnapshot| -> Result<Vec<PathBuf>> {
            let mut new = empty_folders_apart(&root, &paths, (&files, studio))?;
            new.sort();
            Ok(new)
        };
        let sent = ["box", "shared/Kept", "shared/Sub", "shared/Sub/Deep"].map(PathBuf::from);
        assert_eq!(new(&ProjectSnapshot::default())?, sent);
        assert!(new(&files)?.is_empty());
        // One that is gone is told too, but not the mapped folder itself.
        fs::remove_dir_all(root.join("shared/Sub"))?;
        fs::remove_dir(root.join("box"))?;
        let left = capture_snapshot(&root, &[PathBuf::from("shared")])?;
        let mut gone = empty_folders_apart(&root, &paths, (&left, &files))?;
        gone.sort();
        assert_eq!(gone, sent[2..]);
        Ok(())
    }

    /// What a push of new files says of the instances around them, each row
    /// with the files, and with those that this makes and that were there.
    #[test]
    fn new_files_make_their_instances_alone() -> Result<()> {
        let meta = r#"{"properties":{"RunContext":"Client"},"attributes":{"A":1}}"#;
        type Row<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str], &'a [&'a str]);
        let attribute = r#"{"attributes":{"A":1}}"#;
        let rows: [Row; 7] = [
            (
                &[
                    ("Odd.luau", "return 1"),
                    ("Odd/In.luau", "return 1"),
                    ("Odd.txt", "a"),
                ],
                &["Odd:ModuleScript", "Odd:Folder", "Odd:StringValue", "In"],
                &["Kit", "Sub"],
            ),
            (
                &[
                    ("Odd.luau", "return 1"),
                    ("Odd.client.luau", "--1"),
                    ("Odd.meta.json", attribute),
                ],
                &["Odd:ModuleScript", "Odd:LocalScript"],
                &["Kit", "Sub"],
            ),
            (
                &[("Kit.json", "[1]"), ("Kit.server.luau", "--1")],
                &["Kit:ModuleScript:0", "Kit:Script"],
                &["Kit:ModuleScript:1", "Sub"],
            ),
            (
                &[("Fresh.server.luau", "--1"), ("Fresh.meta.json", meta)],
                &["Fresh"],
                &[],
            ),
            (&[("Kit/Data.json", "[1]")], &["Data"], &["Kit", "Sub"]),
            (
                &[
                    ("Kit/Fresh.luau", "return 1"),
                    ("Kit/Fresh.meta.json", meta),
                ],
                &["Fresh"],
                &["Kit", "Sub"],
            ),
            (
                &[("New/A.luau", "return 1"), ("New/Deep/Data.json", "[1]")],
                &["New", "A", "Deep", "Data"],
                &["Kit"],
            ),
        ];
        for (files, made, there) in rows {
            let root = crate::tests::support::temp_dir("new-files-described");
            let _cleanup = crate::system::files::OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            let put = |path: &str, text: &str| -> Result<()> {
                let path = root.join("src/shared").join(path);
                fs::create_dir_all(path.parent().context("A file has a folder")?)?;
                Ok(fs::write(path, text)?)
            };
            fs::create_dir_all(config::remembered_files(&root))?;
            put("Kit/init.luau", "return 1")?;
            put("Kit/Sub.luau", "return 1")?;
            fs::write(
                root.join("default.project.json"),
                r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
            )?;
            let context = context(&root);
            let services = vec!["ReplicatedStorage".to_string()];
            let source = Path::new("src");
            for sent_before in [false, true] {
                if sent_before {
                    for (path, _) in files {
                        fs::remove_file(root.join("src/shared").join(path))?;
                    }
                    for folder in ["New", "Odd"] {
                        let _ = fs::remove_dir_all(root.join("src/shared").join(folder));
                    }
                    let sent = ExportProjectStage::create(&root, source, &services)?;
                    config::services_to_send((&sent.project_root, &root), &services, &[])?;
                }
                files.iter().try_for_each(|(path, text)| put(path, text))?;
                let changed = files
                    .iter()
                    .map(|(path, _)| Path::new("src/shared").join(path));
                let changed = changed.collect::<HashSet<_>>();
                let described = described_paths(&root, &changed)?;
                let stage = ExportProjectStage::create(&root, source, &services)?;
                let held = ProjectSnapshot::default();
                let folders = (stage.project_root.as_path(), root.as_path());
                let known = last_sent(&stage, folders, &held, (&described, &changed), &services)?;
                assert!(known.is_some() || !sent_before, "{made:?}");
                let files = (&described, &changed);
                let plan = described_changes(&context, (&stage, source), &held, files)?;
                let rows = config::services_to_send(folders, &services, &[])?;
                let rows = &rows["ReplicatedStorage"].instances;
                // An instance by its name, class and how many it holds.
                let is_made = |name: &str| {
                    let held = |at| rows.iter().filter(move |row| row.parent_index == Some(at));
                    let row = rows.iter().enumerate().find(|(at, row)| {
                        let (own, class, held) = (&row.name, &row.class_name, held(*at).count());
                        [
                            own.clone(),
                            format!("{own}:{class}"),
                            format!("{own}:{class}:{held}"),
                        ]
                        .iter()
                        .any(|told| told == name)
                    });
                    let row = row.map(|(_, row)| row);
                    row.map(|row| {
                        let service = "ReplicatedStorage".to_string();
                        (plan.target_settings_ids)
                            .contains(&format!("{service}/{}", row.settings_id))
                            && !(plan.previous_paths)
                                .contains_key(&(service, row.settings_id.clone()))
                    })
                };
                for name in made {
                    assert_eq!(is_made(name), Some(true), "{name}, {sent_before}");
                }
                let before = plan.previous_paths.values();
                let mut before = before.filter_map(|place| place.path_segments.last());
                assert!(
                    !before.any(|name| made.contains(&name.as_str())),
                    "{made:?}"
                );
                for name in there {
                    assert_eq!(is_made(name), Some(false), "{name}, {sent_before}");
                }
            }
        }
        Ok(())
    }

    /// The first push of a project, each row with what it maps, its files and
    /// the instances that Studio is to get.
    #[test]
    fn a_first_push_makes_every_mapped_folder() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        const SERVICE: &str = "ReplicatedStorage";
        let rows: [(&str, &[&str], &[&str]); 9] = [
            (
                r#"{"Empty":{"$path":"src/empty"}}"#,
                &["src/empty/.gitkeep"],
                &["Empty"],
            ),
            (
                r#"{"Empty":{"$path":"src/empty"}}"#,
                &["src/empty/"],
                &["Empty"],
            ),
            (
                r#"{"Empty":{"$path":"src/empty"}}"#,
                &["src/empty/below/README.md"],
                &["Empty", "Empty.below"],
            ),
            (
                r#"{"Kit":{"$className":"Folder","Bare":{"$className":"Folder"}}}"#,
                &[],
                &["Kit", "Kit.Bare"],
            ),
            (
                r#"{"Kit":{"$className":"Folder","Inner":{"$path":"src/inner"}}}"#,
                &["src/inner/.gitkeep"],
                &["Kit", "Kit.Inner"],
            ),
            (
                r#"{"Kit":{"$className":"Folder","Inner":{"$path":"src/inner"}}}"#,
                &["src/inner/Main.luau", "src/inner/README.md"],
                &["Kit", "Kit.Inner", "Kit.Inner.Main"],
            ),
            (
                r#"{"Kit":{"Inner":{"$path":"src/inner"}}}"#,
                &["src/inner/.gitkeep"],
                &["Kit", "Kit.Inner"],
            ),
            (
                r#"{"Kit":{"$className":"Folder","$path":"src/kit"}}"#,
                &["src/kit/.gitkeep"],
                &["Kit"],
            ),
            (
                r#"{"Shared":{"$path":"src/shared"},"Empty":{"$path":"src/empty"},"Kit":{"$className":"Folder","Inner":{"$path":"src/inner"},"Bare":{"$className":"Folder"}}}"#,
                &[
                    "src/shared/Main.luau",
                    "src/empty/.gitkeep",
                    "src/inner/.gitkeep",
                ],
                &[
                    "Empty",
                    "Kit",
                    "Kit.Bare",
                    "Kit.Inner",
                    "Shared",
                    "Shared.Main",
                ],
            ),
        ];
        let services = [SERVICE.to_string()];
        let source = Path::new("src");
        for (tree, files, expected) in rows {
            // Studio can have lost again what the last push gave it.
            for (replace, is_lost) in [(false, false), (true, false), (false, true)] {
                let case = format!("{tree} {files:?} {replace} {is_lost}");
                let root = crate::tests::support::temp_dir("first-push-folders");
                let _cleanup = crate::system::files::OnDrop::new(|| {
                    let _ = fs::remove_dir_all(&root);
                });
                fs::create_dir_all(root.join("src"))?;
                fs::create_dir_all(config::remembered_files(&root))?;
                for file in files {
                    let path = root.join(file);
                    if file.ends_with('/') {
                        fs::create_dir_all(path)?;
                        continue;
                    }
                    fs::create_dir_all(path.parent().unwrap())?;
                    fs::write(path, "return 1")?;
                }
                fs::write(
                    root.join("renium.project.jsonc"),
                    format!(r#"{{"schemaVersion":1,"tree":{{"{SERVICE}":{tree}}}}}"#),
                )?;
                if is_lost {
                    let sent = ExportProjectStage::create(&root, source, &services)?;
                    config::services_to_send((&sent.project_root, &root), &services, &[])?;
                }
                let mut stage = ExportProjectStage::create(&root, source, &services)?;
                let captured = stage.import_project_root.join(SERVICE);
                fs::remove_dir_all(&captured)?;
                fs::create_dir_all(&captured)?;
                let alone = settings_instance(SERVICE, SERVICE, SERVICE, None);
                settings_document(vec![alone])
                    .write_file(&crate::system::files::service_settings_path(&captured))?;
                stage.last_sync = Some(crate::snapshot::export::SyncedFiles::default());
                stage.finish_projection(false)?;
                let project = capture_snapshot(&root, stage.publish_paths())?;
                let mut studio = capture_snapshot(&stage.project_root, stage.publish_paths())?;
                stage.settle_unheld(&mut studio, (!replace).then_some(&project))?;
                let mut differences = snapshot_differences(&project, &studio)?;
                differences.retain(|path| !only_a_folder(&project, &studio, path));
                let mut plan = reconciliation_push_plan_for_paths_with_prepared_settings(
                    &studio,
                    &project,
                    &differences,
                    &HashMap::new(),
                    false,
                    replace,
                )?;
                (plan.changed_paths).extend(stage.lacked_folders(&studio, &project)?);
                let sent = (differences, &*plan.changed_paths);
                super::super::push_flow::stage_sent_paths(&stage, sent, &project, true)?;
                append_described_changes(&context(&root), (&stage, source), &studio, &mut plan)?;
                let mut given = config::composed_services(&stage.project_root, &services, &[])?;
                let given = given.remove(SERVICE).context("The service is not given")?;
                let named = |mut index: usize| {
                    let mut names = Vec::new();
                    while let Some(parent) = given.instances[index].parent_index {
                        names.push(&*given.instances[index].name);
                        index = parent;
                    }
                    names.reverse();
                    names.join(".")
                };
                let sent = |index: &usize| {
                    let target = format!("{SERVICE}/{}", given.instances[*index].settings_id);
                    plan.target_settings_ids.contains(&target)
                };
                let scripts = (plan.changed_paths.iter()).filter(|path| is_source_path(path));
                let mut made = (0..given.instances.len())
                    .filter(sent)
                    .map(named)
                    .collect::<BTreeSet<_>>();
                for script in scripts {
                    let folder = script.parent().and_then(Path::file_name).unwrap();
                    let inside = (0..given.instances.len())
                        .map(named)
                        .find(|name| name.to_lowercase().ends_with(folder.to_str().unwrap()))
                        .context("The script's folder is not given")?;
                    made.insert(format!("{inside}.Main"));
                    made.insert(inside);
                }
                assert_eq!(made.iter().collect::<Vec<_>>(), expected, "{case}");
                let known = plan
                    .previous_paths
                    .values()
                    .map(|place| &place.path_segments);
                let known = known.collect::<Vec<_>>();
                assert!(
                    known.iter().all(|place| **place == [SERVICE]),
                    "{case}: {known:?}"
                );
                let other = (plan.changed_paths.iter()).find(|path| {
                    !is_source_path(path) && !crate::snapshot::export::is_store_path(path)
                });
                assert!(replace || other.is_none(), "{case}: {other:?}");
            }
        }
        Ok(())
    }

    /// The context a `.meta.json` gives a script stands over the one its file's
    /// name tells, which a push would send with the script.
    #[test]
    fn a_metadata_file_tells_the_context_of_its_script() -> Result<()> {
        let root = crate::tests::support::temp_dir("context-of-metadata");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(root.join("src/shared"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )?;
        for script in ["Told", "Plain"] {
            fs::write(root.join(format!("src/shared/{script}.server.luau")), "--1")?;
        }
        let metadata = root.join("src/shared/Told.meta.json");
        fs::write(&metadata, r#"{"properties":{"RunContext":"Client"}}"#)?;
        let contexts = || -> Result<[Option<String>; 2]> {
            let loaded = config::load_project(None, Some(&root))?;
            let stage = config::stage_pushed(&loaded, &root, || Ok(None))?;
            let of = |script: &str| {
                let script = format!("ReplicatedStorage/Shared/{script}.server.luau");
                let script = stage.root().join(script);
                let service = "ReplicatedStorage";
                // As the push names the folder of the services.
                let folder = stage.root().join(".");
                crate::editor::paths::infer_editor_source_path_spec(&folder, service, &script)
                    .and_then(|spec| spec.run_context)
            };
            Ok([of("Told"), of("Plain")])
        };
        let legacy = || Some("Legacy".to_string());
        assert_eq!(contexts()?, [None, legacy()]);
        fs::remove_file(metadata)?;
        assert_eq!(contexts()?, [legacy(), legacy()]);
        Ok(())
    }

    /// A folder that held nothing goes from Studio once the files lost it.
    #[test]
    fn an_empty_folder_that_is_gone_is_deleted() -> Result<()> {
        let root = crate::tests::support::temp_dir("gone-empty-folder");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(config::remembered_files(&root))?;
        fs::create_dir_all(root.join("src/shared/Empty/Deep"))?;
        fs::write(root.join("src/shared/A.luau"), "return 1")?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )?;
        let paths = [PathBuf::from("src/shared")];
        let held = capture_snapshot(&root, &paths)?;
        fs::remove_dir_all(root.join("src/shared/Empty"))?;
        let (source, services) = (Path::new("src"), ["ReplicatedStorage".to_string()]);
        let stage = ExportProjectStage::create(&root, source, &services)?;
        let files = capture_snapshot(&root, &paths)?;
        let known = held.entries.keys().cloned().collect();
        let mut plan = ReconcilePushPlan {
            changed_paths: empty_folders_apart(&root, &known, (&files, &held))?,
            ..Default::default()
        };
        append_described_changes(&context(&root), (&stage, source), &held, &mut plan)?;
        let deleted = plan.instance_deletes.iter().flat_map(|it| &it.instances);
        let mut names = deleted.filter_map(|it| it.path_segments.last());
        assert!(names.any(|name| name == "Empty"));
        assert!(names.all(|name| name == "Deep"));
        assert!(!stage.project_root.join("src/shared/Empty").exists());
        Ok(())
    }

    /// What a data file made goes with it, whatever else has its name.
    #[test]
    fn data_files_go_from_beside_others_of_their_name() -> Result<()> {
        let files = [
            ("X.luau", "return 1"),
            ("X/In.luau", "return 1"),
            ("X.txt", "a"),
        ];
        for gone in [&files[2..], &files[1..], &files[..2], &files[..]] {
            let root = crate::tests::support::temp_dir("gone-data-files");
            let _cleanup = crate::system::files::OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            fs::create_dir_all(config::remembered_files(&root))?;
            let folder = root.join("src/shared");
            fs::create_dir_all(folder.join("X"))?;
            fs::write(folder.join("A.luau"), "return 1")?;
            for (path, text) in files {
                fs::write(folder.join(path), text)?;
            }
            fs::write(
                root.join("default.project.json"),
                r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
            )?;
            let held = capture_snapshot(&root, &[PathBuf::from("src/shared")])?;
            let (source, services) = (Path::new("src"), ["ReplicatedStorage".to_string()]);
            // The store that Studio's state left has the scripts, too.
            let made = config::composed_services(&root, &services, &[])?;
            let mut store = made["ReplicatedStorage"].clone();
            store
                .instances
                .retain(|row| row.class_name != "StringValue");
            let stores = root.join("instances");
            fs::create_dir_all(&stores)?;
            store.write_file(&stores.join("ReplicatedStorage.renium"))?;
            let sent = ExportProjectStage::create(&root, source, &services)?;
            config::services_to_send((&sent.project_root, &root), &services, &[])?;
            for (path, _) in gone {
                fs::remove_file(folder.join(path))?;
            }
            let _ = fs::remove_dir(folder.join("X"));
            let stage = ExportProjectStage::create(&root, source, &services)?;
            let paths = gone
                .iter()
                .map(|(path, _)| Path::new("src/shared").join(path));
            let mut plan = ReconcilePushPlan {
                changed_paths: paths.collect(),
                ..Default::default()
            };
            append_described_changes(&context(&root), (&stage, source), &held, &mut plan)?;
            let deleted = plan.instance_deletes.iter().flat_map(|it| &it.instances);
            let mut classes = deleted.map(|row| row.class_name.as_str());
            let is_gone = gone.contains(&files[2]);
            assert_eq!(
                classes.any(|class| class == "StringValue"),
                is_gone,
                "{gone:?}"
            );
        }
        Ok(())
    }

    /// The stage of a push holds Studio's folders: those the project no longer
    /// has are no instances of their own once their scripts are gone.
    #[test]
    fn a_folder_goes_from_the_stage_with_its_last_script() -> Result<()> {
        let root = crate::tests::support::temp_dir("emptied-stage-folders");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(root.join("src/shared/Kept"))?;
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )?;
        let services = ["ReplicatedStorage".to_string()];
        let stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
        for folder in ["Kept", "Gone/Deep", "Studios"] {
            fs::create_dir_all(stage.project_root.join("src/shared").join(folder))?;
        }
        let own = stage.project_root.join("src/shared/Studios/Own.luau");
        fs::write(own, "return 1")?;
        let studio = capture_snapshot(&stage.project_root, &[PathBuf::from("src/shared")])?;
        remove_emptied_folders(&root, &stage, &studio)?;
        let made = config::composed_services(&stage.project_root, &services, &[])?;
        let names = made["ReplicatedStorage"].instances.iter().skip(1);
        let mut names = names.map(|row| row.name.as_str()).collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(names, ["Kept", "Own", "Shared", "Studios"]);
        Ok(())
    }

    #[test]
    fn snapshot_matches_disk_handles_nested_roots_without_hiding_missing_files() -> Result<()> {
        let root = crate::tests::support::temp_dir("nested-snapshot-matches-disk");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(root.join("src/Workspace"))?;
        fs::create_dir_all(root.join("src/ServerStorage"))?;
        fs::write(root.join("src/Workspace/a.luau"), "return 1")?;
        fs::write(root.join("src/ServerStorage/b.luau"), "return 2")?;
        let expected = capture_snapshot(&root, &[PathBuf::from("src")])?;
        fs::remove_dir_all(root.join("src/ServerStorage"))?;
        assert!(
            !snapshot_matches_disk(
                &root,
                &[PathBuf::from("src"), PathBuf::from("src/Workspace")],
                &expected,
            )?,
            "nested roots must not double-count entries and hide missing files"
        );
        Ok(())
    }

    #[test]
    fn bootstrap_retained_container_strips_unchanged_unreadable_defaults_only() -> Result<()> {
        let mut desired_props = Map::new();
        desired_props.insert("Gravity".to_string(), json!(120.0));
        desired_props.insert(
            "PrimalPhysicsSolver".to_string(),
            json!({"_type": "EnumItem", "enumType": "Enum.PrimalPhysicsSolver", "name": "Default", "value": 0}),
        );
        desired_props.insert(
            "StreamingIntegrityMode".to_string(),
            json!({"_type": "EnumItem", "enumType": "Enum.StreamingIntegrityMode", "name": "MinimumRadiusPause", "value": 2}),
        );
        let desired = SettingsBytecode {
            version: 1,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "ws-root".to_string(),
                name: "Workspace".to_string(),
                class_name: "Workspace".to_string(),
                parent_index: None,
                properties: desired_props.clone(),
                attributes: Map::new(),
            }],
        };
        let observed = SettingsBytecode {
            version: 1,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "ws-root".to_string(),
                name: "Workspace".to_string(),
                class_name: "Workspace".to_string(),
                parent_index: None,
                properties: Map::from_iter([("Gravity".to_string(), json!(196.2))]),
                attributes: Map::new(),
            }],
        };
        let mut plan = ReconcilePushPlan {
            initial_native_services: HashSet::from(["Workspace".to_string()]),
            ..Default::default()
        };
        append_aligned_settings_push_plan(
            Path::new("instances/Workspace.renium"),
            &desired,
            &observed,
            &mut plan,
        )?;
        let mut changes = crate::editor::types::EditorChangeSet {
            property_changes: vec![crate::editor::types::EditorPropertyChange {
                service: "Workspace".to_string(),
                settings_id: Some("ws-root".to_string()),
                class_name: "Workspace".to_string(),
                properties: desired_props,
                ..Default::default()
            }],
            unchanged_native_root_properties: plan.unchanged_native_root_properties,
            ..Default::default()
        };
        changes.strip_unchanged_native_root_properties();
        let remaining = &changes.property_changes[0].properties;
        assert!(!remaining.contains_key("PrimalPhysicsSolver"));
        assert!(remaining.contains_key("StreamingIntegrityMode"));
        assert!(remaining.contains_key("Gravity"));
        Ok(())
    }
}
