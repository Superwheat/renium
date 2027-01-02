use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::app::build::{
    GIT_HASH as BUILD_GIT_HASH, TIMESTAMP_UNIX as BUILD_TIMESTAMP_UNIX, VERSION as BUILD_VERSION,
};
use crate::app::output::{compact_text_output, log_global, print_json_result};
use crate::app::timing::{
    elapsed_ms, log_timing_ms, quiet_timings, set_quiet_timings, verbose_timing_logs,
};
use crate::automation::reconcile::history;
use crate::automation::reconcile::{
    HeldAtPull, HeldBack, KeptOrder, KnownUnkept, LastSync, LeftStores, PlacesTaken,
    ProjectSnapshot, PulledEdits, PulledStore, ScopeSet, SnapshotEntry, Stood, StoresApart, Unkept,
    UnkeptValues, apply_snapshot_paths, capture_snapshot, entry_publish_state, keep_order,
    kept_order, last_synced_files, last_synced_store, lost_digests, name_moved_as_last,
    places_in_files, pulled_edits, script_folders, stay_together, stores_beside_put_back,
    stores_with_removed, sync_services,
};
use crate::automation::{op, presence::OPENS_STUDIO};
use crate::bytecode::acquire_settings_file_locks;
use crate::bytecode::references::PlacedStores;
use crate::cli::PullArgs;
use crate::daemon::daemon_control_request;
use crate::editor::types::StoreWrite;
use crate::project::config;
use crate::project::git_filter;
use crate::project::layout::apply_configured_project_layout;
use crate::project::package_links::{PullLinkRestore, StudioOverrides};
use crate::project::sourcemap::{generate_project_sourcemap, is_left_to_rojo};
use crate::project::storage::{store_key, store_service_name};
use crate::project::structural::{
    MovedReference, NamedById, is_to_moved, moved_references_between_documents,
    rewrite_moved_references, store_paths,
};
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::bytecode::captured::{UNIQUE_ID, keep_unread};
use crate::settings::bytecode::property_edit::root_values;
use crate::settings::bytecode::{SettingsBytecode, encode_settings_bytecode, holds_any_string_set};
use crate::settings::equivalence::{SettingsAlignment, align_settings_bytes_to_reference};
use crate::snapshot::import::{
    DirectImportDispatcher, DirectImportRoots, SourcemapWriter, build_service_state_from_instances,
    direct_import_export_order, normalize_class_defaults, parse_services,
    resolve_direct_import_workers,
};
use crate::snapshot::types::{
    ExportedSnapshotParts, ServiceExecutionSpan, ServiceExportOutput, ServiceState,
};
use crate::studio::bridge::{
    BridgeChunk, BridgeInfoPayload, BridgeServer, BridgeTarget, ChunkFetchMetrics,
    MAX_BRIDGE_CHUNK_BYTES, MAX_BRIDGE_REASSEMBLY_BYTES,
};
use crate::studio::native::editor::{EditorBinaryExportFinishGuard, editor_binary_export_parts};
use crate::system::LockRecover;
use crate::system::contents::{self, FileBytes};
use crate::system::files::{
    EXPORT_STAGE_PREFIX, OnDrop, copy_root, create_unique_directory, exact_path_key, exchange,
    is_service_settings_file_name, make_folder, reach, read_file_if_present,
    resolve_existing_project_root, retry_denied, sanitize_name, sha256_hex, unless_gone,
    write_bytes_if_changed, written_place,
};
use crate::system::listing::{Kind, Listing, list_again, standing_at};
use crate::system::path_map::{PathMap, in_order};

pub(crate) const BRIDGE_PROTOCOL_VERSION: &str = "compact-v5";
const BRIDGE_CODEC_VERSION_SCHEMA9: &str = "compact-v5-schema-9";
const BRIDGE_CODEC_VERSION_SCHEMA8: &str = "compact-v5-schema-8";
const BRIDGE_CODEC_VERSION: &str = BRIDGE_CODEC_VERSION_SCHEMA9;
const SUPPORTED_BRIDGE_CODEC_VERSIONS: [&str; 2] =
    [BRIDGE_CODEC_VERSION, BRIDGE_CODEC_VERSION_SCHEMA8];

/// Has the plugin show the time of this sync, once the command is answered.
pub(crate) fn note_sync_completion(bridge: &BridgeServer) {
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit);
    crate::daemon::after_answer(bridge, move |bridge| {
        let noted = info.and_then(|info| {
            let (method, edit) = ("recordSyncCompletion", BridgeTarget::Edit);
            bridge.call_for_runtime_with_timeout(method, json!({}), edit, &info.runtime_id, None)
        });
        if let Err(error) = noted {
            log_global(
                5,
                format_args!("[renium] Studio does not show the time of the sync: {error:#}"),
            );
        }
    });
}

pub(crate) fn validate_bridge_info(info: &BridgeInfoPayload) -> Result<()> {
    if info.protocol_version != BRIDGE_PROTOCOL_VERSION {
        bail!(
            "Unsupported plugin protocol {} (expected {})",
            info.protocol_version,
            BRIDGE_PROTOCOL_VERSION
        );
    }
    if !is_supported_bridge_codec(&info.codec_version) {
        bail!(
            "Unsupported plugin codec {} (expected one of {})",
            info.codec_version,
            SUPPORTED_BRIDGE_CODEC_VERSIONS.join(", ")
        );
    }
    Ok(())
}

pub(crate) fn is_supported_bridge_codec(value: &str) -> bool {
    SUPPORTED_BRIDGE_CODEC_VERSIONS.contains(&value)
}

fn finish_service_export_output(
    output: ServiceExportOutput,
    dispatcher: &DirectImportDispatcher,
    service_export_spans: &mut Vec<ServiceExecutionSpan>,
    cumulative_service_latency_ms: &mut f64,
) -> Result<()> {
    *cumulative_service_latency_ms += output.span.export_end_ms - output.span.export_start_ms;
    dispatcher.check_error()?;
    dispatcher.enqueue_parts(&output.span.service, output.parts)?;
    service_export_spans.push(output.span);
    Ok(())
}

struct ExportPrelude {
    total_started: Instant,
    project_root: PathBuf,
    services: Vec<String>,
}

/// Copy of the project's existing files into a stage, run on a background
/// thread so Studio can serialize at the same time. Every consumer of the staged
/// files waits for it first.
#[derive(Clone)]
pub(crate) struct StageCopy(Arc<StageCopyState>);

struct StageCopyState {
    handle: Mutex<Option<std::thread::JoinHandle<Result<()>>>>,
    outcome: OnceLock<Result<(), String>>,
}

impl StageCopy {
    fn spawn(jobs: Vec<(PathBuf, PathBuf)>) -> Result<Self> {
        let handle = std::thread::Builder::new()
            .name("renium-stage-copy".to_string())
            .spawn(move || {
                for (source, destination) in jobs {
                    copy_isolated_path(&source, &destination)?;
                }
                Ok(())
            })
            .context("Failed to start the export stage copy")?;
        Ok(Self(Arc::new(StageCopyState {
            handle: Mutex::new(Some(handle)),
            outcome: OnceLock::new(),
        })))
    }

    pub(crate) fn wait(&self) -> Result<()> {
        self.0
            .outcome
            .get_or_init(|| match self.0.handle.lock_recover().take() {
                Some(handle) => match handle.join() {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(format!("{error:#}")),
                    Err(_) => Err("The export stage copy panicked".to_string()),
                },
                None => Ok(()),
            })
            .clone()
            .map_err(anyhow::Error::msg)
    }
}

/// A message that names the files of the project for those of a staged copy.
pub(crate) fn without_stage(message: &str) -> String {
    const SEPARATORS: [char; 2] = ['/', '\\'];
    let mut parts = message.split(".renium");
    let mut named = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let mut folders = named.trim_end_matches(SEPARATORS).rsplit(SEPARATORS);
        let project = folders.next().unwrap_or_default();
        let number = |it: char| it.is_ascii_digit() || it == '-';
        let file = (part.strip_prefix(SEPARATORS))
            .and_then(|part| part.strip_prefix(EXPORT_STAGE_PREFIX))
            .and_then(|part| part.trim_start_matches(number).strip_prefix(SEPARATORS))
            .and_then(|part| part.strip_prefix(project)?.strip_prefix(SEPARATORS));
        match file {
            Some(file) => named.push_str(file),
            None => named.extend([".renium", part]),
        }
    }
    named
}

/// What a copy of the project is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StageUse {
    /// Takes what Studio holds, in place of the project's files.
    Capture,
    /// Is sent to Studio.
    Push,
    /// Takes what Studio holds, without the project's files.
    Comparison,
}

pub(crate) struct ExportProjectStage {
    pub(crate) project_root: PathBuf,
    container: PathBuf,
    copy: Option<StageCopy>,
    pub(crate) import_project_root: PathBuf,
    pub(crate) import_src_dir: PathBuf,
    publish_paths: Vec<PathBuf>,
    publish_baseline: PathMap<PublishEntryState>,
    virtual_scripts: Option<Arc<crate::snapshot::import::VirtualScriptStage>>,
    pub(crate) loaded: Option<config::LoadedProject>,
    pub(crate) projection: Option<config::ProjectionStage>,
    settings_already_aligned: bool,
    /// Stores that know the ids of the files' and go there in the order they
    /// stand in, as the script files beside them do.
    placed: HashSet<PathBuf>,
    /// Stores that took no instance from Studio which refers to another one.
    pub(crate) refer_within: HashSet<PathBuf>,
    link_restore: Option<PullLinkRestore>,
    restored_links: Vec<Value>,
    studio_overrides: StudioOverrides,
    pub(crate) pull_guard: Option<PullGuard>,
    stops_at_local_work: bool,
    /// What the files held when Studio last had the same.
    pub(crate) last_sync: Option<SyncedFiles>,
    /// Where Studio has same-named siblings in another order than the files.
    order: KeptOrder,
    unheld: Mutex<Vec<config::Unheld>>,
    pub(crate) unkept: Mutex<UnkeptValues>,
    holds_project_files: bool,
    /// Whether the publication tells what it wrote.
    pub(crate) keeps_written: bool,
    /// Whether dropping the stage discards its container. A publication
    /// clears it before it moves a first project path aside: from then on
    /// the container holds the only copy of one, which a stop or a panic
    /// leaves to recovery, and only a complete rollback sets it again.
    active: bool,
    /// What it is left as for the next push or pull.
    sent_as: Option<SentStage>,
}

/// A step of a publication, where a test can stop it as a killed daemon
/// would or change the files as a user would.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PublicationStep {
    /// The settlement journal does not yet hold what recovery needs.
    BeforeRecord,
    /// Before the second disk scan that guards the swap window.
    BeforeConcurrencyCheck,
    /// The path is about to be moved aside.
    MoveAside(PathBuf),
    /// The replacement of the path is about to change places with it.
    Exchange(PathBuf),
    /// The path is moved aside, and its replacement still staged or none.
    MovedAside(PathBuf),
    /// The staged path is in place.
    PublishedIn(PathBuf),
    /// Every path is in place. The container, which holds what was moved
    /// aside, is not yet removed.
    Swapped,
    /// The settlement journal is about to be cleared.
    BeforeClear,
}

#[cfg(test)]
pub(crate) type StepHook = Box<dyn FnMut(&PublicationStep)>;

#[cfg(test)]
thread_local! {
    /// Runs at each step of a publication of this thread.
    pub(crate) static PUBLICATION_STEP: std::cell::RefCell<Option<StepHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn publication_step(step: PublicationStep) {
    PUBLICATION_STEP.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(&step);
        }
    });
}

/// Runs `hook` at each step of the publications of this thread until the
/// returned guard drops.
#[cfg(test)]
pub(crate) fn hook_publication_steps(hook: impl FnMut(&PublicationStep) + 'static) -> impl Drop {
    PUBLICATION_STEP.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    OnDrop::new(|| {
        PUBLICATION_STEP.with(|slot| slot.borrow_mut().take());
    })
}

/// A path a publication moved aside, put in place, or both.
struct Swap {
    destination: PathBuf,
    relative: PathBuf,
    backup: Option<PathBuf>,
    placed: bool,
}

/// The size and last write of a file. A rename keeps both.
type FileStamp = (u64, SystemTime);

/// The folder in `container` for a copy of the project. It has the project's
/// name, which composing gives to a tree without a name of its own.
fn staged_root(container: &Path, project_root: &Path) -> Result<PathBuf> {
    let name = project_root
        .file_name()
        .context("Project root has no directory name")?;
    let copy = copy_root(container, project_root);
    Ok(if copy == container {
        copy.join(name)
    } else {
        copy
    })
}

impl ExportProjectStage {
    /// The directory of the stage, which holds what its publication moved
    /// aside under `previous`.
    pub(crate) fn container(&self) -> &Path {
        &self.container
    }

    pub(crate) fn create(project_root: &Path, src_dir: &Path, services: &[String]) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Capture,
            false,
            None,
            None,
        )
    }

    /// Has the next pull make a stage of its own, where none is to be expected.
    pub(crate) fn leave_nothing(&mut self) {
        self.sent_as = None;
    }

    /// Like `create`, for a push that writes what it sends into the copy
    /// before anything reads that: its services are composed only then.
    pub(crate) fn create_to_send(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
    ) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Push,
            false,
            None,
            None,
        )
    }

    /// Like `create`, with the publication baseline of the stage's publish
    /// paths taken from `baseline` instead of hashing the files again, for a
    /// caller that has just read them. Publication still compares the files
    /// on disk with it, so a baseline older than the copy fails closed.
    pub(crate) fn create_with_baseline(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
        baseline: PublishBaseline<'_>,
    ) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Capture,
            false,
            Some(baseline),
            None,
        )
    }

    pub(crate) fn create_with_baseline_background(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
        baseline: PublishBaseline<'_>,
    ) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Capture,
            true,
            Some(baseline),
            None,
        )
    }

    pub(crate) fn create_selective_background(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
        captured_services: &[String],
        baseline: Option<PublishBaseline<'_>>,
    ) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Capture,
            true,
            baseline,
            Some(captured_services),
        )
    }

    /// Like `create`, but copies existing files in the background. Only callers
    /// that wait through `copy_gate` before touching staged files may use it.
    pub(crate) fn create_with_background_copy(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
    ) -> Result<Self> {
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Capture,
            true,
            None,
            None,
        )
    }

    pub(crate) fn copy_gate(&self) -> Option<crate::snapshot::import::ImportReadyGate> {
        self.copy
            .clone()
            .map(|copy| Arc::new(move || copy.wait()) as crate::snapshot::import::ImportReadyGate)
    }

    pub(crate) fn wait_for_copy(&self) -> Result<()> {
        self.copy.as_ref().map_or(Ok(()), StageCopy::wait)
    }

    #[cfg(test)]
    pub(crate) fn holds_project_files(&self) -> bool {
        self.holds_project_files
    }

    pub(crate) fn virtual_scripts(
        &self,
    ) -> Option<&Arc<crate::snapshot::import::VirtualScriptStage>> {
        self.virtual_scripts.as_ref()
    }

    pub(crate) fn create_for_comparison(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
    ) -> Result<Self> {
        let _span = crate::app::profile::span("export project stage for comparison");
        Self::create_inner(
            project_root,
            src_dir,
            services,
            StageUse::Comparison,
            false,
            None,
            None,
        )
    }

    fn create_inner(
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
        stage_use: StageUse,
        background_copy: bool,
        baseline: Option<PublishBaseline<'_>>,
        captured_services: Option<&[String]>,
    ) -> Result<Self> {
        let started = Instant::now();
        let clone_project_data = stage_use != StageUse::Comparison;
        let (loaded, clone_paths, publish_paths) =
            export_paths(project_root, src_dir, services, clone_project_data)?;
        // Loading the staged project below reads its configuration files, and a
        // temporary projection, tree nodes or mounts can read staged data too.
        // Only a plain layout copies its service directories while Studio
        // serializes; single files (configuration, stores) are copied now.
        let is_mapped = match &loaded {
            Some(loaded) if background_copy => {
                !loaded.project.tree.is_empty()
                    || !loaded.project.mounts.is_empty()
                    || config::project_requires_temporary_stage(loaded)?
            }
            _ => false,
        };
        let background_copy = background_copy && !is_mapped;
        let stays = stage_use == StageUse::Push || is_mapped;
        let sent_as = stays.then(|| SentStage::of(project_root, services));
        let left = sent_as.as_ref().and_then(SentStage::take);
        let is_left = left.is_some();
        let container = left.map_or_else(
            || create_unique_directory(&project_root.join(".renium"), EXPORT_STAGE_PREFIX),
            Ok,
        )?;
        let mut cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&container);
        });
        let staged_root = staged_root(&container, project_root)?;
        make_folder(&staged_root)?;
        let publish_baseline = match baseline {
            _ if stage_use != StageUse::Capture => PathMap::new(),
            Some(baseline) => baseline(&publish_paths)?,
            None => collect_publish_entries(project_root, &publish_paths)?.0,
        };
        let mut virtual_service_dirs: Vec<PathBuf> = services
            .iter()
            .map(|service| src_dir.join(sanitize_name(service)))
            .collect();
        normalize_owned_paths(&mut virtual_service_dirs);
        let virtual_service_dir_set: HashSet<PathBuf> = virtual_service_dirs.into_iter().collect();
        let has_covering_parent_clone = clone_paths.iter().any(|rel| {
            virtual_service_dir_set
                .iter()
                .any(|vdir| vdir != rel && vdir.starts_with(rel))
        });
        let plain_service_stage = background_copy
            && clone_project_data
            && !project_root.join("renium-link.json").exists()
            && loaded
                .as_ref()
                .is_none_or(|loaded| loaded.project.adapters.is_empty())
            && !publish_baseline
                .values()
                .any(|state| matches!(state, PublishEntryState::Symlink(_)));
        let use_virtual_scripts = plain_service_stage
            && captured_services.is_none()
            && !virtual_service_dir_set.is_empty()
            && !has_covering_parent_clone;
        let (captured_dir_set, captured_store_set) = match captured_services {
            Some(captured) if plain_service_stage => {
                let mut dirs = captured
                    .iter()
                    .map(|service| src_dir.join(sanitize_name(service)))
                    .collect::<Vec<_>>();
                normalize_owned_paths(&mut dirs);
                let dir_set: HashSet<PathBuf> = dirs.into_iter().collect();
                let captured_has_covering_parent_clone = clone_paths.iter().any(|rel| {
                    dir_set
                        .iter()
                        .any(|cdir| cdir != rel && cdir.starts_with(rel))
                });
                if captured_has_covering_parent_clone {
                    (HashSet::new(), HashSet::new())
                } else {
                    let stores = captured
                        .iter()
                        .filter_map(|service| {
                            let store = crate::system::files::service_settings_path(
                                &project_root.join(src_dir).join(sanitize_name(service)),
                            );
                            store.strip_prefix(project_root).ok().map(Path::to_path_buf)
                        })
                        .collect::<HashSet<_>>();
                    (dir_set, stores)
                }
            }
            _ => (HashSet::new(), HashSet::new()),
        };
        let use_selective_store_only = !captured_dir_set.is_empty();
        let own = if plain_service_stage {
            own_entries(&publish_baseline, PublishEntryState::kind, |_| false)
        } else {
            PathMap::new()
        };
        let (mut copies, mut deferred) = (Vec::new(), Vec::new());
        let tree_file = loaded.as_ref().map(config::LoadedProject::tree_file);
        let tree_file = tree_file
            .as_deref()
            .and_then(|file| file.strip_prefix(project_root).ok());
        let is_current =
            is_left && stands_again((project_root, &staged_root), &clone_paths, tree_file)?;
        let copied = if is_current { &[][..] } else { &clone_paths };
        for relative in copied {
            let source = project_root.join(relative);
            let destination = staged_root.join(relative);
            let is_store = relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name);
            match fs::symlink_metadata(&source) {
                Ok(metadata)
                    if background_copy
                        && metadata.is_dir()
                        && captured_dir_set.contains(relative) =>
                {
                    make_folder(&destination)?;
                    let store = source.join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
                    if store.is_file() {
                        let staged = crate::system::files::SERVICE_SETTINGS_FILE_NAME;
                        copies.push((store, destination.join(staged)));
                    }
                    for (path, state) in own.at_and_below(relative) {
                        let staged = staged_root.join(path);
                        if matches!(state, PublishEntryState::Directory) {
                            make_folder(staged)?;
                        } else {
                            copies.push((project_root.join(path), staged));
                        }
                    }
                }
                Ok(_) if background_copy && captured_store_set.contains(relative) => {
                    copies.push((source, destination));
                }
                Ok(metadata)
                    if use_virtual_scripts
                        && metadata.is_dir()
                        && virtual_service_dir_set.contains(relative) =>
                {
                    make_folder(&destination)?;
                    for store_rel in publish_baseline.keys() {
                        if store_rel.starts_with(relative)
                            && store_rel
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(is_service_settings_file_name)
                        {
                            deferred
                                .push((project_root.join(store_rel), staged_root.join(store_rel)));
                        }
                    }
                }
                Ok(metadata) if background_copy && (metadata.is_dir() || is_store) => {
                    deferred.push((source, destination));
                }
                Ok(_) => copies.push((source, destination)),
                Err(_) => {}
            }
        }
        (copies.par_iter()).try_for_each(|(from, to)| copy_isolated_path(from, to))?;

        let staged_loaded = (loaded.as_ref())
            .map(|loaded| {
                let folders = (project_root, staged_root.as_path());
                staged_project(folders, loaded, services, &publish_paths)
            })
            .transpose()?;
        let projection = composed(stage_use, loaded.as_ref().zip(staged_loaded.as_ref()))?;
        let (import_project_root, import_src_dir) = match projection.as_ref() {
            Some(projection) if projection.is_temporary() => {
                (projection.root().to_path_buf(), PathBuf::from("."))
            }
            Some(projection) => (
                staged_root.clone(),
                projection
                    .root()
                    .strip_prefix(&staged_root)
                    .unwrap_or(src_dir)
                    .to_path_buf(),
            ),
            None => (staged_root.clone(), src_dir.to_path_buf()),
        };
        // Started last: an earlier failure discards the container, which a
        // running copy would otherwise recreate.
        let copy = if deferred.is_empty() {
            None
        } else {
            Some(StageCopy::spawn(deferred)?)
        };
        let virtual_scripts = use_virtual_scripts.then(|| {
            let own = (virtual_service_dir_set.iter()).flat_map(|dir| own.at_and_below(dir));
            Arc::new(crate::snapshot::import::VirtualScriptStage::new(
                project_root.to_path_buf(),
                staged_root.clone(),
                Arc::new(publish_baseline.clone()),
                own.map(|(path, state)| (path.clone(), (*state).clone()))
                    .collect(),
            ))
        });
        cleanup.disarm();
        drop(cleanup);
        let stage = Self {
            project_root: staged_root,
            container,
            copy,
            import_project_root,
            import_src_dir,
            publish_paths,
            publish_baseline,
            virtual_scripts,
            loaded: staged_loaded,
            projection,
            settings_already_aligned: false,
            placed: HashSet::new(),
            refer_within: HashSet::new(),
            link_restore: None,
            restored_links: Vec::new(),
            studio_overrides: PathMap::new(),
            pull_guard: None,
            stops_at_local_work: false,
            last_sync: None,
            order: KeptOrder::new(),
            unheld: Mutex::default(),
            unkept: Mutex::default(),
            holds_project_files: clone_project_data && !use_selective_store_only,
            keeps_written: true,
            sent_as,
            active: true,
        };
        log_global(
            5,
            format_args!(
                "[renium] export project stage copy: {:.1}ms",
                elapsed_ms(started)
            ),
        );
        log_timing_ms("export project stage copy", elapsed_ms(started));
        Ok(stage)
    }

    /// Has a stage made for a comparison hold `services` as `project` has
    /// them, with all that the project maps into these: what a push that
    /// changes no other reads.
    pub(crate) fn hold(
        &mut self,
        (project_root, src_dir): (&Path, &Path),
        services: &[String],
        project: &ProjectSnapshot,
    ) -> Result<()> {
        let _span = crate::app::profile::span("pushed services staged");
        let (loaded, copied, published) = export_paths(project_root, src_dir, services, true)?;
        let Some(loaded) = loaded else {
            return Ok(());
        };
        let project_file = loaded.tree_file();
        let read = ScopeSet::new(&published);
        if self.sent_as.is_none() {
            let sent = SentStage::of(project_root, services);
            if let Some(left) = sent.take() {
                let tree_file = project_file.strip_prefix(project_root)?;
                let stays = |path: &Path, is_folder: bool| {
                    let entry = project.entries.get(path).filter(|_| read.contains(path));
                    entry.is_some_and(|entry| (*entry == SnapshotEntry::Directory) == is_folder)
                };
                self.go_on_in(left, (project_root, tree_file), stays)?;
            }
            self.sent_as = Some(sent);
        }
        let folders = (project_root, self.project_root.as_path());
        self.loaded = Some(staged_project(folders, &loaded, services, &published)?);
        let held = (project.entries.keys()).filter(|path| read.contains(path));
        apply_snapshot_paths(&self.project_root, &held.cloned().collect(), project)?;
        for path in copied {
            let source = project_root.join(&path);
            if source != project_file && !read.contains(&path) && source.symlink_metadata().is_ok()
            {
                copy_isolated_path(&source, &self.project_root.join(&path))?;
            }
        }
        // The project files of the libraries it maps are there now.
        (self.loaded.as_ref()).map_or(Ok(()), |loaded| {
            crate::project::storage::prepare(loaded, false)
        })
    }

    /// Takes the container that the last push of the same services `left` in
    /// place of its own, which has nothing but the project file yet, with what
    /// `stays` of it: a path, and whether it is a folder.
    fn go_on_in(
        &mut self,
        left: PathBuf,
        (project_root, tree_file): (&Path, &Path),
        stays: impl Fn(&Path, bool) -> bool,
    ) -> Result<()> {
        let is_own = |path: &Path| path.as_os_str().is_empty() || path == tree_file;
        let below = |root: &Path| {
            let found = config::plain_stamps_below(root)?.into_iter();
            let found = found.map(|(path, stamp)| {
                let path = path.strip_prefix(root).ok()?.to_path_buf();
                Some((path, stamp.is_none()))
            });
            found.collect::<Option<Vec<_>>>()
        };
        let place = staged_root(&left, project_root)?;
        let is_new = self.copy.is_none()
            && self.projection.is_none()
            && below(&self.project_root)
                .is_some_and(|found| found.iter().all(|(path, _)| is_own(path)));
        let Some(found) = is_new.then(|| below(&place)).flatten() else {
            crate::system::files::discard_directory(&left);
            return Ok(());
        };
        let own = std::mem::replace(&mut self.container, left);
        crate::system::files::discard_directory(&own);
        self.import_project_root.clone_from(&place);
        self.project_root = place;
        clear_notes(&self.project_root)?;
        // What is in a folder comes after it.
        for (path, is_folder) in found.iter().rev() {
            let at = self.project_root.join(path);
            match is_folder {
                _ if is_own(path) || stays(path, *is_folder) => {}
                true => remove_empty(&at)?,
                false => reach(&at, crate::system::files::remove_file)?,
            }
        }
        Ok(())
    }

    /// The project's source root a capture into this stage keeps the script
    /// file layout of, when the stage carries no copy of the project's files.
    pub(crate) fn layout_src_root(&self, project_root: &Path) -> Option<PathBuf> {
        ((!self.holds_project_files || self.virtual_scripts.is_some())
            && self.import_project_root == self.project_root)
            .then(|| project_root.join(&self.import_src_dir))
    }

    pub(crate) fn mark_settings_aligned(&mut self) {
        self.settings_already_aligned = self
            .projection
            .as_ref()
            .is_none_or(|projection| !projection.is_temporary())
            && self
                .loaded
                .as_ref()
                .is_none_or(|loaded| loaded.project.adapters.is_empty());
    }

    pub(crate) fn prepare_read_only_links(
        &mut self,
        project_root: &Path,
        src_dir: &Path,
        services: &[String],
    ) -> Result<()> {
        let restore = PullLinkRestore::prepare(
            project_root,
            src_dir,
            &self.project_root,
            &self.container,
            services,
        )?;
        if let Some(restore) = &restore {
            let paths = restore.publish_paths();
            self.publish_baseline
                .extend(collect_publish_hashes(project_root, &paths)?);
            self.publish_paths.extend(paths);
            normalize_owned_paths(&mut self.publish_paths);
        }
        self.link_restore = restore;
        Ok(())
    }

    fn restore_read_only_links(&mut self) -> Result<()> {
        let Some(restore) = self.link_restore.take() else {
            return Ok(());
        };
        let services = restore.services.clone();
        (self.restored_links, self.studio_overrides) = restore.apply(&self.project_root)?;
        if !self.studio_overrides.is_empty() {
            // Restore rewrites stores and sources after the importer constructed
            // its map. Keep service nodes that this partial pull did not include.
            let mut nodes =
                crate::project::sourcemap::load_existing_sourcemap_root(&self.project_root)?
                    .map(|root| {
                        root.children
                            .into_iter()
                            .map(|node| (node.name.clone(), node))
                            .collect::<HashMap<_, _>>()
                    })
                    .unwrap_or_default();
            let root = crate::project::sourcemap::build_project_sourcemap_with_loaded(
                &self.project_root,
                self.loaded.as_ref(),
            )?;
            nodes.retain(|service, _| !services.contains(service));
            nodes.extend(
                root.children
                    .into_iter()
                    .filter(|node| services.contains(&node.name))
                    .map(|node| (node.name.clone(), node)),
            );
            crate::project::sourcemap::finalize_project_sourcemap_temp(
                &self.project_root,
                &nodes,
                false,
            )?;
        }
        Ok(())
    }

    /// Brings what Studio holds from the staged copy into the project's files
    /// of this stage. What they cannot hold stays as they have it and is told
    /// by `unheld_note`.
    pub(crate) fn finish_projection(&self, generate_sourcemap: bool) -> Result<()> {
        self.wait_for_copy()?;
        if let (Some(loaded), Some(projection)) = (&self.loaded, &self.projection) {
            let last_sync = self.last_sync.as_ref().map(|last| {
                let naming = config::project_script_naming(&loaded.project);
                let lost = last.lost_by(&self.publish_baseline, &self.publish_paths, &naming);
                SyncedFiles {
                    lost,
                    ..last.clone()
                }
            });
            let mut unheld = config::syncback_project_projection(
                loaded,
                projection,
                last_sync.as_ref(),
                &mut self.unkept.lock_recover(),
            )?;
            for unheld in &mut unheld {
                if let Ok(path) = unheld.path.strip_prefix(&self.project_root) {
                    unheld.path = path.to_path_buf();
                }
            }
            self.unheld.lock_recover().append(&mut unheld);
        }
        if let Some(loaded) = &self.loaded {
            let adapter_root = self.projection.as_ref().map_or_else(
                || loaded.root.join(&loaded.project.source_root),
                |projection| projection.root().to_path_buf(),
            );
            config::syncback_project_adapters_from_root(loaded, &adapter_root, false)?;
        }
        if generate_sourcemap {
            generate_project_sourcemap(&self.project_root)?;
        }
        Ok(())
    }

    /// What Studio was found not to hold of the described files that a push
    /// sent.
    pub(crate) fn found_unkept(&self, sent: &HashSet<PathBuf>) -> Vec<Unkept> {
        let found = match &mut *self.unkept.lock_recover() {
            UnkeptValues::Sent { found, .. } => std::mem::take(found),
            _ => Vec::new(),
        };
        (found.into_iter())
            .filter(|(file, _)| sent.contains(file))
            .map(|(_, mut unkept)| {
                unkept.described = true;
                unkept
            })
            .collect()
    }

    /// What Studio changed that no file of the project can say.
    pub(crate) fn unheld(&self) -> Vec<config::Unheld> {
        use config::UnheldKind::{Changed, Gone};
        let mut told = self.unheld.lock_recover().clone();
        told.retain(|unheld| matches!(unheld.kind, Changed | Gone));
        told
    }

    /// Takes what the capture staged in `part` found of that.
    pub(crate) fn take_unheld(&self, part: &Self) {
        (self.unheld.lock_recover()).append(&mut part.unheld.lock_recover());
    }

    #[cfg(test)]
    pub(crate) fn note_unheld(&self, kind: config::UnheldKind, path: &str) {
        self.unheld.lock_recover().push(config::Unheld {
            service: String::new(),
            path: path.into(),
            kind,
            note: None,
        });
    }

    pub(crate) fn unheld_note(&self) -> Option<String> {
        config::unheld_note(&self.unheld.lock_recover())
    }

    /// The files edited since a sync told of what Studio changed there.
    pub(crate) fn edited(&self) -> BTreeSet<PathBuf> {
        let unheld = self.unheld.lock_recover();
        let edited = (unheld.iter()).filter(|it| it.kind == config::UnheldKind::Edited);
        edited.map(|unheld| unheld.path.clone()).collect()
    }

    /// The files that the project maps only since the last sync.
    pub(crate) fn not_sent_yet(&self) -> Vec<PathBuf> {
        let unheld = self.unheld.lock_recover();
        let unsent = (unheld.iter()).filter(|it| it.kind == config::UnheldKind::Unsent);
        unsent.map(|unheld| unheld.path.clone()).collect()
    }

    /// The files mapped to where Studio has nothing, as `held` has them. What
    /// only the files can hold says nothing of one that was never sent.
    pub(crate) fn lacked_by(&self, held: &ProjectSnapshot) -> Result<Vec<PathBuf>> {
        use config::UnheldKind::{Gone, Unsent};
        let mut lacked = Vec::new();
        for unheld in self.unheld.lock_recover().iter() {
            let is_lacked = match unheld.kind {
                Gone => held.entries.at_and_below(&unheld.path).next().is_none(),
                Unsent => !self.makes_instances(held, &unheld.path)?,
                _ => false,
            };
            if is_lacked {
                lacked.push(unheld.path.clone());
            }
        }
        Ok(lacked)
    }

    /// The folders that Studio has no instance for and that files which make none keep
    /// in the capture.
    pub(crate) fn absent(&self) -> Vec<PathBuf> {
        let unheld = self.unheld.lock_recover();
        let absent = (unheld.iter()).filter(|it| it.kind == config::UnheldKind::Absent);
        absent.map(|unheld| unheld.path.clone()).collect()
    }

    /// The mapped folders of `files` that `held` lacks and that no file in them
    /// tells of.
    pub(crate) fn lacked_folders(
        &self,
        held: &ProjectSnapshot,
        files: &ProjectSnapshot,
    ) -> Result<HashSet<PathBuf>> {
        let mut folders = HashSet::new();
        for path in self.lacked_by(held)? {
            if matches!(files.entries.get(&path), Some(SnapshotEntry::Directory))
                && !self.makes_instances(files, &path)?
            {
                folders.insert(path);
            }
        }
        Ok(folders)
    }

    /// Whether a file of `files` at or below `path` makes an instance.
    fn makes_instances(&self, files: &ProjectSnapshot, path: &Path) -> Result<bool> {
        let below = (files.entries.at_and_below(path))
            .filter(|(_, entry)| matches!(entry, SnapshotEntry::File(_)))
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        if below.is_empty() || below.iter().any(|path| holds_instances(path)) {
            return Ok(!below.is_empty());
        }
        let described = config::DescribedFiles::of(&self.project_root)?;
        Ok(below.iter().any(|path| described.holds(path)))
    }

    /// Gives a capture of this stage those of `files` for the files that
    /// cannot say what Studio holds, so that a comparison leaves them alone,
    /// or takes them out of it, so that it finds them different. One edited
    /// since that was told stays as the last sync left it. What only the files
    /// can hold is no difference either.
    pub(crate) fn settle_unheld(
        &self,
        captured: &mut ProjectSnapshot,
        files: Option<&ProjectSnapshot>,
    ) -> Result<()> {
        for unheld in self.unheld.lock_recover().iter() {
            let path = &unheld.path;
            let edited = files.is_some() && unheld.kind == config::UnheldKind::Edited;
            let is_absent = unheld.kind == config::UnheldKind::Absent;
            if edited || is_absent || path.as_os_str().is_empty() {
                continue;
            }
            (captured.entries).retain(|entry, _| !entry.starts_with(path));
            let files = files.filter(|_| unheld.kind != config::UnheldKind::Unsent);
            let held = files.map(|files| files.entries.at_and_below(path));
            let held = held.into_iter().flatten();
            (captured.entries).extend(held.map(|(path, entry)| (path.clone(), entry.clone())));
        }
        let Some(files) = files else {
            return Ok(());
        };
        let known = std::cell::OnceCell::new();
        let described = |path: &Path| {
            let known = known.get_or_init(|| config::DescribedFiles::of(&self.project_root));
            known.as_ref().is_ok_and(|known| known.holds(path))
        };
        let kind = |entry: &SnapshotEntry| match entry {
            SnapshotEntry::Directory => Kind::Folder,
            SnapshotEntry::File(_) => Kind::File,
            SnapshotEntry::Symlink { .. } => Kind::Link,
        };
        // Folders that Studio has no instance for, which no file in them tells.
        let makes = |(path, entry): (&PathBuf, &SnapshotEntry)| match entry {
            SnapshotEntry::File(_) => holds_instances(path) || described(path),
            SnapshotEntry::Directory => false,
            SnapshotEntry::Symlink { .. } => true,
        };
        let mut unsent = self.not_sent_yet();
        unsent.retain(|folder| !files.entries.at_and_below(folder).any(makes));
        let own = own_entries(&files.entries, kind, described);
        let is_lacked = |path: &&PathBuf| !captured.entries.contains_key(*path);
        let lacked = own
            .keys()
            .filter(is_lacked)
            .cloned()
            .collect::<HashSet<_>>();
        if !lacked.is_empty()
            && let Some(loaded) = &self.loaded
            && config::project_requires_temporary_stage(loaded)?
        {
            unsent.extend(crate::automation::reconcile::empty_folders_apart(
                &self.project_root,
                &lacked,
                (files, captured),
            )?);
        }
        for (path, entry) in own {
            if matches!(entry, SnapshotEntry::Directory)
                && unsent.iter().any(|folder| path.starts_with(folder))
            {
                continue;
            }
            captured.entries.or_insert_with(path, || entry.clone());
        }
        known.into_inner().transpose()?;
        Ok(())
    }

    pub(crate) fn capture_sourcemap_needs_regeneration(&self) -> bool {
        self.projection
            .as_ref()
            .is_some_and(config::ProjectionStage::is_temporary)
            || self
                .loaded
                .as_ref()
                .is_some_and(|loaded| !loaded.project.adapters.is_empty())
    }

    pub(crate) fn publish_paths(&self) -> &[PathBuf] {
        &self.publish_paths
    }

    /// Narrows publication to these project paths. Files outside them keep
    /// whatever the project holds, including edits made during the export.
    pub(crate) fn restrict_publish_paths(&mut self, paths: &HashSet<PathBuf>) {
        let mut kept = paths
            .iter()
            .filter(|path| {
                self.publish_paths
                    .iter()
                    .any(|scope| path.starts_with(scope))
            })
            .cloned()
            .collect::<Vec<_>>();
        normalize_owned_paths(&mut kept);
        self.publish_baseline
            .retain(|path, _| kept.iter().any(|scope| path.starts_with(scope)));
        self.publish_paths = kept;
    }

    /// Puts `stores`, which hold what Studio does under the ids of the files',
    /// in the stage, and has them keep their order in the files.
    pub(crate) fn place(&mut self, stores: &ProjectSnapshot) -> Result<()> {
        self.placed = stores.entries.keys().cloned().collect();
        apply_snapshot_paths(&self.project_root, &self.placed, stores)
    }

    /// The stores at `paths` in the stage know the ids of the files' too.
    pub(crate) fn note_placed<'a>(&mut self, paths: impl Iterator<Item = &'a PathBuf>) {
        self.placed.extend(paths.cloned());
    }

    /// Publishes these project paths too, which hold `current` now and are to
    /// have their same-named siblings in Studio's order.
    pub(crate) fn publish_beside(
        &mut self,
        paths: Vec<PathBuf>,
        current: PathMap<PublishEntryState>,
    ) {
        self.publish_baseline.extend(current);
        self.order.retain(|path, _| !paths.contains(path));
        self.publish_paths.extend(paths);
        normalize_owned_paths(&mut self.publish_paths);
    }

    /// Treats the project's current content at these paths as already
    /// accounted for, after the stage has taken those edits into its copy.
    pub(crate) fn accept_project_changes(
        &mut self,
        project_root: &Path,
        paths: &[PathBuf],
    ) -> Result<()> {
        refresh_publish_hashes(project_root, &mut self.publish_baseline, paths)
    }

    pub(crate) fn capture_publish_baseline(&mut self, project_root: &Path) -> Result<()> {
        self.publish_baseline = collect_publish_hashes(project_root, &self.publish_paths)?;
        Ok(())
    }

    pub(crate) fn preview_operations(&self, project_root: &Path) -> Result<Vec<Value>> {
        self.wait_for_copy()?;
        let staged = collect_publish_hashes(&self.project_root, &self.publish_paths)?;
        let current = collect_publish_hashes(project_root, &self.publish_paths)?;
        let mut adapter_paths = Vec::new();
        if let Some(loaded) = self.loaded.as_ref() {
            for adapter in &loaded.project.adapters {
                adapter_paths.push(adapter.source.clone());
                if let Some(output) = config::project_adapter_output_path(loaded, adapter)? {
                    adapter_paths.push(output.strip_prefix(&loaded.root)?.to_path_buf());
                }
            }
            adapter_paths.push(PathBuf::from(".renium/adapter-baseline.json"));
        }
        let paths = publish_operation_paths(&current, &staged);
        let mut operations = Vec::new();
        for relative in paths {
            let action = if staged.contains_key(&relative) {
                "write"
            } else {
                "delete"
            };
            let kind = if adapter_paths
                .iter()
                .any(|path| relative == *path || relative.starts_with(path))
            {
                "adapter"
            } else {
                "filesystem"
            };
            operations.push(json!({
                "action": action,
                "kind": kind,
                "path": relative,
            }));
        }
        Ok(operations)
    }

    fn source_roots(&self, project_root: &Path) -> Result<Vec<PathBuf>> {
        if self.loaded.is_some() {
            // Optional cross-service reference repair still needs the original
            // owners, not just this export's scoped private projection.
            let loaded = config::try_load_project(None, Some(project_root))?
                .context("Project configuration disappeared during Studio export")?;
            return config::project_source_roots(&loaded);
        }
        Ok(vec![project_root.join(&self.import_src_dir)])
    }

    /// Has the stores that say what the files did name what Studio moved, or
    /// gives back with a lost store, by its place in the stores `pulled`.
    /// Answers those that changes, which of those that are not pulled have
    /// work that Studio does not, and what Studio holds of the pulled ones.
    fn stage_moved_reference_updates(
        &mut self,
        project_root: &Path,
        pulled: &PulledStores<'_>,
    ) -> Result<([Vec<PathBuf>; 2], StudioOverrides)> {
        let mut updated = BTreeSet::new();
        let mut studio = StudioOverrides::default();
        let mut unsynced = Vec::new();
        let mut seen_store_sets = HashSet::new();
        for current_source_root in self.source_roots(project_root)? {
            // The stores of a source root are where its layout keeps them,
            // which need not be under the root itself.
            let stores = store_paths(&current_source_root)?;
            let store_key = stores
                .values()
                .map(|path| exact_path_key(path))
                .collect::<Vec<_>>();
            if !seen_store_sets.insert(store_key) {
                continue;
            }
            let taken = pulled.places(project_root, &self.project_root, &stores)?;
            let sought = taken.sought();
            if sought.is_empty() {
                continue;
            }
            let replaced = std::cell::LazyCell::new(|| taken.replaced());
            for current_path in stores.values() {
                let relative = current_path.strip_prefix(project_root)?.to_path_buf();
                let from_studio = self.publish_baseline.contains_key(&relative)
                    && !pulled.kept.contains(&relative);
                if from_studio && !pulled.merged.contains(&relative) {
                    continue;
                }
                let staged_path = self.project_root.join(&relative);
                let Some(mut document) = SettingsBytecode::read_file_if_contains_any_string_set(
                    if from_studio {
                        &staged_path
                    } else {
                        current_path
                    },
                    &sought,
                )?
                else {
                    continue;
                };
                let by_id = NamedById::of(&document.instances, &taken.stores, &taken.placed);
                let is_it = is_to_moved(&taken.stores);
                // Studio can mean what stands at an old place now.
                let is_it = |reference: &_, moved: &MovedReference| {
                    is_it(reference, moved)
                        && !(from_studio && replaced.contains(&moved.settings_id))
                };
                let mut changed = false;
                for instance in &mut document.instances {
                    let mut instance_changed = false;
                    let is_link = instance.class_name == "PackageLink";
                    for values in [&mut instance.properties, &mut instance.attributes] {
                        instance_changed |= !is_link && by_id.refer(values);
                        instance_changed |= !(is_link && from_studio)
                            && rewrite_moved_references(values, &taken.moved, is_it);
                    }
                    if instance_changed && is_link {
                        bail!(
                            "A PackageLink refers to a moved instance and cannot be edited directly"
                        );
                    }
                    changed |= instance_changed;
                }
                if !changed {
                    continue;
                }
                let baseline =
                    collect_publish_hashes(project_root, std::slice::from_ref(&relative))?;
                let held = baseline.get(&relative);
                let synced = match (&self.last_sync, &self.pull_guard) {
                    (Some(last), _) => {
                        last.hashes.get(&relative).map(String::as_str) == publish_digest(held)
                    }
                    (None, Some(guard)) => guard.synced(&relative, held),
                    (None, None) => true,
                };
                self.publish_baseline.extend(baseline);
                if staged_path.is_file() {
                    let held = SnapshotEntry::file(reach(&staged_path, |at| fs::read(at))?);
                    studio.insert(relative.clone(), Some(held));
                }
                write_bytes_if_changed(&staged_path, &encode_settings_bytecode(&document)?)?;
                updated.insert(relative.clone());
                if !synced && !from_studio && !pulled.kept.contains(&relative) {
                    unsynced.push(relative.clone());
                }
                self.publish_paths.push(relative);
            }
        }
        normalize_owned_paths(&mut self.publish_paths);
        Ok(([updated.into_iter().collect(), unsynced], studio))
    }

    /// The stores the pull writes or leaves alike that the files had otherwise,
    /// or not at all, at the last sync.
    fn returned_stores(
        &self,
        kept: &[PathBuf],
        (current, staged): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
    ) -> Vec<PathBuf> {
        let Some(last) = (self.last_sync.as_ref()).filter(|last| !last.hashes.is_empty()) else {
            return Vec::new();
        };
        let returned = (current.iter()).filter(|(path, state)| {
            is_store_path(path)
                && matches!(staged.get(*path), Some(PublishEntryState::File { .. }))
                && last.hashes.get(*path).map(String::as_str) != publish_digest(Some(*state))
                && !kept.contains(*path)
        });
        returned.map(|(path, _)| path.clone()).collect()
    }

    /// Has the `returned` stores name what moved while the files had them
    /// otherwise by its place after the pull, and answers those that changes.
    fn refer_out_of_returned(
        &self,
        project_root: &Path,
        returned: Vec<PathBuf>,
        is_pulled: impl Fn(&Path) -> bool,
    ) -> Result<Vec<PathBuf>> {
        let mut referred = Vec::new();
        if returned.is_empty() {
            return Ok(referred);
        }
        let mut stores = BTreeMap::new();
        for source_root in self.source_roots(project_root)? {
            stores.extend(store_paths(&source_root)?);
        }
        let placed = stores.values().next();
        let placed = placed.map_or_else(PlacedStores::default, |file| PlacedStores::beside(file));
        let target = |key: &str| {
            let Some(file) = stores.get(key) else {
                return Ok(None);
            };
            let store = file.strip_prefix(project_root)?;
            let root = match is_pulled(store) {
                true => &self.project_root,
                false => project_root,
            };
            SettingsBytecode::held_structure(&reach(root.join(store), |at| fs::read(at))?).map(Some)
        };
        for store in returned {
            let path = self.project_root.join(&store);
            let last = (self.last_sync.as_ref()).and_then(|last| last.kept(&store));
            let services = stores.keys().filter_map(|key| key.split('/').next());
            let pulled = reach(&path, |at| fs::read(at))?;
            let named = crate::automation::reconcile::led_to_their_targets(
                &pulled,
                last.as_deref().map(Vec::as_slice),
                services,
                &placed,
                target,
            )?;
            if let Some(named) = named {
                write_bytes_if_changed(&path, &named)?;
                referred.push(store);
            }
        }
        Ok(referred)
    }

    /// Has the references of the pulled `stores` name the instances of the
    /// others by the place these have in the files, and answers the stores
    /// that changes.
    fn refer_as_the_files(
        &self,
        project_root: &Path,
        stores: Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>> {
        let pulled = |path: &Path| stores.iter().any(|store| store == path);
        let places = places_in_files(project_root, &self.order, pulled)?;
        let mut referred = Vec::new();
        for store in stores {
            let staged = self.project_root.join(&store);
            let was = reach(&staged, |at| fs::read(at))?;
            let mut now = FileBytes::from(was);
            let was = now.clone();
            places.refer(&mut now)?;
            if now == was {
                continue;
            }
            let files = read_file_if_present(&project_root.join(&store))?;
            if let Some(files) = files
                && let SettingsAlignment::Equivalent =
                    align_settings_bytes_to_reference(&files, &now)?
            {
                now = files.into();
            }
            write_bytes_if_changed(&staged, &now)?;
            referred.push(store);
        }
        Ok(referred)
    }

    /// Has the references of the pulled `stores` into those that a pull of some
    /// services leaves name what these hold, and answers the stores that
    /// changes.
    fn refer_into_left_stores(
        &self,
        project_root: &Path,
        stores: &[PathBuf],
        staged: &PathMap<PublishEntryState>,
    ) -> Result<Vec<PathBuf>> {
        let mut named = Vec::new();
        let stores = stores
            .iter()
            .filter(|store| !self.refer_within.contains(*store));
        let stores = stores.collect::<Vec<_>>();
        if self.pull_guard.is_none() || stores.is_empty() {
            return Ok(named);
        }
        let mut left = BTreeMap::new();
        for source_root in self.source_roots(project_root)? {
            left.extend(store_paths(&source_root)?);
        }
        left.retain(|_, file| {
            let store = file.strip_prefix(project_root);
            store.is_ok_and(|store| !staged.contains_key(store))
        });
        let Some(mut left) = LeftStores::of(left) else {
            return Ok(named);
        };
        for store in stores {
            let (path, file) = (self.project_root.join(store), project_root.join(store));
            let (pulled, files) = (
                reach(&path, |at| fs::read(at))?,
                reach(file, |at| fs::read(at))?,
            );
            let Some(now) = left.as_the_files_name(&pulled, &files)? else {
                continue;
            };
            let now = match align_settings_bytes_to_reference(&files, &now)? {
                SettingsAlignment::Equivalent => files,
                SettingsAlignment::Changed(_) => now,
            };
            write_bytes_if_changed(&path, &now)?;
            named.push(store.clone());
        }
        Ok(named)
    }

    /// Makes the publication keep each file `guard` finds changed, or, with
    /// `stops`, fail with nothing written where it would overwrite or delete
    /// one.
    pub(crate) fn guard_local_work(&mut self, guard: PullGuard, stops: bool) {
        self.pull_guard = Some(guard);
        self.stops_at_local_work = stops;
    }

    pub(crate) fn publish(
        mut self,
        project_root: &Path,
        repair_reference_paths: bool,
    ) -> Result<PublishedProjectChanges> {
        self.wait_for_copy()?;
        let started = Instant::now();
        let log_phase = |name: &str, phase: Instant| {
            log_global(
                5,
                format_args!("[renium] export publish {name}: {:.1}ms", elapsed_ms(phase)),
            );
        };
        let phase = Instant::now();
        let virtual_scripts = self.virtual_scripts.take();
        let non_virtual_staged_paths: Vec<PathBuf> = match &virtual_scripts {
            Some(vs) => {
                let roots = vs.virtual_roots.lock_recover();
                let mut paths: Vec<PathBuf> = self
                    .publish_paths
                    .iter()
                    .filter(|path| !roots.iter().any(|root| path.starts_with(root)))
                    .cloned()
                    .collect();
                for root in roots.iter() {
                    let dir = self.project_root.join(root);
                    if let Ok(entries) = fs::read_dir(&dir) {
                        for entry in entries.flatten() {
                            if entry
                                .file_name()
                                .to_str()
                                .is_some_and(is_service_settings_file_name)
                            {
                                paths.push(root.join(entry.file_name()));
                            }
                        }
                    }
                }
                paths
            }
            None => self.publish_paths.clone(),
        };
        let (current, staged) = rayon::join(
            || collect_publish_hashes(project_root, &self.publish_paths),
            || collect_publish_hashes(&self.project_root, &non_virtual_staged_paths),
        );
        let mut current = current?;
        let mut staged = staged?;
        if let Some(vs) = &virtual_scripts {
            let entries = vs.staged_entries.lock_recover();
            for (path, state) in entries.iter() {
                staged.insert(path.clone(), state.clone());
            }
        }
        if !self.order.is_empty() {
            let stores = staged.keys().filter(|path| is_store_path(path));
            let referred = self.refer_as_the_files(project_root, stores.cloned().collect())?;
            refresh_publish_hashes(&self.project_root, &mut staged, &referred)?;
        }
        log_phase("current+staged hashes", phase);
        ensure_publish_entries_unchanged(&self.publish_baseline, &current, &self.publish_paths)?;
        if let Some(guard) = &self.pull_guard {
            guard.refuse_gone(&self.publish_paths, &current)?;
        }
        let backup_root = copy_root(&self.container.join("previous"), project_root);
        let mut settings_candidates = current
            .keys()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_service_settings_file_name)
                    && staged.contains_key(*path)
                    && current.get(*path) != staged.get(*path)
            })
            .cloned()
            .collect::<Vec<_>>();
        let phase = Instant::now();
        let alignments = if self.settings_already_aligned {
            &[][..]
        } else {
            settings_candidates.as_slice()
        };
        for relative in alignments {
            if self.placed.contains(relative) {
                continue;
            }
            let current_path = project_root.join(relative);
            let staged_path = self.project_root.join(relative);
            let current_bytes = fs::read(&current_path)
                .with_context(|| format!("Failed to read {}", current_path.display()))?;
            let staged_bytes = fs::read(&staged_path)
                .with_context(|| format!("Failed to read {}", staged_path.display()))?;
            match align_settings_bytes_to_reference(&current_bytes, &staged_bytes)
                .with_context(|| format!("Failed to align {}", relative.display()))?
            {
                SettingsAlignment::Equivalent => {
                    fs::copy(&current_path, &staged_path).with_context(|| {
                        format!("Failed to preserve equivalent {}", relative.display())
                    })?;
                }
                SettingsAlignment::Changed(aligned) => {
                    write_bytes_if_changed(&staged_path, &aligned)?;
                }
            }
        }
        refresh_publish_hashes(&self.project_root, &mut staged, alignments)?;
        let named = self.refer_into_left_stores(project_root, &settings_candidates, &staged)?;
        refresh_publish_hashes(&self.project_root, &mut staged, &named)?;
        log_phase("settings alignment", phase);
        let phase = Instant::now();
        let same_text: Vec<PathBuf> = current
            .par_iter()
            .filter(|(path, state)| {
                matches!(state, PublishEntryState::File { .. })
                    && staged.get(*path).is_some_and(|other| {
                        other != *state && matches!(other, PublishEntryState::File { .. })
                    })
                    && crate::automation::reconcile::is_source_path(path)
                    && same_source_text(&project_root.join(path), &self.project_root.join(path))
            })
            .map(|(path, _)| path.clone())
            .collect();
        for relative in same_text {
            copy_isolated_file(
                &project_root.join(&relative),
                &self.project_root.join(&relative),
            )?;
            staged.insert(relative.clone(), current[&relative].clone());
        }
        let guard = self.pull_guard.take();
        // A store that Studio left alone is no part of the pull.
        let beside = repair_reference_paths || guard.as_ref().is_some_and(|it| it.beside_moves);
        let (mut held_back, mut held_at_pull) = (Vec::new(), None);
        if let Some(guard) = &guard {
            (held_back, held_at_pull) =
                self.hold_back(guard, project_root, (&current, &mut staged))?;
            guard.leave_unkept(project_root, &self.project_root, (&current, &mut staged))?;
        }
        if self.stops_at_local_work
            && let Some(guard) = &guard
        {
            let (changed, _) = guard.changes(&current, &staged);
            ensure_no_local_work(&changed)?;
        }
        let Unsynced {
            kept,
            conflicts,
            mut gone,
            own,
            mut both,
            mut held,
            back,
            merged,
            unlike,
            beside_kept,
        } = match guard {
            Some(guard) => self.unsynced_paths(&guard, project_root, &current, &mut staged)?,
            None => Default::default(),
        };
        // The stage has them only as the copy of the files that it is.
        let unsent = ScopeSet::new(&self.not_sent_yet());
        both.retain(|path, _| !unsent.contains(path));
        log_phase("local work", phase);
        let phase = Instant::now();
        let mut left = kept.clone();
        let own_stores = !merged.is_empty() || kept.iter().any(|path| is_store_path(path));
        if repair_reference_paths || own_stores {
            settings_candidates
                .retain(|path| !kept.contains(path) && current.get(path) != staged.get(path));
            let reopened = std::cell::LazyCell::new(|| {
                let synced = self.last_sync.as_ref();
                synced.map(|synced| lost_digests(project_root, synced))
            });
            let lost = (staged.iter())
                .filter(|(path, state)| {
                    matches!(state, PublishEntryState::File { .. })
                        && is_store_path(path)
                        && !current.contains_key(*path)
                        && !kept.contains(path)
                })
                .map(|(path, _)| {
                    let last = self.last_sync.as_ref().and_then(|last| {
                        let before = reopened.as_ref().and_then(|lost| lost.get(path));
                        (before.and_then(|digest| last.kept_as(path, digest)))
                            .or_else(|| last.kept(path))
                    });
                    (path.clone(), last)
                })
                .collect::<Vec<_>>();
            let stores = PulledStores {
                changed: &settings_candidates,
                lost: &lost,
                kept: &kept,
                merged: &merged,
                beside,
            };
            let ([repaired, mut unsynced], mut studio) =
                self.stage_moved_reference_updates(project_root, &stores)?;
            studio.retain(|path, _| !held.contains_key(path));
            held.extend(studio);
            refresh_publish_hashes(project_root, &mut current, &repaired)?;
            refresh_publish_hashes(&self.project_root, &mut staged, &repaired)?;
            left.retain(|path| !repaired.contains(path));
            // They would count as sent.
            gone.append(&mut unsynced);
        }
        let returned = self.returned_stores(&kept, (&current, &staged));
        let referred = self.refer_out_of_returned(project_root, returned, |store| {
            staged.contains_key(store) && !kept.iter().any(|kept| kept == store)
        })?;
        refresh_publish_hashes(&self.project_root, &mut staged, &referred)?;
        log_phase("reference repair", phase);
        let phase = Instant::now();
        let (operation_paths, mut preserved) = split_preserved_paths(
            publish_operation_paths(&current, &staged),
            &left,
            &current,
            &staged,
        );
        preserved.extend((kept.iter()).filter(|path| !left.contains(path)).cloned());
        preserved.extend(own);
        preserved.extend(conflicts.iter().cloned());
        preserved.sort_unstable();
        preserved.dedup();
        let is_part = |path: &&PathBuf| config::project_part(path).is_some();
        let parts = operation_paths.iter().filter(is_part).cloned();
        let parts = parts.collect::<Vec<_>>();
        let operation_paths =
            self.stage_project_files(project_root, operation_paths, &mut current, &mut staged)?;
        let mut directory_swaps = publish_directory_swaps(
            project_root,
            &self.project_root,
            &self.publish_paths,
            &current,
            &staged,
            &operation_paths,
        )?;
        directory_swaps.retain(|dir| {
            !preserved.iter().any(|kept| kept.starts_with(dir))
                && !virtual_scripts
                    .as_ref()
                    .is_some_and(|vs| vs.has_skipped_under(dir))
        });
        let mut write_paths = operation_paths
            .iter()
            .map(|path| {
                directory_swaps
                    .iter()
                    .find(|directory| path.starts_with(directory))
                    .unwrap_or(path)
                    .clone()
            })
            .collect::<Vec<_>>();
        normalize_owned_paths(&mut write_paths);
        let written = match self.keeps_written {
            true => capture_snapshot(&self.project_root, &[&operation_paths[..], &parts].concat())?,
            false => ProjectSnapshot::default(),
        };
        // A directory swap also replaces its directory entries. Recheck that
        // entire footprint, including files added since the original snapshot.
        let concurrency_paths = write_paths
            .iter()
            .filter(|path| path.as_path() != Path::new("sourcemap.json"))
            .cloned()
            .collect::<Vec<_>>();
        #[cfg(test)]
        publication_step(PublicationStep::BeforeConcurrencyCheck);
        // An edit of one of these stores is written before the check, or it
        // waits and reads the published store.
        let stores = (write_paths.iter())
            .filter(|path| is_store_path(path))
            .map(|path| project_root.join(path))
            .collect::<Vec<_>>();
        let _locks = acquire_settings_file_locks(stores.iter().map(PathBuf::as_path))?;
        let (latest, stamps) = collect_publish_entries(project_root, &concurrency_paths)?;
        ensure_publish_entries_unchanged(&current, &latest, &concurrency_paths)?;
        log_phase("concurrency check", phase);
        let phase = Instant::now();
        let kept_back = match conflicts.is_empty() && self.studio_overrides.is_empty() {
            true => self.studio_side(&preserved, &held, (&staged, &beside_kept))?,
            false => None,
        };
        let operated = ScopeSet::new(&operation_paths);
        let expected = (current.beside(&staged))
            .filter(|(path, _)| config::project_part(path).is_none() && operated.contains(path))
            .map(|(path, [_, staged])| (path.clone(), staged.cloned()))
            .collect();
        let changed_roots = operation_paths.clone();
        log_phase("final staging plan", phase);
        let swapping = crate::app::profile::span("files put in place");
        let mut swaps = Vec::<Swap>::new();
        let phase = Instant::now();
        crate::project::version_control::wait_while_git_reads(project_root);
        let mut exchanges = cfg!(unix);
        let destination_of = |relative: &PathBuf| {
            let destination = project_root.join(relative);
            match self.project_root.join(relative).is_file() {
                true => written_place(&destination).into_owned(),
                false => destination,
            }
        };
        let begun = history::Swaps::of(
            &self.container,
            [&self.project_root, &backup_root],
            (write_paths.iter()).map(|relative| (relative.clone(), destination_of(relative))),
        );
        let begun = history::begin_swaps(project_root, begun)?;
        // A folder may take project files along.
        let moves_projects = write_paths.iter().any(|path| {
            let mut entries = [&current, &staged].into_iter().flat_map(|at| at.get(path));
            config::is_nested_project_path(path) || entries.any(|entry| entry.kind() != Kind::File)
        });
        let publish_result = (|| -> Result<()> {
            for relative in &write_paths {
                let staged = self.project_root.join(relative);
                let destination = destination_of(relative);
                if let Some(parent) = destination.parent() {
                    make_folder(parent)?;
                }
                #[cfg(test)]
                publication_step(PublicationStep::MoveAside(relative.clone()));
                let replacement = fs::symlink_metadata(&staged).ok();
                // This isolated subtree is consumed exactly once. Moving it
                // avoids both recursive copying and deleting that copy.
                let movable = replacement
                    .as_ref()
                    .is_some_and(|staged| !staged.is_dir() || directory_swaps.contains(relative));
                let replaces = fs::symlink_metadata(&destination).is_ok();
                let backup = backup_root.join(relative);
                if replaces {
                    if let Some(parent) = backup.parent() {
                        make_folder(parent)?;
                    }
                    self.active = false;
                }
                if cfg!(target_os = "linux") && replaces && destination.is_dir() {
                    tell_watchers(project_root, relative, &current);
                }
                // The replacement goes where the path it replaces is kept, and
                // the two change places in one step: a Git command that found
                // the path missing would take it for deleted.
                let waits =
                    exchanges && replaces && movable && fs::rename(&staged, &backup).is_ok();
                #[cfg(test)]
                if waits {
                    publication_step(PublicationStep::Exchange(relative.clone()));
                }
                let mut placed = waits && exchange(&destination, &backup).is_ok();
                if waits && !placed {
                    exchanges = false;
                    reach(&backup, |at| fs::rename(at, &staged))?;
                }
                if replaces && !placed {
                    retry_denied(|| fs::rename(&destination, &backup))
                        .with_context(|| format!("Failed to preserve {}", destination.display()))?;
                }
                swaps.push(Swap {
                    destination: destination.clone(),
                    relative: relative.clone(),
                    backup: replaces.then_some(backup),
                    placed,
                });
                #[cfg(test)]
                if replaces && !placed {
                    publication_step(PublicationStep::MovedAside(relative.clone()));
                }
                if replacement.is_some() {
                    placed = placed
                        || place_staged(&staged, &destination, movable).with_context(|| {
                            format!("Failed to publish staged path {}", relative.display())
                        })?;
                    if !placed {
                        return Err(ProjectFilesChanged(relative.display().to_string()).into());
                    }
                    if let Some(swap) = swaps.last_mut() {
                        swap.placed = true;
                    }
                    if cfg!(not(target_os = "linux")) && replaces && destination.is_dir() {
                        tell_watchers(project_root, relative, &current);
                    }
                    #[cfg(test)]
                    publication_step(PublicationStep::PublishedIn(relative.clone()));
                }
                // A file saved since the concurrency check is the one moved
                // aside: put it back rather than replace it. Tools rewrite the
                // sourcemap at any time, which that check leaves out too.
                if replaces && relative.as_path() != Path::new("sourcemap.json") {
                    moved_aside_unchanged(&backup_root, relative, &current, &stamps)?;
                }
            }
            #[cfg(test)]
            publication_step(PublicationStep::Swapped);
            Ok(())
        })();
        if moves_projects {
            list_again();
        }
        if let Err(error) = publish_result {
            let failures = self.roll_back(project_root, &swaps, &staged);
            if !failures.is_empty() {
                return Err(IncompleteRollback {
                    container: self.container.clone(),
                    failures,
                    cause: format!("{error:#}"),
                }
                .into());
            }
            begun.into_iter().for_each(history::Unfinished::done);
            self.active = true;
            return Err(error);
        }
        begun.into_iter().for_each(history::Unfinished::done);
        log_phase("file swaps", phase);
        // Without Git, or with one that fails, there is nothing to tell it.
        let _ = git_filter::look_again(project_root, &backup_root, &settings_candidates);
        drop(swapping);
        self.active = false;
        // Backups live under the container, so discarding it removes them too.
        debug_assert!(swaps.iter().all(|swap| {
            swap.backup
                .as_ref()
                .is_none_or(|backup| backup.starts_with(&self.container))
        }));
        log_timing_ms("export project stage publish", elapsed_ms(started));
        // A kept-back store was not written, so its Studio override must not
        // advance the reconciliation baseline either.
        let mut studio_overrides = std::mem::take(&mut self.studio_overrides);
        studio_overrides.retain(|path, _| {
            !kept
                .iter()
                .any(|kept| path.starts_with(kept) || kept.starts_with(path))
        });
        studio_overrides.extend(held);
        Ok(PublishedProjectChanges {
            kept_back,
            changed_roots,
            expected,
            read_only_links_restored: std::mem::take(&mut self.restored_links),
            studio_overrides,
            preserved,
            gone,
            conflicts,
            synced: false,
            unheld: Vec::new(),
            held_back,
            held_at_pull,
            history_id: None,
            previous: Some(PublishBackups {
                root: backup_root,
                container: self.container.clone(),
                sent_as: self.sent_as.take(),
            }),
            publish_paths: std::mem::take(&mut self.publish_paths),
            settled: staged,
            both,
            back,
            unlike,
            written,
        })
    }

    /// What Studio holds at the paths `preserved`, `beside_kept` and where a merge
    /// left more in the files, which `held` tells; `None` where the stage does not
    /// have it.
    fn studio_side(
        &self,
        preserved: &[PathBuf],
        held: &StudioOverrides,
        (staged, beside_kept): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
    ) -> Result<Option<StudioOverrides>> {
        let mut studio = held.clone();
        let is_folder = |state: &PublishEntryState| *state == PublishEntryState::Directory;
        let (folders, files) =
            (beside_kept.iter()).partition::<Vec<_>, _>(|(_, state)| is_folder(state));
        let paths = files.iter().map(|(path, _)| (*path).clone());
        let mut beside = capture_snapshot(&self.project_root, &paths.collect::<Vec<_>>())?;
        for (path, state) in files {
            let entry = beside.entries.remove(path);
            if entry.as_ref().map(entry_publish_state).as_ref() != Some(state) {
                return Ok(None);
            }
            studio.insert(path.clone(), entry);
        }
        let folders = folders.into_iter().map(|(path, _)| path.clone());
        studio.extend(folders.map(|path| (path, Some(SnapshotEntry::Directory))));
        for path in preserved.iter() {
            if held.contains_key(path) || beside_kept.contains_key(path) {
                continue;
            }
            let mut stage = capture_snapshot(&self.project_root, std::slice::from_ref(path))?;
            let entry = stage.entries.remove(path);
            if entry.as_ref().map(entry_publish_state).as_ref() != staged.get(path) {
                return Ok(None);
            }
            studio.insert(path.clone(), entry);
        }
        Ok(Some(studio))
    }

    /// Puts the project files in place of their parts among `operations`:
    /// each as the project has it, with those parts as staged.
    fn stage_project_files(
        &self,
        project_root: &Path,
        operations: Vec<PathBuf>,
        current: &mut PathMap<PublishEntryState>,
        staged: &mut PathMap<PublishEntryState>,
    ) -> Result<Vec<PathBuf>> {
        let (parts, mut operations) = (operations.into_iter())
            .partition::<Vec<_>, _>(|path| config::project_part(path).is_some());
        current.retain(|path, _| config::project_part(path).is_none());
        if parts.is_empty() {
            return Ok(operations);
        }
        let mut read = config::ProjectParts::default();
        let parts = (parts.into_iter())
            .map(|part| Ok((read.read(&self.project_root, &part)?, part)))
            .collect::<Result<Vec<_>>>()?;
        let files = parts
            .iter()
            .filter_map(|(_, part)| config::project_part(part))
            .map(|(file, _)| file.to_path_buf())
            .collect::<BTreeSet<_>>();
        for file in &files {
            reach(project_root.join(file), |at| {
                fs::copy(at, self.project_root.join(file))
            })?;
        }
        config::write_project_parts(
            &self.project_root,
            (parts.iter()).map(|(bytes, part)| (part.as_path(), bytes.as_deref())),
        )?;
        let files = files.into_iter().collect::<Vec<_>>();
        current.extend(collect_publish_hashes(project_root, &files)?);
        operations.extend(files);
        let written = (parts.into_iter().map(|(_, part)| part)).chain(operations.iter().cloned());
        let written = written.collect::<Vec<_>>();
        staged.extend(collect_publish_hashes(&self.project_root, &written)?);
        Ok(operations)
    }

    /// Has what Studio's switches hold back stand as at the last sync, and
    /// tells the files that differ by it.
    fn hold_back(
        &self,
        guard: &PullGuard,
        project_root: &Path,
        (current, staged): (&PathMap<PublishEntryState>, &mut PathMap<PublishEntryState>),
    ) -> Result<(Vec<PathBuf>, Option<HeldAtPull>)> {
        let told = guard.held_back.as_ref();
        let told = told.and_then(|(switches, state)| Some(((*switches.get()?)?, state)));
        let Some((held, state)) = told else {
            return Ok(Default::default());
        };
        let scope = ScopeSet::new(&self.publish_paths);
        let gives_values = |path: &PathBuf| is_store_path(path) || config::is_described_json(path);
        if !staged.keys().any(gives_values) {
            let mut stood = Stood::default();
            stood.keep_apart(state, &scope)?;
            return Ok((Vec::new(), stood.held_at_pull(held)));
        }
        let last = guard.last_sync.clone();
        let Some(last) = last.or_else(|| last_synced_files(state)) else {
            return Ok(Default::default());
        };
        let read = |root: &Path, path: &Path| -> Result<Option<FileBytes>> {
            let mut held = capture_snapshot(root, &[path.to_path_buf()])?;
            Ok(match held.entries.remove(path) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes),
                _ => None,
            })
        };
        let files = |path: &Path| read(project_root, path);
        let studio = |path: &Path| match read(&self.project_root, path)? {
            None if current.get(path) == staged.get(path) => read(project_root, path),
            staged => Ok(staged),
        };
        let mut stood = held.stand_in(
            project_root,
            (staged.iter())
                .filter(|(path, state)| publish_digest(Some(state)) != last.digest(path))
                .map(|(path, _)| path),
            (&last, &scope),
            [&files, &studio],
        )?;
        if guard.reads_together && !stood.unread.is_empty() {
            return Err(CameFromUnread(stood.unread).into());
        }
        let sourcemap = Path::new("sourcemap.json");
        if stood.restructured
            && let Some(state) = current.get(sourcemap)
        {
            reach(project_root.join(sourcemap), |at| {
                fs::copy(at, self.project_root.join(sourcemap))
            })?;
            staged.insert(sourcemap.to_path_buf(), state.clone());
        }
        let states = (PublishEntryState::Directory, |bytes: &FileBytes| {
            file_publish_state(bytes)
        });
        stood.keep_apart(state, &scope)?;
        let there = stood.held_at_pull(held);
        let held_back = stood.place((&self.project_root, &scope), staged, states)?;
        Ok((held_back, there))
    }

    /// Merges what the files and Studio changed since the last sync, and what
    /// the files keep of the rest.
    fn unsynced_paths(
        &self,
        guard: &PullGuard,
        project_root: &Path,
        current: &PathMap<PublishEntryState>,
        staged: &mut PathMap<PublishEntryState>,
    ) -> Result<Unsynced> {
        guard.refuse_moved_on_both_sides(project_root, [current, staged])?;
        let (mut kept, mut conflicts) = guard.changes(current, staged);
        let mut found = Unsynced::default();
        let mut merged = ScopeSet::new([]);
        let naming = self
            .loaded
            .as_ref()
            .map(|loaded| config::project_script_naming(&loaded.project))
            .unwrap_or_default();
        // What an edited store has may have come from one the files lost.
        let mut lost = guard.lost_stores(current, staged);
        if !kept.iter().any(|path| is_store_path(path))
            && !guard.changed_form(project_root, &lost, &kept)
        {
            lost.clear();
        }
        // Beside a store that stays, Studio's text is no file of its own where
        // the script goes by the other form of it.
        let edits_other_form = || {
            let forms = scripts_in_another_form(current.keys(), current, staged, &naming);
            kept.iter().any(|path| is_store_path(path))
                && forms.iter().any(|(local, studio)| {
                    publish_digest(current.get(local)) != publish_digest(staged.get(studio))
                })
        };
        let mut merges = !conflicts.is_empty() || !lost.is_empty() || edits_other_form();
        let mut moved = self.moved_beside(project_root, &kept, (current, staged), &naming)?;
        merges |= !moved.is_empty();
        // Studio may have a script that the files removed at another place.
        let removed =
            guard.gone_on_both_sides(project_root, &self.publish_paths, [current, staged]);
        let mut elsewhere =
            self.stores_of_moved(guard, project_root, &removed, (current, staged), &naming)?;
        merges |= !elsewhere.is_empty();
        // One both sides took out of a store says nothing there of where it went.
        let edited = (current.iter())
            .filter(|(path, state)| is_store_path(path) && !guard.synced(path, Some(state)));
        let edited = edited.map(|(path, _)| path).collect::<Vec<_>>();
        if let Some(files) = guard.last_sync.as_ref().filter(|_| !edited.is_empty()) {
            let changed = |(path, state): &(&PathBuf, &PublishEntryState)| {
                is_store_path(path) && current.get(*path) != Some(*state)
            };
            let stores = staged.iter().filter(changed).map(|(path, _)| path);
            let stores = stores.collect::<Vec<_>>();
            let sides = [project_root, &self.project_root];
            if stores.len() > 1 && kept.iter().any(|path| is_store_path(path)) {
                elsewhere.extend(stores_beside_put_back(files, sides, &stores)?);
            }
            elsewhere.extend(stores_with_removed(files, sides, &edited, &stores)?);
            merges |= !elsewhere.is_empty();
        }
        let known = kept.len();
        let mut apart = StoresApart::new();
        if let Some(files) = guard.last_sync.as_ref().filter(|_| merges) {
            let forms = scripts_in_another_form(&kept, current, staged, &naming);
            let studio = forms.iter().map(|(_, studio)| studio);
            let edited = kept.iter().chain(studio).chain(lost);
            let edited = edited.chain(&elsewhere).chain(&moved).cloned();
            let edited = edited.collect();
            let left = |store: &Path| {
                guard.leaves_missing_stores
                    && files.hashes.contains_key(store)
                    && !current.contains_key(store)
            };
            let scope = edited_services(project_root, edited, (current, staged), left);
            if let Some((pulled, held, merged_apart, unlike)) = self.merge_edits(
                guard,
                files,
                (&scope, &forms),
                (project_root, current),
                staged,
            )? {
                kept.retain(|path| !scope.contains(path));
                conflicts.retain(|path| !scope.contains(path));
                conflicts.extend(pulled.conflicts);
                (found.own, found.both, found.held) = (pulled.own, pulled.settled, held);
                (found.back, found.unlike) = (pulled.back, unlike);
                let stores = staged.keys().filter(|path| is_store_path(path));
                found.merged = stores
                    .filter(|path| scope.contains(path))
                    .cloned()
                    .collect();
                (merged, apart) = (scope, merged_apart);
            }
        }
        let synced = guard.last_sync.iter().flat_map(|files| files.hashes.keys());
        let left = |path: &&PathBuf| {
            !merged.contains(path) && !current.contains_key(*path) && !guard.is_lost(path, current)
        };
        let synced = synced.filter(left);
        let synced = synced.collect::<Vec<_>>();
        let own = (kept.iter().chain(synced.iter().copied())).cloned();
        let own = own.collect::<Vec<_>>();
        for (local, studio) in scripts_in_another_form(&own, current, staged, &naming) {
            let here = current.contains_key(&studio);
            if here && !kept.contains(&studio) {
                continue;
            }
            let forms = [&local, &studio].into_iter();
            (found.gone).extend(forms.filter(|path| !current.contains_key(*path)).cloned());
            if here {
                continue;
            }
            if !conflicts.contains(&local) && !guard.synced(&studio, staged.get(&studio)) {
                conflicts.push(local);
            }
            if let Some(state) = staged.remove(&studio) {
                found.beside_kept.insert(studio.clone(), state);
            }
            kept.push(studio);
        }
        if merges || kept.len() != known {
            moved = self.moved_beside(project_root, &kept, (current, staged), &naming)?;
        }
        kept.extend(moved);
        let roots = self.source_roots(project_root)?;
        let synced = synced.into_iter();
        let (gone, beside_kept) = keep_scripts_of_kept_stores(
            (project_root, &roots),
            &kept,
            current,
            staged,
            synced.filter(|path| crate::automation::reconcile::is_source_path(path)),
        );
        found.gone.extend(gone);
        found.beside_kept.extend(beside_kept);
        found.gone.sort_unstable();
        found.gone.dedup();
        (found.kept, found.conflicts) = (kept, conflicts);
        self.name_as_the_files(guard, project_root, (current, staged), (&mut found, apart))?;
        if guard.reads_a_part {
            let sides = (current, &*staged);
            self.leave_unseen(guard, project_root, &removed, sides, &naming, &mut found)?;
        }
        Ok(found)
    }

    /// Has the last sync hold on to what the files removed and Studio no longer
    /// has where it was: Studio may have it in a service that the pull did not
    /// read, where it would seem new to the next one.
    fn leave_unseen(
        &self,
        guard: &PullGuard,
        project_root: &Path,
        removed: &[PathBuf],
        (current, staged): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
        naming: &config::ProjectScriptNaming,
        found: &mut Unsynced,
    ) -> Result<()> {
        let Some(files) = &guard.last_sync else {
            return Ok(());
        };
        let removed = (removed.iter())
            .filter_map(|path| script_instance(path, naming))
            .collect::<HashSet<_>>();
        let staged_store = |path: &Path| {
            let file = Some(self.project_root.join(path)).filter(|file| file.is_file());
            contents::read(&file.unwrap_or_else(|| project_root.join(path)))
        };
        let scope = ScopeSet::new(&self.publish_paths);
        let stores = files.hashes.keys().filter(|path| {
            is_store_path(path)
                && scope.contains(path)
                && current.contains_key(*path)
                && staged.contains_key(*path)
                && !found.kept.contains(path)
                && (!removed.is_empty() || !guard.synced(path, current.get(*path)))
        });
        for path in stores.cloned().collect::<Vec<_>>() {
            let now = staged_store(&path)?;
            let now = match found.both.get(&path) {
                Some(Some(digest)) if now.sha256() != digest => files.kept_as(&path, digest),
                Some(None) => None,
                _ => Some(now),
            };
            let (Some(was), Some(now)) = (files.kept(&path), now) else {
                continue;
            };
            let here = contents::read(&project_root.join(&path))?;
            if same_structure_frame(&was, &now) {
                continue;
            }
            let named =
                || crate::automation::reconcile::script_paths_in(was.to_vec(), project_root, &path);
            let mut scripts = match removed.is_empty() {
                true => HashMap::new(),
                false => named()?,
            };
            let is_gone = |path: &Path| {
                script_instance(path, naming).is_some_and(|name| removed.contains(&name))
            };
            let gone = (scripts.iter().filter(|(_, path)| is_gone(path)))
                .map(|(id, _)| id.clone())
                .collect();
            let others = staged.iter().filter(|(other, state)| {
                is_store_path(other) && **other != path && current.get(*other) != Some(*state)
            });
            let seen = others.map(|(other, _)| staged_store(other));
            let seen = seen.collect::<std::io::Result<Vec<_>>>()?;
            let sides = [was.clone(), here, now];
            let left = crate::automation::reconcile::with_removed_unseen(sides, &gone, &seen)?;
            let Some((store, left, holds_scripts)) = left else {
                continue;
            };
            if removed.is_empty() && holds_scripts {
                scripts = named()?;
            }
            let digest = files.keep(&path, store)?;
            found.both.insert(path, Some(digest));
            let scripts = scripts.into_iter().filter(|(id, _)| left.contains(id));
            found.gone.extend(scripts.map(|(_, path)| path));
        }
        Ok(())
    }

    /// The stores that had the scripts `removed` at the last sync and those
    /// that have them in Studio now.
    fn stores_of_moved(
        &self,
        guard: &PullGuard,
        project_root: &Path,
        removed: &[PathBuf],
        (current, staged): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
        naming: &config::ProjectScriptNaming,
    ) -> Result<BTreeSet<PathBuf>> {
        use crate::automation::reconcile::{is_source_path, script_paths_in};
        let mut found = BTreeSet::new();
        let Some(files) = guard.last_sync.as_ref().filter(|_| !removed.is_empty()) else {
            return Ok(found);
        };
        let removed = (removed.iter())
            .filter_map(|path| script_instance(path, naming))
            .collect::<HashSet<_>>();
        let mut had = HashMap::new();
        let mut has = Vec::new();
        for (store, folder) in script_folders(project_root, staged.keys()) {
            if current.get(store) == staged.get(store) {
                continue;
            }
            let has_new = (staged.at_and_below(&folder))
                .any(|(path, state)| is_source_path(path) && current.get(path) != Some(state));
            if has_new {
                has.push(store);
            }
            let holds = |(at, _): &(String, String)| {
                Path::new(at).starts_with(folder.to_string_lossy().to_lowercase())
            };
            if let Some(held) = files.kept(store).filter(|_| removed.iter().any(holds)) {
                let scripts = script_paths_in(held.to_vec(), project_root, store)?;
                let scripts = scripts.into_iter().filter(|(_, path)| {
                    script_instance(path, naming).is_some_and(|name| removed.contains(&name))
                });
                had.extend(scripts.map(|(id, _)| (id, store)));
            }
        }
        for store in has.into_iter().filter(|_| !had.is_empty()) {
            let held = fs::read(self.project_root.join(store))?;
            for id in script_paths_in(held, project_root, store)?.keys() {
                if let Some(from) = had.get(id) {
                    found.extend([(*from).clone(), store.clone()]);
                }
            }
        }
        Ok(found)
    }

    /// Has the stores that the pull writes name what the files have elsewhere
    /// than Studio, and keep there, by its place in the files. Both sides hold
    /// them as Studio does.
    fn name_as_the_files(
        &self,
        guard: &PullGuard,
        project_root: &Path,
        (current, staged): (&PathMap<PublishEntryState>, &mut PathMap<PublishEntryState>),
        (found, mut apart): (&mut Unsynced, StoresApart),
    ) -> Result<()> {
        let Some(files) = &guard.last_sync else {
            return Ok(());
        };
        let is_written = |(path, state): &(&PathBuf, &PublishEntryState)| {
            is_store_path(path) && !found.kept.contains(path) && current.get(*path) != Some(*state)
        };
        let written = staged.iter().filter(is_written);
        let written = written.map(|(path, _)| path.clone()).collect::<Vec<_>>();
        if written.is_empty() {
            return Ok(());
        }
        for path in files.hashes.keys().filter(|path| is_store_path(path)) {
            let here = project_root.join(path);
            let read = |file: &Path| anyhow::Ok(read_file_if_present(file)?.map(FileBytes::from));
            let sides = if found.kept.contains(path) {
                [read(&self.project_root.join(path))?, read(&here)?]
            } else if guard.beside_moves && !self.publish_baseline.contains_key(path) {
                let is = read(&here)?;
                let same = is.as_ref().map(FileBytes::sha256) == files.digest(path);
                [files.kept(path).filter(|_| !same), is]
            } else {
                continue;
            };
            if let [Some(was), Some(is)] = sides
                && !same_structure_frame(&was, &is)
            {
                let [was, is] = [was, is].map(|store| SettingsBytecode::decode_structure(&store));
                apart.push((here, [was?, is?]));
            }
        }
        let places = PlacesTaken::between(apart)?;
        for path in written.into_iter().filter(|_| !places.is_empty()) {
            let file = self.project_root.join(&path);
            let was = reach(&file, |at| fs::read(at))?;
            let Some(now) = places.named_in_store(&was)? else {
                continue;
            };
            write_bytes_if_changed(&file, &now)?;
            staged.insert(path.clone(), file_publish_state(&now));
            let digest = files.keep(&path, &was)?;
            found.both.or_insert(path.clone(), Some(digest));
            let was = SnapshotEntry::file(was);
            found.held.or_insert(path, Some(was));
        }
        Ok(())
    }

    /// The stores and scripts to keep with those `kept`: the stores that
    /// `stay_together` with them, and what belongs to one where a script goes
    /// by another file in Studio's store than in the one here, or its file by
    /// another script: a file goes by the place of its script among namesakes,
    /// so one of Studio's put beside the others here would hold the text of
    /// another script.
    fn moved_beside(
        &self,
        project_root: &Path,
        kept: &[PathBuf],
        (current, staged): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
        naming: &config::ProjectScriptNaming,
    ) -> Result<Vec<PathBuf>> {
        use crate::automation::reconcile::{hold_same_scripts, is_source_path, script_paths_in};
        let mut moved = Vec::new();
        if kept.is_empty() {
            return Ok(moved);
        }
        let kept = kept.iter().collect::<HashSet<_>>();
        let mut gone = HashMap::new();
        let differs = |path: &&PathBuf| current.get(*path) != staged.get(*path);
        for store in staged.keys().filter(|path| is_store_path(path)) {
            let folder = crate::project::storage::source_directory(&project_root.join(store));
            let is_of_it = |path: &PathBuf| {
                is_source_path(path) && project_root.join(path).starts_with(&folder)
            };
            let edited = (kept.iter().filter(|path| is_of_it(path)))
                .filter_map(|path| script_instance(path, naming))
                .collect::<HashSet<_>>();
            let keeps_store = kept.contains(store);
            if !current.contains_key(store)
                || !differs(&store)
                || (edited.is_empty() && !keeps_store)
            {
                continue;
            }
            let scripts = (current.keys())
                .chain(staged.keys().filter(|path| !current.contains_key(*path)))
                .filter(|path| is_of_it(path) && differs(path));
            let others = (scripts.chain([store]))
                .filter(|path| !kept.contains(path))
                .collect::<Vec<_>>();
            if others.is_empty() {
                continue;
            }
            let [here, there] = [project_root, &self.project_root].map(|root| root.join(store));
            let (here, there) = (
                reach(here, |at| fs::read(at))?,
                reach(there, |at| fs::read(at))?,
            );
            if hold_same_scripts(&here, &there) {
                continue;
            }
            let [here, there] = [here, there].map(|held| {
                let paths = script_paths_in(held, project_root, store)?.into_iter();
                let named =
                    paths.filter_map(|(id, path)| Some((id, script_instance(&path, naming)?)));
                anyhow::Ok(named.collect::<HashMap<_, _>>())
            });
            let (here, there) = (here?, there?);
            let left = (here.iter())
                .filter(|(id, name)| edited.contains(name) && !there.contains_key(*id))
                .map(|(id, _)| id.clone())
                .collect::<HashSet<_>>();
            gone.extend((!left.is_empty()).then_some((store, left)));
            let by_name = (there.iter())
                .map(|(id, name)| (name, id))
                .collect::<HashMap<_, _>>();
            let stands_elsewhere = |(id, name): (&String, &(String, String))| {
                (keeps_store || edited.contains(name))
                    && (there.get(id).is_some_and(|now| now != name)
                        || by_name.get(name).is_some_and(|now| *now != id))
            };
            if here.iter().any(stands_elsewhere) {
                moved.extend(others.into_iter().cloned());
            }
        }
        let stores = staged.keys().filter(|path| is_store_path(path));
        let stores = stores.filter(differs).collect::<Vec<_>>();
        let stays = |path: &PathBuf| kept.contains(path) || moved.contains(path);
        let is_to_stay = |path: &&PathBuf| stays(path) || gone.contains_key(path);
        if stores.len() < 2 || !stores.iter().any(is_to_stay) {
            return Ok(moved);
        }
        let stores = stores.into_iter().map(|path| {
            let read = |root: &Path| read_file_if_present(&root.join(path));
            let sides = [read(project_root)?, read(&self.project_root)?];
            anyhow::Ok(PulledStore {
                path,
                sides: sides.map(|store| store.map(Into::into)),
                edited: gone.get(path).cloned().unwrap_or_default(),
                is_kept: stays(path),
            })
        });
        let with = stay_together(&stores.collect::<Result<Vec<_>>>()?)?;
        moved.extend(with.into_iter().cloned());
        Ok(moved)
    }

    /// Merges the files under `scope` into what the stage holds of them: what
    /// Studio changed since the last sync beside what the files did. A script
    /// that Studio has in another form, as one of `forms` or since it moved in
    /// the files, stays in the files' one. Also answers the stores that have
    /// instances elsewhere than Studio's then.
    fn merge_edits(
        &self,
        guard: &PullGuard,
        files: &SyncedFiles,
        (scope, forms): (&ScopeSet, &[(PathBuf, PathBuf)]),
        (project_root, current): (&Path, &PathMap<PublishEntryState>),
        staged: &mut PathMap<PublishEntryState>,
    ) -> Result<Option<Merged>> {
        // A staged script that is as the project has it was not written.
        let mut project = held_snapshot(current, scope, [project_root, project_root])?;
        let mut studio = held_snapshot(staged, scope, [&self.project_root, project_root])?;
        let named = name_moved_as_last(&mut studio, &project, files)?;
        apply_snapshot_paths(&self.project_root, &named, &studio)?;
        for path in named {
            let state = studio.entries.get(&path).map(entry_publish_state);
            staged.extend(state.map(|state| (path, state)));
        }
        let lost = |path: &Path| guard.is_lost(path, current);
        let apart = self.order.iter().filter(|(_, apart)| apart.namesakes);
        let apart = ScopeSet::new(apart.map(|(path, _)| path));
        let here = held_snapshot(current, &apart, [project_root, project_root])?;
        let there = held_snapshot(staged, &apart, [&self.project_root, project_root])?;
        let beside = |service: &str| {
            let store = (staged.keys()).find(|path| is_store_of(path, service));
            let Some(store) = store else {
                return Ok([None, None]);
            };
            let held = reach(project_root.join(store), |at| unless_gone(fs::read(at)))?;
            let after = reach(self.project_root.join(store), |at| {
                unless_gone(fs::read(at))
            })?;
            Ok([held.clone(), after.or(held)].map(|store| store.map(Into::into)))
        };
        // A Studio that opened without them never had them deleted.
        let synced = |path: &Path| {
            let other = crate::automation::reconcile::other_file_form(path);
            files.hashes.contains_key(path)
                || other.is_some_and(|other| files.hashes.contains_key(&other))
        };
        let waiting = (guard.waiting.iter())
            .filter(|[was, _]| scope.contains(was) && !synced(was))
            .filter(|[was, _]| !studio.entries.contains_key(was))
            .filter_map(|[was, file]| Some((was, fs::read(project_root.join(file)).ok()?)))
            .collect::<Vec<_>>();
        for (path, text) in &waiting {
            (project.entries).insert((*path).clone(), SnapshotEntry::file(text.as_slice()));
        }
        let (sides, apart) = ((project, &studio), [&here, &there]);
        let Some(mut pulled) = pulled_edits(files, scope, sides, apart, &lost, &beside)? else {
            return Ok(None);
        };
        for (path, _) in &waiting {
            pulled.files.entries.remove(*path);
            pulled.settled.remove(*path);
            pulled.own.retain(|own| own != *path);
        }
        let mut both = (files.hashes.keys())
            .filter(|path| scope.contains(path))
            .map(|path| (path.clone(), None))
            .collect::<SettledFiles>();
        both.extend(studio.entries.keys().map(|path| {
            let digest = publish_digest(staged.get(path));
            (path.clone(), digest.map(str::to_owned))
        }));
        both.append(&mut pulled.settled);
        for (local, studio) in forms {
            let merged = &mut pulled.files.entries;
            if !merged.contains_key(local) || merged.remove(studio).is_none() {
                continue;
            }
            let last = files.hashes.get(studio).or(files.hashes.get(local));
            if last.map(String::as_str) != publish_digest(staged.get(studio)) {
                pulled.conflicts.push(local.clone());
                both.insert(studio.clone(), last.cloned());
            }
        }
        pulled.settled = both;
        let merged = &mut pulled.files.entries;
        let left_out = keep_file_forms(merged, current);
        pulled.own.retain(|path| !left_out.contains(path));
        let folders = (forms.iter().map(|(_, studio)| studio))
            .chain(&left_out)
            .filter_map(|path| path.parent())
            .chain(
                waiting
                    .iter()
                    .flat_map(|(path, _)| path.ancestors().skip(1)),
            )
            .filter(|folder| !current.contains_key(*folder));
        for folder in folders {
            if merged.below(folder).next().is_none() {
                merged.remove(folder);
            }
        }
        let merged = &pulled.files.entries;
        let unlike = studio
            .unlike(&pulled.files)
            .cloned()
            .collect::<HashSet<_>>();
        for path in &unlike {
            if let Some(SnapshotEntry::File(bytes)) = studio.entries.get(path)
                && !crate::automation::reconcile::is_source_path(path)
            {
                files.keep(path, bytes)?;
            }
            // A store without work of its own says what Studio does, and the
            // next pull takes how Studio says it.
            if let Some(SnapshotEntry::File(bytes)) = merged.get(path)
                && is_store_path(path)
                && studio.entries.contains_key(path)
                && !pulled.own.contains(path)
                && !pulled.conflicts.contains(path)
            {
                let digest = files.keep(path, bytes)?;
                pulled.settled.insert(path.clone(), Some(digest));
            }
        }
        let both = (pulled.settled.iter())
            .filter_map(|(path, digest)| Some((path.clone(), digest.clone()?)));
        let both = SyncedFiles {
            path: files.path.clone(),
            hashes: Arc::new(both.collect()),
            ..Default::default()
        };
        // Without work of their own the files say the same another way.
        let same = pulled.own.is_empty() && pulled.conflicts.is_empty();
        let held = (unlike.iter().filter(|_| !same))
            .map(|path| {
                let theirs = (studio.entries.get(path)).filter(|entry| {
                    publish_digest(Some(&entry_publish_state(entry))) == both.digest(path)
                });
                let held = (theirs.cloned()).or_else(|| both.kept(path).map(SnapshotEntry::file));
                (path.clone(), held)
            })
            .collect();
        let mut apart = StoresApart::new();
        for path in unlike.iter().filter(|path| is_store_path(path)) {
            if let [
                Some(SnapshotEntry::File(was)),
                Some(SnapshotEntry::File(is)),
            ] = [&studio.entries, merged].map(|side| side.get(path))
                && !same_structure_frame(was, is)
            {
                let [was, is] = [was, is].map(|store| SettingsBytecode::decode_structure(store));
                apart.push((project_root.join(path), [was?, is?]));
            }
        }
        apply_snapshot_paths(&self.project_root, &unlike, &pulled.files)?;
        for path in &unlike {
            match merged.get(path) {
                Some(entry) => staged.insert(path.clone(), entry_publish_state(entry)),
                None => staged.remove(path),
            };
        }
        let mut theirs = BTreeMap::new();
        if !pulled.conflicts.is_empty() {
            let stores = unlike.iter().filter(|path| is_store_path(path));
            theirs.extend(stores.filter_map(|path| match studio.entries.get(path)? {
                SnapshotEntry::File(bytes) => Some((path.clone(), bytes.clone())),
                _ => None,
            }));
        }
        Ok(Some((pulled, held, apart, theirs)))
    }

    /// Undoes `swaps`, the latest first, and says what it could not undo.
    fn roll_back(
        &self,
        project_root: &Path,
        swaps: &[Swap],
        staged: &PathMap<PublishEntryState>,
    ) -> Vec<String> {
        swaps
            .iter()
            .rev()
            .filter_map(|swap| {
                self.undo_swap(project_root, swap, staged)
                    .err()
                    .map(|error| format!("{}: {error:#}", swap.relative.display()))
            })
            .collect()
    }

    /// Takes back what the publication put in place, then puts back what it
    /// moved aside: wherever nothing is, and into a directory saved there
    /// meanwhile, each entry that directory lacks. Nothing saved since the
    /// swap is removed or replaced.
    fn undo_swap(
        &self,
        project_root: &Path,
        swap: &Swap,
        staged: &PathMap<PublishEntryState>,
    ) -> Result<()> {
        let destination = &swap.destination;
        if swap.placed {
            self.take_back(project_root, swap, staged)
                .context("could not take back what was put in place")?;
        }
        let Some(backup) = &swap.backup else {
            return Ok(());
        };
        match retry_denied(|| crate::system::files::move_no_replace(backup, destination)) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if reach(backup, |at| fs::symlink_metadata(at))?.is_dir()
                    && reach(destination, |at| fs::symlink_metadata(at))?.is_dir()
                {
                    put_back_missing(backup, destination)?;
                }
                Ok(())
            }
            outcome => outcome,
        }
        .with_context(|| format!("could not restore it from {}", backup.display()))
    }

    /// Moves what the publication put in place for `swap` back into the
    /// stage where it is as staged. Otherwise only the entries that still
    /// are go, and what was saved there since stays, with each directory
    /// that holds a save. It reads what is in place and then renames it, so
    /// a save between the two goes into the stage with it.
    fn take_back(
        &self,
        project_root: &Path,
        swap: &Swap,
        staged: &PathMap<PublishEntryState>,
    ) -> Result<()> {
        let scope = std::slice::from_ref(&swap.relative);
        let placed = collect_publish_hashes(project_root, scope)?;
        if ensure_publish_entries_unchanged(staged, &placed, scope).is_ok()
            && fs::rename(&swap.destination, self.project_root.join(&swap.relative)).is_ok()
        {
            return Ok(());
        }
        let unchanged = placed
            .iter()
            .rev()
            .filter(|(path, state)| staged.get(*path) == Some(*state));
        for (path, state) in unchanged {
            let path = project_root.join(path);
            if *state == PublishEntryState::Directory {
                let _ = fs::remove_dir(&path);
            } else {
                reach(path, |at| {
                    fs::remove_file(at).or_else(|_| fs::remove_dir(at))
                })?;
            }
        }
        Ok(())
    }
}

/// The stores of a pull.
struct PulledStores<'a> {
    /// Those both sides have, which it changes.
    changed: &'a [PathBuf],
    /// Those the files lack, which Studio gives back, as the last sync kept
    /// them.
    lost: &'a [(PathBuf, Option<FileBytes>)],
    /// Those the files keep as they are.
    kept: &'a [PathBuf],
    /// Those that can have work of both sides.
    merged: &'a [PathBuf],
    /// Whether there are others beside them.
    beside: bool,
}

/// The places instances have after a pull that stood elsewhere in the files.
struct PulledPlaces {
    moved: HashMap<String, MovedReference>,
    /// The services of the stores that Studio gives back.
    given_back: Vec<String>,
    /// The stores that have them, by their `store_key`.
    stores: BTreeMap<String, SettingsBytecode>,
    placed: PlacedStores,
}

impl PulledPlaces {
    /// Names of which a store that says one of the old places holds a set.
    fn sought(&self) -> Vec<Vec<String>> {
        let paths = (self.moved.keys())
            .filter_map(|key| key.split_once('\u{1}').map(|(path, _)| path))
            .map(|path| path.split('\0').map(ToString::to_string).collect());
        let given_back = self.given_back.iter().map(|service| vec![service.clone()]);
        paths.chain(given_back).collect()
    }

    /// The instances that moved and have another one at their old place.
    fn replaced(&self) -> HashSet<String> {
        let name = |key: &str| {
            let path = key.split('\u{1}').next()?;
            path.rsplit('\0').next().map(str::to_string)
        };
        let names = self.moved.keys().filter_map(|key| name(key));
        let names = names.collect::<HashSet<_>>();
        let mut replaced = HashSet::new();
        for (key, store) in &self.stores {
            let rows = (store.instances.iter().enumerate())
                .filter(|(_, row)| names.contains(&row.name))
                .map(|(at, _)| at)
                .collect::<Vec<_>>();
            for place in self.placed.paths(store, key, &rows).into_values() {
                let key = crate::bytecode::edit::instance_path_parts_key(
                    &place.path_segments,
                    &place.path_ordinals,
                );
                replaced.extend(self.moved.get(&key).map(|moved| moved.settings_id.clone()));
            }
        }
        replaced
    }
}

impl PulledStores<'_> {
    /// Where the `stores` of the files and the lost ones beside them have the
    /// instances after the pull that `stage` holds.
    fn places(
        &self,
        project_root: &Path,
        stage: &Path,
        stores: &BTreeMap<String, PathBuf>,
    ) -> Result<PulledPlaces> {
        let service = |key: &str| key.split('/').next().unwrap_or(key).to_string();
        let holds = |stores: &[PathBuf], store: &Path| {
            let same = exact_path_key(store);
            stores.iter().any(|held| exact_path_key(held) == same)
        };
        let mut pulled = Vec::new();
        for (key, file) in stores {
            let store = file.strip_prefix(project_root).unwrap_or(file);
            if !holds(self.kept, store) && (holds(self.changed, store) || holds(self.merged, store))
            {
                pulled.push((key.clone(), store.to_path_buf(), Ok(file)));
            }
        }
        for (store, last) in self.lost {
            let file = project_root.join(store);
            if stores
                .values()
                .any(|beside| beside.parent() == file.parent())
                && let Some(key) = store_key(&file)
            {
                pulled.push((key, store.clone(), Err(last)));
            }
        }
        // What the pull leaves as the files have it can say their places.
        let kept = self.kept.iter().filter(|path| is_store_path(path));
        let kept = kept.map(|kept| (kept, project_root));
        let says = kept.chain(self.merged.iter().map(|merged| (merged, stage)));
        let says = if self.beside {
            Vec::new()
        } else {
            says.collect()
        };
        let says = (says.par_iter())
            .map(|(from, root)| -> Result<Vec<&PathBuf>> {
                let Some(said) = read_file_if_present(&root.join(from))? else {
                    return Ok(Vec::new());
                };
                let others = pulled.iter().filter(|(_, store, _)| store != *from);
                let says =
                    others.filter(|(key, ..)| holds_any_string_set(&said, &[vec![service(key)]]));
                Ok(says.map(|(_, store, _)| store).collect())
            })
            .collect::<Result<Vec<_>>>()?;
        let said = says.into_iter().flatten().collect::<HashSet<_>>();
        let is_said = |store: &PathBuf| self.beside || said.contains(store);
        let placed = stores.values().next();
        let placed = placed.map_or_else(PlacedStores::default, |file| PlacedStores::beside(file));
        let mut places = PulledPlaces {
            moved: HashMap::new(),
            given_back: Vec::new(),
            stores: BTreeMap::new(),
            placed,
        };
        if !pulled.iter().any(|(_, store, _)| is_said(store)) {
            return Ok(places);
        }
        let read = (pulled.par_iter())
            .map(|(key, store, file)| -> Result<Option<_>> {
                let Some(is) = read_file_if_present(&stage.join(store))? else {
                    return Ok(None);
                };
                let was = match file {
                    Ok(file) => Some(reach(file, |at| fs::read(at))?.into()),
                    Err(_) if !is_said(store) => return Ok(None),
                    Err(last) => (*last).clone(),
                };
                let decoded = |store: &[u8]| SettingsBytecode::decode_structure(store);
                Ok(match was {
                    Some(was) if file.is_ok() && same_structure_frame(&was, &is) => None,
                    Some(was) if is_said(store) => Some((key, Some(decoded(&was)?), decoded(&is)?)),
                    _ => Some((key, None, decoded(&is)?)),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut before = BTreeMap::new();
        for (key, was, is) in read.into_iter().flatten() {
            if !stores.contains_key(key) {
                places.given_back.push(service(key));
            }
            before.extend(was.map(|was| (key.clone(), was)));
            places.stores.insert(key.clone(), is);
        }
        places.moved = moved_references_between_documents(&before, &places.stores, &places.placed);
        Ok(places)
    }
}

/// What of a pull is not as Studio has it.
#[derive(Default)]
struct Unsynced {
    /// The files left as they are.
    kept: Vec<PathBuf>,
    /// Those both sides changed, which keep their own there.
    conflicts: Vec<PathBuf>,
    /// The scripts the last sync has that the files do not, or not in that
    /// form.
    gone: Vec<PathBuf>,
    /// The files that hold work of their own beside what the pull brings.
    own: Vec<PathBuf>,
    /// What both sides hold of the files that were merged.
    both: SettledFiles,
    /// That of those that differ from Studio's, where some hold more.
    held: StudioOverrides,
    /// The instances that `with_what_may_have_moved` put back.
    back: Vec<String>,
    /// The stores of the services that were merged.
    merged: Vec<PathBuf>,
    /// Beside a conflict, Studio's side of the stores that differ from it.
    unlike: BTreeMap<PathBuf, FileBytes>,
    /// The script files and folders that Studio has and the files do not, which
    /// keep their store or the other form of the script.
    beside_kept: PathMap<PublishEntryState>,
}

/// What `merge_edits` answers, with Studio's side of the stores that differ from
/// it beside a conflict.
type Merged = (
    PulledEdits,
    StudioOverrides,
    StoresApart,
    BTreeMap<PathBuf, FileBytes>,
);

/// The files `edited` with all else of the services they belong to, without
/// those of a service whose store is to be `left`.
fn edited_services(
    project_root: &Path,
    mut edited: Vec<PathBuf>,
    (current, staged): (&PathMap<PublishEntryState>, &PathMap<PublishEntryState>),
    left: impl Fn(&Path) -> bool,
) -> ScopeSet {
    let stores = script_folders(project_root, current.keys().chain(staged.keys()));
    let mut services = BTreeSet::new();
    edited.retain(|path| {
        let holds =
            |(store, folder): &&(&PathBuf, PathBuf)| *store == path || path.starts_with(folder);
        let service = stores.iter().find(holds);
        let left = service.is_some_and(|(store, _)| left(store));
        services.extend(service.filter(|_| !left));
        !left
    });
    for (store, folder) in services {
        edited.extend([(*store).clone(), folder.clone()]);
    }
    ScopeSet::new(&edited)
}

/// What `states` lists under `scope`, each file read from the first of
/// `roots` that has it.
fn held_snapshot(
    states: &PathMap<PublishEntryState>,
    scope: &ScopeSet,
    roots: [&Path; 2],
) -> Result<ProjectSnapshot> {
    let states = states.iter().filter(|(path, _)| scope.contains(path));
    let (parts, files) =
        states.partition::<Vec<_>, _>(|(path, _)| config::project_part(path).is_some());
    let mut entries = (files.into_par_iter())
        .map(|(path, state)| {
            let [file, other] = roots.map(|root| root.join(path));
            let entry = match state {
                PublishEntryState::Directory => SnapshotEntry::Directory,
                PublishEntryState::File { .. } => {
                    let bytes = fs::read(&file).or_else(|_| fs::read(&other));
                    let read = || format!("Failed to read {}", other.display());
                    SnapshotEntry::file(bytes.with_context(read)?)
                }
                PublishEntryState::Symlink(target) => SnapshotEntry::Symlink {
                    target: target.clone(),
                    directory: file.is_dir(),
                },
            };
            Ok((path.clone(), entry))
        })
        .collect::<Result<PathMap<_>>>()?;
    let mut read = config::ProjectParts::default();
    for (path, _) in parts {
        let part = read.read(roots[0], path)?;
        entries.extend(part.map(|part| (path.clone(), SnapshotEntry::file(part))));
    }
    Ok(ProjectSnapshot { entries })
}

/// Leaves the script files of a store the files keep as they are where Studio
/// added, removed or moved some: that store holds the instances of the old
/// ones. Returns the scripts of `synced` neither side has there any more, and
/// what Studio has there that the files do not.
fn keep_scripts_of_kept_stores<'a>(
    (project_root, source_roots): (&Path, &[PathBuf]),
    kept: &[PathBuf],
    current: &PathMap<PublishEntryState>,
    staged: &mut PathMap<PublishEntryState>,
    synced: impl Iterator<Item = &'a PathBuf>,
) -> (Vec<PathBuf>, PathMap<PublishEntryState>) {
    let kept = kept.iter().map(PathBuf::as_path).collect::<HashSet<_>>();
    if !kept.iter().any(|path| is_store_path(path)) {
        return Default::default();
    }
    let of_kept_store = |path: &Path| {
        let path = project_root.join(path);
        let root = source_roots.iter().find(|root| path.starts_with(root))?;
        let service = crate::editor::paths::service_from_changed_path(root, &path)?;
        let store = crate::system::files::service_settings_path(&root.join(service));
        Some(kept.contains(store.strip_prefix(project_root).ok()?))
    };
    let held = |path: &Path| !kept.contains(path) && of_kept_store(path) == Some(true);
    let mut beside_kept = PathMap::new();
    staged.retain(|path, state| {
        let stays = current.contains_key(path) || !held(path);
        if !stays {
            beside_kept.insert(path.clone(), state.clone());
        }
        stays
    });
    for (path, state) in current {
        if !staged.contains_key(path) && held(path) {
            staged.insert(path.clone(), state.clone());
        }
    }
    let gone = synced
        .filter(|path| !current.contains_key(*path) && !staged.contains_key(*path) && held(path));
    (gone.cloned().collect(), beside_kept)
}

/// The folder a script file's instance sits in and the name it goes by, both
/// lowercased: the file name without role suffix and extension, and for an
/// `init` file the folder above its own with that folder's name.
fn script_instance(path: &Path, naming: &config::ProjectScriptNaming) -> Option<(String, String)> {
    let file_name = path.file_name()?.to_str()?;
    let (_, name, _) = crate::editor::paths::infer_source_script(file_name, naming)?;
    let folder = path.parent()?;
    match name {
        Some(name) => Some(instance_key(folder, &name)),
        None => Some(instance_key(
            folder.parent()?,
            folder.file_name()?.to_str()?,
        )),
    }
}

fn instance_key(folder: &Path, name: &str) -> (String, String) {
    (folder.to_string_lossy().to_lowercase(), name.to_lowercase())
}

fn scripts_in_another_form<'a>(
    unsynced: impl IntoIterator<Item = &'a PathBuf>,
    current: &PathMap<PublishEntryState>,
    staged: &PathMap<PublishEntryState>,
    naming: &config::ProjectScriptNaming,
) -> Vec<(PathBuf, PathBuf)> {
    let studio_scripts = staged
        .iter()
        .filter(|(path, state)| {
            !matches!(state, PublishEntryState::Directory) && !current.contains_key(*path)
        })
        .filter_map(|(path, _)| Some((script_instance(path, naming)?, path)))
        .collect::<HashMap<_, _>>();
    if studio_scripts.is_empty() {
        return Vec::new();
    }
    (unsynced.into_iter())
        .filter(|path| !staged.contains_key(*path))
        .filter_map(|path| {
            let studio = studio_scripts.get(&script_instance(path, naming)?)?;
            Some((path.clone(), (*studio).clone()))
        })
        .collect()
}

/// Leaves each script that the files moved the form of its file that `current`
/// has, with its merged text, and answers with the files of the other form.
fn keep_file_forms(
    merged: &mut PathMap<SnapshotEntry>,
    current: &PathMap<PublishEntryState>,
) -> Vec<PathBuf> {
    use crate::automation::reconcile::{is_source_path, other_file_form};
    let twice = (merged.keys())
        .filter(|path| is_source_path(path) && current.contains_key(*path))
        .filter_map(|path| Some((path.clone(), other_file_form(path)?)))
        .filter(|(_, other)| merged.contains_key(other) && !current.contains_key(other))
        .collect::<Vec<_>>();
    for (path, other) in &twice {
        let text = merged.remove(other);
        merged.extend(text.map(|text| (path.clone(), text)));
    }
    twice.into_iter().map(|(_, other)| other).collect()
}

/// Operations on a preserved path stay out of the publish. An operation that
/// would replace a directory holding one is published entry by entry instead,
/// so the directory's other changes still land. The caller learns which paths
/// were kept back.
fn split_preserved_paths(
    operations: Vec<PathBuf>,
    preserved: &[PathBuf],
    current: &PathMap<PublishEntryState>,
    staged: &PathMap<PublishEntryState>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let kept_back = |path: &Path| preserved.iter().any(|kept| path.starts_with(kept));
    let holds_preserved = |path: &Path| preserved.iter().any(|kept| kept.starts_with(path));
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for operation in operations {
        if kept_back(&operation) {
            dropped.push(operation);
            continue;
        }
        if !holds_preserved(&operation) {
            kept.push(operation);
            continue;
        }
        let mut entries = (current.unlike(staged))
            .filter(|path| path.starts_with(&operation) && **path != operation)
            .cloned()
            .collect::<Vec<_>>();
        entries.sort_by_key(|path| path.components().count());
        for entry in entries {
            if kept_back(&entry) {
                dropped.push(entry);
            } else if !holds_preserved(&entry)
                && !kept.iter().any(|parent| entry.starts_with(parent))
            {
                kept.push(entry);
            }
        }
    }
    dropped.sort();
    dropped.dedup();
    (kept, dropped)
}

/// The files a publish replaced, kept until the caller has recorded them as
/// undo data. Dropping the handle discards the stage container they live in.
pub(crate) struct PublishBackups {
    root: PathBuf,
    container: PathBuf,
    /// What the stage in the container is left as.
    sent_as: Option<SentStage>,
}

impl PublishBackups {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Keeps the replaced files on disk for manual recovery and names where.
    pub(crate) fn retain(self) -> PathBuf {
        let root = self.root.clone();
        std::mem::forget(self);
        root
    }
}

impl Drop for PublishBackups {
    fn drop(&mut self) {
        let previous = self.container.join("previous");
        let beside = self.container.parent().unwrap_or(&self.container);
        let is_cleared = || crate::system::files::clear_directory(&previous, beside).is_ok();
        match self.sent_as.take().filter(|_| is_cleared()) {
            Some(sent) => sent.leave(std::mem::take(&mut self.container)),
            None => crate::system::files::discard_directory(&self.container),
        }
    }
}

impl Drop for ExportProjectStage {
    fn drop(&mut self) {
        config::remove_cached_script_naming(&self.project_root);
        // The copy must not recreate paths inside a container being discarded.
        let _ = self.wait_for_copy();
        if self.active {
            match self.sent_as.take() {
                Some(sent) => sent.leave(std::mem::take(&mut self.container)),
                None => crate::system::files::discard_directory(&self.container),
            }
        }
    }
}

/// The stage of a push, or of a pull into a project that maps its folders, stays
/// for the next one of the same services, which copies only the files that are
/// not in it as the project has them.
#[derive(PartialEq)]
struct SentStage {
    root: PathBuf,
    services: Vec<String>,
}

/// The least lately used first.
static SENT_STAGES: Mutex<Vec<(SentStage, PathBuf)>> = Mutex::new(Vec::new());

/// How many stages stay: the pushes of a day go to a few services in turn.
const SENT_STAGES_KEPT: usize = 6;

impl SentStage {
    fn of(root: &Path, services: &[String]) -> Self {
        Self {
            root: root.to_path_buf(),
            services: services.to_vec(),
        }
    }

    fn take(&self) -> Option<PathBuf> {
        let mut kept = SENT_STAGES.lock_recover();
        let at = kept.iter().position(|(stage, _)| stage == self)?;
        let (_, container) = kept.remove(at);
        container.is_dir().then_some(container)
    }

    fn leave(self, container: PathBuf) {
        let mut kept = SENT_STAGES.lock_recover();
        let same = kept.iter().position(|(stage, _)| *stage == self);
        let last = (kept.len() == SENT_STAGES_KEPT).then_some(0);
        if let Some(at) = same.or(last) {
            let (_, container) = kept.remove(at);
            crate::system::files::discard_directory(&container);
        }
        kept.push((self, container));
    }
}

static SENDERS: AtomicUsize = AtomicUsize::new(0);

/// While one lives, the stages that pushes left outlast a pause in the work.
pub(crate) struct SendsOn;

impl SendsOn {
    pub(crate) fn begin() -> Self {
        SENDERS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for SendsOn {
    fn drop(&mut self) {
        SENDERS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Removes the stages that pushes left where nothing sends on.
pub(crate) fn rest_sent_stages() {
    if SENDERS.load(Ordering::Relaxed) == 0 {
        drop_sent_stages();
    }
}

/// Removes the stages that pushes left.
pub(crate) fn drop_sent_stages() {
    for (_, container) in std::mem::take(&mut *SENT_STAGES.lock_recover()) {
        crate::system::files::discard_directory(&container);
    }
}

/// Has the stage that a push left hold `paths` as the project does: a file
/// that was written since, there or here, has another time. False where it has
/// to be copied anew. The project file of the stage is its own, and of the
/// project's private folder it gets the listed files, each time.
fn bring_up_to_date(
    (project_root, staged_root): (&Path, &Path),
    paths: &[PathBuf],
    tree_file: Option<&Path>,
) -> Result<bool> {
    let _span = crate::app::profile::span("sent stage brought up to date");
    let plain = |part: std::path::Component| matches!(part, std::path::Component::Normal(_));
    let (private, paths) =
        (paths.iter()).partition::<Vec<_>, _>(|path| path.starts_with(".renium"));
    let private = (private.into_iter())
        .filter(|path| project_root.join(path).exists())
        .collect::<Vec<_>>();
    let is_plain = |path: &Path| path.components().all(plain) || !project_root.join(path).exists();
    if !(paths.iter().chain(&private)).all(|path| is_plain(path))
        || !(private.iter()).all(|path| project_root.join(path).is_file())
    {
        return Ok(false);
    }
    let relative = |root: &Path, found: config::PlainStamps| {
        let found = found.into_iter();
        let found = found.map(|(path, stamp)| Ok((path.strip_prefix(root)?.to_path_buf(), stamp)));
        found.collect::<Result<BTreeMap<_, _>>>()
    };
    let wanted = || {
        let mut wanted = BTreeMap::new();
        for path in paths {
            let Some(found) = config::plain_stamps_below(&project_root.join(path)) else {
                return Ok(None);
            };
            if !found.is_empty() {
                wanted.extend(
                    path.ancestors()
                        .skip(1)
                        .map(|path| (path.to_path_buf(), None)),
                );
            }
            wanted.extend(relative(project_root, found)?);
        }
        Ok::<_, anyhow::Error>(Some(wanted))
    };
    let held = || {
        let held = config::plain_stamps_below(staged_root);
        held.map(|held| relative(staged_root, held)).transpose()
    };
    let (wanted, held) = rayon::join(wanted, held);
    let (Some(wanted), Some(held)) = (wanted?, held?) else {
        return Ok(false);
    };
    clear_notes(staged_root)?;
    let is_own = |path: &Path| path.as_os_str().is_empty() || Some(path) == tree_file;
    for (path, stamp) in held.iter().rev().filter(|(path, _)| !is_own(path)) {
        let at = staged_root.join(path);
        match (stamp, wanted.get(path)) {
            (None, Some(None)) => {}
            (None, _) => reach(&at, |at| fs::remove_dir(at))?,
            // One that is a file still is written over.
            (Some(_), None | Some(None)) => reach(&at, crate::system::files::remove_file)?,
            _ => {}
        }
    }
    let lacks = (wanted.iter())
        .filter(|(path, stamp)| !is_own(path) && held.get(*path) != Some(stamp))
        .collect::<Vec<_>>();
    for (path, _) in lacks.iter().filter(|(_, stamp)| stamp.is_none()) {
        reach(staged_root.join(path), |at| fs::create_dir(at))?;
    }
    let files = lacks.into_iter().filter(|(_, stamp)| stamp.is_some());
    let files = files.collect::<Vec<_>>().into_par_iter();
    let files = files.with_min_len(crate::system::files::FILES_PER_TASK);
    files.try_for_each(|(path, _)| {
        copy_isolated_file(&project_root.join(path), &staged_root.join(path))
    })?;
    for path in private {
        copy_isolated_path(&project_root.join(path), &staged_root.join(path))?;
    }
    Ok(true)
}

/// Removes what a push left in the private folder of its stage but for what
/// tells how the stage is read.
fn clear_notes(staged_root: &Path) -> Result<()> {
    let notes = fs::read_dir(staged_root.join(".renium"));
    for note in notes.into_iter().flatten() {
        let note = note?;
        let name = note.file_name();
        if !["project-file", "some-services", "reconcile"]
            .iter()
            .any(|own| name == *own)
        {
            reach(note.path(), remove_path)?;
        }
    }
    Ok(())
}

/// Removes a folder that the project has not, unless something in it stays.
fn remove_empty(folder: &Path) -> Result<()> {
    reach(folder, |folder| match fs::remove_dir(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::DirectoryNotEmpty => Err(error),
        _ => Ok(()),
    })
}

/// `bring_up_to_date`, or an empty stage where that cannot be.
fn stands_again(
    (project_root, staged_root): (&Path, &Path),
    paths: &[PathBuf],
    tree_file: Option<&Path>,
) -> Result<bool> {
    let is_current = bring_up_to_date((project_root, staged_root), paths, tree_file)?;
    if !is_current {
        reach(staged_root, |at| fs::remove_dir_all(at))?;
        make_folder(staged_root)?;
    }
    Ok(is_current)
}

fn project_path_is_nested(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.ends_with(".project.json") || name.ends_with(".project.jsonc")
        })
}

fn collect_nested_project_paths(
    project_root: &Path,
    project_path: &Path,
    clone_paths: &mut Vec<PathBuf>,
    publish_paths: &mut Vec<PathBuf>,
    visited: &mut HashSet<PathBuf>,
    writable: bool,
) -> Result<()> {
    let project_path = if project_path.is_absolute() {
        project_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(project_path)
    };
    if !visited.insert(project_path.clone()) {
        bail!("Nested project cycle includes {}", project_path.display());
    }
    let loaded = config::load_nested_project(&project_path)?;
    // Its paths may start from a folder around its own, whose stores are not its.
    let stores = project_path.with_file_name("instances");
    let relative = |path: &Path| -> Result<PathBuf> {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        Ok(path
            .strip_prefix(project_root)
            .with_context(|| {
                format!(
                    "Nested project path {} is outside {}",
                    path.display(),
                    project_root.display()
                )
            })?
            .to_path_buf())
    };
    clone_paths.push(relative(&loaded.path)?);
    let source_root = loaded.root.join(&loaded.project.source_root);
    clone_paths.push(relative(&source_root)?);
    clone_paths.push(relative(&stores)?);
    if writable {
        publish_paths.push(relative(&source_root)?);
        publish_paths.push(relative(&stores)?);
    }
    let mut visit = |path: PathBuf, writable: bool| -> Result<()> {
        clone_paths.push(relative(&path)?);
        if writable {
            publish_paths.push(relative(&path)?);
        }
        if project_path_is_nested(&path) && path.is_file() {
            collect_nested_project_paths(
                project_root,
                &path,
                clone_paths,
                publish_paths,
                visited,
                writable,
            )?;
        }
        Ok(())
    };
    for (_, node) in config::project_tree_nodes(&loaded.project.tree) {
        if let Some(path) = node.path {
            visit(loaded.root.join(path), writable)?;
        }
    }
    for mount in &loaded.project.mounts {
        visit(
            loaded.root.join(&mount.source),
            writable && mount.ownership != config::MountOwnership::ReadOnly,
        )?;
    }
    for adapter in &loaded.project.adapters {
        visit(
            loaded.root.join(&adapter.source),
            writable && loaded.takes_back(adapter),
        )?;
    }
    for adapter in &loaded.project.adapters {
        if let Some(output) = config::project_adapter_output_path(&loaded, adapter)? {
            clone_paths.push(relative(&output)?);
        }
    }
    let baseline = loaded.root.join(".renium/adapter-baseline.json");
    clone_paths.push(relative(&baseline)?);
    if writable {
        publish_paths.push(relative(&baseline)?);
    }
    visited.remove(&project_path);
    Ok(())
}

#[derive(Default)]
pub(crate) struct PublishedProjectChanges {
    pub(crate) changed_roots: Vec<PathBuf>,
    pub(crate) expected: PathMap<Option<PublishEntryState>>,
    pub(crate) read_only_links_restored: Vec<Value>,
    pub(crate) studio_overrides: StudioOverrides,
    /// Project paths the publish left alone because their edits are unsynced.
    pub(crate) preserved: Vec<PathBuf>,
    /// What Studio holds at those and at the merged ones, where neither side
    /// conflicts with the other.
    pub(crate) kept_back: Option<StudioOverrides>,
    /// Script files the last sync still tells of that the files do not have,
    /// or not in that form, and the stores `referring` to what moved.
    pub(crate) gone: Vec<PathBuf>,
    pub(crate) conflicts: Vec<PathBuf>,
    /// Whether one of the `conflicts` had synced with this place before.
    pub(crate) synced: bool,
    /// What Studio changed that no file of the project can say.
    pub(crate) unheld: Vec<config::Unheld>,
    /// The files that stand without what Studio's switches hold back.
    pub(crate) held_back: Vec<PathBuf>,
    /// What Studio has at these, where they are stores alone.
    pub(crate) held_at_pull: Option<HeldAtPull>,
    pub(crate) previous: Option<PublishBackups>,
    /// The sync history entry a pull recorded for its replaced files.
    pub(crate) history_id: Option<String>,
    /// The project paths the publish covered.
    pub(crate) publish_paths: Vec<PathBuf>,
    /// What each entry under them held once the publish wrote, outside the
    /// paths it preserved.
    pub(crate) settled: PathMap<PublishEntryState>,
    /// What both sides hold where a merged service's files hold more.
    pub(crate) both: SettledFiles,
    /// The instances that `with_what_may_have_moved` put back.
    pub(crate) back: Vec<String>,
    /// Beside a conflict in merged services, what Studio has of the stores that
    /// the files hold otherwise.
    pub(crate) unlike: BTreeMap<PathBuf, FileBytes>,
    /// What the publish wrote at the `changed_roots`, which somebody may have
    /// edited since, and the parts of project files among it.
    pub(crate) written: ProjectSnapshot,
}

impl PublishedProjectChanges {
    /// Whether the files have all that Studio changed in what the pull read.
    pub(crate) fn took_all(&self) -> bool {
        self.conflicts.is_empty() && self.unheld.is_empty()
    }

    /// Has it tell what the switches of Studio's panel `held` back besides.
    pub(crate) fn leave_to_studio(&mut self, held: Option<HeldAtPull>) {
        let Some(HeldAtPull { switches, studio }) = held else {
            return;
        };
        let is_known = self.held_back.is_empty() || self.held_at_pull.is_some();
        self.held_back.extend(studio.keys().cloned());
        if is_known {
            let before = self.held_at_pull.take().into_iter();
            let studio = before.flat_map(|held| held.studio).chain(studio).collect();
            self.held_at_pull = Some(HeldAtPull { switches, studio });
        }
    }

    /// Whether the files and what the pull kept back of them tell all that
    /// Studio holds.
    pub(crate) fn tells_all_of_studio(&self) -> bool {
        let told = |path: &PathBuf| {
            let kept_back = self.kept_back.as_ref();
            kept_back.is_some_and(|kept_back| kept_back.contains_key(path))
        };
        let referring = self.gone.iter().filter(|path| is_store_path(path));
        let unsent = self.preserved.iter().chain(referring);
        (unsent.chain(self.studio_overrides.keys())).all(told)
            && self.read_only_links_restored.is_empty()
            && self.unheld.is_empty()
            && (self.held_back.is_empty() || self.held_at_pull.is_some())
    }

    /// `files`, those under its paths since, with what Studio holds where the
    /// publish kept them. `None` where they are not as it left them.
    pub(crate) fn as_studio_has(&self, mut files: ProjectSnapshot) -> Option<ProjectSnapshot> {
        let none = Default::default();
        let mut studio = self.kept_back.as_ref().unwrap_or(&none).clone();
        let mut settled = self.settled.clone();
        settled.retain(|path, _| !studio.contains_key(path));
        for path in studio.keys() {
            files.entries.remove(path);
        }
        // Studio has no folder that stands for these files alone.
        for folder in studio.keys().flat_map(|path| path.ancestors().skip(1)) {
            if !settled.contains_key(folder) && files.entries.below(folder).next().is_none() {
                files.entries.remove(folder);
            }
        }
        let as_left = crate::automation::reconcile::publish_settled(&files, &settled);
        files.exchange(&mut studio);
        as_left.then_some(files)
    }

    /// Lists the files `unsent` that a pull of a part had no reason to look at.
    pub(crate) fn kept_beside(&mut self, unsent: BTreeSet<PathBuf>) {
        let looked_at = ScopeSet::new(&self.publish_paths);
        (self.preserved).extend(unsent.into_iter().filter(|path| !looked_at.contains(path)));
        self.preserved.sort_unstable();
    }

    /// What the publish wrote, where that is all under its paths. It stays for
    /// a `live` session too.
    pub(crate) fn take_whole(&mut self, live: bool) -> Option<ProjectSnapshot> {
        let written = ScopeSet::new(&self.changed_roots);
        let whole = (self.publish_paths.iter())
            .filter(|path| !crate::automation::reconcile::derived_project_path(path))
            .all(|path| written.contains(path));
        match live {
            true => whole.then(|| self.written.clone()),
            false => Some(std::mem::take(&mut self.written)).filter(|_| whole),
        }
    }

    /// The paths a pull took from Studio, what Studio holds there, and the
    /// `conflicts`.
    pub(crate) fn take_pulled(&mut self) -> (Vec<PathBuf>, ProjectSnapshot, Vec<PathBuf>) {
        let mut paths = self.changed_roots.clone();
        let mut studio = std::mem::take(&mut self.written);
        let is_part = |path: &&PathBuf| config::project_part(path).is_some();
        paths.extend(studio.entries.keys().filter(is_part).cloned());
        for (path, entry) in std::mem::take(&mut self.studio_overrides) {
            match entry {
                Some(entry) => studio.entries.insert(path.clone(), entry),
                None => studio.entries.remove(&path),
            };
            paths.push(path);
        }
        (paths, studio, self.conflicts.clone())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ExportPurpose {
    Pull,
    Readback,
}

impl ExportPurpose {
    fn is_pull(self) -> bool {
        matches!(self, Self::Pull)
    }
}

#[derive(Clone, PartialEq)]
pub(crate) enum PublishEntryState {
    Directory,
    File { sha256: String, length: u64 },
    Symlink(PathBuf),
}

impl PublishEntryState {
    fn kind(&self) -> Kind {
        match self {
            Self::Directory => Kind::Folder,
            Self::File { .. } => Kind::File,
            Self::Symlink(_) => Kind::Link,
        }
    }
}

fn ensure_no_local_work(changed: &[PathBuf]) -> Result<()> {
    const NAMED: usize = 10;
    if changed.is_empty() {
        return Ok(());
    }
    let mut named = (changed.iter().take(NAMED))
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>()
        .join(", ");
    if changed.len() > NAMED {
        named += &format!(" and {} more", changed.len() - NAMED);
    }
    bail!(
        "The import would overwrite or delete files that changed since the last import or sync: {named}. Nothing was written; `rbx pi PLACE --replace-local` goes on, and `rbx rev` brings the files back."
    )
}

type SyncedCheck = dyn Fn(&Path, Option<&PublishEntryState>) -> bool + Send + Sync;

/// A file at a path or below it that is not in what the project has there, and
/// that somebody deleted without a word yet to who asks.
type GoneCheck = dyn Fn(&Path, &PathMap<PublishEntryState>) -> Option<PathBuf> + Send + Sync;

#[derive(Clone)]
pub(crate) struct PullGuard {
    synced: Arc<SyncedCheck>,
    gone: Option<Arc<GoneCheck>>,
    last_sync: Option<SyncedFiles>,
    leaves_missing_stores: bool,
    gone_with_stores: Arc<HashSet<PathBuf>>,
    /// Whether the files have instances elsewhere than at the last sync.
    beside_moves: bool,
    /// The stores the files lost and moved scripts of.
    moved_in: Vec<PathBuf>,
    /// What `waiting_for_a_store` has.
    waiting: Vec<[PathBuf; 2]>,
    unkept: Option<PathBuf>,
    /// What Studio's switches hold back, once Studio told, and where the state
    /// of the last sync is.
    held_back: Option<(ToldSwitches, PathBuf)>,
    /// Whether the pull stops where something comes from a store it did not read.
    reads_together: bool,
    /// Whether the pull leaves out services.
    reads_a_part: bool,
}

pub(crate) type ToldSwitches = Arc<OnceLock<Option<HeldBack>>>;

/// Studio moved scripts too that the files moved in these stores, which are
/// gone. Nothing was written.
#[derive(Debug)]
pub(crate) struct MovedOnBothSides(pub(crate) Vec<PathBuf>);

impl std::fmt::Display for MovedOnBothSides {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Both sides moved scripts of {:?}", self.0)
    }
}

impl std::error::Error for MovedOnBothSides {}

/// Something came from these stores that the pull did not read: alone it would
/// leave that in both. Nothing was written.
#[derive(Debug)]
pub(crate) struct CameFromUnread(pub(crate) BTreeSet<PathBuf>);

impl std::fmt::Display for CameFromUnread {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Studio moved something out of {:?}", self.0)
    }
}

impl std::error::Error for CameFromUnread {}

/// The digest of what both sides hold at some paths, `None` for nothing.
pub(crate) type SettledFiles = PathMap<Option<String>>;

#[derive(Clone, Default)]
pub(crate) struct SyncedFiles {
    pub(crate) path: PathBuf,
    pub(crate) hashes: Arc<PathMap<String>>,
    /// Those of the folders lost since that both sides had there, where known.
    pub(crate) folders: HashSet<PathBuf>,
    /// `lost_by` the files since, where known.
    pub(crate) lost: Vec<(PathBuf, bool)>,
}

pub(crate) fn publish_digest(entry: Option<&PublishEntryState>) -> Option<&str> {
    match entry {
        Some(PublishEntryState::File { sha256, .. }) => Some(sha256),
        Some(PublishEntryState::Symlink(_)) => Some("link"),
        _ => None,
    }
}

pub(crate) fn is_store_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_service_settings_file_name)
}

/// Whether `path` is that of the store of `service`.
pub(crate) fn is_store_of(path: &Path, service: &str) -> bool {
    is_store_path(path) && store_service_name(path).as_deref() == Some(service)
}

/// What `files`, those of a project, hold that no capture of Studio does:
/// links, files that hold no instance and are not `described`, folders with
/// nothing in them, and the folders of all these.
fn own_entries<E>(
    files: &PathMap<E>,
    kind: impl Fn(&E) -> Kind,
    described: impl Fn(&Path) -> bool,
) -> PathMap<&E> {
    let mut own = PathMap::new();
    let mut entries = files.iter().peekable();
    while let Some((path, entry)) = entries.next() {
        let is_own = match kind(entry) {
            Kind::Link => true,
            Kind::File => !holds_instances(path) && !described(path),
            Kind::Folder => (entries.peek()).is_none_or(|(next, _)| !next.starts_with(path)),
        };
        if is_own {
            let folders = path.ancestors().skip(1).map(Path::to_path_buf);
            own.extend(folders.filter_map(|folder| Some((folder.clone(), files.get(&folder)?))));
            own.insert(path.clone(), entry);
        }
    }
    own
}

/// Whether a capture of Studio writes files like the one at `path`.
pub(crate) fn holds_instances(path: &Path) -> bool {
    (crate::automation::reconcile::is_source_path(path) || is_store_path(path))
        && !crate::system::listing::is_apple_double(path)
}

impl PullGuard {
    pub(crate) fn new(
        synced: impl Fn(&Path, Option<&PublishEntryState>) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            synced: Arc::new(synced),
            gone: None,
            last_sync: None,
            leaves_missing_stores: false,
            gone_with_stores: Arc::default(),
            beside_moves: false,
            moved_in: Vec::new(),
            waiting: Vec::new(),
            unkept: None,
            held_back: None,
            reads_together: false,
            reads_a_part: false,
        }
    }

    /// As the pulls of a Live Sync take Studio's changes: they write no store
    /// the project lost, whose file may be on its way back, and leave the
    /// values that `unkept` lists.
    pub(crate) fn of_live_sync(self, unkept: PathBuf) -> Self {
        Self {
            leaves_missing_stores: true,
            unkept: Some(unkept),
            ..self
        }
    }

    /// Has the pull write nothing where a file is `gone` that the session has
    /// yet to hear of: what Studio has of it would come as something new.
    pub(crate) fn stopping_at(
        self,
        gone: impl Fn(&Path, &PathMap<PublishEntryState>) -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        Self {
            gone: Some(Arc::new(gone)),
            ..self
        }
    }

    fn refuse_gone(&self, scopes: &[PathBuf], local: &PathMap<PublishEntryState>) -> Result<()> {
        let Some(gone) = &self.gone else {
            return Ok(());
        };
        match scopes.iter().find_map(|scope| gone(scope, local)) {
            Some(path) => Err(ProjectFilesChanged(path.display().to_string()).into()),
            None => Ok(()),
        }
    }

    /// Has the pull write `gone` again too, the files that went with a store.
    pub(crate) fn writing_again(self, gone: HashSet<PathBuf>) -> Self {
        Self {
            gone_with_stores: Arc::new(gone),
            ..self
        }
    }

    pub(crate) fn beside_moves(self, beside_moves: bool) -> Self {
        Self {
            beside_moves,
            ..self
        }
    }

    /// What the switches of Studio's panel hold back, where these are told.
    pub(crate) fn switches(&self) -> Option<HeldBack> {
        *self.held_back.as_ref()?.0.get()?
    }

    /// The stores that only together tell what these hold back: `HeldBack::apart`.
    pub(crate) fn stores_apart(&self) -> BTreeSet<[PathBuf; 2]> {
        let state = self.held_back.as_ref().map(|(_, state)| state);
        let held = self.switches().zip(state);
        held.map(|(switches, state)| switches.apart(state))
            .unwrap_or_default()
    }

    /// Has the pull leave out what the switches hold back of the changes since
    /// the last sync, whose state is at `state`.
    pub(crate) fn holding_back(self, switches: ToldSwitches, state: PathBuf) -> Self {
        Self {
            held_back: Some((switches, state)),
            ..self
        }
    }

    pub(crate) fn reading_a_part(self, reads_a_part: bool) -> Self {
        Self {
            reads_a_part,
            ..self
        }
    }

    pub(crate) fn reading_together(self) -> Self {
        Self {
            reads_together: true,
            ..self
        }
    }

    pub(crate) fn with_moves_in(self, moved_in: Vec<PathBuf>) -> Self {
        Self { moved_in, ..self }
    }

    /// Has the pull leave the instances of the scripts `waiting_for_a_store`:
    /// their move is followed once that is back.
    pub(crate) fn beside_waiting(self, waiting: Vec<[PathBuf; 2]>) -> Self {
        Self { waiting, ..self }
    }

    fn refuse_moved_on_both_sides(
        &self,
        project_root: &Path,
        [local, incoming]: [&PathMap<PublishEntryState>; 2],
    ) -> Result<()> {
        let Some(files) = self
            .last_sync
            .as_ref()
            .filter(|_| !self.moved_in.is_empty())
        else {
            return Ok(());
        };
        let left = |path: &PathBuf| {
            crate::automation::reconcile::is_source_path(path)
                && !local.contains_key(path)
                && !incoming.contains_key(path)
        };
        let folders = script_folders(project_root, self.moved_in.iter());
        let mut scripts =
            (folders.iter()).flat_map(|(_, folder)| files.hashes.at_and_below(folder));
        if scripts.any(|(path, _)| left(path)) {
            return Err(MovedOnBothSides(self.moved_in.clone()).into());
        }
        Ok(())
    }

    /// Whether the project lost the file at `path` with no edit meant by it: a
    /// store holds no local work and its absence can never reach Studio, so a
    /// pull that was asked for writes it again with what went with it.
    fn is_lost(&self, path: &Path, local: &PathMap<PublishEntryState>) -> bool {
        !self.leaves_missing_stores
            && !local.contains_key(path)
            && (is_store_path(path) || self.gone_with_stores.contains(path))
    }

    /// Whether one of the files `kept` is a script of a `lost` store that the
    /// last sync has in the other form of its file.
    fn changed_form(&self, project_root: &Path, lost: &[&PathBuf], kept: &[PathBuf]) -> bool {
        let Some(files) = self.last_sync.as_ref().filter(|_| !lost.is_empty()) else {
            return false;
        };
        let folders = script_folders(project_root, lost.iter().copied());
        (kept.iter())
            .filter(|path| folders.iter().any(|(_, folder)| path.starts_with(folder)))
            .filter_map(|path| crate::automation::reconcile::other_file_form(path))
            .any(|other| files.hashes.contains_key(&other))
    }

    /// The scripts of the last sync that neither side has a file for, of those
    /// at or below the `compared` paths in the services whose stores differ.
    fn gone_on_both_sides(
        &self,
        project_root: &Path,
        compared: &[PathBuf],
        [local, incoming]: [&PathMap<PublishEntryState>; 2],
    ) -> Vec<PathBuf> {
        use crate::automation::reconcile::{is_source_path, other_file_form};
        let differs = |(path, state): &(&PathBuf, &PublishEntryState)| {
            is_store_path(path) && local.get(*path).is_some_and(|here| here != *state)
        };
        let Some(files) = &self.last_sync else {
            return Vec::new();
        };
        let stores = incoming.iter().filter(differs).map(|(path, _)| path);
        let has = |path: &PathBuf| local.contains_key(path) || incoming.contains_key(path);
        let folders = script_folders(project_root, stores);
        let paths = folders.iter().flat_map(|(_, folder)| {
            let holds = |path: &&PathBuf| path.starts_with(folder);
            match compared.iter().any(|path| folder.starts_with(path)) {
                true => vec![folder],
                false => compared.iter().filter(holds).collect(),
            }
        });
        let gone = paths
            .flat_map(|path| {
                let mut here = local.at_and_below(path).map(|(path, _)| path).peekable();
                let synced = files.hashes.at_and_below(path).map(|(path, _)| path);
                synced.filter(move |path| {
                    while here.next_if(|at| in_order(at, path).is_lt()).is_some() {}
                    here.next_if_eq(path).is_none()
                })
            })
            .filter(|path| is_source_path(path) && !has(path) && !self.is_lost(path, local))
            .filter(|path| !other_file_form(path).is_some_and(|other| has(&other)))
            .cloned()
            .collect::<Vec<_>>();
        // One that Studio moved has a new or another text where it is now.
        let told = |(path, state): (&PathBuf, &PublishEntryState)| {
            is_source_path(path) && local.get(path) != Some(state)
        };
        if gone.is_empty() || !self.reads_a_part && !incoming.iter().any(told) {
            return Vec::new();
        }
        gone
    }

    /// The stores that the last sync knew and Studio still has, and the project
    /// lost.
    fn lost_stores<'a>(
        &self,
        local: &PathMap<PublishEntryState>,
        incoming: &'a PathMap<PublishEntryState>,
    ) -> Vec<&'a PathBuf> {
        let known = |path: &PathBuf| {
            (self.last_sync.as_ref()).is_some_and(|files| files.hashes.contains_key(path))
        };
        let lost =
            |path: &&PathBuf| is_store_path(path) && known(path) && self.is_lost(path, local);
        incoming.keys().filter(lost).collect()
    }

    /// Keeps the files' values in the staged stores where Studio holds what
    /// it kept instead of them.
    fn leave_unkept(
        &self,
        project_root: &Path,
        stage_root: &Path,
        (current, staged): (&PathMap<PublishEntryState>, &mut PathMap<PublishEntryState>),
    ) -> Result<()> {
        let Some(unkept) = &self.unkept else {
            return Ok(());
        };
        let mut known = KnownUnkept::read(unkept.clone())?;
        let store = |root: &Path, path: &Path| {
            Ok(read_file_if_present(&root.join(path))?.map(FileBytes::from))
        };
        known.forget_followed(
            project_root,
            [&|path| store(project_root, path), &|path| {
                store(stage_root, path)
            }],
        )?;
        let mut left = Vec::new();
        for path in staged.keys() {
            if !is_store_path(path) || !current.contains_key(path) {
                continue;
            }
            let read = |root: &Path| reach(root.join(path), |at| fs::read(at));
            if let Some(bytes) = known.stand_in(path, || read(project_root), || read(stage_root))? {
                crate::system::files::atomic_write_file(&stage_root.join(path), &bytes)?;
                left.push(path.clone());
            }
        }
        known.save()?;
        refresh_publish_hashes(stage_root, staged, &left)
    }

    pub(crate) fn synced(&self, path: &Path, state: Option<&PublishEntryState>) -> bool {
        (self.synced)(path, state)
    }

    fn changes(
        &self,
        local: &PathMap<PublishEntryState>,
        incoming: &PathMap<PublishEntryState>,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut dirty = Vec::new();
        let mut conflicts = Vec::new();
        for path in local
            .keys()
            .chain(incoming.keys().filter(|p| !local.contains_key(*p)))
        {
            if crate::automation::reconcile::derived_project_path(path)
                || local.get(path) == incoming.get(path)
                || self.is_lost(path, local)
                || self.synced(path, local.get(path))
            {
                continue;
            }
            dirty.push(path.clone());
            if !self.synced(path, incoming.get(path)) {
                conflicts.push(path.clone())
            }
        }
        (dirty, conflicts)
    }
}

/// What the notes used last say, the latest first, each with the bytes it is
/// written with: a sync asks for those of its pair and of its place file by
/// turns.
struct Notes(Vec<(FileBytes, Arc<PathMap<String>>)>);

static NOTES: Mutex<Notes> = Mutex::new(Notes(Vec::new()));

impl Notes {
    const HELD: usize = 4;

    fn of(bytes: &FileBytes) -> Option<Arc<PathMap<String>>> {
        let notes = &mut NOTES.lock_recover().0;
        let at = notes.iter().position(|(held, _)| held == bytes)?;
        notes[..=at].rotate_right(1);
        Some(Arc::clone(&notes[0].1))
    }

    fn keep(bytes: FileBytes, hashes: &Arc<PathMap<String>>) {
        let notes = &mut NOTES.lock_recover().0;
        notes.retain(|(held, _)| *held != bytes);
        notes.truncate(Self::HELD - 1);
        notes.insert(0, (bytes, Arc::clone(hashes)));
    }
}

impl SyncedFiles {
    /// What was noted at `path`. A note that a power cut left torn says
    /// nothing.
    pub(crate) fn read(path: PathBuf) -> Result<Option<Self>> {
        let Some(bytes) = reach(&path, |at| unless_gone(contents::read(at)))? else {
            return Ok(None);
        };
        if let Some(hashes) = Notes::of(&bytes) {
            return Ok(Some(Self {
                path,
                hashes,
                folders: HashSet::new(),
                lost: Vec::new(),
            }));
        }
        let hashes = rmp_serde::from_slice::<PathMap<_>>(&bytes).or_else(|_| {
            rmp_serde::from_slice::<(BTreeSet<PathBuf>, _)>(&bytes).map(|(_, hashes)| hashes)
        });
        Ok(hashes.ok().map(Arc::new).map(|hashes| {
            Notes::keep(bytes, &hashes);
            Self {
                path,
                hashes,
                folders: HashSet::new(),
                lost: Vec::new(),
            }
        }))
    }

    /// Notes the same files at its path.
    fn write(&self) -> Result<()> {
        let bytes = FileBytes::from(rmp_serde::to_vec(&*self.hashes)?);
        crate::system::files::atomic_write_note(&self.path, &bytes)?;
        Notes::keep(bytes, &self.hashes);
        Ok(())
    }

    /// The digest of the file at `path`. A part of a project file that gave
    /// nothing at the last sync, or before the project had one, gave no value.
    pub(crate) fn digest(&self, path: &Path) -> Option<&str> {
        static NOTHING: OnceLock<String> = OnceLock::new();
        let nothing = || {
            (!self.hashes.is_empty() && config::project_part(path).is_some())
                .then(|| NOTHING.get_or_init(|| sha256_hex(b"{}")))
        };
        (self.hashes.get(path).or_else(nothing)).map(String::as_str)
    }

    /// Whether both sides held `path` of the project at `root`, or something
    /// in it.
    pub(crate) fn held_below(&self, root: &Path, path: &Path) -> bool {
        let path = path.strip_prefix(root).unwrap_or(path);
        self.hashes.at_and_below(path).next().is_some()
    }

    /// The folders in the `scopes` that the `files` lost and that were the instance of
    /// a project, a script or the class a file in them says, each with whether it was
    /// no script. One that lost only the file that says so is among them. One that a
    /// script file came for since may be that now.
    fn lost_by(
        &self,
        files: &PathMap<PublishEntryState>,
        scopes: &[PathBuf],
        naming: &config::ProjectScriptNaming,
    ) -> Vec<(PathBuf, bool)> {
        use crate::automation::reconcile::is_source_path;
        let scopes = ScopeSet::new(scopes);
        let mut lost = Vec::<(PathBuf, bool)>::new();
        for path in self.hashes.keys() {
            let name = path.file_name().and_then(|name| name.to_str());
            let is_described =
                config::is_nested_project_path(path) || config::names_its_folder(path);
            let is_init =
                name.is_some_and(|name| name.starts_with("init.")) && is_source_path(path);
            if !is_described && !is_init {
                continue;
            }
            let Some(folder) = path.parent().filter(|it| it.file_name().is_some()) else {
                continue;
            };
            let is_known = lost.iter().any(|(known, _)| folder.starts_with(known));
            if is_known
                || !scopes.contains(path)
                || is_described && (files.contains_key(path) || self.kept(path).is_none())
                || !is_described && files.at_and_below(folder).next().is_some()
            {
                continue;
            }
            let mut beside = crate::editor::twins::scripts_named(naming, folder);
            if !beside.any(|(it, _)| files.contains_key(&it) && !self.hashes.contains_key(&it)) {
                lost.push((folder.to_path_buf(), is_described));
            }
        }
        lost
    }

    /// Where the pair keeps what Studio does not hold of the files.
    pub(crate) fn unkept_path(&self) -> PathBuf {
        self.path.with_extension("").with_extension("unkept")
    }

    pub(crate) fn guard(&self) -> PullGuard {
        let files = self.clone();
        PullGuard {
            synced: Arc::new(move |path, state| publish_digest(state) == files.digest(path)),
            gone: None,
            last_sync: Some(self.clone()),
            leaves_missing_stores: false,
            gone_with_stores: Arc::default(),
            beside_moves: false,
            moved_in: Vec::new(),
            waiting: Vec::new(),
            unkept: Some(self.unkept_path()),
            held_back: None,
            reads_together: false,
            reads_a_part: false,
        }
    }

    pub(crate) fn remember(
        self,
        scopes: &[PathBuf],
        kept: &[PathBuf],
        files: &PathMap<PublishEntryState>,
        settled: SettledFiles,
    ) -> Result<Self> {
        self.advance(
            scopes,
            kept,
            files
                .iter()
                .filter_map(|(p, entry)| Some((p.clone(), publish_digest(Some(entry))?.into()))),
            settled,
        )
    }

    /// Takes `hashes` for the files under `scopes` that are not under `kept`,
    /// and then `settled`.
    pub(crate) fn advance(
        self,
        scopes: &[PathBuf],
        kept: &[PathBuf],
        hashes: impl Iterator<Item = (PathBuf, String)> + Send,
        settled: SettledFiles,
    ) -> Result<Self> {
        use crate::automation::reconcile::{
            Aside, derived_project_path, is_source_path, other_file_form,
        };
        if scopes.is_empty() && settled.is_empty() {
            return Ok(self);
        }
        let mut files = Arc::unwrap_or_clone(self.hashes);
        let selected = ScopeSet::new(scopes);
        // The files may have a script in another form than both sides held.
        let scripts = kept.iter().filter(|path| is_source_path(path));
        let other_forms = scripts.filter_map(|path| other_file_form(path));
        let kept = (kept.iter().cloned().chain(other_forms)).collect::<Vec<_>>();
        let kept = ScopeSet::new(&kept);
        let covers = |path: &Path| selected.contains(path) && !kept.contains(path);
        let taken = hashes.filter(|(p, _)| !derived_project_path(p) && covers(p));
        let mut held = HashSet::new();
        let (_, mut synced) = rayon::join(
            || {
                files.retain(|path, digest| {
                    let goes = covers(path);
                    if goes {
                        held.insert(std::mem::take(digest));
                    }
                    !goes
                });
            },
            || taken.collect::<PathMap<_>>(),
        );
        for (path, digest) in settled {
            held.extend(files.remove(&path));
            synced.remove(&path);
            synced.extend(digest.map(|digest| (path, digest)));
        }
        let (stores, others) = synced
            .iter()
            .map(|(path, digest)| (path.clone(), digest.clone()))
            .partition::<Vec<_>, _>(|(path, _)| is_store_path(path));
        // A script has one file, whatever form it had before.
        if !files.is_empty() {
            for script in synced.keys().filter(|path| is_source_path(path)) {
                other_file_form(script).and_then(|form| files.remove(&form));
            }
        }
        files.append(&mut synced);
        let known = Aside::read(&self.path)?;
        let aside = known.unsaid();
        aside.put_back(&mut files);
        let synced = Self {
            path: self.path,
            hashes: Arc::new(files),
            ..Default::default()
        };
        synced.write()?;
        if aside != known {
            aside.write(&synced.path)?;
        }
        keep_synced_stores(&synced.path, &stores)?;
        let scripts = (others.iter())
            .filter(|(path, digest)| is_source_path(path) && !held.contains(digest))
            .collect::<Vec<_>>();
        keep_mixed_scripts(&synced.path, &scripts)?;
        keep_described_files(&synced.path, &others)?;
        for copies in [
            synced_stores,
            mixed_copies,
            described_copies,
            project_copies,
        ] {
            synced.drop_copies(&copies(&synced.path), &held)?;
        }
        KnownUnkept::forget_replaced(&synced, &stores)?;
        Ok(synced)
    }

    /// Adds to `settled` the stores a push wrote itself where the last sync
    /// is what they were before, and gives the others, which held more.
    pub(crate) fn wrote(
        &self,
        root: &Path,
        stores: &[StoreWrite],
        settled: &mut SettledFiles,
    ) -> BTreeSet<PathBuf> {
        let mut others = BTreeSet::new();
        for store in stores {
            let Ok(path) = store.path.strip_prefix(root) else {
                continue;
            };
            let [before, after] = store.digests();
            let held = settled.get(path).map(Option::as_ref);
            if held.unwrap_or_else(|| self.hashes.get(path)) == before.as_ref() {
                settled.insert(path.to_path_buf(), after);
            } else {
                others.insert(path.to_path_buf());
            }
        }
        others
    }

    /// Removes the copies in `directory` that no state names any more, where
    /// this one `held` some of them before. Others may be another command's,
    /// which names them in a moment, so those go once they are old.
    fn drop_copies(&self, directory: &Path, held: &HashSet<String>) -> Result<()> {
        const OLD: Duration = Duration::from_secs(3600);
        let (Ok(copies), Some(states)) = (fs::read_dir(directory), self.path.parent()) else {
            return Ok(());
        };
        let mut unnamed = (copies.flatten())
            .map(|copy| (copy.file_name().to_string_lossy().into_owned(), copy))
            .collect::<HashMap<_, _>>();
        for digest in self.hashes.values() {
            unnamed.remove(digest);
        }
        if !unnamed.keys().any(|name| held.contains(name)) {
            return Ok(());
        }
        for entry in reach(states, |at| fs::read_dir(at))? {
            let path = entry?.path();
            if path.to_string_lossy().ends_with(".pull.rmp")
                && let Ok(Some(files)) = Self::read(path)
            {
                for digest in files.hashes.values() {
                    unnamed.remove(digest);
                }
            }
        }
        for digest in crate::automation::reconcile::saved_digests(states) {
            unnamed.remove(&digest);
        }
        for (name, copy) in unnamed {
            let written = copy.metadata().and_then(|copy| copy.modified());
            let is_old = || written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > OLD));
            if held.contains(&name) || is_old() {
                let _ = fs::remove_file(copy.path());
            }
        }
        let _ = fs::remove_dir(directory);
        Ok(())
    }

    fn copies(&self, path: &Path) -> PathBuf {
        match is_store_path(path) {
            true => synced_stores(&self.path),
            false if config::is_nested_project_path(path) => project_copies(&self.path),
            false => described_copies(&self.path),
        }
    }

    /// Keeps what a store or a file that describes instances held for the
    /// next save, and says its digest.
    pub(crate) fn keep(&self, path: &Path, bytes: impl Into<FileBytes>) -> Result<String> {
        let bytes = bytes.into();
        let digest = bytes.sha256().to_owned();
        let copy = self.copies(path).join(&digest);
        if !copy.exists() {
            crate::system::files::atomic_write_note(&copy, &bytes)?;
        }
        Ok(digest)
    }

    /// A store or a file that describes instances as the last sync left it.
    pub(crate) fn kept(&self, path: &Path) -> Option<FileBytes> {
        self.kept_as(path, self.digest(path)?)
    }

    /// The same as it was with this digest.
    pub(crate) fn kept_as(&self, path: &Path, digest: &str) -> Option<FileBytes> {
        let intact = |bytes: &FileBytes| bytes.sha256() == digest;
        contents::read(&self.copies(path).join(digest))
            .ok()
            .filter(intact)
            .or_else(|| {
                use crate::automation::reconcile::{SnapshotEntry, recorded_files};
                let recorded = recorded_files(&self.path, &[path.to_path_buf()]);
                match recorded?.entries.remove(path)? {
                    SnapshotEntry::File(bytes) => Some(bytes).filter(intact),
                    _ => None,
                }
            })
            .or_else(|| Some(FileBytes::from("{}")).filter(intact))
    }

    /// The script at `path` as the last sync left it, where its lines end in
    /// more than one way.
    pub(crate) fn kept_script(&self, path: &Path) -> Option<FileBytes> {
        let digest = self.hashes.get(path)?;
        let copy = fs::read(mixed_copies(&self.path).join(digest)).ok()?;
        Some(FileBytes::from(copy)).filter(|bytes| bytes.sha256() == digest)
    }

    /// Whether the last sync left a script with the lines of `text` at `path`,
    /// told by its copy: Studio ends all lines in one way.
    pub(crate) fn had_text(&self, path: &Path, text: &[u8]) -> bool {
        use crate::system::text::normalized_source_bytes;
        crate::automation::reconcile::is_source_path(path)
            && (self.kept_script(path)).is_some_and(|kept| {
                normalized_source_bytes(&kept).eq(normalized_source_bytes(text))
            })
    }

    /// The same files as the state at `path`, with the stores they name and
    /// those that describe instances kept.
    pub(crate) fn copy_to(&self, path: &Path) -> Result<Self> {
        use crate::automation::reconcile::{SnapshotEntry, is_source_path, recorded_files};
        let copy = Self {
            path: path.to_path_buf(),
            hashes: Arc::clone(&self.hashes),
            ..Default::default()
        };
        copy.write()?;
        let nothing = sha256_hex(b"{}");
        let mut unkept = (self.hashes.iter())
            .filter(|(path, digest)| !is_source_path(path) && **digest != nothing)
            .filter(|(path, digest)| !self.copies(path).join(digest).exists())
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        if let Some(root) = path.ancestors().nth(3)
            && !unkept.iter().all(|path| is_store_path(path))
        {
            let described = config::DescribedFiles::of(root)?;
            unkept.retain(|path| {
                is_store_path(path) || config::is_nested_project_path(path) || described.holds(path)
            });
        }
        let recorded = (!unkept.is_empty())
            .then(|| recorded_files(&self.path, &unkept))
            .flatten();
        for (path, entry) in recorded.into_iter().flat_map(|files| files.entries) {
            if let SnapshotEntry::File(bytes) = entry
                && self.hashes.get(&path) == Some(&sha256_hex(&bytes))
            {
                self.keep(&path, &bytes)?;
            }
        }
        Ok(copy)
    }
}

fn synced_stores(state: &Path) -> PathBuf {
    state.with_file_name("stores")
}

/// Keeps a copy of each of `stores`. No link to the store: what overwrites that
/// in place would overwrite both.
fn keep_synced_stores(state: &Path, stores: &[(PathBuf, String)]) -> Result<()> {
    let Some(root) = state.ancestors().nth(3) else {
        return Ok(());
    };
    let directory = synced_stores(state);
    for (path, digest) in stores {
        let copy = directory.join(digest);
        if !copy.exists()
            && let Ok(bytes) = contents::read(&root.join(path))
            && bytes.sha256() == digest
        {
            crate::system::files::atomic_write_note(&copy, &bytes)?;
        }
    }
    Ok(())
}

fn described_copies(state: &Path) -> PathBuf {
    state.with_file_name("files")
}

/// Apart from `described_copies`, whose folder makes a project one that syncs
/// with its parts.
fn mixed_copies(state: &Path) -> PathBuf {
    state.with_file_name("scripts")
}

/// Those of the projects in folders, apart for the same reason.
fn project_copies(state: &Path) -> PathBuf {
    state.with_file_name("projects")
}

/// Keeps a copy of each of `scripts` whose lines end in more than one way: its
/// digest does not tell the text that Studio holds of it.
fn keep_mixed_scripts(state: &Path, scripts: &[&(PathBuf, String)]) -> Result<()> {
    let Some(root) = state.ancestors().nth(3) else {
        return Ok(());
    };
    scripts.par_iter().try_for_each(|(path, digest)| {
        let bytes = fs::read(root.join(path)).unwrap_or_default();
        if crate::system::text::has_mixed_line_ends(&bytes) && sha256_hex(&bytes) == *digest {
            let copy = mixed_copies(state).join(digest);
            crate::system::files::atomic_write_note(&copy, &bytes)?;
        }
        Ok(())
    })
}

/// Keeps a copy of each file of `synced` that describes instances and of each
/// project in a folder, so that a later sync tells what an edit of it changed, also
/// where it is gone by then.
fn keep_described_files(state: &Path, synced: &[(PathBuf, String)]) -> Result<()> {
    let Some(root) = state.ancestors().nth(3) else {
        return Ok(());
    };
    if !synced.is_empty() {
        let described = config::DescribedFiles::of(root)?;
        let mut parts = config::ProjectParts::default();
        for (path, digest) in synced {
            let directory = match config::is_nested_project_path(path) {
                true => project_copies(state),
                false if described.holds(path) => described_copies(state),
                false => continue,
            };
            let copy = directory.join(digest);
            if copy.exists() {
                continue;
            }
            let bytes = match parts.read(root, path)? {
                Some(part) => part,
                None => fs::read(root.join(path)).unwrap_or_default(),
            };
            if bytes != b"{}" && sha256_hex(&bytes) == *digest {
                crate::system::files::atomic_write_note(&copy, &bytes)?;
            }
        }
    }
    Ok(())
}

#[test]
fn a_pull_keeps_every_local_file_that_differs_from_the_last_sync() {
    let synced = |paths: &[&str]| {
        let digest = sha256_hex(b"old");
        SyncedFiles {
            path: PathBuf::new(),
            hashes: Arc::new(
                paths
                    .iter()
                    .map(|path| (PathBuf::from(path), digest.clone()))
                    .collect(),
            ),
            ..Default::default()
        }
        .guard()
    };
    let entries = |list: &[(&str, &str)]| {
        list.iter()
            .map(|(p, v)| {
                (
                    PathBuf::from(format!("{p}.luau")),
                    file_publish_state(v.as_bytes()),
                )
            })
            .collect::<PathMap<_>>()
    };
    let paths = |list: &[&str]| {
        list.iter()
            .map(|p| PathBuf::from(format!("{p}.luau")))
            .collect::<Vec<_>>()
    };
    let local = entries(&[
        ("both", "x"),
        ("edited", "x"),
        ("gone", "old"),
        ("new", "mine"),
        ("written", "mine"),
    ]);
    let studio = entries(&[
        ("both", "y"),
        ("edited", "old"),
        ("deleted", "old"),
        ("new", "theirs"),
        ("studio", "y"),
    ]);
    let guard = synced(&["deleted.luau", "edited.luau", "both.luau", "gone.luau"]);
    let (dirty, conflicts) = guard.changes(&local, &studio);
    assert_eq!(
        dirty,
        paths(&["both", "edited", "new", "written", "deleted"])
    );
    assert_eq!(conflicts, paths(&["both", "new"]));

    let (dirty, conflicts) = synced(&[]).changes(&local, &studio);
    assert_eq!(dirty, paths(&["both", "edited", "gone", "new", "written"]));
    assert_eq!(conflicts, paths(&["both", "edited", "new"]));

    let store = "instances/Lighting.renium";
    let studio = PathMap::from([(PathBuf::from(store), file_publish_state(b"old"))]);
    let (dirty, _) = synced(&[store]).changes(&PathMap::new(), &studio);
    assert!(dirty.is_empty());
}

#[test]
fn the_last_synced_stores_stay_readable_until_no_state_names_them() -> Result<()> {
    let root = crate::tests::support::temp_dir("synced-stores");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let store = PathBuf::from("instances/Lighting.renium");
    let states = root.join(".renium/reconcile");
    fs::create_dir_all(root.join("instances"))?;
    fs::create_dir_all(&states)?;
    let files = |name: &str| -> Result<SyncedFiles> {
        let path = states.join(name);
        Ok(
            SyncedFiles::read(path.clone())?.unwrap_or_else(|| SyncedFiles {
                path,
                ..Default::default()
            }),
        )
    };
    let write =
        |content: &[u8]| crate::system::files::atomic_write_file(&root.join(&store), content);
    let sync = |name: &str, content: &[u8]| {
        files(name)?.advance(
            std::slice::from_ref(&store),
            &[],
            std::iter::once((store.clone(), sha256_hex(content))),
            SettledFiles::new(),
        )
    };
    write(b"first")?;
    sync("one.pull.rmp", b"first")?;
    sync("two.pull.rmp", b"first")?;
    write(b"second")?;
    let kept = |name: &str, text: &str| -> Result<bool> {
        Ok(files(name)?.kept(&store) == Some(text.into()))
    };
    assert!(kept("one.pull.rmp", "first")?);
    sync("one.pull.rmp", b"second")?;
    assert!(kept("one.pull.rmp", "second")?);
    assert!(kept("two.pull.rmp", "first")?);
    write(b"third")?;
    sync("two.pull.rmp", b"third")?;
    assert_eq!(fs::read_dir(states.join("stores"))?.count(), 2);
    let settled = files("two.pull.rmp")?.keep(&store, b"settled")?;
    let settled = SettledFiles::from([(store.clone(), Some(settled))]);
    files("two.pull.rmp")?.advance(&[], &[], std::iter::empty(), settled)?;
    assert!(kept("two.pull.rmp", "settled")?);
    assert_eq!(fs::read_dir(states.join("stores"))?.count(), 2);
    // Another command keeps one that no state names yet, and writes the next.
    let begun = files("one.pull.rmp")?.keep(&store, b"begun")?;
    let written = states.join("stores/digest.1-1.renium-tmp");
    fs::write(&written, b"half")?;
    write(b"fourth")?;
    sync("two.pull.rmp", b"fourth")?;
    assert!(states.join("stores").join(&begun).exists() && written.exists());
    assert_eq!(fs::read_dir(states.join("stores"))?.count(), 4);
    let long_ago = SystemTime::now() - Duration::from_secs(7200);
    let old = fs::File::options().write(true).open(&written)?;
    old.set_modified(long_ago)?;
    drop(old);
    write(b"fifth")?;
    sync("two.pull.rmp", b"fifth")?;
    assert!(states.join("stores").join(&begun).exists() && !written.exists());
    // The files hold other work than what both sides held by now.
    write(b"edited")?;
    sync("two.pull.rmp", b"sixth")?;
    assert!(!kept("two.pull.rmp", "edited")?);
    write(b"sixth")?;
    sync("two.pull.rmp", b"sixth")?;
    assert!(kept("two.pull.rmp", "sixth")?);
    let older = (
        BTreeSet::from([PathBuf::new()]),
        BTreeMap::from([(&store, "digest")]),
    );
    fs::write(states.join("one.pull.rmp"), rmp_serde::to_vec(&older)?)?;
    assert_eq!(files("one.pull.rmp")?.hashes[&store], "digest");
    Ok(())
}

#[cfg(test)]
pub(crate) fn write_workspace_root(root: &Path, behavior: &str) -> Result<PathBuf> {
    use crate::settings::bytecode::SettingsBytecodeInstance;
    let store = PathBuf::from("instances/Workspace.renium");
    let mut service = SettingsBytecodeInstance::new(
        "service".into(),
        "Workspace".into(),
        "Workspace".into(),
        None,
    );
    service.properties = serde_json::Map::from_iter([
        (
            "ModelStreamingBehavior".into(),
            json!({"_type": "EnumItem", "name": behavior}),
        ),
        ("StreamingTargetRadius".into(), json!(1500)),
        ("SourceAssetId".into(), json!(5)),
        ("Tags".into(), json!([])),
    ]);
    service.attributes = serde_json::Map::from_iter([("RBX_Mark".into(), json!(3))]);
    let mut instances = vec![service];
    for (index, name) in ["Door", "Twin", "Twin"].into_iter().enumerate() {
        let id = json!({"_type": "UniqueId", "value": format!("{:032x}", index + 1)});
        let mut part = SettingsBytecodeInstance::new(
            format!("part{index}"),
            name.into(),
            "Part".into(),
            Some(0),
        );
        part.properties = serde_json::Map::from_iter([(UNIQUE_ID.into(), id)]);
        instances.push(part);
    }
    let document = SettingsBytecode {
        version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
        instances,
    };
    fs::create_dir_all(root.join("instances"))?;
    let bytes = encode_settings_bytecode(&document)?;
    crate::system::files::atomic_write_file(&root.join(&store), &bytes)?;
    Ok(store)
}

/// The state of a last sync that left `behavior` in the Workspace.
#[cfg(test)]
pub(crate) fn sync_workspace_root(root: &Path, behavior: &str) -> Result<PathBuf> {
    let store = write_workspace_root(root, behavior)?;
    let path = root.join(".renium/reconcile/one.pull.rmp");
    let files = SyncedFiles {
        path: path.clone(),
        ..Default::default()
    };
    let hashes = collect_publish_hashes(root, std::slice::from_ref(&store))?;
    files.remember(&[store], &[], &hashes, SettledFiles::new())?;
    Ok(path)
}

#[test]
fn what_a_capture_cannot_read_stays_as_the_last_sync_left_it() -> Result<()> {
    use crate::editor::native_roots::unread_root_fields;
    let root = crate::tests::support::temp_dir("unread-root-fields");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let state = sync_workspace_root(&root, "Improved")?;
    let store = root.join(write_workspace_root(&root, "Legacy")?);
    let captured = |last_sync: &LastSync, names: &[&str]| -> Result<Vec<Value>> {
        let read = serde_json::Map::from_iter([("StreamingTargetRadius".into(), json!(1024))]);
        let instance =
            |index: usize, name: &str, class: &str| crate::snapshot::types::SnapshotInstance {
                name: name.into(),
                class_name: class.into(),
                instance_index: Some(index + 1),
                parent_index: (index > 0).then_some(1),
                debug_id: Some(format!("0_{}", index + 90)),
                ..Default::default()
            };
        let mut instances = vec![instance(0, "Workspace", "Workspace")];
        instances[0].properties = read.clone();
        instances.extend((names.iter().enumerate()).map(|(i, name)| {
            let (name, id) = name.split_once('=').unwrap_or((name, ""));
            let mut part = instance(i + 1, name, "Part");
            if !id.is_empty() {
                let id = json!({"_type": "UniqueId", "value": id});
                part.properties.insert(UNIQUE_ID.into(), id);
            }
            part
        }));
        let parts = ExportedSnapshotParts {
            class_defaults: json!({}),
            unread_root_fields: unread_root_fields("Workspace", &read)?,
            open_root_fields: crate::rbx::decode::open_service_fields("Workspace", &[], true),
            instances,
            native_properties_by_instance: None,
        };
        let held = parts.unread_from("Workspace", || Ok(Some(last_sync.clone())), &store)?;
        let state = exported_parts_to_service_state("Workspace", parts, held)?;
        let root = &state.instances[0].properties;
        Ok([
            &root["ModelStreamingBehavior"]["name"],
            &root["StreamingTargetRadius"],
            &root["Tags"],
            &root["SourceAssetId"],
            &state.instances[0].attributes["RBX_Mark"],
        ]
        .into_iter()
        .chain(
            (state.instances[1..].iter()).map(|row| match row.properties.get(UNIQUE_ID) {
                Some(id) => &id["value"],
                None => &Value::Null,
            }),
        )
        .cloned()
        .collect())
    };
    let ids = [1, 2, 3].map(|id| json!(format!("{id:032x}")));
    let [door, first, second] = &ids;
    let read = |behavior: &str| {
        let given = [json!(1024), json!([]), json!(5), json!(3)];
        [&[json!(behavior)][..], &given].concat()
    };
    let place = root.join("open.rbxlx");
    fs::write(
        &place,
        r#"<roblox version="4"><Item class="Workspace" referent="RBX0"><Properties><string name="Name">Workspace</string><token name="ModelStreamingBehavior">0</token></Properties></Item></roblox>"#,
    )?;
    let synced = |state: &Path| LastSync {
        files: Arc::default(),
        sent: false,
        state: state.into(),
        place: Arc::new({
            let place = place.clone();
            move || Some(place.clone())
        }),
    };
    let saved = |seconds: u64| -> Result<()> {
        let at = fs::metadata(&state)?.modified()? - std::time::Duration::from_secs(10);
        let place = fs::File::options().write(true).open(&place)?;
        Ok(place.set_modified(at + std::time::Duration::from_secs(seconds))?)
    };
    let of_no_sync = LastSync {
        place: Arc::new(|| None),
        ..synced(&state.with_file_name("two.pull.rmp"))
    };
    for (behavior, sync, seconds) in [
        ("Improved", synced(&state), 0),
        ("Default", synced(&state), 20),
        ("Legacy", of_no_sync, 0),
    ] {
        saved(seconds)?;
        let sync = &sync;
        assert_eq!(
            captured(sync, &["Twin", "New", "Twin", "Door"])?,
            [
                &read(behavior)[..],
                &[first.clone(), Value::Null, second.clone(), door.clone()]
            ]
            .concat()
        );
        assert_eq!(
            captured(sync, &["Door", "Twin"])?,
            [&read(behavior)[..], &[door.clone(), Value::Null]].concat(),
            "one of two that is left is either of them"
        );
        assert_eq!(
            captured(sync, &["Door=9", "Twin"])?,
            [&read(behavior)[..], &[json!("9"), Value::Null]].concat(),
            "a capture that read the UniqueIds stands as it is"
        );
    }
    Ok(())
}

/// The keys of a curve and the emotes of a description stay in the files where
/// the plugin alone captures, whatever the format of the store; what the native
/// part read stands as it is.
#[test]
fn a_capture_of_the_plugin_alone_has_the_values_that_only_functions_read() -> Result<()> {
    use crate::settings::bytecode::SettingsBytecodeInstance;

    let keys = |text: &str| json!({"_type": "BinaryString", "base64": text});
    let held = [
        ("Walk", "FloatCurve", "ValuesAndTimes", keys("AAAB")),
        ("Walk", "FloatCurve", "ValuesAndTimes", keys("AAAC")),
        (
            "Rig",
            "HumanoidDescription",
            "EmotesDataInternal",
            json!("Wave^5^\\"),
        ),
        ("Was", "RotationCurve", "ValuesAndTimes", keys("AAAD")),
    ];
    let service = "ReplicatedStorage";
    let mut document = SettingsBytecode {
        version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "root".into(),
            service.into(),
            service.into(),
            None,
        )],
    };
    for (index, (name, class, property, value)) in held.iter().enumerate() {
        let id = format!("one{index}");
        let mut one = SettingsBytecodeInstance::new(id, (*name).into(), (*class).into(), Some(0));
        one.properties.insert((*property).into(), value.clone());
        document.instances.push(one);
    }
    let root = crate::tests::support::temp_dir("unread-values");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    fs::create_dir_all(&root)?;
    let store = root.join("held.renium");
    let now = [
        ("Rig", "HumanoidDescription", "EmotesDataInternal"),
        ("Walk", "FloatCurve", "ValuesAndTimes"),
        ("New", "FloatCurve", "ValuesAndTimes"),
        ("Was", "FloatCurve", "ValuesAndTimes"),
        ("Walk", "FloatCurve", "ValuesAndTimes"),
    ];
    let captured = |native: bool| -> Result<Vec<Option<Value>>> {
        let instance =
            |index: usize, name: &str, class: &str| crate::snapshot::types::SnapshotInstance {
                name: name.into(),
                class_name: class.into(),
                instance_index: Some(index + 1),
                parent_index: (index > 0).then_some(1),
                debug_id: Some(format!("0_{}", index + 90)),
                ..Default::default()
            };
        let mut instances = vec![instance(0, service, service)];
        let rows = now.iter().enumerate();
        instances.extend(rows.map(|(index, (name, class, _))| instance(index + 1, name, class)));
        let parts = ExportedSnapshotParts {
            class_defaults: json!({}),
            unread_root_fields: Vec::new(),
            open_root_fields: Vec::new(),
            native_properties_by_instance: native.then(|| vec![Vec::new(); instances.len()]),
            instances,
        };
        let held = parts.unread_from(service, || Ok(None), &store)?;
        let state = exported_parts_to_service_state(service, parts, held)?;
        let rows = state.instances[1..].iter().zip(now);
        Ok(rows
            .map(|(row, (.., name))| row.properties.get(name).cloned())
            .collect())
    };
    let kept = [
        Some(held[2].3.clone()),
        Some(held[0].3.clone()),
        None,
        None,
        Some(held[1].3.clone()),
    ];
    for bytes in [
        encode_settings_bytecode(&document)?,
        crate::settings::bytecode::encode_settings_bytecode_v11(&document)?,
    ] {
        fs::write(&store, bytes)?;
        assert_eq!(captured(false)?, kept);
        assert_eq!(captured(true)?, [const { None }; 5]);
    }
    Ok(())
}

/// The publication baseline of a stage's publish paths.
pub(crate) type PublishBaseline<'a> = &'a dyn Fn(&[PathBuf]) -> Result<PathMap<PublishEntryState>>;

pub(crate) fn collect_publish_hashes(
    root: &Path,
    publish_paths: &[PathBuf],
) -> Result<PathMap<PublishEntryState>> {
    let _span = crate::app::profile::span("files hashed");
    PublishFiles::find(root, publish_paths)?.hashed()
}

/// The files of a project that go to Studio, each with the stamp it had when
/// it was found.
pub(crate) struct PublishFiles {
    states: PathMap<PublishEntryState>,
    root: PathBuf,
    found: Vec<(PathBuf, FoundFile)>,
}

enum FoundFile {
    Folder,
    Link,
    File(contents::Seen),
}

impl PublishFiles {
    pub(crate) fn find(root: &Path, publish_paths: &[PathBuf]) -> Result<Self> {
        let mut parts = config::ProjectParts::default();
        let mut states = PathMap::new();
        let mut paths = Vec::new();
        for relative in publish_paths {
            match parts.read(root, relative)? {
                Some(part) => drop(states.insert(relative.clone(), file_publish_state(&part))),
                None => paths.push(relative),
            }
        }
        let look = |(relative, kind): (PathBuf, Kind)| {
            let found = match kind {
                Kind::Folder => Some(FoundFile::Folder),
                Kind::Link => Some(FoundFile::Link),
                Kind::File => {
                    let seen = reach(root.join(&relative), |at| {
                        unless_gone(contents::Seen::at(at))
                    });
                    seen?.map(FoundFile::File)
                }
            };
            anyhow::Ok(found.map(|found| (relative, found)))
        };
        let found = standing_at(root, paths)?.into_par_iter().map(look);
        let found = found.collect::<Result<Vec<_>>>()?;
        Ok(Self {
            states,
            root: root.to_path_buf(),
            found: found.into_iter().flatten().collect(),
        })
    }

    pub(crate) fn hashed(self) -> Result<PathMap<PublishEntryState>> {
        Ok(self.read(|stamp, _| stamp)?.0)
    }

    /// What they hold while `work` runs, without those written since they were
    /// found.
    pub(crate) fn during<T: Send>(
        self,
        root: &Path,
        work: impl FnOnce() -> T + Send,
    ) -> (T, Result<PathMap<PublishEntryState>>) {
        let (done, read) = rayon::join(work, || self.read(|stamp, _| stamp));
        let unchanged = read.map(|(mut states, stamps)| {
            let stamp = |path: &Path| file_stamp(&fs::metadata(root.join(path)).ok()?);
            let written = stamps
                .par_iter()
                .filter(|(path, at)| stamp(path) != Some(**at));
            for (path, _) in written.collect::<Vec<_>>() {
                states.remove(path);
            }
            states
        });
        (done, unchanged)
    }

    /// Reads the files. `stamped` gets the stamp and the length read of each and
    /// gives the stamp to go on with.
    fn read(
        self,
        stamped: impl Fn(Option<FileStamp>, u64) -> Option<FileStamp> + Sync,
    ) -> Result<(PathMap<PublishEntryState>, PathMap<FileStamp>)> {
        let Self {
            mut states,
            root,
            found,
        } = self;
        let read = |(relative, found): (PathBuf, FoundFile)| {
            let path = root.join(&relative);
            let (state, stamp) = match found {
                FoundFile::Folder => (PublishEntryState::Directory, None),
                FoundFile::Link => match reach(path, |at| unless_gone(fs::read_link(at)))? {
                    Some(target) => (PublishEntryState::Symlink(target), None),
                    None => return Ok(None),
                },
                FoundFile::File(seen) => {
                    let read = reach(&path, |at| unless_gone(seen.sha256(at)))?;
                    let Some((sha256, length)) = read else {
                        return Ok(None);
                    };
                    let stamp = stamped(seen.written(), length);
                    (PublishEntryState::File { sha256, length }, stamp)
                }
            };
            Ok(Some((relative, state, stamp)))
        };
        let entries = found
            .into_par_iter()
            .map(read)
            .collect::<Result<Vec<_>>>()?;
        let mut stamps = PathMap::new();
        for (relative, state, stamp) in entries.into_iter().flatten() {
            if let Some(stamp) = stamp {
                stamps.insert(relative.clone(), stamp);
            }
            states.insert(relative, state);
        }
        Ok((states, stamps))
    }
}

/// What `collect_publish_hashes` finds and the stamp of each file a later
/// write is sure to change. A stamp is read before the file's bytes, so a
/// write after it changes the stamp or the bytes read.
fn collect_publish_entries(
    root: &Path,
    publish_paths: &[PathBuf],
) -> Result<(PathMap<PublishEntryState>, PathMap<FileStamp>)> {
    let read_at = SystemTime::now();
    PublishFiles::find(root, publish_paths)?.read(|stamp, read| {
        stamp.filter(|(length, modified)| {
            *length == read && contents::has_settled(*modified, read_at)
        })
    })
}

fn file_stamp(metadata: &fs::Metadata) -> Option<FileStamp> {
    Some((metadata.len(), metadata.modified().ok()?))
}

/// Checks that what was moved aside to `relative` under `backup_root` is
/// what the publication found at `relative` as it began. Files that hold
/// the stamps the concurrency check read them with are not read again.
fn moved_aside_unchanged(
    backup_root: &Path,
    relative: &Path,
    current: &PathMap<PublishEntryState>,
    stamps: &PathMap<FileStamp>,
) -> Result<()> {
    if stamps_hold(backup_root, relative, current, stamps)? {
        return Ok(());
    }
    let scope = [relative.to_path_buf()];
    let mut moved = collect_publish_hashes(backup_root, &scope)?;
    // What a link leads to stays where it is.
    let is_link = |state: &PublishEntryState| matches!(state, PublishEntryState::Symlink(_));
    let links = moved.iter().filter(|(_, state)| is_link(state));
    let links = links.map(|(path, _)| path.clone()).collect::<Vec<_>>();
    for link in links
        .iter()
        .filter(|link| !current.get(*link).is_some_and(is_link))
    {
        moved.remove(link);
        moved.extend(
            (current.at_and_below(link)).map(|(path, state)| (path.clone(), state.clone())),
        );
    }
    if current.at_and_below(relative).eq(moved.iter()) {
        return Ok(());
    }
    ensure_publish_entries_unchanged(current, &moved, &scope)
}

/// Whether the entries at `relative` under `root` are those `current` holds
/// there, each file with its stamp in `stamps`. The stamp is read from the
/// file: a directory listing may hold an older last write.
fn stamps_hold(
    root: &Path,
    relative: &Path,
    current: &PathMap<PublishEntryState>,
    stamps: &PathMap<FileStamp>,
) -> Result<bool> {
    let entries = WalkDir::new(root.join(relative))
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    if entries.len() != current.at_and_below(relative).count() {
        return Ok(false);
    }
    entries
        .par_iter()
        .map(|entry| {
            let path = entry.path().strip_prefix(root)?;
            Ok(match current.get(path) {
                Some(PublishEntryState::Directory) => entry.file_type().is_dir(),
                Some(PublishEntryState::File { .. }) if entry.file_type().is_file() => {
                    let stamp = file_stamp(&reach(entry.path(), |at| fs::symlink_metadata(at))?);
                    stamp.is_some() && stamp.as_ref() == stamps.get(path)
                }
                Some(PublishEntryState::Symlink(target)) => {
                    fs::read_link(entry.path()).is_ok_and(|now| now == *target)
                }
                _ => false,
            })
        })
        .try_reduce(|| true, |held, holds| Ok(held && holds))
}

/// Puts the staged path at `destination` without replacing what is there:
/// false where something is. A path that cannot move there, as a directory
/// whose path crosses a link, is copied first, and that copy moved in: from
/// beside `destination` where that is on another volume.
fn place_staged(staged: &Path, destination: &Path, movable: bool) -> Result<bool> {
    use crate::system::files::{move_no_replace, temp_path_for};
    use std::io::ErrorKind::{AlreadyExists, CrossesDevices, Unsupported};
    let copied = |copy: &Path| -> Result<std::io::Result<()>> {
        let placed = || move_no_replace(copy, destination);
        let moved = copy_isolated_path(staged, copy).map(|()| retry_denied(placed));
        let done = matches!(moved, Ok(Ok(())));
        let _ = remove_path(if done { staged } else { copy });
        moved
    };
    let fails = |moved: &std::io::Result<()>, unless: &[std::io::ErrorKind]| {
        (moved.as_ref()).is_err_and(|error| !unless.contains(&error.kind()))
    };
    let mut moved = if movable {
        move_no_replace(staged, destination)
    } else {
        Err(Unsupported.into())
    };
    if fails(&moved, &[AlreadyExists, CrossesDevices]) {
        moved = copied(&temp_path_for(destination))?;
    }
    if fails(&moved, &[AlreadyExists]) {
        let temp = temp_path_for(destination);
        moved = copied(&destination.with_file_name(temp.file_name().unwrap_or_default()))?;
    }
    match moved {
        Err(error) if error.kind() == AlreadyExists => Ok(false),
        moved => Ok(moved.map(|()| true)?),
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Moves each entry of `backup` that `target` lacks into it, through every
/// directory both hold. What `target` holds already stays.
fn put_back_missing(backup: &Path, target: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(backup)? {
        let entry = entry?;
        let path = target.join(entry.file_name());
        let back = || crate::system::files::move_no_replace(&entry.path(), &path);
        match retry_denied(back) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if entry.file_type()?.is_dir() && fs::symlink_metadata(&path)?.is_dir() {
                    put_back_missing(&entry.path(), &path)?;
                }
            }
            outcome => outcome?,
        }
    }
    Ok(())
}

/// A failed publication that could not put every path back; the container
/// holds what it moved aside.
#[derive(Debug)]
pub(crate) struct IncompleteRollback {
    container: PathBuf,
    failures: Vec<String>,
    cause: String,
}

impl std::fmt::Display for IncompleteRollback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Export rollback was incomplete; recovery data remains in {}: {}. The export failed: {}",
            self.container.display(),
            self.failures.join("; "),
            self.cause
        )
    }
}

impl std::error::Error for IncompleteRollback {}

#[cfg(test)]
impl IncompleteRollback {
    /// One of a publication into `container` that files saved meanwhile
    /// stopped.
    pub(crate) fn after_changed_files(container: &Path) -> Self {
        Self {
            container: container.to_path_buf(),
            failures: vec!["src/A.luau: could not restore it".into()],
            cause: ProjectFilesChanged("src/B.luau".into()).to_string(),
        }
    }
}

pub(crate) fn file_publish_state(bytes: &[u8]) -> PublishEntryState {
    PublishEntryState::File {
        sha256: sha256_hex(bytes),
        length: bytes.len() as u64,
    }
}

fn refresh_publish_hashes(
    root: &Path,
    entries: &mut PathMap<PublishEntryState>,
    paths: &[PathBuf],
) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut paths = paths.to_vec();
    normalize_owned_paths(&mut paths);
    entries.retain(|path, _| !paths.iter().any(|changed| path.starts_with(changed)));
    entries.extend(collect_publish_hashes(root, &paths)?);
    Ok(())
}

fn ensure_publish_entries_unchanged(
    before: &PathMap<PublishEntryState>,
    after: &PathMap<PublishEntryState>,
    scopes: &[PathBuf],
) -> Result<()> {
    let scopes = ScopeSet::new(scopes);
    let changed = (before.unlike(after))
        .filter(|path| scopes.contains(path) && path.as_path() != Path::new("sourcemap.json"))
        .take(10)
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    if changed.is_empty() {
        return Ok(());
    }
    Err(ProjectFilesChanged(changed.join(", ")).into())
}

/// Files a publication would replace changed since its stage read them; it
/// replaced none of them.
#[derive(Debug)]
pub(crate) struct ProjectFilesChanged(pub(crate) String);

impl std::fmt::Display for ProjectFilesChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Project files changed while Studio export was running; retry without overwriting: {}",
            self.0
        )
    }
}

impl std::error::Error for ProjectFilesChanged {}

pub(crate) fn publish_operation_paths(
    current: &PathMap<PublishEntryState>,
    staged: &PathMap<PublishEntryState>,
) -> Vec<PathBuf> {
    let mut operations = Vec::<PathBuf>::new();
    for path in current.unlike(staged) {
        // What is below a path follows it.
        if !(operations.last()).is_some_and(|parent| path.starts_with(parent)) {
            operations.push(path.clone());
        }
    }
    // What goes or changes comes before what is new at the same depth.
    operations.sort_by_key(|path| (path.components().count(), !current.contains_key(path)));
    operations
}

fn publish_directory_swaps(
    project_root: &Path,
    staged_root: &Path,
    owned_paths: &[PathBuf],
    current: &PathMap<PublishEntryState>,
    staged: &PathMap<PublishEntryState>,
    operations: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for candidate in owned_paths.iter().chain(operations) {
        if staged.get(candidate) != Some(&PublishEntryState::Directory)
            || current
                .get(candidate)
                .is_some_and(|state| *state != PublishEntryState::Directory)
            || !owned_paths.iter().any(|owner| candidate.starts_with(owner))
            || !operations.iter().any(|path| path.starts_with(candidate))
            || directories
                .iter()
                .any(|parent| candidate.starts_with(parent))
        {
            continue;
        }
        // Do not turn a partial update into replacement of unchanged files,
        // links or unrelated empty directories. Ancestor directories alone may
        // be coalesced; configured owners remain bounded by their exact scopes.
        if current.iter().any(|(path, state)| {
            path.starts_with(candidate)
                && !operations
                    .iter()
                    .any(|operation| path.starts_with(operation))
                && (*state != PublishEntryState::Directory
                    || !operations
                        .iter()
                        .any(|operation| operation.starts_with(path)))
        }) {
            continue;
        }
        if publish_directory_can_move(project_root, staged_root, candidate)? {
            directories.push(candidate.clone());
        }
    }
    normalize_owned_paths(&mut directories);
    Ok(directories)
}

fn publish_directory_can_move(
    project_root: &Path,
    staged_root: &Path,
    relative: &Path,
) -> Result<bool> {
    // The private project is a sibling of the destination. Links, mount points
    // or parent traversal can invalidate that same-filesystem guarantee; leave
    // those paths on the existing copy path instead of retrying a failed move.
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Ok(false);
    }
    #[cfg(unix)]
    let device = {
        use std::os::unix::fs::MetadataExt;
        reach(staged_root, |at| fs::symlink_metadata(at))?.dev()
    };
    for root in [project_root, staged_root] {
        for ancestor in relative.ancestors() {
            let path = root.join(ancestor);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Failed to inspect {}", path.display()));
                }
            };
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Ok(false);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return Ok(false); // FILE_ATTRIBUTE_REPARSE_POINT, including junctions.
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.dev() != device {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn normalize_owned_paths(paths: &mut Vec<PathBuf>) {
    paths.retain(|path| !path.as_os_str().is_empty() && path.is_relative());
    paths.sort_by_key(|path| path.components().count());
    let mut output = Vec::<PathBuf>::new();
    for path in paths.drain(..) {
        if !output.iter().any(|parent| path.starts_with(parent)) {
            output.push(path);
        }
    }
    *paths = output;
}

fn copy_isolated_path(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source)
        .with_context(|| format!("Failed to inspect {}", source.display()))?;
    let kind = Kind::at(source, metadata.file_type());
    if kind == Some(Kind::Link) {
        if let Some(parent) = destination.parent() {
            make_folder(parent)?;
        }
        return copy_symbolic_link(source, destination);
    }
    if kind == Some(Kind::File) {
        if let Some(parent) = destination.parent() {
            make_folder(parent)?;
        }
        copy_isolated_file(source, destination)?;
        return Ok(());
    }
    if kind != Some(Kind::Folder) {
        bail!("Cannot stage unsupported path {}", source.display());
    }
    // Directories are created in walk order (parents first); file copies are
    // independent and dominated by per-file system overhead, so they run in
    // parallel.
    let listing = Listing::anew(source);
    let place = |path: &Path| anyhow::Ok(destination.join(path.strip_prefix(source)?));
    for folder in listing.folders_under(source) {
        make_folder(&place(folder)?)?;
    }
    for link in listing.links_under(source) {
        copy_symbolic_link(link, &place(link)?)?;
    }
    (listing.all_under(source)?.par_iter())
        .try_for_each(|file| copy_isolated_file(file, &place(file)?))
}

/// Whether two script files hold the same text under either line ending. A
/// publication keeps the project's file then: a pull never rewrites a script
/// only to change its line endings.
fn same_source_text(left: &Path, right: &Path) -> bool {
    let (Ok(left), Ok(right)) = (fs::read(left), fs::read(right)) else {
        return false;
    };
    crate::system::text::normalized_source_bytes(&left)
        .eq(crate::system::text::normalized_source_bytes(&right))
}

/// Copies one file; one deleted since its folder was listed is left out. A
/// save that lands meanwhile does not fail: publication compares the project
/// with the baseline taken before the copy and refuses when the file changed.
fn copy_isolated_file(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    if clone_file(source, destination) {
        return Ok(());
    }
    retry_denied(|| unless_gone(crate::system::files::copy_over(source, destination, true)))
        .map(drop)
        .with_context(|| format!("Failed to stage {}", source.display()))
}

/// Sets what each file at `relative` that was there before has already, its
/// permissions on Linux and its last write elsewhere. A watcher is told of a
/// folder that took the place of another, but not of the files in it, and an
/// editor would go on showing the old text of one it has open. On Linux this
/// comes before the exchange: a watcher follows the new folder only later.
fn tell_watchers(root: &Path, relative: &Path, before: &PathMap<PublishEntryState>) {
    let files = (before.at_and_below(relative))
        .filter(|(_, state)| matches!(state, PublishEntryState::File { .. }))
        .map(|(path, _)| root.join(path))
        .collect::<Vec<_>>();
    files.par_iter().for_each(|path| {
        #[cfg(target_os = "linux")]
        let _ = fs::metadata(path).and_then(|about| fs::set_permissions(path, about.permissions()));
        #[cfg(not(target_os = "linux"))]
        {
            let mut options = fs::File::options();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const READ_AND_WRITE_ATTRIBUTES: u32 = 0x180;
                options.access_mode(READ_AND_WRITE_ATTRIBUTES);
            }
            if let Ok(file) = options.open(path) {
                let _ = (file.metadata().and_then(|about| about.modified()))
                    .and_then(|written| file.set_modified(written));
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn clone_file(source: &Path, destination: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_source) = CString::new(source.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_destination) = CString::new(destination.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: both C strings remain alive for the call and contain complete filesystem paths.
    let clone = || unsafe { libc::clonefile(c_source.as_ptr(), c_destination.as_ptr(), 0) } == 0;
    // It writes over no file, so one that is there goes first.
    clone() || fs::remove_file(destination).is_ok() && clone()
}

#[cfg(unix)]
fn copy_symbolic_link(source: &Path, destination: &Path) -> Result<()> {
    std::os::unix::fs::symlink(reach(source, |at| fs::read_link(at))?, destination)
        .with_context(|| format!("Failed to stage symbolic link {}", source.display()))
}

#[cfg(windows)]
fn copy_symbolic_link(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    let target = reach(source, |at| fs::read_link(at))?;
    // Windows notes what a link leads to, which itself may be gone.
    let made = match reach(source, |at| fs::symlink_metadata(at))?
        .file_type()
        .is_symlink_dir()
    {
        true => symlink_dir(target, destination),
        false => symlink_file(target, destination),
    };
    made.with_context(|| format!("Failed to stage symbolic link {}", source.display()))
}

fn export_snapshots_prelude(args: &PullArgs) -> Result<ExportPrelude> {
    set_quiet_timings(args.quiet_timings);

    let total_started = Instant::now();
    let project_root = resolve_existing_project_root(&args.project_root)?;
    config::validate_relative_portable_path(&args.src_dir, "srcDir")?;
    let services = parse_services(&args.services)?;
    println!(
        "[renium] export start: version={}, git={}, build_ts={}, protocol={}, services={}",
        BUILD_VERSION,
        BUILD_GIT_HASH,
        BUILD_TIMESTAMP_UNIX,
        BRIDGE_PROTOCOL_VERSION,
        services.len()
    );
    Ok(ExportPrelude {
        total_started,
        project_root,
        services,
    })
}

pub(crate) fn pull_from_studio(mut args: PullArgs) -> Result<()> {
    crate::project::layout::ensure_named_project_root()?;
    apply_configured_project_layout(&mut args.project_root, &mut args.src_dir)?;
    let parameters = json!({
        "srcDir": args.src_dir,
        "services": args.services,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
        "replaceLocal": args.replace_local,
        OPENS_STUDIO: true,
    });
    let mut result = daemon_control_request(op::PULL, Some(&args.project_root), parameters, false)?;
    if compact_text_output() {
        compact_pull_result(&mut result);
    }
    print_json_result(&result, false)
}

fn compact_pull_result(result: &mut Value) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    for key in ["historyId", "recovery", "pendingChangesAcknowledged"] {
        map.remove(key);
    }
    map.entry("changedPaths").or_insert(json!([]));
    for (list, count) in [
        ("changedPaths", "changedPathCount"),
        ("keptFiles", "keptFileCount"),
        ("conflicts", "conflictCount"),
    ] {
        let Some(paths) = map.get_mut(list).and_then(Value::as_array_mut) else {
            continue;
        };
        for path in paths.iter_mut() {
            let name = path.as_str().unwrap_or_default();
            *path = json!(name.replace(std::path::MAIN_SEPARATOR, "/"));
        }
        let listed = json!(paths.len());
        if map.get(count) == Some(&listed) {
            map.remove(count);
        }
    }
}

#[test]
fn a_pull_answers_with_its_files_and_the_totals_of_cut_lists() {
    let store = Path::new("instances").join("StarterGui.renium");
    let mut pulled = json!({
        "ok": true, "services": 1, "changedPaths": [store],
        "changedPathCount": 1, "historyId": "20", "recovery": "rbx rev --preview 20",
        "pendingChangesAcknowledged": true,
    });
    compact_pull_result(&mut pulled);
    assert_eq!(
        pulled,
        json!({"ok": true, "services": 1, "changedPaths": ["instances/StarterGui.renium"]})
    );
    let mut kept = json!({
        "ok": true, "services": 1, "keptFiles": ["src/A.luau"], "keptFileCount": 35, "next": "x",
    });
    compact_pull_result(&mut kept);
    assert_eq!(
        kept,
        json!({
            "ok": true, "services": 1, "changedPaths": [], "keptFiles": ["src/A.luau"],
            "keptFileCount": 35, "next": "x",
        })
    );
}

pub(crate) fn export_snapshots_with_warm_bridge(
    args: PullArgs,
    bridge: &BridgeServer,
    bridge_info: &BridgeInfoPayload,
    bridge_info_refresh_ms: f64,
    repair_reference_paths: bool,
    purpose: ExportPurpose,
) -> Result<PublishedProjectChanges> {
    export_snapshots_core(
        &args,
        bridge,
        bridge_info,
        bridge_info_refresh_ms,
        repair_reference_paths,
        purpose,
        (&mut |_| Ok(()), &mut || Ok(())),
    )
}

/// What adds to the stage of an export, and what it checks before it publishes.
pub(crate) type BeforePublish<'a> = (
    &'a mut dyn FnMut(&mut ExportProjectStage) -> Result<()>,
    &'a mut dyn FnMut() -> Result<()>,
);

/// A pull's export whose publication waits on `before_publish`: an error
/// from it leaves the project's files as they were.
pub(crate) fn export_pull_checked(
    args: &PullArgs,
    bridge: &BridgeServer,
    bridge_info: &BridgeInfoPayload,
    before_publish: BeforePublish<'_>,
) -> Result<PublishedProjectChanges> {
    export_snapshots_core(
        args,
        bridge,
        bridge_info,
        0.0,
        false,
        ExportPurpose::Pull,
        before_publish,
    )
}

/// Capture the ordinary native export, including source and property overlays,
/// without publishing a filesystem projection or reporting sync completion.
pub(crate) fn capture_exported_services<T: Send>(
    args: &PullArgs,
    bridge: &BridgeServer,
    bridge_info: &BridgeInfoPayload,
    project_service: impl Fn(&str, ExportedSnapshotParts) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let prelude = export_snapshots_prelude(args)?;
    validate_bridge_info(bridge_info)?;
    let outputs = Mutex::new(Vec::with_capacity(prelude.services.len()));
    // Consume each exported service immediately. Waiting for the last export
    // before projecting the first would serialize two otherwise parallel stages.
    std::thread::scope(|scope| -> Result<()> {
        let mut guard = editor_binary_export_parts(
            bridge,
            &prelude.services,
            prelude.total_started,
            &mut |output| {
                let outputs = &outputs;
                let project_service = &project_service;
                scope.spawn(crate::studio::bridge::for_request(move || {
                    let service = output.span.service;
                    let result = project_service(&service, output.parts);
                    outputs.lock_recover().push(result);
                }));
                Ok(())
            },
            &mut || Ok(()),
        )?;
        finish_native_export(&mut guard)
    })?;
    let projected = outputs
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    Ok(projected)
}

fn log_export_bridge_connection(
    total_started: Instant,
    bridge_info_ms: f64,
    bridge_info: &BridgeInfoPayload,
) -> f64 {
    let cli_to_listen_ms = elapsed_ms(total_started);
    log_timing_ms("cli start to bridge listen", cli_to_listen_ms);
    log_timing_ms("all channels connected to bridge info", bridge_info_ms);
    println!(
        "[renium] bridge info: version={}, build_unix={}, protocol={}, codec={}",
        bridge_info.bridge_version,
        bridge_info.bridge_build_unix,
        bridge_info.protocol_version,
        bridge_info.codec_version
    );
    cli_to_listen_ms
}

struct ServiceExportRun<'a> {
    spans: Vec<ServiceExecutionSpan>,
    cumulative_latency_ms: f64,
    native_finish_guard: Option<EditorBinaryExportFinishGuard<'a>>,
}

/// What a test's Studio holds, in place of a capture and its import: it
/// writes the services it is asked for into the stage, whose copy is done.
#[cfg(test)]
pub(crate) type StudioExport = Box<dyn FnMut(&[String], &ExportProjectStage) -> Result<()>>;

#[cfg(test)]
thread_local! {
    pub(crate) static STUDIO_EXPORT: std::cell::RefCell<Option<StudioExport>> =
        const { std::cell::RefCell::new(None) };
}

fn run_service_exports<'a>(
    bridge: &'a BridgeServer,
    run_started: Instant,
    services: &[String],
    dispatcher: &DirectImportDispatcher,
    #[cfg_attr(not(test), allow(unused_variables))] stage: &ExportProjectStage,
) -> Result<ServiceExportRun<'a>> {
    let mut run = ServiceExportRun {
        spans: Vec::with_capacity(services.len()),
        cumulative_latency_ms: 0.0,
        native_finish_guard: None,
    };
    #[cfg(test)]
    if let Some(staged) = STUDIO_EXPORT.with(|studio| {
        (studio.borrow_mut().as_mut())
            .map(|studio| stage.wait_for_copy().and_then(|()| studio(services, stage)))
    }) {
        return staged.map(|()| run);
    }
    let guard = {
        let mut finish_output = |output| {
            finish_service_export_output(
                output,
                dispatcher,
                &mut run.spans,
                &mut run.cumulative_latency_ms,
            )
        };
        let mut release_import = || {
            dispatcher.activate_workers(1);
            Ok(())
        };
        editor_binary_export_parts(
            bridge,
            services,
            run_started,
            &mut finish_output,
            &mut release_import,
        )?
    };
    run.native_finish_guard = Some(guard);
    run.spans.sort_by(|a, b| {
        a.export_start_ms
            .partial_cmp(&b.export_start_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(run)
}

#[derive(Default)]
pub(crate) struct ImportFinishMetrics {
    dispatcher_drain_ms: f64,
    sourcemap_finalize_ms: f64,
}

pub(crate) fn finish_export_import(
    dispatcher: DirectImportDispatcher,
    sourcemap_writer: SourcemapWriter,
) -> Result<ImportFinishMetrics> {
    let mut metrics = ImportFinishMetrics::default();
    let drain_started = Instant::now();
    dispatcher.finish()?;
    metrics.dispatcher_drain_ms = elapsed_ms(drain_started);
    log_timing_ms(
        "direct import dispatcher drain",
        metrics.dispatcher_drain_ms,
    );
    sourcemap_writer.request_finish();
    let sourcemap_started = Instant::now();
    sourcemap_writer.join()?;
    metrics.sourcemap_finalize_ms = elapsed_ms(sourcemap_started);
    log_timing_ms("sourcemap finalize", metrics.sourcemap_finalize_ms);
    Ok(metrics)
}

pub(crate) struct ExportExecutionSetup {
    pub(crate) project_stage: ExportProjectStage,
    pub(crate) sourcemap_writer: SourcemapWriter,
    pub(crate) direct_import_dispatcher: DirectImportDispatcher,
    pub(crate) export_services: Vec<String>,
}

pub(crate) fn prepare_export_execution(
    src_dir: &Path,
    project_root: &Path,
    (layout_src_root, last_sync): (Option<&Path>, Option<&LastSync>),
    services: &[String],
    total_started: Instant,
) -> Result<ExportExecutionSetup> {
    let project_stage =
        ExportProjectStage::create_with_background_copy(project_root, src_dir, services)?;
    let import_project_root = project_stage.import_project_root.clone();
    let import_src_dir = project_stage.import_src_dir.clone();
    log_global(
        5,
        format_args!(
            "[renium] export stage roots: project={} stage={} import={} src={}",
            project_root.display(),
            project_stage.project_root.display(),
            import_project_root.display(),
            import_src_dir.display()
        ),
    );
    let sourcemap_writer = SourcemapWriter::start(
        import_project_root.clone(),
        false,
        project_stage.copy_gate(),
    );
    let workers = resolve_direct_import_workers();
    log_global(
        4,
        format_args!("[renium] direct import workers during export: {workers}"),
    );
    let virtual_scripts = project_stage.virtual_scripts.clone();
    let direct_import_dispatcher = DirectImportDispatcher::start(
        DirectImportRoots {
            project_root: import_project_root.clone(),
            src_dir: import_src_dir,
            layout_src_root: layout_src_root.map(Path::to_path_buf),
            virtual_scripts,
            last_sync: last_sync.cloned(),
        },
        workers,
        workers,
        Some(sourcemap_writer.sender()),
        total_started,
        project_stage.copy_gate(),
    )?;
    let export_services = direct_import_export_order(services);
    if export_services != services {
        log_global(
            4,
            format_args!(
                "[renium] direct import export order: {}",
                export_services.join(",")
            ),
        );
    }
    Ok(ExportExecutionSetup {
        project_stage,
        sourcemap_writer,
        direct_import_dispatcher,
        export_services,
    })
}

fn finish_native_export(guard: &mut EditorBinaryExportFinishGuard<'_>) -> Result<()> {
    let result = guard.finish();
    // A reported mutation already expires the plugin session. Do not let Drop
    // retry finalization (or mask its first error); an undelivered request still
    // has the existing plugin lease/expiry cleanup.
    guard.export_id = None;
    result
}

/// `undo_source` names the script source directory of a pull whose replaced
/// files get a sync history entry.
pub(crate) fn finish_export_publication(
    mut stage: Option<ExportProjectStage>,
    project_root: &Path,
    repair_reference_paths: bool,
    undo_source: Option<&Path>,
    finalize_native: impl FnOnce() -> Result<()>,
) -> Result<PublishedProjectChanges> {
    if let Some(stage) = stage.as_mut() {
        stage.mark_settings_aligned();
        stage.keeps_written = undo_source.is_some();
        let started = Instant::now();
        stage.finish_projection(false)?;
        log_global(
            5,
            format_args!(
                "[renium] export project stage projection: {:.1}ms",
                elapsed_ms(started)
            ),
        );
    }
    finalize_native()?;
    if let Some(stage) = stage.as_mut() {
        stage.restore_read_only_links()?;
    }
    Ok(if let Some(stage) = stage {
        let started = Instant::now();
        let (unheld, not_sent) = (stage.unheld(), stage.not_sent_yet());
        let mut published = stage.publish(project_root, repair_reference_paths)?;
        published.unheld = unheld;
        published.preserved.extend(not_sent);
        log_global(
            5,
            format_args!(
                "[renium] export project stage publish: {:.1}ms",
                elapsed_ms(started)
            ),
        );
        if let Some(source) = undo_source {
            record_pull_undo_history(project_root, source, &mut published);
        }
        published
    } else {
        PublishedProjectChanges::default()
    })
}

fn export_snapshots_core(
    args: &PullArgs,
    bridge: &BridgeServer,
    bridge_info: &BridgeInfoPayload,
    all_channels_connected_to_bridge_info_ms: f64,
    repair_reference_paths: bool,
    purpose: ExportPurpose,
    (add_to_stage, before_publish): BeforePublish<'_>,
) -> Result<PublishedProjectChanges> {
    let ExportPrelude {
        total_started,
        project_root,
        services,
        ..
    } = export_snapshots_prelude(args)?;
    println!(
        "[renium] persistent warm bridge: channels={}/{}, cached_bridge_info={}, per_export_handshake_ms={:.1}",
        bridge.channel_count(),
        bridge.expected_channel_count(),
        all_channels_connected_to_bridge_info_ms == 0.0,
        all_channels_connected_to_bridge_info_ms
    );
    let cli_start_to_bridge_listen_ms = log_export_bridge_connection(
        total_started,
        all_channels_connected_to_bridge_info_ms,
        bridge_info,
    );
    let bridge_info_ms = elapsed_ms(total_started);
    let ExportExecutionSetup {
        mut project_stage,
        sourcemap_writer,
        direct_import_dispatcher,
        export_services,
    } = prepare_export_execution(
        &args.src_dir,
        &project_root,
        (args.layout_src_root.as_deref(), args.pair_state.as_ref()),
        &services,
        total_started,
    )?;
    if purpose.is_pull() {
        project_stage.prepare_read_only_links(&project_root, &args.src_dir, &services)?;
        project_stage.pull_guard.clone_from(&args.guard);
        project_stage.last_sync.clone_from(&args.last_sync);
        let unkept = args.guard.as_ref().and_then(|guard| guard.unkept.clone());
        project_stage.unkept = Mutex::new(match unkept {
            Some(path) => UnkeptValues::Known(KnownUnkept::read(path)?),
            None => UnkeptValues::Changed,
        });
    }
    let pulled = project_stage.publish_paths.clone();
    let pulled = |path: &Path| pulled.iter().any(|pulled| path.starts_with(pulled));
    let ServiceExportRun {
        spans: service_export_spans,
        cumulative_latency_ms: cumulative_service_latency_ms,
        mut native_finish_guard,
    } = run_service_exports(
        bridge,
        total_started,
        &export_services,
        &direct_import_dispatcher,
        &project_stage,
    )?;
    let first_service_export_ms = service_export_spans
        .first()
        .map_or(bridge_info_ms, |span| span.export_start_ms);
    let last_service_export_ms = service_export_spans
        .last()
        .map_or(bridge_info_ms, |span| span.export_end_ms);
    let bridge_info_to_first_service_export_ms =
        (first_service_export_ms - bridge_info_ms).max(0.0);
    let first_service_export_to_last_service_export_ms =
        (last_service_export_ms - first_service_export_ms).max(0.0);
    log_timing_ms(
        "bridge info to first service export",
        bridge_info_to_first_service_export_ms,
    );
    log_timing_ms(
        "first service export to last service export",
        first_service_export_to_last_service_export_ms,
    );

    let dispatcher_drain_start_ms = elapsed_ms(total_started);
    let last_service_export_to_dispatcher_drain_start_ms =
        (dispatcher_drain_start_ms - last_service_export_ms).max(0.0);
    log_timing_ms(
        "last service export to dispatcher drain start",
        last_service_export_to_dispatcher_drain_start_ms,
    );
    let ImportFinishMetrics {
        dispatcher_drain_ms,
        sourcemap_finalize_ms,
    } = finish_export_import(direct_import_dispatcher, sourcemap_writer)?;
    if purpose.is_pull()
        && let Some(last) = &args.pair_state
    {
        project_stage.order = kept_order(&last.state)?;
    }
    let repair_reference_paths =
        repair_reference_paths || project_stage.order.keys().any(|path| pulled(path));
    add_to_stage(&mut project_stage)?;
    let publishing = Instant::now();
    let published = finish_export_publication(
        Some(project_stage),
        &project_root,
        repair_reference_paths,
        purpose.is_pull().then_some(args.src_dir.as_path()),
        move || {
            if let Some(mut guard) = native_finish_guard.take() {
                finish_native_export(&mut guard)?;
            }
            before_publish()
        },
    )?;
    let publish_ms = elapsed_ms(publishing);
    note_sync_completion(bridge);
    if purpose.is_pull()
        && let Some(last) = &args.pair_state
    {
        keep_order(&last.state, &BTreeMap::new(), |path| {
            pulled(path) && !published.preserved.iter().any(|kept| kept == path)
        })?;
    }

    let total_run_ms = elapsed_ms(total_started);
    let handshake_ms = all_channels_connected_to_bridge_info_ms;
    let core_export_ms =
        bridge_info_to_first_service_export_ms + first_service_export_to_last_service_export_ms;
    let import_critical_tail_ms = last_service_export_to_dispatcher_drain_start_ms
        + dispatcher_drain_ms
        + sourcemap_finalize_ms
        + publish_ms;
    let unmeasured_or_scheduler_gap_ms = (total_run_ms
        - cli_start_to_bridge_listen_ms
        - handshake_ms
        - core_export_ms
        - import_critical_tail_ms)
        .max(0.0);
    if verbose_timing_logs() {
        for span in &service_export_spans {
            println!(
                "[renium] service export span: service={}, start_ms={:.1}, end_ms={:.1}, duration_ms={:.1}",
                span.service,
                span.export_start_ms,
                span.export_end_ms,
                span.export_end_ms - span.export_start_ms
            );
        }
    }
    println!(
        "[renium] run timing spans: cli_start_to_bridge_listen_ms={cli_start_to_bridge_listen_ms:.1}, all_channels_connected_to_bridge_info_ms={all_channels_connected_to_bridge_info_ms:.1}, bridge_info_to_first_service_export_ms={bridge_info_to_first_service_export_ms:.1}, first_service_export_to_last_service_export_ms={first_service_export_to_last_service_export_ms:.1}, cumulative_service_latency_ms={cumulative_service_latency_ms:.1}, last_service_export_to_dispatcher_drain_start_ms={last_service_export_to_dispatcher_drain_start_ms:.1}, dispatcher_drain_ms={dispatcher_drain_ms:.1}, sourcemap_finalize_ms={sourcemap_finalize_ms:.1}, publish_ms={publish_ms:.1}, total_run_ms={total_run_ms:.1}"
    );
    println!(
        "[renium] run timing summary: total_ms={total_run_ms:.1}, core_export_ms={core_export_ms:.1}, bridge_startup_ms={cli_start_to_bridge_listen_ms:.1}, handshake_ms={handshake_ms:.1}, cumulative_service_latency_ms={cumulative_service_latency_ms:.1}, import_critical_tail_ms={import_critical_tail_ms:.1}, unmeasured_or_scheduler_gap_ms={unmeasured_or_scheduler_gap_ms:.1}"
    );
    log_timing_ms("full export-snapshots run", total_run_ms);
    println!("[renium] export done");
    Ok(published)
}

/// A pull that cannot record its undo entry keeps the replaced files in the
/// export's recovery folder and says so, instead of failing after the write.
fn record_pull_undo_history(
    project_root: &Path,
    source: &Path,
    published: &mut PublishedProjectChanges,
) {
    let _span = crate::app::profile::span("undo entry recorded");
    let error = match crate::automation::reconcile::history::record_published_files(
        project_root,
        source,
        published,
    ) {
        Ok(id) => {
            published.history_id = id;
            return;
        }
        Err(error) => error,
    };
    let retained = published.previous.take().map(PublishBackups::retain);
    log_global(
        1,
        format_args!(
            "[renium] pull undo history was not recorded: {error:#}{}",
            retained
                .map(|root| format!("; the replaced files are kept in {}", root.display()))
                .unwrap_or_default()
        ),
    );
}

pub(crate) fn parse_bridge_ports(raw: &str) -> Result<Vec<u16>> {
    if raw.trim().eq_ignore_ascii_case("auto") {
        bail!(
            "Automatic bridge ports cannot be coordinated with the Studio plugin; configure the same two ports in Renium and Studio"
        );
    }
    let mut out = Vec::new();
    for token in raw.split(',') {
        let text = token.trim();
        if text.is_empty() {
            continue;
        }
        let value: u16 = text
            .parse()
            .with_context(|| format!("Invalid bridge port: {text}"))?;
        if value == 0 {
            bail!("Invalid bridge port: {text}");
        }
        if !out.contains(&value) {
            out.push(value);
        }
    }
    if out.len() != 2 {
        bail!(
            "Exactly 2 distinct bridge ports are required; got {} in {:?}",
            out.len(),
            out
        );
    }
    Ok(out)
}

impl ExportedSnapshotParts {
    /// What the last sync, or the place file saved after it, holds of the
    /// service, or the file `store` where neither has it, and the store alone
    /// where the UniqueIds are unread. None where the capture read all: the
    /// native part alone reads some fields of a service and every UniqueId.
    pub(crate) fn unread_from(
        &self,
        service: &str,
        last_sync: impl FnOnce() -> Result<Option<LastSync>>,
        store: &Path,
    ) -> Result<Option<HeldService>> {
        let unique_id = |index: usize| {
            let native = self.native_properties_by_instance.as_ref();
            self.instances[index].properties.contains_key(UNIQUE_ID)
                || native.is_some_and(|rows| rows[index].iter().any(|held| held.name == UNIQUE_ID))
        };
        let count = self.instances.len();
        let fields = &self.unread_root_fields;
        let ids_read = count < 2 || (1..count).any(unique_id);
        if fields.is_empty() && self.open_root_fields.is_empty() && ids_read {
            return Ok(None);
        }
        let last_sync = last_sync()?;
        let synced = (last_sync.as_ref()).and_then(|last| last_synced_store(&last.state, service));
        let store = synced.or_else(|| fs::read(store).ok());
        let (mut root, attributes) = store
            .as_deref()
            .map(root_values)
            .transpose()?
            .unwrap_or_default();
        if !fields.is_empty()
            && let Some(saved) = last_sync.and_then(|last| last.saved_root(service))
        {
            root.extend(
                saved
                    .into_iter()
                    .filter(|(name, _)| fields.contains(&name.as_str())),
            );
        }
        let store = store.filter(|_| !ids_read);
        Ok(Some(HeldService {
            root,
            attributes,
            store,
        }))
    }
}

/// What is known of a service apart from a capture of it.
#[derive(Default)]
pub(crate) struct HeldService {
    root: Map<String, Value>,
    attributes: Map<String, Value>,
    store: Option<Vec<u8>>,
}

/// The captured service, with what the capture could not read of it as
/// `unread_from` has it.
pub(crate) fn exported_parts_to_service_state(
    service: &str,
    mut parts: ExportedSnapshotParts,
    unread_from: Option<HeldService>,
) -> Result<ServiceState> {
    let HeldService {
        root: held,
        attributes,
        store,
    } = unread_from.unwrap_or_default();
    if let Some(root) = parts.instances.first_mut() {
        for (name, value) in held {
            // The native part names the tags of a service without any as well.
            let untagged = name == "Tags" && value.as_array().is_some_and(Vec::is_empty);
            let fields = [&parts.unread_root_fields, &parts.open_root_fields];
            if untagged || fields.iter().any(|fields| fields.contains(&name.as_str())) {
                root.properties.entry(name).or_insert(value);
            }
        }
        // Nor does a plugin give the marks that Roblox leaves on a service.
        if !parts.open_root_fields.is_empty() {
            for (name, value) in attributes {
                if name.starts_with("RBX") {
                    root.attributes.entry(name).or_insert(value);
                }
            }
        }
    }
    let native_properties_by_instance = parts.native_properties_by_instance;
    let class_defaults_by_class = normalize_class_defaults(parts.class_defaults);
    let mut state =
        build_service_state_from_instances(service, parts.instances, class_defaults_by_class)?;
    if let Some(native_properties) = native_properties_by_instance {
        if native_properties.len() != state.instances.len() {
            bail!(
                "Native settings values contain {} {service} instances; expected {}",
                native_properties.len(),
                state.instances.len()
            );
        }
        state.native_properties_by_instance = Some(native_properties);
    }
    if let Some(store) = store {
        keep_unread(&mut state, &store)?;
    }
    #[cfg(feature = "count-live-memory")]
    super::memory::measure(service, &state);
    Ok(state)
}

pub(crate) fn parse_bridge_chunk(value: Value) -> Result<BridgeChunk> {
    let chunk: BridgeChunk =
        serde_json::from_value(value).context("Invalid bridge chunk payload")?;
    validate_bridge_chunk(&chunk)?;
    Ok(chunk)
}

pub(crate) fn validate_bridge_chunk(chunk: &BridgeChunk) -> Result<()> {
    if chunk.chunk.len() > MAX_BRIDGE_CHUNK_BYTES {
        bail!(
            "Bridge chunk exceeds safe size limit ({} bytes; maximum is {MAX_BRIDGE_CHUNK_BYTES})",
            chunk.chunk.len()
        );
    }
    if chunk.total > MAX_BRIDGE_REASSEMBLY_BYTES {
        bail!(
            "Bridge payload advertises {} bytes, above the safe {MAX_BRIDGE_REASSEMBLY_BYTES}-byte limit",
            chunk.total
        );
    }
    if let Some(payload_hash) = &chunk.payload_hash
        && (payload_hash.is_empty()
            || payload_hash.len() > 128
            || payload_hash.chars().any(char::is_whitespace))
    {
        bail!("Bridge chunk has an invalid payload hash");
    }
    if chunk.payload_cache_hit
        && (chunk.payload_hash.is_none()
            || !chunk.chunk.is_empty()
            || chunk.start != 1
            || chunk.next_start != 1
            || chunk.total == 0)
    {
        bail!("Bridge chunk has an invalid payload cache hit");
    }
    match chunk.compression.as_deref() {
        Some("zstd-base64-v1") => {
            let uncompressed_bytes = chunk
                .uncompressed_bytes
                .context("Compressed bridge chunk omitted its uncompressed size")?;
            if uncompressed_bytes == 0 || uncompressed_bytes > MAX_BRIDGE_REASSEMBLY_BYTES {
                bail!("Compressed bridge chunk has an invalid uncompressed size");
            }
            if chunk.payload_cache_hit {
                bail!("Compressed bridge chunk cannot be a payload cache hit");
            }
        }
        Some(_) => bail!("Bridge chunk uses an unsupported compression format"),
        None if chunk.uncompressed_bytes.is_some() => {
            bail!("Uncompressed bridge chunk reports an uncompressed size")
        }
        None => {}
    }
    if chunk.total == 0 {
        if !chunk.chunk.is_empty() {
            bail!("Bridge chunk has payload bytes but reports a zero total");
        }
        return Ok(());
    }
    if chunk.start == 0 {
        bail!("Bridge chunk is missing a positive start cursor");
    }
    if chunk.start > chunk.total.saturating_add(1) {
        bail!(
            "Bridge chunk start {} is outside its total {}",
            chunk.start,
            chunk.total
        );
    }
    if chunk.next_start < chunk.start.max(1) || chunk.next_start > chunk.total.saturating_add(1) {
        bail!(
            "Bridge chunk cursor {} is invalid for start {} and total {}",
            chunk.next_start,
            chunk.start,
            chunk.total
        );
    }
    if !chunk.chunk.is_empty() && chunk.next_start <= chunk.start {
        bail!(
            "Bridge chunk has payload bytes but does not advance its cursor (start {}, next {})",
            chunk.start,
            chunk.next_start
        );
    }
    Ok(())
}

pub(crate) fn merge_chunk_fetch_metrics(
    target: &mut ChunkFetchMetrics,
    partial: ChunkFetchMetrics,
) {
    target.bytes = target.bytes.saturating_add(partial.bytes);
    target.chunks = target.chunks.saturating_add(partial.chunks);
    target.max_chunk_bytes = target.max_chunk_bytes.max(partial.max_chunk_bytes);
    target.plugin_server_ms += partial.plugin_server_ms;
    target.plugin_encode_ms += partial.plugin_encode_ms;
    target.reassembly_ms += partial.reassembly_ms;
    target.json_parse_ms += partial.json_parse_ms;
}

pub(crate) fn log_chunk_fetch_metrics(label: &str, metrics: ChunkFetchMetrics) {
    if metrics.chunks == 0 || (quiet_timings() && !crate::app::output::global_log_enabled(5)) {
        return;
    }
    let message = format!(
        "[renium] timing: {label} chunk metrics -> chunks={}, bytes={}, max_chunk_bytes={}, plugin_server_ms={:.1}, plugin_encode_ms={:.1}, reassembly_ms={:.1}, json_parse_ms={:.1}",
        metrics.chunks,
        metrics.bytes,
        metrics.max_chunk_bytes,
        metrics.plugin_server_ms,
        metrics.plugin_encode_ms,
        metrics.reassembly_ms,
        metrics.json_parse_ms
    );
    if quiet_timings() {
        log_global(5, format_args!("{message}"));
    } else {
        println!("{message}");
    }
}

pub(crate) fn fetch_text_chunks<F>(
    chunk_size: usize,
    mut fetcher: F,
) -> Result<(String, ChunkFetchMetrics)>
where
    F: FnMut(usize, usize) -> Result<BridgeChunk>,
{
    let reassembly_started = Instant::now();
    let mut metrics = ChunkFetchMetrics::default();
    let max_len = chunk_size.max(256);
    let first = fetcher(1, max_len)?;
    validate_bridge_chunk(&first)?;
    if first.start > 0 && first.start != 1 {
        bail!(
            "Plugin returned an initial chunk starting at {}, expected 1",
            first.start
        );
    }
    metrics.max_chunk_bytes = first.chunk.len();
    metrics.bytes = first.chunk.len();
    metrics.chunks = 1;
    metrics.plugin_server_ms += first.plugin_server_ms.unwrap_or(0.0);
    metrics.plugin_encode_ms += first.plugin_encode_ms.unwrap_or(0.0);
    let compression = first.compression.clone();
    let uncompressed_bytes = first.uncompressed_bytes;
    if first.total > 0 && first.next_start <= 1 {
        bail!(
            "Plugin returned a non-advancing initial payload chunk (next={}, total={})",
            first.next_start,
            first.total
        );
    }
    let first_done = first.total == 0 || first.next_start > first.total;
    let mut output = first.chunk;
    if first_done {
        output = decompress_bridge_text(output, compression.as_deref(), uncompressed_bytes)?;
        metrics.reassembly_ms = elapsed_ms(reassembly_started);
        return Ok((output, metrics));
    }
    if output.len() > first.total && first.total > 0 {
        bail!(
            "Plugin returned {} bytes for a payload declared as {} bytes",
            output.len(),
            first.total
        );
    }
    if first.total > output.len() {
        output
            .try_reserve_exact(first.total - output.len())
            .context("Failed to reserve memory for bridge payload")?;
    }
    let mut start = first.next_start;
    let total = first.total;
    let max_chunks = total.div_ceil(256).saturating_add(2);
    loop {
        if metrics.chunks >= max_chunks {
            bail!("Plugin returned too many chunks for a {total}-byte payload");
        }
        let chunk = fetcher(start, max_len)?;
        validate_bridge_chunk(&chunk)?;
        if chunk.total != total {
            bail!(
                "Plugin changed payload total between chunks (expected {total}, got {})",
                chunk.total
            );
        }
        if chunk.compression != compression || chunk.uncompressed_bytes != uncompressed_bytes {
            bail!("Plugin changed payload compression between chunks");
        }
        if chunk.start > 0 && chunk.start != start {
            bail!(
                "Plugin returned chunk start {} while {} was requested",
                chunk.start,
                start
            );
        }
        if output.len().saturating_add(chunk.chunk.len()) > total {
            bail!("Plugin returned more bytes than its declared payload total");
        }
        metrics.max_chunk_bytes = metrics.max_chunk_bytes.max(chunk.chunk.len());
        output.push_str(&chunk.chunk);
        metrics.bytes = metrics.bytes.saturating_add(chunk.chunk.len());
        metrics.chunks = metrics.chunks.saturating_add(1);
        metrics.plugin_server_ms += chunk.plugin_server_ms.unwrap_or(0.0);
        metrics.plugin_encode_ms += chunk.plugin_encode_ms.unwrap_or(0.0);

        if chunk.total == 0 || chunk.next_start > chunk.total {
            break;
        }
        if chunk.next_start <= start {
            bail!(
                "Plugin returned a non-advancing payload chunk (start={start}, next={}, total={})",
                chunk.next_start,
                chunk.total
            );
        }
        start = chunk.next_start;
    }
    if total > 0 && output.len() != total {
        bail!(
            "Plugin payload ended at {} bytes but declared {total} bytes",
            output.len()
        );
    }
    output = decompress_bridge_text(output, compression.as_deref(), uncompressed_bytes)?;
    metrics.reassembly_ms = elapsed_ms(reassembly_started);
    Ok((output, metrics))
}

const BRIDGE_TEXT_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
const BRIDGE_TEXT_CACHE_MAX_ENTRIES: usize = 24;

#[derive(Default)]
struct BridgeTextPayloadCache {
    entries: VecDeque<(String, Arc<str>)>,
    last_hash_by_slot: HashMap<String, String>,
    total_bytes: usize,
}

fn bridge_text_payload_cache() -> &'static Mutex<BridgeTextPayloadCache> {
    static CACHE: OnceLock<Mutex<BridgeTextPayloadCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BridgeTextPayloadCache::default()))
}

pub(crate) fn drop_bridge_text_payload_cache() -> usize {
    let mut cache = bridge_text_payload_cache().lock_recover();
    let dropped = cache.total_bytes;
    *cache = BridgeTextPayloadCache::default();
    dropped
}

pub(crate) fn bridge_text_payload_known(slot: &str) -> Option<(String, Arc<str>)> {
    let cache = bridge_text_payload_cache().lock_recover();
    let hash = cache.last_hash_by_slot.get(slot)?;
    cache.entries.iter().find_map(|(entry_hash, text)| {
        (entry_hash == hash).then(|| (hash.clone(), Arc::clone(text)))
    })
}

pub(crate) fn bridge_text_payload_insert(slot: &str, hash: String, text: &str) {
    if text.len() > BRIDGE_TEXT_CACHE_MAX_BYTES {
        return;
    }
    let mut cache = bridge_text_payload_cache().lock_recover();
    cache
        .last_hash_by_slot
        .insert(slot.to_string(), hash.clone());
    if cache
        .entries
        .iter()
        .any(|(entry_hash, _)| entry_hash == &hash)
    {
        return;
    }
    while cache.entries.len() >= BRIDGE_TEXT_CACHE_MAX_ENTRIES
        || cache.total_bytes.saturating_add(text.len()) > BRIDGE_TEXT_CACHE_MAX_BYTES
    {
        let Some((_, removed)) = cache.entries.pop_front() else {
            break;
        };
        cache.total_bytes = cache.total_bytes.saturating_sub(removed.len());
    }
    let text: Arc<str> = Arc::from(text);
    cache.total_bytes = cache.total_bytes.saturating_add(text.len());
    cache.entries.push_back((hash, text));
}

pub(crate) fn fetch_text_chunks_with_cache<F>(
    chunk_size: usize,
    cache_slot: &str,
    mut fetcher: F,
) -> Result<(String, ChunkFetchMetrics)>
where
    F: FnMut(usize, usize, Option<&str>) -> Result<BridgeChunk>,
{
    // Keep advertised bytes alive across the request. Other service exports can
    // evict the cache entry before Studio returns its hash-only response.
    let known_payload = bridge_text_payload_known(cache_slot);
    let known_hash = known_payload.as_ref().map(|(hash, _)| hash.as_str());
    let mut first = true;
    let mut payload_hash = None;
    let (text, metrics) = fetch_text_chunks(chunk_size, |start, max_len| {
        let chunk = fetcher(start, max_len, first.then_some(known_hash).flatten())?;
        if first {
            first = false;
            payload_hash.clone_from(&chunk.payload_hash);
            if chunk.payload_cache_hit {
                let hash = chunk
                    .payload_hash
                    .as_deref()
                    .context("Bridge text cache hit omitted its payload hash")?;
                let Some((known_hash, text)) = &known_payload else {
                    bail!("Bridge returned an unexpected text payload cache hit");
                };
                if known_hash != hash {
                    bail!("Bridge returned an unexpected text payload cache hit");
                }
                if text.len() != chunk.total {
                    bail!("Bridge text payload cache entry has the wrong size");
                }
                return Ok(BridgeChunk {
                    start: 1,
                    next_start: text.len() + 1,
                    total: text.len(),
                    chunk: text.to_string(),
                    plugin_server_ms: chunk.plugin_server_ms,
                    plugin_encode_ms: chunk.plugin_encode_ms,
                    serialization_complete: chunk.serialization_complete,
                    payload_hash: chunk.payload_hash,
                    payload_cache_hit: false,
                    compression: None,
                    uncompressed_bytes: None,
                });
            }
        } else if chunk.payload_hash != payload_hash {
            bail!("Plugin changed payload hash between chunks");
        }
        Ok(chunk)
    })?;
    if let Some(hash) = payload_hash {
        bridge_text_payload_insert(cache_slot, hash, &text);
    }
    Ok((text, metrics))
}

fn decompress_bridge_text(
    text: String,
    compression: Option<&str>,
    uncompressed_bytes: Option<usize>,
) -> Result<String> {
    if compression.is_none() {
        return Ok(text);
    }
    let expected_len = uncompressed_bytes.context("Compressed bridge payload omitted its size")?;
    let compressed =
        base64::decode(text.as_bytes()).context("Compressed bridge payload is not valid base64")?;
    drop(text);
    let decoded = zstd::bulk::decompress(&compressed, expected_len)
        .context("Compressed bridge payload has invalid zstd data")?;
    if decoded.len() != expected_len {
        bail!(
            "Compressed bridge payload has {} bytes; expected {expected_len}",
            decoded.len()
        );
    }
    String::from_utf8(decoded).context("Compressed bridge payload is not valid UTF-8")
}

pub(crate) fn fetch_typed_payload_with_size_cached<T, F>(
    chunk_size: usize,
    cache_slot: &str,
    fetcher: F,
) -> Result<(T, ChunkFetchMetrics)>
where
    T: DeserializeOwned,
    F: FnMut(usize, usize, Option<&str>) -> Result<BridgeChunk>,
{
    let (text, mut metrics) = fetch_text_chunks_with_cache(chunk_size, cache_slot, fetcher)?;
    metrics.bytes = text.len();
    let parse_started = Instant::now();
    let value = serde_json::from_slice(text.as_bytes()).context("Invalid chunked JSON payload")?;
    metrics.json_parse_ms = elapsed_ms(parse_started);
    Ok((value, metrics))
}

/// The project as `services` see it, with the paths under its root that an
/// export of them copies and those it writes.
fn export_paths(
    project_root: &Path,
    src_dir: &Path,
    services: &[String],
    clone_project_data: bool,
) -> Result<(Option<config::LoadedProject>, Vec<PathBuf>, Vec<PathBuf>)> {
    let mut loaded = config::try_load_project(None, Some(project_root))?
        .filter(|loaded| loaded.root == project_root);
    let mut publish_paths = Vec::new();
    let mut clone_paths = Vec::new();
    if let Some(loaded) = loaded.as_mut() {
        config::validate_project_header(loaded)?;
        if config::syncs_parts(loaded) {
            let file = loaded.tree_file();
            let file = file.strip_prefix(project_root)?;
            publish_paths.extend(services.iter().map(|service| file.join(service)));
        }
        scope_export_project(loaded, services);
        config::validate_project_targets(loaded)?;
        collect_configured_export_paths(
            loaded,
            project_root,
            services,
            clone_project_data,
            &mut clone_paths,
            &mut publish_paths,
        )?;
    } else {
        for service in services {
            let path = src_dir.join(sanitize_name(service));
            if clone_project_data {
                clone_paths.push(path.clone());
            }
            publish_paths.push(path);
        }
    }
    if clone_project_data {
        clone_paths.push(PathBuf::from("sourcemap.json"));
    }
    if !loaded.as_ref().is_some_and(is_left_to_rojo) {
        publish_paths.push(PathBuf::from("sourcemap.json"));
    }
    normalize_owned_paths(&mut clone_paths);
    normalize_owned_paths(&mut publish_paths);
    Ok((loaded, clone_paths, publish_paths))
}

/// The publish paths of a stage for `services`, without the stage.
pub(crate) fn stage_publish_paths(
    project_root: &Path,
    src_dir: &Path,
    services: &[String],
) -> Result<Vec<PathBuf>> {
    let (_, _, paths) = export_paths(project_root, src_dir, services, false)?;
    Ok(paths)
}

/// The paths under the project's root that hold `services`.
pub(crate) fn service_publish_paths(
    project_root: &Path,
    src_dir: &Path,
    services: &[String],
) -> Result<Vec<PathBuf>> {
    let mut paths = stage_publish_paths(project_root, src_dir, services)?;
    paths.retain(|path| !crate::automation::reconcile::derived_project_path(path));
    Ok(paths)
}

fn collect_configured_export_paths(
    loaded: &config::LoadedProject,
    project_root: &Path,
    services: &[String],
    clone_project_data: bool,
    clone_paths: &mut Vec<PathBuf>,
    publish_paths: &mut Vec<PathBuf>,
) -> Result<()> {
    let project_file = loaded.tree_file();
    clone_paths.push(project_file.strip_prefix(project_root)?.to_path_buf());
    let adapter_baseline = PathBuf::from(".renium").join("adapter-baseline.json");
    if clone_project_data {
        clone_paths.push(adapter_baseline.clone());
    }
    publish_paths.push(adapter_baseline);
    let source_root = loaded.project.source_root.clone();
    for service in services {
        let path = source_root.join(sanitize_name(service));
        for extension in ["json", "jsonc"] {
            let metadata = source_root.join(format!("{service}.meta.{extension}"));
            clone_paths.push(metadata.clone());
            publish_paths.push(metadata);
        }
        let store = PathBuf::from("instances").join(format!("{}.renium", sanitize_name(service)));
        let mapped_stores = PathBuf::from("instances").join(sanitize_name(service));
        if clone_project_data {
            clone_paths.push(path.clone());
            clone_paths.push(store.clone());
            clone_paths.push(mapped_stores.clone());
        }
        publish_paths.push(path);
        publish_paths.push(store);
        publish_paths.push(mapped_stores);
    }
    let mut nested_projects = HashSet::new();
    for (_, node) in config::project_tree_nodes(&loaded.project.tree) {
        if let Some(path) = node.path {
            if clone_project_data {
                clone_paths.push(path.clone());
            }
            publish_paths.push(path.clone());
            let source = loaded.root.join(&path);
            if clone_project_data && project_path_is_nested(&source) && source.is_file() {
                collect_nested_project_paths(
                    project_root,
                    &source,
                    clone_paths,
                    publish_paths,
                    &mut nested_projects,
                    true,
                )?;
            }
        }
    }
    for source in config::sources_elsewhere(loaded)? {
        // What lies outside of the project is not its own to write.
        if let Ok(source) = source.strip_prefix(project_root) {
            if clone_project_data {
                clone_paths.push(source.to_path_buf());
            }
            publish_paths.push(source.to_path_buf());
        }
    }
    for mount in &loaded.project.mounts {
        clone_paths.push(mount.source.clone());
        if mount.ownership != config::MountOwnership::ReadOnly {
            publish_paths.push(mount.source.clone());
        }
        let source = loaded.root.join(&mount.source);
        if project_path_is_nested(&source) && source.is_file() {
            collect_nested_project_paths(
                project_root,
                &source,
                clone_paths,
                publish_paths,
                &mut nested_projects,
                mount.ownership != config::MountOwnership::ReadOnly,
            )?;
        }
    }
    for adapter in &loaded.project.adapters {
        clone_paths.push(adapter.source.clone());
        if loaded.takes_back(adapter) {
            publish_paths.push(adapter.source.clone());
        }
        let source = loaded.root.join(&adapter.source);
        if project_path_is_nested(&source) && source.is_file() {
            collect_nested_project_paths(
                project_root,
                &source,
                clone_paths,
                publish_paths,
                &mut nested_projects,
                adapter.direction != config::AdapterDirection::ToProject,
            )?;
        }
        if let Some(output) = config::project_adapter_output_path(loaded, adapter)? {
            clone_paths.push(output.strip_prefix(project_root)?.to_path_buf());
        }
    }
    Ok(())
}

/// What a stage for `stage_use` composes of its project, which is
/// `loaded` and, in the stage, `staged`: nothing where that takes files of the
/// project, which only a capture goes without.
fn composed(
    stage_use: StageUse,
    project: Option<(&config::LoadedProject, &config::LoadedProject)>,
) -> Result<Option<config::ProjectionStage>> {
    let Some((loaded, staged)) = project else {
        return Ok(None);
    };
    let projection = if stage_use == StageUse::Capture {
        config::stage_captured(staged)?
    } else if config::project_requires_temporary_stage(loaded)? {
        return Ok(None);
    } else {
        config::stage_project(staged)?
    };
    Ok(Some(projection.dated()))
}

/// Writes the project file of a stage of `services`, whose configuration is
/// `loaded`: the user's own is neither rewritten nor published.
fn staged_project(
    (project_root, staged_root): (&Path, &Path),
    loaded: &config::LoadedProject,
    services: &[String],
    publish_paths: &[PathBuf],
) -> Result<config::LoadedProject> {
    // The file with the tree holds the whole project there.
    let staged = staged_root.join(loaded.tree_file().strip_prefix(project_root)?);
    let mut project = loaded.project.clone();
    project.rojo_project = None;
    write_bytes_if_changed(&staged, &serde_json::to_vec(&project)?)?;
    if loaded.shares_with_rojo() {
        config::note_project_file(&staged)?;
        config::note_how_read(staged_root, loaded)?;
    }
    // A copy of this copy syncs the same parts of it.
    if (publish_paths.iter()).any(|path| config::project_part(path).is_some()) {
        make_folder(config::remembered_files(staged_root))?;
    }
    if config::remembered_projects(project_root).is_dir() {
        fs::create_dir_all(config::remembered_projects(staged_root))?;
    }
    if (sync_services().iter()).any(|service| !services.contains(service)) {
        config::note_some_services(staged_root, services)?;
    }
    config::load_project(Some(&staged), None)
}

fn scope_export_project(loaded: &mut config::LoadedProject, services: &[String]) {
    let mut others = config::projection_source_owner_paths(loaded);
    // The private projection must have the same service scope as the
    // capture, including configured owners outside the ordinary src tree.
    loaded
        .project
        .tree
        .retain(|service, _| services.contains(service));
    loaded.project.mounts.retain(|mount| {
        mount
            .target
            .segments()
            .first()
            .is_none_or(|service| services.contains(service))
    });
    loaded.project.adapters.retain(|adapter| {
        adapter
            .target
            .segments()
            .first()
            .is_none_or(|service| services.contains(service))
    });
    // What another service takes from a folder of these is not theirs.
    let owners = config::projection_source_owner_paths(loaded);
    others.retain(|path| !owners.contains(path));
    let source_root = loaded.root.join(&loaded.project.source_root);
    let folders = (services.iter())
        .map(|service| crate::system::files::absolutize_for_daemon(&source_root.join(service)))
        .chain(owners.into_iter().filter(|_| !loaded.shares_with_rojo()))
        .collect::<Vec<_>>();
    for path in others {
        if folders.iter().any(|folder| path.starts_with(folder))
            && let Ok(path) = path.strip_prefix(&loaded.root)
        {
            let glob = globset::escape(&path.to_string_lossy().replace('\\', "/"));
            loaded.project.glob_ignore_paths.push(format!("{glob}/**"));
            loaded.project.glob_ignore_paths.push(glob);
        }
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use clap::Parser;
    use std::cell::Cell;

    const SOURCE: &str = "src/ReplicatedStorage/Mod.luau";
    const ORIGINAL_MAP: &str = r#"{"name":"Fixture","className":"DataModel","children":[]}"#;

    struct Fixture {
        container: PathBuf,
        root: PathBuf,
        stage: Option<ExportProjectStage>,
    }

    /// The copy of a folder that a pull works in.
    #[test]
    fn a_link_is_copied_as_a_link() {
        #[cfg(unix)]
        use std::os::unix::fs::{symlink as link_folder, symlink as link_file};
        #[cfg(windows)]
        use std::os::windows::fs::{symlink_dir as link_folder, symlink_file as link_file};
        let root = crate::tests::support::temp_dir("copied-links");
        fs::create_dir_all(root.join("from/in")).unwrap();
        fs::write(root.join("from/in/A.luau"), "a").unwrap();
        let inner = Path::new("in").join("A.luau");
        let linked = link_file(&inner, root.join("from/B.luau"));
        // Windows lets only some accounts make links.
        if cfg!(windows) && linked.is_err() {
            return;
        }
        linked.unwrap();
        link_folder("gone", root.join("from/C")).unwrap();
        link_folder("in", root.join("from/D")).unwrap();
        for (from, to) in [("from", "to"), ("from/B.luau", "alone/B.luau")] {
            copy_isolated_path(&root.join(from), &root.join(to)).unwrap();
        }
        let leads = |path: &str| fs::read_link(root.join(path)).unwrap();
        for copy in ["to/B.luau", "alone/B.luau"] {
            assert_eq!(leads(copy), inner);
        }
        assert_eq!(leads("to/C"), Path::new("gone"));
        assert_eq!(leads("to/D"), Path::new("in"));
        assert_eq!(fs::read_to_string(root.join("to/D/A.luau")).unwrap(), "a");
        assert_eq!(fs::read_to_string(root.join("to/in/A.luau")).unwrap(), "a");
    }

    #[test]
    fn a_file_written_during_a_build_is_not_told_as_built_from() {
        let fixture = Fixture::new();
        let built = PathBuf::from("src/ReplicatedStorage/Built.luau");
        fs::write(fixture.root.join(&built), "return 'built'\n").unwrap();
        let found = PublishFiles::find(&fixture.root, &["src".into()]).unwrap();
        let write = || fs::write(fixture.root.join(SOURCE), "return 'later'\n").unwrap();
        let ((), files) = found.during(&fixture.root, write);
        let files = files.unwrap();
        let told = [&built, Path::new(SOURCE)].map(|path| files.contains_key(path));
        assert_eq!(told, [true, false]);
    }

    /// A side of a sync: its files, each with what it holds.
    type Side = BTreeMap<PathBuf, Vec<u8>>;

    /// A service with these instances, each by its ID, name and class: its store
    /// and the files of the scripts.
    fn service(name: &str, instances: &[(&str, &str, &str)]) -> Side {
        use crate::tests::support::{settings_document, settings_instance};
        let rows = (instances.iter())
            .map(|(id, name, class)| settings_instance(*id, *name, *class, Some(0)));
        let root = settings_instance(name, name, name, None);
        let store = settings_document(std::iter::once(root).chain(rows).collect());
        let store = encode_settings_bytecode(&store).unwrap();
        let scripts = instances.iter().filter(|it| it.2 == "ModuleScript");
        let scripts = scripts.map(|(_, script, _)| {
            let file = Path::new("src").join(name).join(format!("{script}.luau"));
            (file, b"return 1".to_vec())
        });
        scripts.chain([(store_of(name), store)]).collect()
    }

    fn store_of(service: &str) -> PathBuf {
        Path::new("instances").join(format!("{service}.renium"))
    }

    /// A pull between what both sides held at the last sync and what each holds.
    struct Between {
        fixture: Fixture,
        stage: ExportProjectStage,
        guard: PullGuard,
        current: PathMap<PublishEntryState>,
        staged: PathMap<PublishEntryState>,
    }

    fn between(services: &[&str], [last, files, studio]: [&Side; 3]) -> Result<Between> {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let put = |root: &Path, side: &Side| -> Result<()> {
            for folder in ["src", "instances"].map(|folder| root.join(folder)) {
                unless_gone(fs::remove_dir_all(&folder))?;
                fs::create_dir_all(&folder)?;
            }
            for (path, bytes) in side {
                fs::create_dir_all(root.join(path).parent().unwrap())?;
                fs::write(root.join(path), bytes)?;
            }
            Ok(())
        };
        let all = ["src", "instances"].map(PathBuf::from);
        put(&fixture.root, last)?;
        let held = collect_publish_hashes(&fixture.root, &all)?;
        let synced = SyncedFiles {
            path: fixture.root.join(".renium/reconcile/pair.pull.rmp"),
            ..Default::default()
        };
        let guard = (synced.remember(&all, &[], &held, SettledFiles::new())?).guard();
        put(&fixture.root, files)?;
        let services = services.iter().map(ToString::to_string);
        let services = services.collect::<Vec<_>>();
        let stage = ExportProjectStage::create(&fixture.root, Path::new("src"), &services)?;
        put(&stage.project_root, studio)?;
        let current = collect_publish_hashes(&fixture.root, &stage.publish_paths)?;
        let staged = collect_publish_hashes(&stage.project_root, &stage.publish_paths)?;
        Ok(Between {
            fixture,
            stage,
            guard,
            current,
            staged,
        })
    }

    const BOTH: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];
    const MAIN: (&str, &str, &str) = ("main", "Main", "ModuleScript");
    const SECOND: (&str, &str, &str) = ("other", "Other", "ModuleScript");
    const LOST: (&str, &str, &str) = ("lost", "Lost", "ModuleScript");

    /// Both services, the first without the file of `MAIN`.
    fn without_main(replicated: Side, server: Side) -> Side {
        let mut files = replicated;
        assert!(files.remove(&main_file()).is_some());
        files.extend(server);
        files
    }

    fn main_file() -> PathBuf {
        ["src", "ReplicatedStorage", "Main.luau"].iter().collect()
    }

    fn joined(replicated: Side, server: Side) -> Side {
        replicated.into_iter().chain(server).collect()
    }

    #[test]
    fn a_script_the_files_removed_is_sought_in_the_stores_it_moved_between() -> Result<()> {
        let [replicated, server] =
            BOTH.map(|name| move |instances: &[(&str, &str, &str)]| service(name, instances));
        let last = joined(replicated(&[MAIN, SECOND]), server(&[]));
        let removed = || without_main(replicated(&[MAIN, SECOND]), server(&[]));
        let noted = |mut side: Side, text: &str| {
            side.insert("src/ServerStorage/notes.txt".into(), text.into());
            side
        };
        let more = ("more", "More", "Folder");
        for (case, files, studio, found) in [
            (
                "Studio moved it",
                removed(),
                joined(replicated(&[SECOND]), server(&[MAIN])),
                true,
            ),
            (
                "both moved it to one place",
                noted(
                    without_main(replicated(&[MAIN, SECOND]), server(&[MAIN])),
                    "1",
                ),
                noted(joined(replicated(&[SECOND]), server(&[MAIN, more])), "2"),
                false,
            ),
            (
                "Studio removed it and moved another one",
                removed(),
                joined(replicated(&[]), server(&[SECOND])),
                false,
            ),
            (
                "both took it out of its store",
                joined(replicated(&[SECOND]), server(&[])),
                joined(replicated(&[SECOND]), server(&[MAIN])),
                false,
            ),
        ] {
            let pull = between(&BOTH, [&last, &files, &studio])?;
            let stores = pull.stage.stores_of_moved(
                &pull.guard,
                &pull.fixture.root,
                &[main_file()],
                (&pull.current, &pull.staged),
                &Default::default(),
            )?;
            let wanted = BOTH.map(store_of).into_iter().filter(|_| found);
            assert_eq!(stores, wanted.collect(), "{case}");
        }
        Ok(())
    }

    /// The IDs in the store of ReplicatedStorage that the last sync holds after
    /// it, if another than before, and the scripts it says are gone.
    fn left_unseen(pull: &Between, found: &mut Unsynced) -> Result<Option<Vec<String>>> {
        pull.stage.leave_unseen(
            &pull.guard,
            &pull.fixture.root,
            &[main_file()],
            (&pull.current, &pull.staged),
            &Default::default(),
            found,
        )?;
        let store = store_of("ReplicatedStorage");
        assert!(found.both.keys().all(|path| *path == store));
        let digest = found.both.get(&store).cloned().flatten();
        let kept = digest.map(|digest| {
            let files = pull.guard.last_sync.as_ref().unwrap();
            let kept = files.kept_as(&store, &digest).unwrap();
            let kept = crate::settings::bytecode::decode_settings_bytecode(&kept).unwrap();
            let ids = kept.instances.into_iter().skip(1).map(|it| it.settings_id);
            let mut ids = ids.collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        });
        Ok(kept)
    }

    #[test]
    fn what_the_files_removed_stays_known_unless_a_pull_saw_where_it_went() -> Result<()> {
        let [replicated, server] =
            BOTH.map(|name| move |instances: &[(&str, &str, &str)]| service(name, instances));
        let was = || replicated(&[MAIN, SECOND, LOST]);
        let last = joined(was(), server(&[("gone", "Gone", "ModuleScript")]));
        let files = without_main(was(), server(&[]));
        let taken_out = joined(replicated(&[SECOND, LOST]), server(&[]));
        let studio = replicated(&[SECOND]);
        let stays = |ids: &[&str]| Some(ids.iter().map(ToString::to_string).collect::<Vec<_>>());

        // Studio's own removal of `LOST` is none of both sides.
        let mut found = Unsynced::default();
        let mut pull = between(&BOTH[..1], [&last, &files, &studio])?;
        // ServerStorage, which also lost a script, is not of this pull.
        let all = ["src", "instances"].map(PathBuf::from);
        pull.current = collect_publish_hashes(&pull.fixture.root, &all)?;
        for (path, state) in &pull.current {
            if path.starts_with("src/ServerStorage") || *path == store_of("ServerStorage") {
                pull.staged.insert(path.clone(), state.clone());
            }
        }
        assert_eq!(left_unseen(&pull, &mut found)?, stays(&["main", "other"]));
        assert_eq!(found.gone, [main_file()]);

        // A store that stays as the files have it says nothing of Studio's.
        let store = store_of("ReplicatedStorage");
        let mut found = Unsynced {
            kept: vec![store.clone()],
            ..Default::default()
        };
        assert_eq!(left_unseen(&pull, &mut found)?, None);
        assert!(found.gone.is_empty());

        let moved = joined(replicated(&[SECOND, LOST]), server(&[MAIN]));
        let pull = between(&BOTH, [&joined(was(), server(&[])), &files, &moved])?;
        assert_eq!(left_unseen(&pull, &mut Unsynced::default())?, None);

        // The stage has no copy of a store that Studio holds as the files do.
        let mut pull = between(&BOTH[..1], [&last, &taken_out, &Side::new()])?;
        assert_eq!(left_unseen(&pull, &mut Unsynced::default())?, None);
        let state = pull.current.get(&store).unwrap().clone();
        pull.staged.insert(store, state);
        let mut found = Unsynced::default();
        let left = left_unseen(&pull, &mut found)?;
        assert_eq!(left, stays(&["lost", "main", "other"]));
        assert_eq!(found.gone, [main_file()]);
        Ok(())
    }

    #[test]
    fn only_a_pull_of_some_services_keeps_in_mind_what_both_sides_lost() -> Result<()> {
        let [replicated, server] =
            BOTH.map(|name| move |instances: &[(&str, &str, &str)]| service(name, instances));
        let last = joined(replicated(&[MAIN, SECOND]), server(&[]));
        let files = without_main(replicated(&[MAIN, SECOND]), server(&[]));
        for (server_has, is_part, is_sought, stays) in [
            (None, false, false, false),
            (None, true, true, true),
            (Some(("new", "New", "ModuleScript")), false, true, false),
            // That Studio moved it is a conflict, which the last sync stays behind.
            (Some(MAIN), false, true, true),
        ] {
            let case = format!("{server_has:?}, {is_part}");
            let studio = joined(
                replicated(&[SECOND]),
                server(&server_has.into_iter().collect::<Vec<_>>()),
            );
            let mut pull = between(&BOTH, [&last, &files, &studio])?;
            let project = pull.fixture.root.join("renium.project.jsonc");
            let _selection = crate::app::context::select_automation_for_thread(None, project, None);
            let guard = pull.guard.reading_a_part(is_part);
            let (root, paths) = (&pull.fixture.root, &pull.stage.publish_paths);
            let sought = guard.gone_on_both_sides(root, paths, [&pull.current, &pull.staged]);
            assert_eq!(!sought.is_empty(), is_sought, "{case}");
            assert!(sought.iter().all(|path| *path == main_file()), "{case}");
            let found =
                (pull.stage).unsynced_paths(&guard, root, &pull.current, &mut pull.staged)?;
            let files = guard.last_sync.as_ref().unwrap();
            let store = store_of("ReplicatedStorage");
            let digest = match found.both.get(&store) {
                Some(digest) => digest.clone(),
                None => publish_digest(pull.staged.get(&store)).map(str::to_owned),
            };
            let held = digest.and_then(|digest| files.kept_as(&store, &digest));
            let has_main = held.is_some_and(|held| {
                let held = crate::settings::bytecode::decode_settings_bytecode(&held).unwrap();
                held.instances.iter().any(|it| it.settings_id == MAIN.0)
            });
            assert_eq!(has_main, stays, "{case}");
        }
        Ok(())
    }

    #[test]
    fn the_folders_the_files_lost_are_those_that_were_an_instance() -> Result<()> {
        let fixture = Fixture::new();
        let mut files = SyncedFiles {
            path: fixture.root.join(".renium/reconcile/pair.pull.rmp"),
            ..Default::default()
        };
        let mut hashes = PathMap::new();
        for (path, is_kept) in [
            ("src/Kit/default.project.json", true),
            ("src/Kit/low/init.luau", false),
            ("src/Mod/init.luau", false),
            ("src/Told/init.meta.json", true),
            ("src/Unkept/init.meta.json", false),
            ("src/Plain/a.luau", false),
            ("src/Text/init.txt", false),
            ("src/There/init.luau", false),
            ("src/Came/init.luau", false),
            ("src/Was/init.luau", false),
            ("src/Was.luau", false),
            ("else/Mod/init.luau", false),
        ] {
            let digest = match is_kept {
                true => files.keep(Path::new(path), path.as_bytes().to_vec())?,
                false => sha256_hex(path.as_bytes()),
            };
            hashes.insert(PathBuf::from(path), digest);
        }
        files.hashes = Arc::new(hashes);
        let there = ["src/There/init.luau", "src/Came.luau", "src/Was.luau"];
        let there = there.map(|path| (PathBuf::from(path), PublishEntryState::Directory));
        let lost = files.lost_by(&there.into(), &["src".into()], &Default::default());
        let lost = lost.into_iter().collect::<BTreeMap<_, _>>();
        let wanted = [
            ("Kit", true),
            ("Mod", false),
            ("Told", true),
            ("Was", false),
        ];
        let wanted = wanted.map(|(name, is_told)| (Path::new("src").join(name), is_told));
        assert_eq!(lost, wanted.into());

        // The project's own folder is no instance that could go.
        files.hashes = Arc::new([("init.luau".into(), sha256_hex(b""))].into());
        let none = PathMap::new();
        let lost = files.lost_by(&none, &["init.luau".into()], &Default::default());
        assert!(lost.is_empty(), "{lost:?}");
        Ok(())
    }

    #[test]
    fn what_studio_does_not_hold_is_taken_out_of_a_capture_file_by_file() -> Result<()> {
        use crate::automation::reconcile::SnapshotEntry;
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        let unheld = |path: &str, kind| config::Unheld {
            service: "ReplicatedStorage".into(),
            path: path.into(),
            kind,
            note: None,
        };
        *stage.unheld.lock_recover() = vec![
            unheld("", config::UnheldKind::Changed),
            unheld("src/Absent", config::UnheldKind::Absent),
            unheld("src/Changed", config::UnheldKind::Changed),
        ];
        let paths = ["src/Absent/README.md", "src/Changed/a.json", "src/b.luau"];
        let entries = paths.map(|path| (PathBuf::from(path), SnapshotEntry::file("1")));
        let mut captured = ProjectSnapshot {
            entries: entries.into(),
        };
        stage.settle_unheld(&mut captured, None)?;
        let left = captured.entries.keys().map(|path| path.to_str().unwrap());
        assert_eq!(left.collect::<Vec<_>>(), [paths[0], paths[2]]);
        assert_eq!(stage.absent(), [Path::new("src/Absent")]);
        Ok(())
    }

    #[test]
    fn a_rollback_leaves_what_was_saved_where_it_moved_something_aside() -> Result<()> {
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        for (case, backup, saved) in [
            ("a file, now a folder", false, true),
            ("a folder, now a file", true, false),
            ("a folder both times", true, true),
            ("a file both times", false, false),
        ] {
            let root = fixture.container.join(case);
            let [aside, there] = ["aside", "there"].map(|name| root.join(name));
            for (path, is_folder) in [(&aside, backup), (&there, saved)] {
                let name = path.file_name().unwrap();
                fs::create_dir_all(if is_folder { path } else { &root })?;
                let file = if is_folder {
                    path.join(name)
                } else {
                    path.clone()
                };
                fs::write(file, name.to_str().unwrap())?;
            }
            let swap = Swap {
                destination: there.clone(),
                relative: "there".into(),
                backup: Some(aside),
                placed: false,
            };
            (stage.undo_swap(&root, &swap, &PathMap::new())).context(case)?;
            let held = if saved {
                there.join("there")
            } else {
                there.clone()
            };
            assert_eq!(fs::read_to_string(held)?, "there", "{case}");
            assert_eq!(there.join("aside").exists(), backup && saved, "{case}");
        }
        Ok(())
    }

    #[test]
    fn only_a_folder_that_still_holds_something_stays_without_a_word() -> Result<()> {
        let root = crate::tests::support::temp_dir("removed-empty");
        for folder in ["empty", "full"] {
            fs::create_dir(root.join(folder))?;
        }
        fs::write(root.join("full/a"), "")?;
        remove_empty(&root.join("empty"))?;
        remove_empty(&root.join("full"))?;
        let there = ["empty", "full"].map(|folder| root.join(folder).exists());
        assert_eq!(there, [false, true]);
        assert!(remove_empty(&root.join("empty")).is_err());
        Ok(())
    }

    /// As where a mapped folder lies outside of the project.
    #[test]
    fn a_stage_that_cannot_be_brought_up_to_date_begins_empty() -> Result<()> {
        let fixture = Fixture::new();
        let staged = fixture.container.join("staged");
        fs::create_dir(&staged)?;
        fs::write(staged.join("old.luau"), "")?;
        let outside = [PathBuf::from("../project/src")];
        assert!(!stands_again((&fixture.root, &staged), &outside, None)?);
        assert_eq!(fs::read_dir(&staged)?.count(), 0);
        Ok(())
    }

    #[test]
    fn a_stage_has_the_folders_of_the_project_that_hold_nothing() -> Result<()> {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.join("src/ReplicatedStorage/Empty"))?;
        fs::create_dir(fixture.root.join("src/ServerStorage"))?;
        fs::write(fixture.root.join("src/ServerStorage/Only.luau"), "")?;
        let (source, services) = (Path::new("src"), BOTH.map(str::to_owned));
        let stage = ExportProjectStage::create_selective_background(
            &fixture.root,
            source,
            &services,
            &services,
            None,
        )?;
        stage.wait_for_copy()?;
        let folder = stage.project_root.join("src/ReplicatedStorage/Empty");
        assert!(folder.is_dir());
        // Studio may hold no script of it any more.
        let service = stage.project_root.join("src/ServerStorage");
        assert!(service.is_dir() && !service.join("Only.luau").exists());
        let stage =
            ExportProjectStage::create_with_background_copy(&fixture.root, source, &services)?;
        assert!(stage.virtual_scripts.is_some());
        assert!(stage.project_root.join("src/ReplicatedStorage").is_dir());

        let root = fixture.container.join("nothing");
        fs::create_dir(&root)?;
        let stage = ExportProjectStage::create(&root, source, &services)?;
        assert!(stage.project_root.is_dir());
        Ok(())
    }

    /// Its files say more than a script each, which is read from the whole copy.
    #[test]
    fn a_project_with_metadata_is_copied_before_studio_is_read() -> Result<()> {
        let fixture = Fixture::new();
        let (source, services) = (Path::new("src"), ["ReplicatedStorage".to_string()]);
        for (has_metadata, is_apart) in [(false, true), (true, false)] {
            if has_metadata {
                let file = fixture.root.join("src/ReplicatedStorage/Mod.meta.json");
                fs::write(file, r#"{"attributes":{"A":1}}"#)?;
            }
            let stage =
                ExportProjectStage::create_with_background_copy(&fixture.root, source, &services)?;
            assert_eq!(stage.virtual_scripts.is_some(), is_apart);
            assert_eq!(stage.project_root.join(SOURCE).is_file(), !is_apart);
        }
        Ok(())
    }

    /// Some volumes of a network or a stick are of that kind.
    #[test]
    fn a_pull_also_replaces_files_where_two_paths_cannot_change_places() -> Result<()> {
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        crate::system::files::EXCHANGES.set(false);
        stage.publish(&fixture.root, false)?;
        let source = fs::read_to_string(fixture.root.join(SOURCE))?;
        assert_eq!(source, "return 'captured'\n");
        let map = fs::read_to_string(fixture.root.join("sourcemap.json"))?;
        assert_eq!(map, "{\"name\":\"Captured\"}");
        Ok(())
    }

    #[test]
    fn a_first_pull_makes_the_folder_of_the_stores() -> Result<()> {
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        let (path, store) = (service("ReplicatedStorage", &[]).into_iter())
            .find(|(path, _)| is_store_path(path))
            .unwrap();
        assert!(!fixture.root.join("instances").exists());
        fs::create_dir_all(stage.project_root.join("instances"))?;
        fs::write(stage.project_root.join(&path), &store)?;
        stage.publish(&fixture.root, false)?;
        assert!(fixture.root.join(path).is_file());
        Ok(())
    }

    /// An editor that shows a file is told of its new text, also where the
    /// whole folder changed places with another one.
    #[test]
    fn who_watches_a_file_is_told_when_its_folder_is_replaced() {
        use notify::Watcher;
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        fs::write(stage.project_root.join(SOURCE), "return 'new'\n").unwrap();
        let root = crate::system::files::canonical_path(&fixture.root).unwrap();
        let (send, events) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |event| drop(send.send(event))).unwrap();
        let all = notify::RecursiveMode::Recursive;
        watcher.watch(&root.join("src"), all).unwrap();
        let swapped = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = swapped.clone();
        let _hook = hook_publication_steps(move |step| {
            let folder = Path::new(SOURCE).parent().unwrap();
            seen.set(seen.get() || *step == PublicationStep::PublishedIn(folder.into()));
        });
        stage.publish(&fixture.root, false).unwrap();
        assert!(swapped.get(), "the folder went as one");
        let source = root.join(SOURCE);
        loop {
            let event = events.recv_timeout(std::time::Duration::from_secs(10));
            let event = event.expect("the file is told").unwrap();
            if event.kind.is_modify() && event.paths.contains(&source) {
                break;
            }
        }
    }

    /// What the project maps since and Studio never had is not taken as synced by a
    /// pull that merges what both sides changed.
    #[test]
    fn a_pull_with_a_conflict_leaves_what_is_unsent_unsent() -> Result<()> {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let scopes = [PathBuf::from("src")];
        let source = fixture.root.join(SOURCE);
        fs::write(&source, "return 1")?;
        let state = fixture.root.join(".renium/reconcile/pair.pull.rmp");
        let synced = SyncedFiles {
            path: state.clone(),
            ..Default::default()
        };
        let hashes = collect_publish_hashes(&fixture.root, &scopes)?;
        let synced = synced.remember(&scopes, &[], &hashes, SettledFiles::new())?;
        let new = source.with_file_name("New");
        fs::create_dir_all(&new)?;
        fs::write(new.join("init.luau"), "return 2")?;
        fs::write(&source, "return 3")?;
        let services = ["ReplicatedStorage".into()];
        let mut stage = ExportProjectStage::create(&fixture.root, Path::new("src"), &services)?;
        fs::write(stage.project_root.join(SOURCE), "return 4")?;
        let new = new.strip_prefix(&fixture.root)?.to_path_buf();
        stage.unheld.lock_recover().push(config::Unheld {
            service: "ReplicatedStorage".into(),
            path: new.clone(),
            kind: config::UnheldKind::Unsent,
            note: None,
        });
        stage.pull_guard = Some(synced.guard());
        let published = stage.publish(&fixture.root, false)?;
        assert!(published.both.contains_key(Path::new(SOURCE)));
        assert!(!published.both.contains_key(new.join("init.luau").as_path()));
        Ok(())
    }

    /// Studio's copy of a nested project is its files', wherever an import puts
    /// the script that stands for its folder.
    #[test]
    fn a_nested_project_comes_back_as_it_is() -> Result<()> {
        let root = crate::tests::support::temp_dir("nested-project-back");
        let write = |path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        write(
            "default.project.json",
            r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        );
        write("src/shared/A.luau", "return 1");
        write(
            "src/shared/lib/default.project.json",
            r#"{"name":"lib","tree":{"$path":"src"}}"#,
        );
        write("src/shared/lib/src/init.luau", "return 2");
        let services = ["ReplicatedStorage".to_string()];
        let script = Path::new("src/shared/lib/src/init.luau");
        let mut wrong = Vec::new();
        for imported in [None, Some("lib.luau"), Some("lib/init.luau")] {
            let mut stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
            stage.last_sync = Some(SyncedFiles::default());
            let folder = stage.import_project_root.join("ReplicatedStorage/Shared");
            if let Some(imported) = imported {
                fs::remove_dir_all(folder.join("lib"))?;
                let at = folder.join(imported);
                fs::create_dir_all(at.parent().unwrap())?;
                fs::write(at, "return 3")?;
                // Studio's rows have ids of their own.
                let store = stage.import_project_root.join("ReplicatedStorage");
                let store = crate::system::files::service_settings_path(&store);
                let mut rows = SettingsBytecode::read_file(&store)?;
                for (index, row) in rows.instances.iter_mut().enumerate() {
                    row.settings_id = format!("studio-{index}");
                }
                rows.write_file(&store)?;
            }
            stage.finish_projection(false)?;
            let held = fs::read_to_string(stage.project_root.join(script)).ok();
            let wanted = if imported.is_some() {
                "return 3"
            } else {
                "return 2"
            };
            if held.as_deref() != Some(wanted) {
                wrong.push((
                    imported,
                    held,
                    crate::project::config::lent::scripts_of_rows(
                        &stage.import_project_root.join("ReplicatedStorage"),
                    ),
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        Ok(())
    }

    /// Filters hold for a pull also in a project that maps nothing, whose
    /// stores take Studio's otherwise as they are.
    #[test]
    fn a_pull_leaves_what_filters_name_where_nothing_is_mapped() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("plain-filters");
        let store = root.join("instances/Workspace.renium");
        fs::create_dir_all(store.parent().unwrap())?;
        fs::create_dir_all(root.join("src/Workspace"))?;
        let services = ["Workspace".to_string()];
        let crate_with = |clear: f64, held: &str, shown: &str| {
            let mut row = settings_instance("crate", "Crate", "Part", Some(0));
            row.properties.insert("Transparency".into(), json!(clear));
            row.properties.insert("Reflectance".into(), json!(clear));
            row.attributes.insert("Held".into(), json!(held));
            row.attributes.insert("Shown".into(), json!(shown));
            row
        };
        let workspace = || settings_instance("root", "Workspace", "Workspace", None);
        let pulled = |filters: &str| -> Result<_> {
            let project = format!(r#"{{"schemaVersion": 1, "filters": {filters}}}"#);
            fs::write(root.join("renium.project.jsonc"), project)?;
            settings_document(vec![workspace(), crate_with(0.25, "files", "files")])
                .write_file(&store)?;
            let mut stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
            stage.last_sync = Some(SyncedFiles::default());
            let folder = (stage.import_project_root)
                .join(&stage.import_src_dir)
                .join("Workspace");
            settings_document(vec![
                workspace(),
                crate_with(0.5, "studio", "studio"),
                settings_instance("lamp", "Lamp", "PointLight", Some(1)),
                settings_instance("inbox", "Inbox", "Folder", Some(0)),
                settings_instance("made", "Made", "ModuleScript", Some(3)),
            ])
            .write_file(&crate::system::files::service_settings_path(&folder))?;
            fs::create_dir_all(folder.join("Inbox"))?;
            fs::write(folder.join("Inbox/Made.luau"), "return 1\n")?;
            stage.finish_projection(false)?;
            let held = stage.project_root.join("instances/Workspace.renium");
            let held = SettingsBytecode::read_file(&held)?.instances;
            let names = held.iter().map(|row| row.name.clone()).collect::<Vec<_>>();
            let taken = &held.iter().find(|row| row.name == "Crate").unwrap();
            let script = stage.project_root.join("src/Workspace/Inbox/Made.luau");
            Ok((
                names.join(" "),
                ["Transparency", "Reflectance"].map(|name| taken.properties[name].as_f64()),
                ["Held", "Shown"].map(|name| taken.attributes[name].clone()),
                script.exists(),
            ))
        };
        let all = "Workspace Crate Lamp Inbox Made";
        for filters in [
            "[]",
            r#"[{"class": "Part", "direction": "files-to-studio"}]"#,
        ] {
            let (names, numbers, texts, script) = pulled(filters)?;
            assert_eq!(names, all, "{filters}");
            assert_eq!((numbers, script), ([Some(0.5); 2], true), "{filters}");
            assert_eq!(texts, ["studio", "studio"], "{filters}");
        }
        let (names, numbers, texts, script) = pulled(
            r#"[{"isA": "Light"}, {"name": "Inbox", "direction": "studio-to-files"}, {"name": "Made"},
                {"property": "Transparency"}, {"attribute": "Held"}]"#,
        )?;
        assert_eq!(names, "Workspace Crate");
        assert_eq!((numbers, script), ([Some(0.25), Some(0.5)], false));
        assert_eq!(texts, ["files", "studio"]);
        Ok(())
    }

    /// A script whose context a metadata file gives keeps its file when Studio
    /// has it in that context.
    #[test]
    fn a_context_of_metadata_comes_back_as_it_is() -> Result<()> {
        use crate::snapshot::import::import_service_state_with_sourcemap_virtual;
        use crate::snapshot::types::SnapshotInstance;
        let root = crate::tests::support::temp_dir("context-back");
        let write = |path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        write(
            "default.project.json",
            r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        );
        write("src/shared/Told.server.luau", "--1");
        let metadata = r#"{"properties":{"RunContext":"Client"}}"#;
        write("src/shared/Told.meta.json", metadata);
        write("src/shared/Plain.server.luau", "--2");
        let service = "ReplicatedStorage";
        let stage = ExportProjectStage::create(&root, Path::new("src"), &[service.to_string()])?;
        let row = |id: usize, name: &str, class: &str, values: Value| SnapshotInstance {
            name: name.into(),
            class_name: class.into(),
            instance_index: Some(id),
            parent_index: id
                .checked_sub(1)
                .filter(|parent| *parent > 0)
                .map(|parent| parent.min(2)),
            properties: values.as_object().cloned().unwrap_or_default(),
            ..Default::default()
        };
        let context = crate::editor::paths::editor_run_context_value;
        let state = build_service_state_from_instances(
            service,
            vec![
                row(1, service, service, json!({})),
                row(2, "Shared", "Folder", json!({})),
                row(
                    3,
                    "Told",
                    "Script",
                    json!({"Source": "--3", "RunContext": context("Client")}),
                ),
                row(
                    4,
                    "Plain",
                    "Script",
                    json!({"Source": "--4", "RunContext": context("Legacy")}),
                ),
            ],
            HashMap::new(),
        )?;
        import_service_state_with_sourcemap_virtual(
            state,
            &stage.import_project_root,
            &stage.import_project_root.join(&stage.import_src_dir),
            None,
            service,
            (&Mutex::new(())).into(),
            None,
        )?;
        stage.finish_projection(false)?;
        let shared = stage.project_root.join("src/shared");
        let mut there = fs::read_dir(&shared)?
            .map(|file| {
                let path = file?.path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                Ok((name, fs::read_to_string(path)?))
            })
            .collect::<Result<Vec<_>>>()?;
        there.sort();
        let wanted = [
            ("Plain.server.luau", "--4"),
            ("Told.meta.json", metadata),
            ("Told.server.luau", "--3"),
        ];
        assert_eq!(
            there,
            wanted.map(|(name, text)| (name.to_string(), text.to_string()))
        );
        Ok(())
    }

    /// Studio's scripts go back into their own files where one is that of a
    /// project beside another one of its name, in whichever order they stand.
    #[test]
    fn a_project_beside_a_script_takes_back_its_own_text() -> Result<()> {
        use crate::snapshot::import::import_service_state_with_sourcemap_virtual;
        use crate::snapshot::types::SnapshotInstance;
        let service = "ReplicatedStorage";
        let shapes = [
            (
                "Lib/default.project.json",
                "lib",
                "src/shared/Lib/lib/init.luau",
            ),
            (
                "Lib/default.project.json",
                "main.luau",
                "src/shared/Lib/main.luau",
            ),
            (
                "Lib.project.json",
                "../../vendor/lib",
                "vendor/lib/init.luau",
            ),
            (
                "Lib/default.project.json",
                "../../../vendor/lib",
                "vendor/lib/init.luau",
            ),
            ("Lib.project.json", "../../vendor/m.luau", "vendor/m.luau"),
        ];
        let mut wrong = Vec::new();
        for (project, path, main) in shapes {
            let texts = [("main", "file"), ("edited", "file"), ("main", "edited")];
            for (at, (own, file)) in texts.repeat(4).into_iter().enumerate() {
                // A capture of Live Sync stages the staged copy once more.
                let (first, twice) = (at % 2 == 0, at >= 6);
                let root = crate::tests::support::temp_dir("project-back");
                let write = |path: &str, text: &str| {
                    let file = root.join(path);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, text).unwrap();
                };
                write(
                    "default.project.json",
                    r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
                );
                let nested = format!(r#"{{"name":"Lib","tree":{{"$path":"{path}"}}}}"#);
                write(&format!("src/shared/{project}"), &nested);
                write(main, "main");
                write("src/shared/Lib.luau", "file");
                let services = [service.to_string()];
                let stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
                let row = |id: usize, name: &str, class: &str, text: &str| SnapshotInstance {
                    name: name.into(),
                    class_name: class.into(),
                    debug_id: Some(format!("0_{}", id + 90)),
                    instance_index: Some(id),
                    parent_index: (id > 1).then(|| (id - 1).min(2)),
                    properties: match text {
                        "" => Map::new(),
                        text => Map::from_iter([("Source".to_string(), json!(text))]),
                    },
                    ..Default::default()
                };
                let texts = if first { [own, file] } else { [file, own] };
                let state = build_service_state_from_instances(
                    service,
                    vec![
                        row(1, service, service, ""),
                        row(2, "Shared", "Folder", ""),
                        row(3, "Lib", "ModuleScript", texts[0]),
                        row(4, "Lib", "ModuleScript", texts[1]),
                    ],
                    HashMap::new(),
                )?;
                let copy = twice.then(|| {
                    let (root, source) = (&stage.import_project_root, &stage.import_src_dir);
                    ExportProjectStage::create_with_background_copy(root, source, &services)
                });
                let copy = copy.transpose()?;
                let to = copy.as_ref().unwrap_or(&stage);
                to.wait_for_copy()?;
                import_service_state_with_sourcemap_virtual(
                    state,
                    &to.import_project_root,
                    &to.import_project_root.join(&to.import_src_dir),
                    None,
                    service,
                    (&Mutex::new(())).into(),
                    to.virtual_scripts.as_ref(),
                )?;
                if twice {
                    let to = &stage.import_project_root;
                    finish_export_publication(copy, to, false, None, || Ok(()))?;
                }
                stage.finish_projection(false)?;
                let read = |file: &str| fs::read_to_string(stage.project_root.join(file)).ok();
                let scripts = ["src", "vendor"]
                    .into_iter()
                    .flat_map(|folder| walkdir::WalkDir::new(stage.project_root.join(folder)))
                    .filter_map(|entry| Some(entry.ok()?.into_path()))
                    .filter(|path| path.is_file() && !path.ends_with(project));
                let held = (read(main), read("src/shared/Lib.luau"), scripts.count());
                if held != (Some(own.to_string()), Some(file.to_string()), 2) {
                    wrong.push(format!("{path} {first} {twice} {own} {file}: {held:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    }

    /// The stage that a push left is for the next one what a new stage is.
    #[test]
    fn a_push_finds_the_stage_of_the_last_one_as_the_project_is_now() {
        let name = "snapshot::export::publication_tests::a_push_finds_the_stage_of_the_last_one_as_the_project_is_now";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return;
        }
        let container = crate::tests::support::temp_dir("sent-stage");
        let root = container.join("project");
        let write = |path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let project = r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"shared","$properties":{"Name":"ReplicatedStorage"}}}}"#;
        write("default.project.json", project);
        for (path, text) in [
            ("shared/A.luau", "return 1"),
            ("shared/Gone/B.luau", "return 2"),
            ("shared/kit.luau", "return 3"),
            ("shared/C.model.json", r#"{"className":"Folder"}"#),
            ("shared/Turns/init.luau", "return 4"),
        ] {
            write(path, text);
        }
        let services = ["ReplicatedStorage".to_string()];
        let send =
            || ExportProjectStage::create_to_send(&root, Path::new("src"), &services).unwrap();
        let holds = |stage: &ExportProjectStage| {
            let files = config::plain_stamps_below(&stage.project_root).unwrap();
            let files = files.into_iter().map(|(path, stamp)| {
                let text = stamp.map(|_| fs::read_to_string(&path).unwrap());
                let below = path.strip_prefix(&stage.project_root).unwrap();
                (below.to_path_buf(), text)
            });
            files.collect::<BTreeMap<_, _>>()
        };
        let first = send();
        let place = first.container.clone();
        for (path, text) in [
            ("shared/A.luau", "changed by the push"),
            ("shared/Made/New.luau", ""),
            ("instances/ReplicatedStorage.renium", "store"),
            (".renium/aside-1/A.luau", ""),
        ] {
            let file = first.project_root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        drop(first);
        fs::remove_dir_all(root.join("shared/Gone")).unwrap();
        // Wine leaves a file as it is where only the case of its name changes.
        fs::rename(root.join("shared/kit.luau"), root.join("shared/kit")).unwrap();
        fs::rename(root.join("shared/kit"), root.join("shared/Kit.luau")).unwrap();
        fs::remove_dir_all(root.join("shared/Turns")).unwrap();
        write("shared/Turns", "a file now");
        write("shared/Deep/Er/D.luau", "return 5");
        write("shared/C.model.json", r#"{"className":"Model"}"#);
        write(".renium/adapter-baseline.json", r#"{"entries":{}}"#);
        let next = send();
        assert_eq!(next.container, place);
        assert!(!next.project_root.join(".renium/aside-1").exists());
        let beside = send();
        assert_ne!(beside.container, place);
        assert_eq!(holds(&next), holds(&beside));
        assert!(holds(&next).contains_key(Path::new("shared/Kit.luau")));
        let baseline = |root: &Path| fs::read_to_string(root.join(".renium/adapter-baseline.json"));
        let ours = baseline(&root).unwrap();
        for stage in [&next, &beside] {
            assert_eq!(baseline(&stage.project_root).unwrap(), ours);
        }
        drop(beside);
        // A file as it was is not copied again: this text stays in the stage.
        let kit = "shared/Kit.luau";
        let staged = next.project_root.join(kit);
        let written = fs::metadata(root.join(kit)).unwrap().modified().unwrap();
        fs::write(&staged, "return 9").unwrap();
        let file = fs::File::options().write(true).open(&staged).unwrap();
        file.set_modified(written).unwrap();
        drop((file, next));
        let last = send();
        assert_eq!(last.container, place);
        assert_eq!(fs::read_to_string(&staged).unwrap(), "return 9");
        drop(last);
        drop_sent_stages();
        crate::system::files::wait_for_discards();
        assert!(!place.exists());
    }

    /// So does the stage of a pull, without the files that it replaced. That of a
    /// project that maps nothing goes.
    #[test]
    fn a_pull_goes_on_in_the_stage_of_the_last_one() -> Result<()> {
        let name =
            "snapshot::export::publication_tests::a_pull_goes_on_in_the_stage_of_the_last_one";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return Ok(());
        }
        let container = crate::tests::support::temp_dir("pulled-stage");
        let services = ["ReplicatedStorage".to_string()];
        let pull = |root: &Path| {
            let src = Path::new("src");
            let stage = ExportProjectStage::create_with_background_copy(root, src, &services)?;
            stage.wait_for_copy()?;
            anyhow::Ok(stage)
        };
        let plain = container.join("plain");
        fs::create_dir_all(plain.join("src/ReplicatedStorage"))?;
        let stage = pull(&plain)?;
        let place = stage.container.clone();
        drop(stage);
        assert!(!place.exists());

        let root = container.join("mapped");
        let mapped = r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"shared"}}}"#;
        fs::create_dir_all(root.join("shared"))?;
        fs::write(root.join("default.project.json"), mapped)?;
        for name in ["A", "B", "C", "D"] {
            fs::write(
                root.join(format!("shared/{name}.luau")),
                format!("return '{name}'"),
            )?;
        }
        let first = pull(&root)?;
        let place = first.container.clone();
        let staged = first.project_root.join("shared");
        fs::write(staged.join("A.luau"), "return 'Studio'").context("A in the stage")?;
        fs::write(staged.join("New.luau"), "return 'new'").context("New in the stage")?;
        fs::remove_file(staged.join("B.luau")).context("B in the stage")?;
        let published = first.publish(&root, false)?;
        let replaced = published.previous.as_ref().unwrap().root();
        let replaced = fs::read_to_string(replaced.join("shared/A.luau")).context("A aside")?;
        assert_eq!(replaced, "return 'A'");
        drop(published);
        assert!(!place.join("previous").exists());

        fs::write(root.join("shared/C.luau"), "return 'an edit'").context("C in the project")?;
        let (next, beside) = (pull(&root)?, pull(&root)?);
        assert_eq!(next.container, place);
        assert_ne!(beside.container, place);
        for stage in [&next, &beside] {
            let texts = ["A", "B", "C", "D", "New"].map(|name| {
                let script = stage.project_root.join(format!("shared/{name}.luau"));
                fs::read_to_string(script).ok()
            });
            let wanted = [
                Some("Studio"),
                None,
                Some("an edit"),
                Some("D"),
                Some("new"),
            ];
            let wanted = wanted.map(|text| text.map(|text| format!("return '{text}'")));
            assert_eq!(texts, wanted);
        }
        drop((next, beside));
        drop_sent_stages();
        crate::system::files::wait_for_discards();
        Ok(())
    }

    /// As a virus scan holds it, which reads what the last pull wrote.
    #[cfg(windows)]
    #[test]
    fn a_pull_waits_for_a_file_of_the_last_stage_that_is_held() -> Result<()> {
        let name = "snapshot::export::publication_tests::a_pull_waits_for_a_file_of_the_last_stage_that_is_held";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return Ok(());
        }
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let root = crate::tests::support::temp_dir("held-in-stage");
        let services = ["ReplicatedStorage".to_string()];
        let pull = || {
            let src = Path::new("src");
            ExportProjectStage::create_with_background_copy(&root, src, &services)
        };
        let mapped = r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"shared"}}}"#;
        fs::create_dir_all(root.join("shared"))?;
        fs::write(root.join("default.project.json"), mapped)?;
        for name in ["A", "B"] {
            fs::write(root.join(format!("shared/{name}.luau")), "return 1")?;
        }
        let first = pull()?;
        let held = first.project_root.join("shared/B.luau");
        let place = first.container.clone();
        drop(first);
        fs::remove_file(root.join("shared/B.luau"))?;
        let mut options = fs::File::options();
        let scan = options.read(true).share_mode(SHARE_READ).open(&held)?;
        let scan = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(scan);
        });
        let next = pull()?;
        scan.join().unwrap();
        assert_eq!(next.container, place);
        assert!(!held.exists() && next.project_root.join("shared/A.luau").exists());
        drop(next);
        drop_sent_stages();
        crate::system::files::wait_for_discards();
        Ok(())
    }

    /// The stage that a comparison left holds for the next one what a new stage
    /// does: the project as that one read it.
    #[test]
    fn a_comparison_goes_on_in_the_stage_of_the_last_one() {
        let name = "snapshot::export::publication_tests::a_comparison_goes_on_in_the_stage_of_the_last_one";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return;
        }
        let container = crate::tests::support::temp_dir("held-stage");
        let root = container.join("project");
        let write = |root: &Path, path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let project = r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"shared"}}}"#;
        write(&root, "default.project.json", project);
        for (path, text) in [
            ("shared/A.luau", "return 1"),
            ("shared/Same/S.luau", "return 's'"),
            ("shared/Gone/Deep/B.luau", "return 2"),
            ("shared/Turns/init.luau", "return 4"),
            ("shared/Back", "a file"),
        ] {
            write(&root, path, text);
        }
        let (src, services) = (Path::new("src"), ["ReplicatedStorage".to_string()]);
        let read = || {
            let (_, _, published) = export_paths(&root, src, &services, true).unwrap();
            capture_snapshot(&root, &published).unwrap()
        };
        let hold = |project: &ProjectSnapshot| {
            let mut stage =
                ExportProjectStage::create_for_comparison(&root, src, &services).unwrap();
            stage.hold((&root, src), &services, project).unwrap();
            stage
        };
        let holds = |stage: &ExportProjectStage| {
            let files = config::plain_stamps_below(&stage.project_root).unwrap();
            let files = files.into_iter().map(|(path, stamp)| {
                let text = stamp.map(|_| fs::read_to_string(&path).unwrap());
                let below = path.strip_prefix(&stage.project_root).unwrap();
                (below.to_path_buf(), text)
            });
            files.collect::<BTreeMap<_, _>>()
        };
        let first = hold(&read());
        let place = first.container.clone();
        for (path, text) in [
            ("shared/A.luau", "return 9"),
            ("shared/Made/New.luau", ""),
            ("instances/ReplicatedStorage.renium", "store"),
            (".renium/aside-1/A.luau", ""),
        ] {
            write(&first.project_root, path, text);
        }
        drop(first);
        fs::remove_dir_all(root.join("shared/Gone")).unwrap();
        fs::remove_dir_all(root.join("shared/Turns")).unwrap();
        fs::remove_file(root.join("shared/Back")).unwrap();
        write(&root, "shared/Turns", "a file now");
        write(&root, "shared/Back/C.luau", "return 5");
        let now = read();
        // What is written after the project was read is not in its stage.
        write(&root, "shared/Same/S.luau", "return 'l'");
        let next = hold(&now);
        assert_eq!(next.container, place);
        assert!(!next.project_root.join(".renium/aside-1").exists());
        let beside = hold(&now);
        assert_ne!(beside.container, place);
        assert_eq!(holds(&next), holds(&beside));
        let same = fs::read_to_string(next.project_root.join("shared/Same/S.luau"));
        assert_eq!(same.unwrap(), "return 's'");
        assert_eq!(next.import_project_root, next.project_root);
        drop((next, beside));
        drop_sent_stages();
        crate::system::files::wait_for_discards();
        assert!(!place.exists());
    }

    impl Fixture {
        fn new() -> Self {
            let container = crate::tests::support::temp_dir("export-publication");
            let root = container.join("project");
            fs::create_dir_all(root.join("src/ReplicatedStorage")).unwrap();
            fs::write(
                root.join("renium.project.jsonc"),
                serde_json::to_vec(&config::ReniumProject::default()).unwrap(),
            )
            .unwrap();
            fs::write(root.join(SOURCE), "return 'original'\n").unwrap();
            fs::write(root.join("sourcemap.json"), ORIGINAL_MAP).unwrap();
            let stage =
                ExportProjectStage::create(&root, Path::new("src"), &["ReplicatedStorage".into()])
                    .unwrap();
            fs::write(stage.project_root.join(SOURCE), "return 'captured'\n").unwrap();
            fs::write(
                stage.project_root.join("sourcemap.json"),
                "{\"name\":\"Captured\"}",
            )
            .unwrap();
            Self {
                container,
                root,
                stage: Some(stage),
            }
        }

        fn planned_directory_swaps(&self, stage: &ExportProjectStage) -> Vec<PathBuf> {
            let current = collect_publish_hashes(&self.root, &stage.publish_paths).unwrap();
            let staged = collect_publish_hashes(&stage.project_root, &stage.publish_paths).unwrap();
            publish_directory_swaps(
                &self.root,
                &stage.project_root,
                &stage.publish_paths,
                &current,
                &staged,
                &publish_operation_paths(&current, &staged),
            )
            .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            drop(self.stage.take());
            // Windows keeps a just-closed file undeletable for a moment.
            for _ in 0..20 {
                if fs::remove_dir_all(&self.container).is_ok() || !self.container.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    #[test]
    fn a_request_looks_for_project_files_again_once_a_pull_moved_some() -> Result<()> {
        for (scope, is_asked_again) in
            [("configured/Lib", true), ("configured/Lib/Mod.luau", false)]
        {
            let mut fixture = Fixture::new();
            let mut stage = fixture.stage.take().unwrap();
            let library = fixture.root.join("configured/Lib/default.project.json");
            let script = Path::new("configured/Lib/Mod.luau");
            for (root, text) in [
                (&fixture.root, "original"),
                (&stage.project_root, "captured"),
            ] {
                crate::system::files::atomic_write_file(&root.join(script), text.as_bytes())?;
            }
            fs::write(&library, "{}")?;
            stage.publish_paths = vec![scope.into()];
            stage.capture_publish_baseline(&fixture.root)?;
            let _request = crate::system::listing::ListedOnce::of_request();
            let projects = || Listing::projects_under(&fixture.root.join("configured"));
            assert_eq!(projects(), std::slice::from_ref(&library));
            stage.publish(&fixture.root, false)?;
            assert_eq!(fs::read(fixture.root.join(script))?, b"captured");
            assert_eq!(library.exists(), !is_asked_again);
            if !is_asked_again {
                fs::remove_file(&library)?;
            }
            assert_eq!(projects().is_empty(), is_asked_again);
        }
        Ok(())
    }

    #[test]
    fn export_publication_directory_swaps_stay_inside_exact_owner_scopes() {
        // These are publication scopes after projection/adapter syncback, not
        // permission to replace their parents or unrelated source-root content.
        for owner in ["configured/Partial", "mount/source", "adapter/records.csv"] {
            let mut fixture = Fixture::new();
            let mut stage = fixture.stage.take().unwrap();
            let scope = PathBuf::from(owner);
            let is_file = scope.extension().is_some();
            let file = if is_file {
                scope.clone()
            } else {
                scope.join("Mod.luau")
            };
            for root in [&fixture.root, &stage.project_root] {
                fs::create_dir_all(root.join(file.parent().unwrap())).unwrap();
            }
            fs::write(fixture.root.join(&file), "original").unwrap();
            fs::write(stage.project_root.join(&file), "captured").unwrap();
            let neighbor = fixture
                .root
                .join(scope.parent().unwrap())
                .join("unrelated.txt");
            fs::write(&neighbor, "outside owner").unwrap();
            stage.publish_paths = vec![scope.clone()];
            stage.capture_publish_baseline(&fixture.root).unwrap();
            let swaps = fixture.planned_directory_swaps(&stage);
            if is_file {
                assert!(swaps.is_empty());
            } else {
                assert_eq!(swaps, [scope]);
            }
            let published = stage.publish(&fixture.root, false).unwrap();
            assert_eq!(published.changed_roots, std::slice::from_ref(&file));
            assert_eq!(
                fs::read_to_string(fixture.root.join(file)).unwrap(),
                "captured"
            );
            assert_eq!(fs::read_to_string(neighbor).unwrap(), "outside owner");
            assert_eq!(
                fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
                "return 'original'\n"
            );
        }
    }

    #[test]
    fn restricted_publication_still_refuses_a_concurrent_edit_it_would_overwrite() {
        let mut fixture = Fixture::new();
        let mut stage = fixture.stage.take().unwrap();
        fs::write(fixture.root.join(SOURCE), "return 'edited meanwhile'\n").unwrap();
        stage.restrict_publish_paths(&HashSet::from([PathBuf::from(SOURCE)]));
        let error = stage.publish(&fixture.root, false).err().unwrap();
        assert!(error.to_string().contains("Project files changed"));
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'edited meanwhile'\n"
        );
    }

    #[test]
    fn a_restricted_stage_publishes_only_its_own_paths_and_knows_no_others() {
        let mut fixture = Fixture::new();
        let mut stage = fixture.stage.take().unwrap();
        let own = PathBuf::from(SOURCE);
        let other = own.with_file_name("Other.luau");
        fs::write(fixture.root.join(&other), "return 0\n").unwrap();
        stage.capture_publish_baseline(&fixture.root).unwrap();
        let known = |stage: &ExportProjectStage| {
            let files = [&own, &other].map(|path| stage.publish_baseline.contains_key(path));
            (files, stage.publish_baseline.keys().count())
        };
        assert_eq!(known(&stage).0, [true; 2]);
        stage.restrict_publish_paths(&HashSet::from([own.clone(), "outside.txt".into()]));
        assert_eq!(stage.publish_paths(), std::slice::from_ref(&own));
        assert_eq!(known(&stage), ([true, false], 1));
    }

    /// Files and folders reach a folder of the project that lies on another
    /// volume, and nothing else stays there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_on_another_volume_takes_files_and_folders() {
        use std::os::unix::fs::{MetadataExt, symlink};
        let root = crate::tests::support::temp_dir("two-volumes");
        crate::project::version_control::ensure_renium_local_state_ignored(&root).unwrap();
        let volume = create_unique_directory(Path::new("/dev/shm"), "renium-volume-").unwrap();
        let device = |path: &Path| fs::metadata(path).unwrap().dev();
        assert_ne!(device(&root), device(&volume));
        symlink(&volume, root.join("src")).unwrap();
        let staged = root.join(".renium/stage/Shared");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("A.luau"), "staged").unwrap();
        let written = root.join("src/B.luau");
        for text in ["first", "second"] {
            crate::system::files::write_utf8_file(&written, text).unwrap();
        }
        assert!(place_staged(&staged, &root.join("src/Shared"), false).unwrap());
        assert_eq!(fs::read(volume.join("B.luau")).unwrap(), b"second");
        assert_eq!(fs::read(volume.join("Shared/A.luau")).unwrap(), b"staged");
        assert_eq!(fs::read_dir(&volume).unwrap().count(), 2);
        assert!(!staged.exists());
        let _ = fs::remove_dir_all(volume);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn export_publication_leaves_links_and_writes_to_what_they_lead_to() {
        use std::os::unix::fs::symlink;
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let root = fixture.root.clone();
        crate::project::version_control::ensure_renium_local_state_ignored(&root).unwrap();
        for file in ["store/one/a.luau", "store/two/b.luau", "store/c.luau"] {
            save(&root.join(file), "before");
        }
        let folder = root.join("src/ReplicatedStorage");
        for (to, link) in [("one", "One"), ("two", "Two"), ("c.luau", "C.luau")] {
            symlink(Path::new("../../store").join(to), folder.join(link)).unwrap();
        }
        let mut stage =
            ExportProjectStage::create(&root, Path::new("src"), &["ReplicatedStorage".into()])
                .unwrap();
        stage.keeps_written = true;
        let staged = stage.project_root.join("src/ReplicatedStorage");
        assert!(!staged.join("One").is_symlink());
        fs::write(staged.join("One/a.luau"), "after").unwrap();
        fs::write(staged.join("C.luau"), "after").unwrap();
        fs::remove_dir_all(staged.join("Two")).unwrap();
        let published = stage.publish(&root, false).unwrap();
        for link in ["One", "C.luau"] {
            assert!(folder.join(link).is_symlink(), "{link}");
        }
        let now = |file: &str| fs::read_to_string(root.join(file)).unwrap();
        assert_eq!(now("store/one/a.luau"), "after");
        assert_eq!(now("store/c.luau"), "after");
        assert!(!folder.join("Two").is_symlink());
        assert_eq!(now("store/two/b.luau"), "before");
        let undo = crate::automation::reconcile::history::record_published_files(
            &root,
            &root.join("src"),
            &published,
        );
        let id = undo.unwrap().unwrap();
        crate::automation::reconcile::history::revert_sync(&root, &root.join("src"), &id).unwrap();
        assert_eq!(now("store/one/a.luau"), "before");
        assert_eq!(now("store/c.luau"), "before");
        assert!(folder.join("C.luau").is_symlink());
        assert_eq!(now("src/ReplicatedStorage/Two/b.luau"), "before");
        assert!(folder.join("Two").is_symlink());
    }

    #[test]
    fn export_publication_rolls_back_directory_swaps_when_a_later_swap_fails() {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let second = "src/ServerStorage/Other.luau";
        fs::create_dir_all(fixture.root.join("src/ServerStorage")).unwrap();
        fs::write(fixture.root.join(second), "second original").unwrap();
        let stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into(), "ServerStorage".into()],
        )
        .unwrap();
        fs::write(stage.project_root.join(SOURCE), "first captured").unwrap();
        fs::write(stage.project_root.join(second), "second captured").unwrap();
        assert_eq!(
            fixture.planned_directory_swaps(&stage),
            [
                PathBuf::from("src/ReplicatedStorage"),
                PathBuf::from("src/ServerStorage")
            ]
        );
        // The first service is installed, then the second backup rename must
        // fail on both Windows and Unix (onto a nonempty directory).
        let blocked_backup = stage.container.join("previous/src/ServerStorage");
        fs::create_dir_all(&blocked_backup).unwrap();
        fs::write(blocked_backup.join("blocker"), "block second backup").unwrap();
        let stage_container = stage.container.clone();
        let error = stage.publish(&fixture.root, false).err().unwrap();
        assert!(error.to_string().contains("Failed to preserve"));
        assert!(!error.to_string().contains("rollback was incomplete"));
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'original'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join(second)).unwrap(),
            "second original"
        );
        assert!(!stage_container.exists());
    }

    const OTHER: &str = "src/ServerStorage/Other.luau";
    const EXTRA: &str = "src/ServerStorage/Extra.luau";

    /// A stage over two services whose every file changes, so that each
    /// service is swapped as one directory. With `by_file`, each also holds
    /// a file the stage leaves alone, and their files are swapped one by one.
    fn two_services(fixture: &mut Fixture, by_file: bool) -> ExportProjectStage {
        drop(fixture.stage.take());
        fs::create_dir_all(fixture.root.join("src/ServerStorage")).unwrap();
        fs::write(fixture.root.join(OTHER), "other original").unwrap();
        fs::write(fixture.root.join(EXTRA), "extra original").unwrap();
        if by_file {
            for service in ["ReplicatedStorage", "ServerStorage"] {
                let kept = Path::new("src").join(service).join("Kept.luau");
                fs::write(fixture.root.join(kept), "kept").unwrap();
            }
        }
        let stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into(), "ServerStorage".into()],
        )
        .unwrap();
        fs::write(stage.project_root.join(SOURCE), "first captured").unwrap();
        fs::write(stage.project_root.join(OTHER), "other captured").unwrap();
        fs::write(stage.project_root.join(EXTRA), "extra captured").unwrap();
        stage
    }

    /// A Git command that goes through the project while a publication
    /// replaces its files finds each of them, or is done before.
    #[test]
    fn export_publication_replaces_files_that_git_never_misses() {
        for by_file in [false, true] {
            let mut fixture = Fixture::new();
            let stage = two_services(&mut fixture, by_file);
            let lock = fixture.root.join(".git/index.lock");
            fs::create_dir_all(lock.parent().unwrap()).unwrap();
            fs::write(&lock, "").unwrap();
            let git = std::thread::spawn({
                let lock = lock.clone();
                move || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    fs::remove_file(lock).unwrap();
                }
            });
            let files = [SOURCE, OTHER, EXTRA].map(|file| fixture.root.join(file));
            let _hook = hook_publication_steps(move |step| {
                if let PublicationStep::MoveAside(_) = step {
                    assert!(!lock.exists());
                }
                if cfg!(unix) {
                    assert!(files.iter().all(|file| file.exists()), "{step:?}");
                }
            });
            publish_two(&fixture, stage, by_file).unwrap();
            git.join().unwrap();
            assert_eq!(read(&fixture, OTHER), "other captured");
        }
    }

    /// A publication that panics once it moved a path aside leaves the
    /// container, which holds the only copy of that path.
    #[test]
    fn export_publication_that_panics_during_its_swaps_leaves_what_it_moved_aside() {
        let mut fixture = Fixture::new();
        let stage = two_services(&mut fixture, true);
        fs::remove_file(stage.project_root.join(OTHER)).unwrap();
        let _hook = hook_publication_steps(|step| {
            if matches!(step, PublicationStep::MovedAside(path) if path == Path::new(OTHER)) {
                panic!("stopped in the swaps");
            }
        });
        let stage_container = stage.container.clone();
        let root = fixture.root.clone();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _ = stage.publish(&root, false);
        }));
        assert!(outcome.is_err());
        assert!(!fixture.root.join(OTHER).exists());
        assert_eq!(
            fs::read_to_string(stage_container.join("previous").join(OTHER)).unwrap(),
            "other original"
        );
    }

    #[test]
    fn export_publication_guard_failure_preserves_outside_edits_and_discards_stage() {
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        let stage_container = stage.container.clone();
        let calls = Cell::new(0);
        let error = finish_export_publication(Some(stage), &fixture.root, false, None, || {
            calls.set(calls.get() + 1);
            fs::write(fixture.root.join(SOURCE), "return 'outside'\n")?;
            bail!("Studio changed ReplicatedStorage during native export")
        })
        .err()
        .expect("a failed guard must abort publication");
        assert_eq!(
            error.to_string(),
            "Studio changed ReplicatedStorage during native export"
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'outside'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join("sourcemap.json")).unwrap(),
            ORIGINAL_MAP
        );
        assert!(!stage_container.exists());
    }

    #[test]
    fn export_publication_import_workers_write_only_to_stage() {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let args = PullArgs::try_parse_from(["pull"]).unwrap();
        let setup = prepare_export_execution(
            &args.src_dir,
            &fixture.root,
            (None, None),
            &["ReplicatedStorage".into()],
            Instant::now(),
        )
        .unwrap();
        let stage_container = setup.project_stage.container.clone();
        let import_project_root = setup.project_stage.import_project_root.clone();
        let import_src_dir = setup.project_stage.import_src_dir.clone();
        assert!(import_project_root.starts_with(&stage_container));
        assert_ne!(import_project_root, fixture.root);
        // Import workers wait for the background stage copy the same way.
        if let Some(ready) = setup.project_stage.copy_gate() {
            ready().unwrap();
        }
        fs::write(
            import_project_root
                .join(import_src_dir)
                .join("ReplicatedStorage/Mod.luau"),
            "return 'private'\n",
        )
        .unwrap();
        let ExportExecutionSetup {
            project_stage,
            sourcemap_writer,
            direct_import_dispatcher,
            ..
        } = setup;
        drop(direct_import_dispatcher);
        drop(sourcemap_writer);
        // Files are renamed out of a stage, which only one disk allows.
        let state = fixture.root.join(".renium");
        assert_eq!(stage_container.parent(), Some(state.as_path()));
        let [abandoned, holds_files] =
            ["export-99999996-1-0", "export-99999996-1-1"].map(|name| state.join(name));
        fs::create_dir_all(abandoned.join("project")).unwrap();
        fs::create_dir_all(holds_files.join("previous")).unwrap();
        drop(project_stage);
        crate::system::files::wait_for_discards();
        assert!(!stage_container.exists());
        assert!(!abandoned.exists() && holds_files.exists());
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'original'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join("sourcemap.json")).unwrap(),
            ORIGINAL_MAP
        );
    }

    #[test]
    fn export_virtual_script_stage_skips_unchanged_and_publishes_changes() {
        use crate::snapshot::import::import_service_state_with_sourcemap_virtual;
        use crate::snapshot::types::SnapshotInstance;
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let service_dir = fixture.root.join("src/ReplicatedStorage");
        fs::write(service_dir.join("Keep.luau"), "return 'same'\n").unwrap();
        fs::write(service_dir.join("Edit.luau"), "return 'before'\n").unwrap();
        fs::write(service_dir.join("Gone.luau"), "return 'gone'\n").unwrap();
        fs::create_dir_all(service_dir.join("Old")).unwrap();
        fs::write(service_dir.join("Old/Gone.luau"), "return 'gone'\n").unwrap();
        fs::create_dir_all(service_dir.join("New")).unwrap();
        fs::create_dir_all(service_dir.join("Docs/Pictures")).unwrap();
        let own = ["notes.txt", "Docs/Pictures/map.png"].map(|file| service_dir.join(file));
        for file in &own {
            fs::write(file, "mine").unwrap();
        }
        let own_files_stay = || {
            assert!(own.iter().all(|file| file.is_file()));
            assert!(service_dir.join("New").is_dir());
            assert!(!service_dir.join("Old").exists());
        };

        let make_state = || {
            let module = |id: usize, name: &str, source: &str| SnapshotInstance {
                name: name.into(),
                class_name: "ModuleScript".into(),
                instance_index: Some(id),
                parent_index: Some(1),
                properties: serde_json::Map::from_iter([("Source".into(), json!(source))]),
                ..Default::default()
            };
            build_service_state_from_instances(
                "ReplicatedStorage",
                vec![
                    SnapshotInstance {
                        name: "ReplicatedStorage".into(),
                        class_name: "ReplicatedStorage".into(),
                        instance_index: Some(1),
                        ..Default::default()
                    },
                    module(2, "Keep", "return 'same'\n"),
                    module(3, "Edit", "return 'after'\n"),
                    module(4, "Added", "return 'added'\n"),
                ],
                HashMap::new(),
            )
            .unwrap()
        };

        let store_gate = Mutex::new(());
        let stage = ExportProjectStage::create_with_background_copy(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        stage.wait_for_copy().unwrap();
        let vs = stage
            .virtual_scripts
            .clone()
            .expect("plain layout must use VirtualScriptStage");
        let stage_src = stage.import_project_root.join(&stage.import_src_dir);
        import_service_state_with_sourcemap_virtual(
            make_state(),
            &stage.import_project_root,
            &stage_src,
            Some(&fixture.root.join("src")),
            "ReplicatedStorage",
            (&store_gate).into(),
            Some(&vs),
        )
        .unwrap();

        let keep_rel = PathBuf::from("src/ReplicatedStorage/Keep.luau");
        assert!(
            vs.skipped_paths.lock_recover().contains(&keep_rel),
            "unchanged script must be skipped by VirtualScriptStage"
        );
        assert!(
            !stage.project_root.join(&keep_rel).exists(),
            "unchanged script must not be materialized in stage"
        );

        let published = stage.publish(&fixture.root, false).unwrap();
        assert!(
            fixture
                .root
                .join("instances/ReplicatedStorage.renium")
                .is_file(),
            "configured settings store must be published under VirtualScriptStage"
        );
        assert_eq!(
            fs::read_to_string(service_dir.join("Keep.luau")).unwrap(),
            "return 'same'\n"
        );
        assert_eq!(
            fs::read_to_string(service_dir.join("Edit.luau")).unwrap(),
            "return 'after'\n"
        );
        assert_eq!(
            fs::read_to_string(service_dir.join("Added.luau")).unwrap(),
            "return 'added'\n"
        );
        assert!(!service_dir.join("Gone.luau").exists());
        assert!(!published.changed_roots.contains(&keep_rel));
        own_files_stay();

        fs::create_dir_all(service_dir.join("Old")).unwrap();
        fs::write(service_dir.join("Old/Gone.luau"), "return 'gone'\n").unwrap();
        let copied = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        import_service_state_with_sourcemap_virtual(
            make_state(),
            &copied.import_project_root,
            &copied.import_project_root.join(&copied.import_src_dir),
            None,
            "ReplicatedStorage",
            (&store_gate).into(),
            None,
        )
        .unwrap();
        let files =
            crate::automation::reconcile::capture_snapshot(&fixture.root, copied.publish_paths())
                .unwrap();
        let mut studio = files.clone();
        studio.entries.retain(|path, _| holds_instances(path));
        copied.settle_unheld(&mut studio, Some(&files)).unwrap();
        let differ = (files.entries.keys()).filter(|path| !studio.entries.contains_key(*path));
        assert_eq!(
            differ.collect::<Vec<_>>(),
            [Path::new("src/ReplicatedStorage/Old")]
        );
        copied.publish(&fixture.root, false).unwrap();
        own_files_stay();

        fs::remove_file(fixture.root.join("renium.project.jsonc")).unwrap();
        let stage_inline = ExportProjectStage::create_with_background_copy(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        stage_inline.wait_for_copy().unwrap();
        let vs_inline = stage_inline.virtual_scripts.clone().unwrap();
        let stage_inline_src = stage_inline
            .import_project_root
            .join(&stage_inline.import_src_dir);
        import_service_state_with_sourcemap_virtual(
            make_state(),
            &stage_inline.import_project_root,
            &stage_inline_src,
            Some(&fixture.root.join("src")),
            "ReplicatedStorage",
            (&store_gate).into(),
            Some(&vs_inline),
        )
        .unwrap();
        stage_inline.publish(&fixture.root, false).unwrap();
        assert!(
            service_dir.join("__roblox_sync_settings.renium").is_file(),
            "inline settings file must be published under VirtualScriptStage"
        );
        assert!(
            vs_inline.skipped_paths.lock_recover().contains(&keep_rel),
            "unchanged script must still be skipped in inline settings layout"
        );

        let stage2 = ExportProjectStage::create_with_background_copy(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        stage2.wait_for_copy().unwrap();
        let vs2 = stage2.virtual_scripts.clone().unwrap();
        let stage2_src = stage2.import_project_root.join(&stage2.import_src_dir);
        import_service_state_with_sourcemap_virtual(
            make_state(),
            &stage2.import_project_root,
            &stage2_src,
            Some(&fixture.root.join("src")),
            "ReplicatedStorage",
            (&store_gate).into(),
            Some(&vs2),
        )
        .unwrap();
        fs::write(service_dir.join("Keep.luau"), "return 'concurrent'\n").unwrap();
        let err = stage2
            .publish(&fixture.root, false)
            .err()
            .expect("concurrent edit must fail publication");
        assert!(
            err.to_string().contains("Project files changed"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn virtual_script_stage_handles_dot_source_root_deletions_and_windows_case_only_names() {
        use crate::snapshot::import::import_service_state_with_sourcemap_virtual;
        use crate::snapshot::types::SnapshotInstance;
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let _ = fs::remove_file(fixture.root.join("renium.project.jsonc"));
        let service_dir = fixture.root.join("ReplicatedStorage");
        fs::create_dir_all(&service_dir).unwrap();
        fs::write(service_dir.join("Keep.luau"), "return 'keep'\n").unwrap();
        fs::write(service_dir.join("Deleted.luau"), "return 'gone'\n").unwrap();

        let stage = ExportProjectStage::create_with_background_copy(
            &fixture.root,
            Path::new("."),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        stage.wait_for_copy().unwrap();
        let vs = stage.virtual_scripts.clone().unwrap();
        let stage_src = stage.import_project_root.join(&stage.import_src_dir);
        let state = build_service_state_from_instances(
            "ReplicatedStorage",
            vec![
                SnapshotInstance {
                    name: "ReplicatedStorage".into(),
                    class_name: "ReplicatedStorage".into(),
                    instance_index: Some(1),
                    ..Default::default()
                },
                SnapshotInstance {
                    name: "Keep".into(),
                    class_name: "ModuleScript".into(),
                    instance_index: Some(2),
                    parent_index: Some(1),
                    properties: serde_json::Map::from_iter([(
                        "Source".into(),
                        json!("return 'keep'\n"),
                    )]),
                    ..Default::default()
                },
            ],
            HashMap::new(),
        )
        .unwrap();
        let store_gate = Mutex::new(());
        import_service_state_with_sourcemap_virtual(
            state,
            &stage.import_project_root,
            &stage_src,
            Some(&fixture.root),
            "ReplicatedStorage",
            (&store_gate).into(),
            Some(&vs),
        )
        .unwrap();
        stage.publish(&fixture.root, false).unwrap();
        assert!(service_dir.join("Keep.luau").is_file());
        assert!(
            !service_dir.join("Deleted.luau").exists(),
            "R4: source root '.' must delete files removed in Studio instead of putting them back"
        );

        let mut case_fixture = Fixture::new();
        drop(case_fixture.stage.take());
        let case_dir = case_fixture.root.join("src/ReplicatedStorage");
        fs::create_dir_all(&case_dir).unwrap();
        fs::write(case_dir.join("foo.luau"), "return 1\n").unwrap();
        let stage = ExportProjectStage::create_with_background_copy(
            &case_fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".to_string()],
        )
        .unwrap();
        stage.wait_for_copy().unwrap();
        let vs = stage.virtual_scripts.clone().unwrap();
        let stage_src = stage.import_project_root.join(&stage.import_src_dir);
        let state = build_service_state_from_instances(
            "ReplicatedStorage",
            vec![
                SnapshotInstance {
                    name: "ReplicatedStorage".into(),
                    class_name: "ReplicatedStorage".into(),
                    instance_index: Some(1),
                    ..Default::default()
                },
                SnapshotInstance {
                    name: "Foo".into(),
                    class_name: "ModuleScript".into(),
                    instance_index: Some(2),
                    parent_index: Some(1),
                    properties: serde_json::Map::from_iter([(
                        "Source".into(),
                        json!("return 1\n"),
                    )]),
                    ..Default::default()
                },
            ],
            HashMap::new(),
        )
        .unwrap();
        let store_gate = Mutex::new(());
        import_service_state_with_sourcemap_virtual(
            state,
            &stage.import_project_root,
            &stage_src,
            Some(&case_fixture.root),
            "ReplicatedStorage",
            (&store_gate).into(),
            Some(&vs),
        )
        .unwrap();
        let published = stage.publish(&case_fixture.root, false).unwrap();
        assert!(
            case_dir.join("foo.luau").is_file() || case_dir.join("Foo.luau").is_file(),
            "R4: case-only script difference must not delete the file during publish"
        );
        assert!(
            !published
                .changed_roots
                .iter()
                .any(|p| p.ends_with("foo.luau") || p.ends_with("Foo.luau")),
            "R4: unchanged case-only match on case-insensitive FS must not emit add+delete"
        );
    }

    #[test]
    fn a_sourcemap_that_somebody_writes_meanwhile_holds_no_pull_back() {
        let mut fixture = Fixture::new();
        let stage = fixture.stage.take().unwrap();
        let map = fixture.root.join("sourcemap.json");
        let mut wrote = false;
        let _hook = hook_publication_steps(Box::new(move |step: &PublicationStep| {
            if *step == PublicationStep::BeforeConcurrencyCheck && !wrote {
                wrote = true;
                fs::write(&map, "{\"name\":\"Elsewhere\"}").unwrap();
            }
        }));
        stage.publish(&fixture.root, false).unwrap();
        let source = fs::read_to_string(fixture.root.join(SOURCE)).unwrap();
        assert_eq!(source, "return 'captured'\n");
    }

    #[test]
    fn publish_runs_second_concurrency_scan_before_swap_even_without_aligned_entries() {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let service_dir = fixture.root.join("src/ReplicatedStorage");
        fs::create_dir_all(&service_dir).unwrap();
        let script_path = service_dir.join("Race.luau");
        let fixed_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::write(&script_path, "return 'before1'\n").unwrap();
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&script_path)
            .unwrap();
        f.set_modified(fixed_time).unwrap();
        drop(f);

        let stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".to_string()],
        )
        .unwrap();
        fs::write(
            stage.project_root.join("src/ReplicatedStorage/Race.luau"),
            "return 'staged!'\n",
        )
        .unwrap();

        let race_path = script_path.clone();
        let mut injected = false;
        let _hook = hook_publication_steps(Box::new(move |step: &PublicationStep| {
            if *step == PublicationStep::BeforeConcurrencyCheck && !injected {
                injected = true;
                fs::write(&race_path, "return 'before2'\n").unwrap();
                let f = fs::OpenOptions::new().write(true).open(&race_path).unwrap();
                f.set_modified(fixed_time).unwrap();
                drop(f);
            }
        }));
        let Err(err) = stage.publish(&fixture.root, false) else {
            panic!(
                "#8: same-size same-mtime edit right before second scan must make publish refuse"
            );
        };
        assert!(
            err.downcast_ref::<ProjectFilesChanged>().is_some()
                || format!("{err:#}").contains("changed"),
            "#8: unexpected error: {err:#}"
        );
        assert_eq!(
            fs::read_to_string(&script_path).unwrap(),
            "return 'before2'\n",
            "#8: user's concurrent edit must remain intact on disk"
        );
    }

    #[test]
    fn selective_background_stage_guards_links_adapters_and_covering_parent_clones() -> Result<()> {
        let services = vec!["Workspace".to_string(), "ReplicatedStorage".to_string()];
        let captured = vec!["Workspace".to_string()];

        let make_project = |name: &str| -> Result<PathBuf> {
            use crate::tests::support::{settings_document, settings_instance};
            let root = crate::tests::support::temp_dir(name);
            let ws = root.join("src/Workspace");
            let rs = root.join("src/ReplicatedStorage");
            fs::create_dir_all(&ws)?;
            fs::create_dir_all(&rs)?;
            fs::write(ws.join("Keep.luau"), "return 'ws'\n")?;
            fs::write(ws.join("notes.txt"), "mine")?;
            settings_document(vec![settings_instance(
                "ws",
                "Workspace",
                "Workspace",
                None,
            )])
            .write_file(&ws.join(crate::system::files::SERVICE_SETTINGS_FILE_NAME))?;
            fs::write(rs.join("Other.luau"), "return 'rs'\n")?;
            Ok(root)
        };

        let plain = make_project("selective-stage-plain")?;
        let _clean_plain = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&plain);
        });
        let stage = ExportProjectStage::create_selective_background(
            &plain,
            Path::new("src"),
            &services,
            &captured,
            None,
        )?;
        stage.wait_for_copy()?;
        assert!(!stage.holds_project_files);
        assert!(
            !stage.project_root.join("src/Workspace/Keep.luau").exists(),
            "plain layout skips copying scripts into captured service dirs"
        );
        assert!(stage.project_root.join("src/Workspace/notes.txt").exists());
        assert!(
            stage
                .project_root
                .join("src/ReplicatedStorage/Other.luau")
                .exists()
        );

        let linked = make_project("selective-stage-link")?;
        let _clean_linked = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&linked);
        });
        fs::write(linked.join("renium-link.json"), b"{}")?;
        let stage = ExportProjectStage::create_selective_background(
            &linked,
            Path::new("src"),
            &services,
            &captured,
            None,
        )?;
        stage.wait_for_copy()?;
        assert!(stage.holds_project_files);
        assert_eq!(
            fs::read_to_string(stage.project_root.join("src/Workspace/Keep.luau"))?,
            "return 'ws'\n"
        );

        let adapted = make_project("selective-stage-adapter")?;
        let _clean_adapted = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&adapted);
        });
        fs::write(adapted.join("table.csv"), "Key,en\nHello,World\n")?;
        let mut adapted_project = serde_json::to_value(config::ReniumProject::default())?;
        adapted_project["sourceRoot"] = json!("src");
        adapted_project["adapters"] = json!([{
            "source": "table.csv",
            "target": "Workspace.Table",
        }]);
        fs::write(
            adapted.join("renium.project.jsonc"),
            serde_json::to_vec(&adapted_project)?,
        )?;
        let stage = ExportProjectStage::create_selective_background(
            &adapted,
            Path::new("src"),
            &services,
            &captured,
            None,
        )?;
        stage.wait_for_copy()?;
        assert!(stage.holds_project_files);
        assert_eq!(
            fs::read_to_string(stage.project_root.join("src/Workspace/Keep.luau"))?,
            "return 'ws'\n"
        );

        let covering = make_project("selective-stage-covering")?;
        let _clean_covering = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&covering);
        });
        let mut covering_project = serde_json::to_value(config::ReniumProject::default())?;
        covering_project["sourceRoot"] = json!("implicit-src");
        covering_project["tree"] = json!({
            "Workspace": { "$path": "src/Workspace" },
            "ReplicatedStorage": { "$path": "src/ReplicatedStorage" },
        });
        fs::write(
            covering.join("renium.project.jsonc"),
            serde_json::to_vec(&covering_project)?,
        )?;
        let stage = ExportProjectStage::create_selective_background(
            &covering,
            Path::new("src"),
            &services,
            &captured,
            None,
        )?;
        stage.wait_for_copy()?;
        assert!(stage.holds_project_files);
        assert_eq!(
            fs::read_to_string(stage.project_root.join("src/Workspace/Keep.luau"))?,
            "return 'ws'\n"
        );

        Ok(())
    }

    #[test]
    fn background_stage_copy_does_not_block_concurrent_writer() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let service_dir = fixture.root.join("src/ServerStorage");
        fs::create_dir_all(&service_dir).unwrap();
        let store_path = crate::system::files::service_settings_path(&service_dir);
        fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        let payload = vec![0x5Au8; 8 * 1024 * 1024];
        fs::write(&store_path, &payload).unwrap();
        let rel_store = store_path
            .strip_prefix(&fixture.root)
            .unwrap()
            .to_path_buf();

        let stage = ExportProjectStage::create_with_background_copy(
            &fixture.root,
            Path::new("src"),
            &["ServerStorage".to_string()],
        )
        .unwrap();
        let gate = stage
            .copy_gate()
            .expect("background stage copy must run asynchronously");
        let done = Arc::new(AtomicBool::new(false));
        let done_signal = Arc::clone(&done);
        let waiter = std::thread::spawn(move || {
            let outcome = gate();
            done_signal.store(true, Ordering::Release);
            outcome
        });
        while !done.load(Ordering::Acquire) {
            fs::OpenOptions::new()
                .write(true)
                .open(&store_path)
                .expect("background stage copy must not reject concurrent writers");
        }
        waiter.join().unwrap().unwrap();
        let staged = stage.project_root.join(&rel_store);
        assert_eq!(fs::read(&staged).unwrap(), payload);
        assert_eq!(
            fs::metadata(&staged).unwrap().modified().unwrap(),
            fs::metadata(&store_path).unwrap().modified().unwrap()
        );
    }

    fn unsynced(path: &Path) -> PullGuard {
        let unsynced = path.to_path_buf();
        PullGuard::new(move |path, _| path != unsynced)
    }

    #[test]
    fn a_pull_deletes_and_replaces_only_files_that_were_synced() {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let service = PathBuf::from("src/ReplicatedStorage");
        let unpushed = service.join("Unpushed.client.luau");
        let nested = service.join("NewFolder/Child.luau");
        let notes = service.join("Notes.txt");
        let differs = service.join("Differs.luau");
        let reshaped = service.join("Reshaped.luau");
        let gone = service.join("Gone.luau");
        let write = |root: &Path, path: &Path, text: &str| {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), text).unwrap();
        };
        let mine = [&unpushed, &nested, &notes, &differs, &reshaped];
        for path in mine {
            write(&fixture.root, path, "return 'local'\n");
        }
        write(&fixture.root, &gone, "return 'original'\n");
        let mut stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        for path in [&unpushed, &nested, &notes, &reshaped, &gone] {
            fs::remove_file(stage.project_root.join(path)).unwrap();
        }
        fs::remove_dir(stage.project_root.join(service.join("NewFolder"))).unwrap();
        let studio = [PathBuf::from(SOURCE), service.join("StudioOnly.luau")];
        let studio_reshaped = service.join("Reshaped/init.luau");
        for path in studio.iter().chain([&differs, &studio_reshaped]) {
            write(&stage.project_root, path, "return 'studio'\n");
        }
        let synced = sha256_hex(b"return 'original'\n");
        let files = SyncedFiles {
            path: PathBuf::new(),
            hashes: Arc::new(
                [
                    (PathBuf::from(SOURCE), synced.clone()),
                    (gone.clone(), synced),
                ]
                .into(),
            ),
            ..Default::default()
        };
        stage.pull_guard = Some(files.guard());
        let published = stage.publish(&fixture.root, false).unwrap();
        for path in mine {
            assert_eq!(
                fs::read_to_string(fixture.root.join(path)).unwrap(),
                "return 'local'\n",
                "{}",
                path.display()
            );
        }
        assert_eq!(
            published.preserved,
            [&differs, &nested, &notes, &reshaped, &unpushed].map(Clone::clone)
        );
        assert_eq!(published.conflicts, [differs, reshaped]);
        assert!(!fixture.root.join(studio_reshaped).exists());
        for path in &studio {
            assert_eq!(
                fs::read_to_string(fixture.root.join(path)).unwrap(),
                "return 'studio'\n"
            );
        }
        assert!(!fixture.root.join(&gone).exists());
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let lost = SyncedFiles {
            path: PathBuf::new(),
            hashes: Arc::new([(store.clone(), sha256_hex(b"store"))].into()),
            ..Default::default()
        };
        let incoming = [(store.clone(), file_publish_state(b"store"))].into();
        for (guard, left) in [
            (lost.guard(), vec![]),
            (lost.guard().of_live_sync(PathBuf::new()), vec![store]),
        ] {
            assert_eq!(guard.changes(&PathMap::new(), &incoming).0, left);
        }
        assert!(published.changed_roots.contains(&gone));
        assert!(published.expected[&gone].is_none());
    }

    #[test]
    fn a_pulled_store_conflicts_only_over_edits_studio_lacks() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        type Rows<'a> = &'a [(&'a str, &'a str, u8)];
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let document = |parts: &[(&str, &str, u8)]| {
            let service = "ReplicatedStorage";
            let root = parts.first().map_or("root", |part| part.0);
            let mut instances = vec![settings_instance(root.repeat(2), service, service, None)];
            instances.extend(parts.iter().map(|(id, name, value)| {
                let mut part = settings_instance(*id, *name, "Folder", Some(0));
                part.attributes.insert("Value".into(), json!(value));
                part
            }));
            settings_document(instances)
        };
        let shared = ("a", "Shared", 0);
        let mine = ("b", "Mine", 0);
        let (theirs, sent) = (("s1", "Theirs", 0), ("s2", "Mine", 0));
        // The files' and Studio's rows, whether files are kept and conflict,
        // and the values of the files afterwards.
        type Case<'a> = (bool, Rows<'a>, Rows<'a>, bool, bool, &'a [(&'a str, u8)]);
        let cases: [Case; 10] = [
            // Studio opened an older save, whose instances got other ids.
            (
                true,
                &[("f1", "Shared", 1), ("f2", "Mine", 0)],
                &[("s1", "Shared", 2), ("s2", "Theirs", 0)],
                true,
                true,
                &[("Mine", 0), ("Shared", 1), ("Theirs", 0)],
            ),
            (
                true,
                &[shared, mine],
                &[shared, sent, theirs],
                false,
                false,
                &[("Mine", 0), ("Shared", 0), ("Theirs", 0)],
            ),
            (
                true,
                &[shared, mine],
                &[shared],
                true,
                false,
                &[("Mine", 0), ("Shared", 0)],
            ),
            (
                true,
                &[shared, mine],
                &[shared, theirs],
                true,
                false,
                &[("Mine", 0), ("Shared", 0), ("Theirs", 0)],
            ),
            (
                true,
                &[("a", "Shared", 1)],
                &[("a", "Shared", 2), theirs],
                true,
                true,
                &[("Shared", 1), ("Theirs", 0)],
            ),
            (
                true,
                &[shared, ("b", "Mine", 1)],
                &[shared, ("s2", "Mine", 2), theirs],
                true,
                true,
                &[("Mine", 1), ("Shared", 0), ("Theirs", 0)],
            ),
            (true, &[], &[("a", "Shared", 2)], true, true, &[]),
            (
                false,
                &[shared],
                &[shared, theirs],
                false,
                false,
                &[("Shared", 0), ("Theirs", 0)],
            ),
            (
                false,
                &[shared, mine],
                &[shared],
                true,
                false,
                &[("Mine", 0), ("Shared", 0)],
            ),
            (
                false,
                &[shared, mine],
                &[shared, theirs],
                true,
                false,
                &[("Mine", 0), ("Shared", 0), ("Theirs", 0)],
            ),
        ];
        for (synced, local, studio, kept, conflict, left) in cases {
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            fs::create_dir_all(fixture.root.join("instances"))?;
            document(&[shared]).write_file(&fixture.root.join(&store))?;
            let state = fixture.root.join(".renium/reconcile/pair.pull.rmp");
            let none = SyncedFiles {
                path: state.clone(),
                ..Default::default()
            };
            if synced {
                let scopes = [store.clone(), PathBuf::from(SOURCE)];
                none.clone().remember(
                    &scopes,
                    &[],
                    &collect_publish_hashes(&fixture.root, &scopes)?,
                    SettledFiles::new(),
                )?;
            } else {
                let torn = [0x81];
                crate::system::files::atomic_write_file(&state, &torn)?;
            }
            let mut files = SyncedFiles::read(state.clone())?.unwrap_or(none);
            document(local).write_file(&fixture.root.join(&store))?;
            for pull in 1..=2 {
                let mut stage = ExportProjectStage::create(
                    &fixture.root,
                    Path::new("src"),
                    &["ReplicatedStorage".into()],
                )?;
                document(studio).write_file(&stage.project_root.join(&store))?;
                stage.pull_guard = Some(files.guard());
                let mut published = stage.publish(&fixture.root, false)?;
                let case = format!("{synced} {local:?} {studio:?} {pull}");
                assert_taken_as_remembered(&mut published, &case);
                assert_eq!(published.preserved.contains(&store), kept, "{case}");
                assert_eq!(published.conflicts.contains(&store), conflict, "{case}");
                let held = SettingsBytecode::read_file(&fixture.root.join(&store))?;
                let values = held.instances[1..].iter();
                let mut values = values
                    .map(|part| (part.name.as_str(), part.attributes["Value"].clone()))
                    .collect::<Vec<_>>();
                values.sort_by_key(|(name, _)| *name);
                let left = left.iter().map(|(name, value)| (*name, json!(value)));
                assert_eq!(values, left.collect::<Vec<_>>(), "{case}");
                files.remember(
                    &published.publish_paths,
                    &[&published.preserved[..], &published.gone].concat(),
                    &published.settled,
                    published.both.clone(),
                )?;
                files = SyncedFiles::read(state.clone())?.unwrap();
            }
        }
        Ok(())
    }

    /// Studio gives the instances of a place that was not saved another
    /// `UniqueId` each time it opens it.
    #[test]
    fn a_store_that_only_studio_told_apart_holds_no_local_work() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let document = |id: u8| {
            let service = "ReplicatedStorage";
            let mut part = settings_instance("a", "Part", "Folder", Some(0));
            let id = format!("695fa8e6058214380b3dbc9a000000{id:02x}");
            let id = json!({ "_type": "UniqueId", "value": id });
            part.properties.insert("UniqueId".into(), id);
            settings_document(vec![settings_instance("r", service, service, None), part])
        };
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let path = fixture.root.join(&store);
        fs::create_dir_all(fixture.root.join("instances"))?;
        document(1).write_file(&path)?;
        let state = fixture.root.join(".renium/reconcile/pair.pull.rmp");
        let scopes = [store.clone(), PathBuf::from(SOURCE)];
        let mut files = SyncedFiles {
            path: state.clone(),
            ..Default::default()
        }
        .remember(
            &scopes,
            &[],
            &collect_publish_hashes(&fixture.root, &scopes)?,
            SettledFiles::new(),
        )?;
        document(2).write_file(&path)?;
        for pull in 1..=2 {
            let mut stage = ExportProjectStage::create(
                &fixture.root,
                Path::new("src"),
                &["ReplicatedStorage".into()],
            )?;
            document(3).write_file(&stage.project_root.join(&store))?;
            stage.pull_guard = Some(files.guard());
            let published = stage.publish(&fixture.root, false)?;
            assert!(published.preserved.is_empty(), "{pull}");
            files = files.remember(
                &published.publish_paths,
                &[],
                &published.settled,
                published.both.clone(),
            )?;
        }
        let studio = fixture.root.join("studio.renium");
        document(3).write_file(&studio)?;
        assert_eq!(fs::read(&path)?, fs::read(studio)?);
        Ok(())
    }

    /// Live Sync takes for synced what the pull remembers both sides hold,
    /// also of a file with work that Studio does not have.
    fn assert_taken_as_remembered(published: &mut PublishedProjectChanges, case: &str) {
        let (paths, taken, _) = published.take_pulled();
        let paths = ScopeSet::new(&paths);
        if published.preserved.is_empty() {
            return;
        }
        for (path, both) in &published.both {
            let entry = taken.entries.get(path).map(entry_publish_state);
            let kept = published.preserved.contains(path);
            assert!(!kept || paths.contains(path), "{case}: {}", path.display());
            if paths.contains(path) {
                let taken = publish_digest(entry.as_ref());
                assert_eq!(taken, both.as_deref(), "{case}: {}", path.display());
            }
        }
    }

    /// Git gave the file of a script the other form, and then its folder moved.
    #[test]
    fn a_pull_leaves_a_moved_script_the_one_file_it_has() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let document = |folder: &str, value: u8| {
            let service = "ReplicatedStorage";
            let mut instances = vec![
                settings_instance("root", service, service, None),
                settings_instance("a", folder, "Folder", Some(0)),
                settings_instance("b", "Main", "ModuleScript", Some(1)),
                settings_instance("c", "Below", "Folder", Some(2)),
            ];
            instances[3].attributes.insert("Value".into(), json!(value));
            settings_document(instances)
        };
        for removed in [false, true] {
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            let project = fixture.root.join("renium.project.jsonc");
            let _selection = crate::app::context::select_automation_for_thread(None, project, None);
            fs::remove_file(fixture.root.join(SOURCE))?;
            let folder = Path::new("src/ReplicatedStorage");
            let source = fixture.root.join(folder);
            let [synced, moved, second] =
                ["Old/Main/init.luau", "New/Main.luau", "New/Main"].map(|path| source.join(path));
            fs::create_dir_all(fixture.root.join("instances"))?;
            document("Old", 0).write_file(&fixture.root.join(&store))?;
            crate::system::files::atomic_write_file(&synced, b"return 1")?;
            let state = fixture.root.join(".renium/reconcile/pair.pull.rmp");
            let scopes = [store.clone(), folder.into()];
            SyncedFiles {
                path: state.clone(),
                ..Default::default()
            }
            .remember(
                &scopes,
                &[],
                &collect_publish_hashes(&fixture.root, &scopes)?,
                SettledFiles::new(),
            )?;
            document("New", 0).write_file(&fixture.root.join(&store))?;
            fs::remove_dir_all(source.join("Old"))?;
            crate::system::files::atomic_write_file(&moved, b"return 2")?;
            let mut stage = ExportProjectStage::create(
                &fixture.root,
                Path::new("src"),
                &["ReplicatedStorage".into()],
            )?;
            let mut studio = document("Old", 1);
            if removed {
                studio.instances.truncate(1);
            } else {
                let script = stage.project_root.join(folder).join("Old/Main/init.luau");
                crate::system::files::atomic_write_file(&script, b"return 1")?;
            }
            studio.write_file(&stage.project_root.join(&store))?;
            stage.pull_guard = Some(SyncedFiles::read(state)?.unwrap().guard());
            let published = stage.publish(&fixture.root, false)?;
            assert_eq!(fs::read(&moved)?, b"return 2");
            assert!(!second.exists() && !source.join("Old").exists());
            assert!(
                !published
                    .preserved
                    .iter()
                    .any(|path| path.ends_with("New/Main/init.luau"))
            );
            let files = SettingsBytecode::read_file(&fixture.root.join(&store))?;
            assert_eq!(files.instances[1].name, "New");
            if removed {
                let script = folder.join("New/Main.luau");
                assert_eq!(published.conflicts, [store.clone(), script]);
            } else {
                assert!(published.conflicts.is_empty(), "{:?}", published.conflicts);
                assert_eq!(files.instances[3].attributes["Value"], json!(1));
            }
        }
        Ok(())
    }

    #[test]
    fn a_pull_with_conflicts_remembers_two_scripts_of_one_id() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        fs::remove_file(fixture.root.join(SOURCE))?;
        let project = fixture.root.join("renium.project.jsonc");
        let _selection = crate::app::context::select_automation_for_thread(None, project, None);
        let services = ["ReplicatedStorage", "ServerStorage"];
        let paths = |script: &str| {
            services.map(|service| {
                ["instances/{}.renium", script]
                    .map(|path| PathBuf::from(path.replace("{}", service)))
            })
        };
        let write = |root: &Path, name: &str, text: &str| -> Result<()> {
            let script = format!("src/{{}}/{name}.luau");
            for (service, [store, script]) in services.into_iter().zip(paths(&script)) {
                fs::create_dir_all(root.join("instances"))?;
                settings_document(vec![
                    settings_instance("root", service, service, None),
                    settings_instance("one", name, "ModuleScript", Some(0)),
                ])
                .write_file(&root.join(store))?;
                let script = root.join(script);
                let _ = fs::remove_dir_all(script.with_file_name(""));
                crate::system::files::atomic_write_file(&script, text.as_bytes())?;
            }
            Ok(())
        };
        write(&fixture.root, "Main", "return 1")?;
        let scopes = paths("src/{}").concat();
        let held = collect_publish_hashes(&fixture.root, &scopes)?;
        let last_sync = SyncedFiles {
            path: fixture.root.join(".renium/reconcile/pair.pull.rmp"),
            ..Default::default()
        };
        let last_sync = last_sync.remember(&scopes, &[], &held, SettledFiles::new())?;
        write(&fixture.root, "Main", "return 2")?;
        let mut stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &services.map(String::from),
        )?;
        write(&stage.project_root, "Renamed", "return 3")?;
        stage.pull_guard = Some(last_sync.guard());
        let published = stage.publish(&fixture.root, false)?;
        let moved = paths("src/{}/Renamed.luau");
        for ([_, was], [_, is]) in paths("src/{}/Main.luau").iter().zip(&moved) {
            assert_eq!(fs::read(fixture.root.join(is))?, b"return 2");
            let settled = published.both.get(is).and_then(Option::as_deref);
            assert_eq!(settled, publish_digest(held.get(was)), "{is:?}");
        }
        Ok(())
    }

    /// Studio left the store with the reference alone, so the pull has only the
    /// other one.
    #[test]
    fn a_pull_beside_unsent_moves_renames_a_target_in_a_store_it_does_not_have() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let root = &fixture.root;
        let [here, there] = ["ReplicatedStorage", "ServerStorage"];
        let [pulled, beside] =
            [here, there].map(|service| PathBuf::from(format!("instances/{service}.renium")));
        let document = |target: &str, box_is_in: usize| {
            settings_document(vec![
                settings_instance("root", here, here, None),
                settings_instance("thing", target, "Folder", Some(0)),
                settings_instance("rest", "Rest", "Folder", Some(0)),
                settings_instance("box", "Box", "Folder", Some(box_is_in)),
            ])
        };
        fs::create_dir_all(root.join("instances"))?;
        document("Thing", 0).write_file(&root.join(&pulled))?;
        let mut refer = settings_instance("refer", "Refer", "ObjectValue", Some(0));
        let target = json!({
            "_type": "Ref", "settingsId": "thing",
            "pathSegments": [here, "Thing"], "pathOrdinals": [1, 1],
        });
        refer.properties.insert("Value".into(), target);
        settings_document(vec![settings_instance("root2", there, there, None), refer])
            .write_file(&root.join(&beside))?;
        let scopes = [pulled.clone(), beside.clone()];
        let last_sync = SyncedFiles {
            path: root.join(".renium/reconcile/pair.pull.rmp"),
            ..Default::default()
        };
        let held = collect_publish_hashes(root, &scopes)?;
        let last_sync = last_sync.remember(&scopes, &[], &held, SettledFiles::new())?;
        document("Thing", 2).write_file(&root.join(&pulled))?;
        let mut stage = ExportProjectStage::create(root, Path::new("src"), &[here.into()])?;
        document("Named", 0).write_file(&stage.project_root.join(&pulled))?;
        stage.pull_guard = Some(last_sync.guard().beside_moves(true));
        let published = stage.publish(root, false)?;
        assert!(published.conflicts.is_empty(), "{:?}", published.conflicts);
        let files = SettingsBytecode::read_file(&root.join(&pulled))?;
        let row = |name| files.instances.iter().find(|row| row.name == name);
        assert!(row("Named").is_some());
        assert_eq!(row("Box").and_then(|row| row.parent_index), Some(2));
        let files = SettingsBytecode::read_file(&root.join(&beside))?;
        let value = &files.instances[1].properties["Value"];
        assert_eq!(value["pathSegments"], json!([here, "Named"]));
        Ok(())
    }

    #[test]
    fn a_pull_replaces_a_store_only_a_push_had_changed() -> Result<()> {
        use crate::editor::sync::settings_file_hash;
        use crate::tests::support::{settings_document, settings_instance};
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let document = |names: &[&str]| {
            let service = "ReplicatedStorage";
            let mut instances = vec![settings_instance("root", service, service, None)];
            instances.extend(
                names
                    .iter()
                    .map(|name| settings_instance(*name, *name, "Folder", Some(0))),
            );
            settings_document(instances)
        };
        let cases: [(&[&str], &[&str], bool); 2] = [
            (&["Shared"], &["Shared", "Pushed"], false),
            (&["Shared", "Mine"], &["Shared", "Mine", "Pushed"], true),
        ];
        for (local, pushed, kept) in cases {
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            let file = fixture.root.join(&store);
            fs::create_dir_all(fixture.root.join("instances"))?;
            document(&["Shared"]).write_file(&file)?;
            let state = fixture.root.join(".renium/reconcile/pair.pull.rmp");
            let scopes = [store.clone(), PathBuf::from(SOURCE)];
            SyncedFiles {
                path: state.clone(),
                ..Default::default()
            }
            .remember(
                &scopes,
                &[],
                &collect_publish_hashes(&fixture.root, &scopes)?,
                SettledFiles::new(),
            )?;
            document(local).write_file(&file)?;
            let before = settings_file_hash(&file)?;
            document(pushed).write_file(&file)?;
            let written = StoreWrite {
                path: file.clone(),
                before,
                after: settings_file_hash(&file)?,
            };
            let synced = SyncedFiles::read(state.clone())?.unwrap();
            let mut settled = SettledFiles::new();
            synced.wrote(&fixture.root, &[written], &mut settled);
            synced.advance(&[], &[], std::iter::empty(), settled)?;
            let mut stage = ExportProjectStage::create(
                &fixture.root,
                Path::new("src"),
                &["ReplicatedStorage".into()],
            )?;
            document(&["Shared", "Theirs"]).write_file(&stage.project_root.join(&store))?;
            stage.pull_guard = Some(SyncedFiles::read(state)?.unwrap().guard());
            let published = stage.publish(&fixture.root, false)?;
            assert_eq!(published.preserved.contains(&store), kept, "{local:?}");
            assert!(published.conflicts.is_empty(), "{local:?}");
        }
        Ok(())
    }

    #[test]
    fn swapping_a_service_cannot_restore_a_kept_deletion() -> Result<()> {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let service = PathBuf::from("src/ReplicatedFirst");
        let deleted = service.join("Intro.client.luau");
        let added = service.join("Loading.client.luau");
        fs::create_dir_all(fixture.root.join(&service))?;
        let mut stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedFirst".into()],
        )?;
        fs::create_dir_all(stage.project_root.join(&service))?;
        for path in [&deleted, &added] {
            fs::write(stage.project_root.join(path), "return true")?;
        }
        stage.pull_guard = Some(unsynced(&deleted));
        let published = stage.publish(&fixture.root, false)?;
        assert_eq!(published.preserved, std::slice::from_ref(&deleted));
        assert!(!fixture.root.join(&deleted).exists());
        assert!(fixture.root.join(&added).exists());
        assert!(!published.expected.contains_key(&deleted));
        Ok(())
    }

    /// Gives the value of the kit the reference as Renium 0.7.6 wrote it, with a
    /// path from the service.
    fn refer_from_the_service(root: &Path) -> Result<()> {
        let store = root.join("instances/ServerScriptService/Kit.renium");
        let written = fs::read(&store)?;
        let mut document = SettingsBytecode::read_file(&store)?;
        let row = |name| (document.instances.iter()).position(|row| row.name == name);
        let (script, value) = (row("Plain"), row("Ref"));
        let script = script.context("The kit has a script")?;
        let value = value.context("The kit has a value")?;
        let reference = json!({
            "_type": "Ref",
            "settingsId": document.instances[script].settings_id,
            "instanceId": "4",
            "pathSegments": ["ServerScriptService", "Kit", "Plain"],
            "pathOrdinals": [1, 1, 1],
        });
        (document.instances[value].properties).insert("Value".into(), reference);
        document.write_file(&store)?;
        assert_ne!(fs::read(&store)?, written);
        Ok(())
    }

    fn assert_files_have(root: &Path, expected: &[(&str, Option<&str>)], case: &str) {
        for (path, text) in expected {
            let held = fs::read_to_string(root.join(path)).ok();
            match (text, &held) {
                (Some(text), Some(held)) => {
                    assert!(held.contains(text), "{case}: {path} has {held}")
                }
                _ => assert_eq!(held.as_deref(), *text, "{case}: {path}"),
            }
        }
    }

    /// An edit of the file that makes the script is left aside with what Studio
    /// changed in it until a sync told of that, and is one to send from then on.
    /// Once it is sent, what Studio changes there after that is told again.
    fn edited_once_told(
        root: &Path,
        files: &SyncedFiles,
        capture: &dyn Fn(&SyncedFiles) -> Result<ExportProjectStage>,
    ) -> Result<()> {
        use crate::automation::reconcile::{
            SnapshotEntry, capture_snapshot, sent_aside, told_aside,
        };
        let data = PathBuf::from("src/kit/Data.json");
        let both = |stage: &ExportProjectStage| -> Result<[Option<SnapshotEntry>; 2]> {
            let own = capture_snapshot(root, stage.publish_paths())?;
            let mut studio = capture_snapshot(&stage.project_root, stage.publish_paths())?;
            stage.settle_unheld(&mut studio, Some(&own))?;
            Ok([&own, &studio].map(|side| side.entries.get(&data).cloned()))
        };
        let holds = |text: &str| Some(SnapshotEntry::File(text.into()));
        assert!(both(&capture(files)?)? == [holds("[1]"), holds("[1]")]);
        fs::write(root.join(&data), "[2]")?;
        let untold = capture(files)?;
        assert!(both(&untold)? == [holds("[2]"), holds("[2]")]);
        for text in ["[2]", "[3]"] {
            told_aside(&files.path, root, &untold.unheld())?;
            fs::write(root.join(&data), text)?;
            let stage = capture(files)?;
            let sent = text == "[3]";
            assert_eq!(stage.unheld().is_empty(), sent, "{text}");
            assert_eq!(stage.unheld_note().is_none(), sent, "{text}");
            let studio = if sent { "[1]" } else { text };
            assert!(both(&stage)? == [holds(text), holds(studio)], "{text}");
            let edited = stage.edited();
            assert_eq!(edited.contains(&data), sent, "{text}");
            sent_aside(&files.path, |path| edited.contains(path))?;
        }
        let scopes = [data.clone()];
        let hashes = collect_publish_hashes(root, &scopes)?;
        let files = (files.clone()).remember(&scopes, &[], &hashes, SettledFiles::new())?;
        fs::write(root.join(&data), "[4]")?;
        let stage = capture(&files)?;
        assert!(!stage.unheld().is_empty());
        assert!(both(&stage)? == [holds("[4]"), holds("[4]")]);
        Ok(())
    }

    /// What a sync went past in the kit, which Studio lacks, is still to be sent
    /// once Studio has it as it was `before`.
    fn edits_wait_for_the_kit(
        root: &Path,
        services: &[String],
        (scopes, files): (&[PathBuf], &SyncedFiles),
        [before, captured]: [&Path; 2],
        capture: &dyn Fn(&SyncedFiles) -> Result<ExportProjectStage>,
    ) -> Result<()> {
        assert_kit_is(&capture(files)?, root, services, false)?;
        assert_kit_is(&capture(&SyncedFiles::default())?, root, services, true)?;
        // Mapped with nothing in it, it is no less new.
        let [kit, aside] = ["src/kit", "kit-aside"].map(|path| root.join(path));
        fs::rename(&kit, &aside)?;
        fs::create_dir(&kit)?;
        assert_kit_is(&capture(&SyncedFiles::default())?, root, services, true)?;
        fs::remove_dir_all(&kit)?;
        fs::rename(aside, kit)?;
        let edited = [
            ("src/kit/Main.luau", Some("return 9\n")),
            ("src/kit/New.luau", Some("return 10\n")),
        ];
        for (path, text) in edited {
            fs::write(root.join(path), text.unwrap())?;
        }
        capture(files)?;
        let hashes = collect_publish_hashes(root, scopes)?;
        let files = (files.clone()).remember(scopes, &[], &hashes, SettledFiles::new())?;
        let without = root.join("without");
        fs::rename(captured, &without)?;
        fs::rename(before, captured)?;
        let back = capture(&files)?.publish(root, false)?;
        assert_eq!(back.preserved, edited.map(|(path, _)| PathBuf::from(path)));
        assert_files_have(root, &edited, "the kit is back");
        let state = files.path.clone();
        let hashes = &back.settled;
        files.remember(&back.publish_paths, &back.preserved, hashes, back.both)?;
        assert!(crate::automation::reconcile::Aside::read(&state)?.is_empty());
        // Files that go over a Studio without the kit bring its store too.
        fs::remove_dir_all(captured)?;
        fs::rename(without, captured)?;
        let stage = capture(&SyncedFiles::read(state)?.unwrap())?;
        let store = Path::new("instances/ServerScriptService/Kit.renium");
        assert!(root.join(store).is_file());
        let paths = stage.publish_paths();
        let mut held = crate::automation::reconcile::capture_snapshot(&stage.project_root, paths)?;
        stage.settle_unheld(&mut held, None)?;
        let kit = |path: &&PathBuf| path.starts_with("src/kit") || *path == store;
        assert_eq!(held.entries.keys().find(kit), None);
        let lacked = stage.lacked_by(&held)?;
        assert_eq!(lacked, [Path::new("src/kit"), store]);
        let given = config::composed_services(root, services, &lacked)?;
        let mut given = given[&services[0]].instances.iter();
        assert!(given.all(|instance| instance.name != "Kit"));
        Ok(())
    }

    /// Whether the kit, which Studio does not have, counts as mapped since the
    /// last sync, or as removed in Studio.
    fn assert_kit_is(
        stage: &ExportProjectStage,
        root: &Path,
        services: &[String],
        new: bool,
    ) -> Result<()> {
        use crate::automation::reconcile::capture_snapshot;
        let own = capture_snapshot(root, stage.publish_paths())?;
        let mut held = capture_snapshot(&stage.project_root, stage.publish_paths())?;
        stage.settle_unheld(&mut held, Some(&own))?;
        let kit = |path: &&PathBuf| path.starts_with("src/kit");
        let kit = own.entries.keys().filter(kit).cloned().collect::<Vec<_>>();
        assert_eq!(kit.iter().any(|path| held.entries.contains_key(path)), !new);
        assert_eq!(kit.iter().all(|path| held.entries.contains_key(path)), !new);
        assert_eq!(stage.unheld_note().is_none(), new);
        let alone = stage.not_sent_yet();
        assert_eq!(alone.contains(&PathBuf::from("src/kit")), new);
        let given = config::composed_services(root, services, &alone)?;
        let mut given = given[&services[0]].instances.iter();
        assert_eq!(given.any(|instance| instance.name == "Kit"), !new);
        Ok(())
    }

    /// Whether what Studio has at another name than the kit's counts only for
    /// files that go over Studio.
    fn assert_goes_with_the_files(
        capture: &dyn Fn(UnkeptValues) -> Result<ExportProjectStage>,
    ) -> Result<()> {
        for (unkept, taken) in [
            (UnkeptValues::Changed, false),
            (UnkeptValues::Replaced, true),
        ] {
            let store = "instances/ServerScriptService.renium";
            let store = SettingsBytecode::read_file(&capture(unkept)?.project_root.join(store))?;
            let mut held = store.instances.iter();
            assert_eq!(held.any(|row| row.name == "Old"), taken);
        }
        Ok(())
    }

    fn assert_metadata_gives_nothing(stage: &ExportProjectStage) -> Result<()> {
        let side = fs::read(stage.project_root.join("src/kit/Plain.meta.json"))?;
        assert_eq!(side, b"{}");
        // What a metadata file gave a script that is gone is no change
        // of Studio.
        let store = "instances/ServerScriptService/Kit.renium";
        let store = SettingsBytecode::read_file(&stage.project_root.join(store))?;
        for script in ["Main", "init.story"] {
            let held = store.instances.iter().find(|row| row.name == script);
            assert!(held.unwrap().attributes.is_empty(), "{script}");
        }
        Ok(())
    }

    /// A push that `sent` files names nothing that the filters of the project
    /// leave to Studio among the `count` values that differ there.
    fn assert_filters_leave_unnamed(
        root: &Path,
        sent: &[PathBuf],
        count: usize,
        capture: impl FnOnce() -> Result<ExportProjectStage>,
    ) -> Result<()> {
        let held = fs::read_to_string(root.join("renium.project.jsonc"))?;
        let filters = r#"{"filters": [
            {"direction": "files-to-studio", "property": "Range"},
            {"direction": "files-to-studio", "attribute": "Speed"}
        ], "#;
        let filtered = held.replacen('{', filters, 1);
        fs::write(root.join("renium.project.jsonc"), filtered)?;
        let left = capture()?;
        let left = left.found_unkept(&sent.iter().cloned().collect());
        let named = (left.iter().filter(|found| found.is_named())).map(Unkept::label);
        assert_eq!(
            named.collect::<Vec<_>>(),
            [
                "ServerScriptService.Range (Studio holds 2.0)",
                "ServerScriptService.Kit.Note.Value (Studio holds \"new\")",
            ]
        );
        assert_eq!(left.len(), count);
        fs::write(root.join("renium.project.jsonc"), held)?;
        Ok(())
    }

    /// A pull of a project whose files describe instances, each row with what
    /// Studio changed and what the files did since the last sync.
    #[test]
    fn a_pull_writes_studios_values_into_the_files_that_give_them() -> Result<()> {
        use crate::tests::support::settings_instance;
        type Files<'a> = &'a [(&'a str, Option<&'a str>)];
        type Studio = fn(&mut SettingsBytecode, &Path);
        const PROJECT: &str = r#"{
  "schemaVersion": 1,
  "globIgnorePaths": ["**/*.spec.luau"],
  // The game
  "tree": {
    "ServerScriptService": {
      "$attributes": { "Range": 1 }, // meters
      "Kit": { "$path": "src/kit" }
    }
  },
  "adapters": [{ "generated": true, "source": "data/rate.json", "target": "ServerScriptService.Rate" }],
  "syncRules": [
    { "pattern": "**/*.json", "suffix": ".json", "use": "json" },
    { "pattern": "**/*.txt", "suffix": ".txt", "use": "txt" },
    { "pattern": "**/*.model.json", "suffix": ".model.json", "use": "model-json" }
  ]
}
"#;
        const META: &str = "{\n  // How fast\n  \"attributes\": { \"Speed\": 1 }\n}\n";
        const MODEL: &str = r#"{ "className": "Folder", "children": [
  { "name": "Lamp", "className": "PointLight", "properties": { "Range": 8 } }
] }
"#;
        let edited = PROJECT.replace("\"Range\": 1", "\"Reach\": 5");
        let beside = PROJECT.replace("\"Range\": 1", "\"Range\": 1, \"Reach\": 5");
        let more = PROJECT.replace("\"Kit\"", "\"New\": { \"$path\": \"src/new\" }, \"Kit\"");
        let rows: &[(&str, Studio, Files, Files, Option<&str>)] = &[
            ("nothing", |_, _| {}, &[], &[], None),
            (
                "values",
                |studio, _| {
                    for instance in &mut studio.instances {
                        match instance.name.as_str() {
                            "ServerScriptService" => {
                                instance.attributes.insert("Range".into(), json!(2.0));
                            }
                            "Kit" => {
                                instance.attributes.insert("Speed".into(), json!(3.0));
                            }
                            "Note" => {
                                instance.properties.insert("Value".into(), json!("new"));
                            }
                            "Lamp" => {
                                instance.properties.insert("Range".into(), json!(12.0));
                            }
                            _ => {}
                        }
                    }
                },
                &[],
                &[
                    ("renium.project.jsonc", Some("\"Range\": 2 }, // meters")),
                    (
                        "src/kit/init.meta.json",
                        Some("// How fast\n  \"attributes\": { \"Speed\": 3 }"),
                    ),
                    ("src/kit/Note.txt", Some("new")),
                    (
                        "src/kit/Lights.model.json",
                        Some("\"properties\": { \"Range\": 12 }"),
                    ),
                ],
                None,
            ),
            (
                "copied in Studio",
                |studio, folder| {
                    for name in ["Kit", "Note", "Rate"] {
                        let mut held = studio.instances.iter_mut();
                        let first = held.find(|instance| instance.name == name).unwrap();
                        let mut copy = first.clone();
                        copy.settings_id = format!("copy of {name}");
                        if name == "Note" {
                            first.properties.insert("Value".into(), json!("new"));
                        }
                        studio.instances.push(copy);
                    }
                    fs::copy(folder.join("Rate.luau"), folder.join("Rate_2.luau")).unwrap();
                },
                &[],
                &[("src/kit/Note.txt", Some("new"))],
                Some(
                    "Studio has ServerScriptService.Kit 2 times, and src/kit goes into the first. Give each copy a name of its own to have it in the files too, or delete it in Studio. Studio has ServerScriptService.Kit.Note 2 times, and src/kit/Note.txt goes into the first. Give each copy a name of its own to have it in the files too, or delete it in Studio. Studio has ServerScriptService.Rate 2 times, and data/rate.json goes into the first. Give each copy a name of its own to have it in the files too, or delete it in Studio.",
                ),
            ),
            (
                "removed in Studio",
                |studio, folder| {
                    fs::remove_file(folder.join("Kit/Main.luau")).unwrap();
                    let gone = ["Main", "Note", "Lights", "Lamp"];
                    let kept = (studio.instances.iter())
                        .map(|instance| !gone.contains(&instance.name.as_str()))
                        .collect::<Vec<_>>();
                    let moved = |index: usize| kept[..index].iter().filter(|kept| **kept).count();
                    for instance in &mut studio.instances {
                        instance.parent_index = instance.parent_index.map(moved);
                    }
                    let mut kept = kept.iter();
                    studio.instances.retain(|_| *kept.next().unwrap());
                },
                &[],
                &[
                    ("src/kit/Main.luau", None),
                    ("src/kit/Main.meta.json", None),
                    ("src/kit/Note.txt", None),
                    ("src/kit/Lights.model.json", None),
                    ("src/kit/init.meta.json", Some("\"Speed\": 1")),
                ],
                None,
            ),
            (
                "renamed in Studio",
                |studio, folder| {
                    for (name, new, ending) in [
                        ("Main", "Flat", ".luau"),
                        ("init.story", "Tale", ".luau"),
                        ("Sub", "Below", ""),
                    ] {
                        let named = studio.instances.iter_mut().find(|row| row.name == name);
                        named.unwrap().name = new.into();
                        let file = |name| folder.join(format!("Kit/{name}{ending}"));
                        fs::rename(file(name), file(new)).unwrap();
                    }
                },
                &[],
                &[
                    ("src/kit/Main.meta.json", None),
                    ("src/kit/Flat.meta.json", Some(META)),
                    ("src/kit/init.story.meta.json", None),
                    ("src/kit/Tale.meta.json", Some(META)),
                    ("src/kit/Sub/init.meta.json", None),
                    ("src/kit/Below/init.meta.json", Some(META)),
                    ("src/kit/init.meta.json", Some(META)),
                ],
                None,
            ),
            (
                "the mapped folder renamed in Studio",
                |studio, folder| {
                    let kit = studio.instances.iter_mut().find(|row| row.name == "Kit");
                    kit.unwrap().name = "Old".into();
                    fs::rename(folder.join("Kit"), folder.join("Old")).unwrap();
                },
                &[],
                &[("src/kit/Main.luau", Some("return 1\n"))],
                Some(
                    "Studio has ServerScriptService.Kit as ServerScriptService.Old, and renium.project.jsonc maps src/kit into it. Rename it in renium.project.jsonc too, or make ServerScriptService.Kit again with `rbx ps src/kit --replace-studio`.",
                ),
            ),
            (
                "the mapped folder removed in Studio",
                |studio, folder| {
                    fs::remove_dir_all(folder.join("Kit")).unwrap();
                    let kept = ["ServerScriptService", "Rate"];
                    (studio.instances).retain(|instance| kept.contains(&instance.name.as_str()));
                },
                &[],
                &[("src/kit/Main.luau", Some("return 1"))],
                Some(
                    "Studio has no ServerScriptService.Kit, and renium.project.jsonc maps src/kit into it. Take it out of renium.project.jsonc, or put it back with `rbx ps src/kit --replace-studio`.",
                ),
            ),
            (
                "edited files, Studio unchanged",
                |_, _| {},
                &[
                    ("renium.project.jsonc", Some(&edited)),
                    ("src/kit/init.meta.json", Some("{}")),
                    ("src/kit/Note.txt", None),
                    ("src/kit/Data.json", None),
                    ("src/kit/Added.txt", Some("mine")),
                    ("src/kit/Plain.meta.json", Some(META)),
                    ("src/kit/Main.luau", None),
                    ("src/kit/Main.meta.json", None),
                    ("src/kit/init.story.luau", None),
                ],
                &[
                    ("renium.project.jsonc", Some("\"Reach\": 5 }, // meters")),
                    ("src/kit/Main.luau", None),
                    ("src/kit/Main.meta.json", None),
                    ("src/kit/init.story.luau", None),
                    ("src/kit/init.story.meta.json", Some(META)),
                    ("src/kit/init.meta.json", Some("{}")),
                    ("src/kit/Note.txt", None),
                    ("src/kit/Data.json", None),
                    ("src/kit/Added.txt", Some("mine")),
                    ("src/kit/Data.luau", None),
                    ("src/kit/Added.luau", None),
                ],
                None,
            ),
            (
                "values both sides gave since",
                |studio, _| {
                    for instance in &mut studio.instances {
                        let name = match instance.name.as_str() {
                            "ServerScriptService" => "Reach",
                            "Plain" => "Speed",
                            _ => continue,
                        };
                        instance.attributes.insert(name.into(), json!(3.0));
                    }
                },
                &[
                    ("renium.project.jsonc", Some(&beside)),
                    ("src/kit/Plain.meta.json", Some(META)),
                    ("src/kit/Added.txt", Some("mine")),
                    ("src/kit/fresh/Added.txt", Some("mine")),
                    ("src/kit/fresh/Data.json", Some("[2]")),
                ],
                &[
                    ("renium.project.jsonc", Some("\"Range\": 1, \"Reach\": 5 }")),
                    ("src/kit/Plain.meta.json", Some(META)),
                    ("src/kit/Added.txt", Some("mine")),
                    ("src/kit/fresh/Added.txt", Some("mine")),
                    ("src/kit/fresh/Data.json", Some("[2]")),
                ],
                None,
            ),
            (
                "values both sides changed in one file",
                |studio, _| {
                    for instance in &mut studio.instances {
                        let name = match instance.name.as_str() {
                            "ServerScriptService" => "Range",
                            "Kit" => "Speed",
                            _ => continue,
                        };
                        instance.attributes.insert(name.into(), json!(3.0));
                    }
                },
                &[
                    ("renium.project.jsonc", Some(&beside)),
                    (
                        "src/kit/init.meta.json",
                        Some("{ \"attributes\": { \"Speed\": 1, \"Reach\": 5 } }"),
                    ),
                    ("src/kit/Extra.luau", Some("return 3\n")),
                    ("src/kit/Other.luau", Some("return 4\n")),
                ],
                &[
                    (
                        "renium.project.jsonc",
                        Some("{ \"Range\": 3, \"Reach\": 5 }, // meters"),
                    ),
                    (
                        "src/kit/init.meta.json",
                        Some("{ \"Speed\": 3, \"Reach\": 5 }"),
                    ),
                    ("src/kit/Other.luau", Some("return 4\n")),
                    ("src/kit/Extra.luau", Some("return 3\n")),
                    ("src/kit/Extra.spec.luau", Some("return 5\n")),
                ],
                None,
            ),
            (
                "a folder mapped since",
                |_, _| {},
                &[
                    ("renium.project.jsonc", Some(&more)),
                    ("src/new/init.meta.json", Some(META)),
                    ("src/new/Main.luau", Some("return 3")),
                ],
                &[
                    ("renium.project.jsonc", Some("\"New\": { \"$path\"")),
                    ("src/new/init.meta.json", Some(META)),
                    ("src/new/Main.luau", Some("return 3")),
                ],
                None,
            ),
            (
                "a generated script",
                |_, folder| fs::write(folder.join("Kit/Data.luau"), "return 2").unwrap(),
                &[],
                &[
                    ("src/kit/Data.json", Some("[1]")),
                    ("src/kit/Data.luau", None),
                    ("src/kit/Note.txt", Some("old")),
                ],
                Some(
                    "Studio changed ServerScriptService.Kit.Data in a way src/kit/Data.json cannot say. Write it into that file to keep it; `rbx ps src/kit/Data.json` then makes Studio what the file says.",
                ),
            ),
            (
                "an attribute of a text",
                |studio, _| {
                    let mut instances = studio.instances.iter_mut();
                    let note = instances.find(|it| it.name == "Note").unwrap();
                    note.attributes.insert("Own".into(), json!(3.0));
                },
                &[],
                &[
                    ("src/kit/Note.txt", Some("old")),
                    ("src/kit/Note.meta.json", None),
                ],
                Some(
                    "Studio changed ServerScriptService.Kit.Note in a way src/kit/Note.txt cannot say. Write it into src/kit/Note.meta.json to keep it; `rbx ps src/kit/Note.txt` then makes Studio what the file says.",
                ),
            ),
            (
                "a script made from one mapped file",
                |_, folder| fs::write(folder.join("Rate.luau"), "return 2").unwrap(),
                &[],
                &[("data/rate.json", Some("[1]"))],
                Some(
                    "Studio changed ServerScriptService.Rate in a way data/rate.json cannot say. Write it into that file to keep it; `rbx ps data/rate.json` then makes Studio what the file says.",
                ),
            ),
        ];
        for (case, studio, edits, expected, note) in rows {
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            let root = &fixture.root;
            let write = |(path, text): &(&str, Option<&str>)| match text {
                Some(text) => {
                    fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
                    fs::write(root.join(path), text).unwrap();
                }
                None => fs::remove_file(root.join(path)).unwrap(),
            };
            for file in [
                ("renium.project.jsonc", PROJECT),
                ("src/kit/Main.luau", "return 1\n"),
                ("src/kit/Main.meta.json", META),
                ("src/kit/init.meta.json", META),
                ("src/kit/Plain.luau", "return 2\n"),
                ("src/kit/Extra.spec.luau", "return 5\n"),
                ("src/kit/init.story.luau", "return 6\n"),
                ("src/kit/init.story.meta.json", META),
                ("src/kit/Sub/Own.luau", "return 7\n"),
                ("src/kit/Sub/init.meta.json", META),
                ("src/kit/Plain.meta.json", "{}"),
                ("src/kit/Note.txt", "old"),
                ("src/kit/Data.json", "[1]"),
                ("src/kit/Lights.model.json", MODEL),
                ("data/rate.json", "[1]"),
            ] {
                write(&(file.0, Some(file.1)));
            }
            let service = "ServerScriptService".to_string();
            let services = std::slice::from_ref(&service);
            let source = Path::new("src");
            let project = root.join("renium.project.jsonc");
            let _selection = crate::app::context::select_automation_for_thread(None, project, None);
            let state = root.join(".renium/reconcile/pair.pull.rmp");
            let scopes = service_publish_paths(root, source, services)?;
            SyncedFiles {
                path: state.clone(),
                ..Default::default()
            }
            .remember(
                &scopes,
                &[],
                &collect_publish_hashes(root, &scopes)?,
                SettledFiles::new(),
            )?;
            let held = ExportProjectStage::create(root, source, services)?;
            let captured = held.import_project_root.join(&service);
            let store = crate::system::files::service_settings_path(&captured);
            let mut document = SettingsBytecode::read_file(&store)?;
            // Studio gives each instance an identity and tells numbers its own way.
            for instance in &mut document.instances {
                let id = json!({"_type": "UniqueId", "value": "695fa8e6058214380b3dbc9a00000b08"});
                instance.properties.insert("UniqueId".into(), id);
                if let Some(speed) = instance.attributes.get_mut("Speed") {
                    *speed = json!(1.0);
                }
            }
            // A value in a mapped folder that refers to a script beside it.
            let row = |name| (document.instances.iter()).position(|row| row.name == name);
            let (kit, other) = (row("Kit"), row("Plain").context("The kit has a script")?);
            let mut value = settings_instance("ref", "Ref", "ObjectValue", kit);
            let other = &document.instances[other].settings_id;
            let other = json!({ "_type": "Ref", "settingsId": other });
            value.properties.insert("Value".into(), other);
            document.instances.push(value);
            document.write_file(&store)?;
            let before = root.join("before");
            copy_isolated_path(&captured, &before)?;
            studio(&mut document, &captured);
            document.write_file(&store)?;
            edits.iter().for_each(write);
            let files = SyncedFiles::read(state)?.unwrap();
            let capture = |unkept: Mutex<UnkeptValues>, last_sync: Option<&SyncedFiles>| {
                let mut stage = ExportProjectStage::create(root, source, services)?;
                let copy = stage.import_project_root.join(&service);
                fs::remove_dir_all(&copy)?;
                copy_isolated_path(&captured, &copy)?;
                stage.pull_guard = last_sync.map(SyncedFiles::guard);
                stage.last_sync = last_sync.cloned();
                stage.unkept = unkept;
                stage.finish_projection(false)?;
                anyhow::Ok(stage)
            };
            if *case == "values" {
                let files_sent = [
                    "src/kit/Note.txt",
                    "src/kit/Lights.model.json",
                    "src/kit/init.meta.json",
                    "renium.project.jsonc/ServerScriptService",
                ]
                .map(PathBuf::from);
                // What was sent is a merge that is not in the files yet.
                let merge = BTreeMap::from([(files_sent[0].clone(), Some(b"new".to_vec()))]);
                let sent = capture(UnkeptValues::sent(merge), None)?;
                assert_eq!(fs::read(sent.project_root.join(&files_sent[0]))?, b"new");
                let found = sent.found_unkept(&files_sent[..2].iter().cloned().collect());
                assert_eq!(found.len(), 1);
                // Where the files were just sent, Studio did not keep them.
                let sent = capture(UnkeptValues::sent(BTreeMap::new()), None)?;
                let found = sent.found_unkept(&files_sent.iter().cloned().collect());
                assert_eq!(
                    found.iter().map(Unkept::label).collect::<Vec<_>>(),
                    [
                        "ServerScriptService.Range (Studio holds 2.0)",
                        "ServerScriptService.Kit.Lights.Lamp.Range (Studio holds 12.0)",
                        "ServerScriptService.Kit.Note.Value (Studio holds \"new\")",
                        "ServerScriptService.Kit.Speed (Studio holds 3.0)",
                    ]
                );
                assert_filters_leave_unnamed(root, &files_sent, found.len(), || {
                    capture(UnkeptValues::sent(BTreeMap::new()), None)
                })?;
                fs::write(files.unkept_path(), serde_json::to_vec(&found)?)?;
                let known = UnkeptValues::Known(KnownUnkept::read(files.unkept_path())?);
                for stage in [sent, capture(Mutex::new(known), Some(&files))?] {
                    let [held, own] = [&stage.project_root, root].map(|at| {
                        use crate::automation::reconcile::{SnapshotEntry, capture_snapshot};
                        let mut files = capture_snapshot(at, stage.publish_paths()).unwrap();
                        (files.entries).retain(|path, entry| {
                            !is_store_path(path) && *entry != SnapshotEntry::Directory
                        });
                        files.entries
                    });
                    let unlike = (held.iter().chain(&own))
                        .filter(|(path, _)| held.get(*path) != own.get(*path))
                        .map(|(path, _)| path)
                        .collect::<Vec<_>>();
                    assert!(unlike.is_empty(), "{unlike:?}");
                }
            }
            let stage = capture(Mutex::new(UnkeptValues::Changed), Some(&files))?;
            assert_eq!(stage.unheld_note().as_deref(), *note, "{case}");
            let gone = (stage.unheld().into_iter()).find_map(|unheld| {
                (unheld.kind == config::UnheldKind::Gone).then_some(unheld.path)
            });
            let removed = case.starts_with("the mapped folder");
            assert_eq!(gone, removed.then(|| "src/kit".into()), "{case}");
            if *case == "edited files, Studio unchanged" {
                assert_metadata_gives_nothing(&stage)?;
            }
            if *case == "the mapped folder renamed in Studio" {
                assert_goes_with_the_files(&|unkept| capture(Mutex::new(unkept), Some(&files)))?;
            }
            let mut published = stage.publish(root, false)?;
            let contested = match *case {
                "values both sides gave since" => vec![
                    PathBuf::from("renium.project.jsonc/ServerScriptService"),
                    PathBuf::from("src/kit/Plain.meta.json"),
                ],
                _ => Vec::new(),
            };
            assert_eq!(published.conflicts, contested, "{case}");
            let undo = crate::automation::reconcile::history::record_published_files(
                root, source, &published,
            )?;
            let changed = !expected.is_empty() && contested.is_empty();
            assert!(undo.is_some() || !changed, "{case}");
            assert_taken_as_remembered(&mut published, case);
            assert_files_have(root, expected, case);
            let kept = [&published.preserved[..], &published.gone].concat();
            let both = published.both.clone();
            files.remember(&published.publish_paths, &kept, &published.settled, both)?;
            let files = SyncedFiles::read(root.join(".renium/reconcile/pair.pull.rmp"))?.unwrap();
            let again = capture(Mutex::new(UnkeptValues::Changed), Some(&files))?;
            let again = again.publish(root, false)?;
            assert!(again.changed_roots.is_empty(), "{case} again");
            assert_eq!(again.preserved, published.preserved, "{case} again");
            assert_eq!(again.conflicts, published.conflicts, "{case} again");
            let since = |files: &_| capture(Mutex::new(UnkeptValues::Changed), Some(files));
            match *case {
                "a generated script" => edited_once_told(root, &files, &since)?,
                "the mapped folder removed in Studio" => {
                    let files = (&scopes[..], &files);
                    edits_wait_for_the_kit(root, services, files, [&before, &captured], &since)?;
                }
                _ => {}
            }
            if *case == "nothing" {
                // A place mapped once counts as given up where nothing makes it.
                let place = |name: &str| (vec![service.clone(), name.into()], "lib".into());
                let mut places = BTreeMap::from(["Kit", "Rate", "Once"].map(place));
                config::retain_unmade(root, &mut places)?;
                assert_eq!(places, BTreeMap::from([place("Once")]));
                refer_from_the_service(root)?;
                let hashes = collect_publish_hashes(root, &scopes)?;
                files.remember(&scopes, &[], &hashes, SettledFiles::new())?;
                let state = root.join(".renium/reconcile/pair.pull.rmp");
                let files = SyncedFiles::read(state)?.unwrap();
                let stage = capture(Mutex::new(UnkeptValues::Changed), Some(&files))?;
                let published = stage.publish(root, false)?;
                assert!(published.conflicts.is_empty());
            }
        }
        Ok(())
    }

    /// A value that a file gave at the last sync and Studio still holds is no
    /// change of Studio, also where the file no longer gives it, and neither is
    /// what Studio keeps in place of one that the file has otherwise since.
    #[test]
    fn what_a_file_no_longer_gives_is_no_change_of_studio() -> Result<()> {
        let service = "Lighting".to_string();
        let services = std::slice::from_ref(&service);
        let source = Path::new("src");
        for own in [None, Some(3.0)] {
            let both = r#"{"Brightness":1.5,"FogEnd":9}"#;
            let (held, now) = (r#"{"Brightness":50}"#, r#"{"Brightness":51}"#);
            let stored = r#"{"FogEnd":9,"Brightness":3}"#;
            for ([before, after], studio, told) in [
                (
                    [r#"{"Brightness":1.5}"#, "{}"],
                    "{}",
                    r#"{"Brightness":1.5}"#,
                ),
                ([both, r#"{"FogEnd":9}"#], "{}", both),
                ([both, r#"{"FogEnd":8}"#], "{}", both),
                ([held, now], r#"{"Brightness":10}"#, held),
                ([held, now], r#"{"Brightness":11}"#, r#"{"Brightness":11}"#),
                // What the file gives since then, the store had already.
                ([r#"{"FogEnd":9}"#, stored], "{}", stored),
            ] {
                if after == stored && own.is_none() {
                    continue;
                }
                let mut fixture = Fixture::new();
                drop(fixture.stage.take());
                let root = &fixture.root;
                let give = |values: &str| {
                    let tree = format!(r#"{{"Lighting":{{"$properties":{values}}}}}"#);
                    let project =
                        format!(r#"{{"schemaVersion":1,"sourceRoot":"src","tree":{tree}}}"#);
                    fs::write(root.join("renium.project.jsonc"), project)
                };
                give(before)?;
                let store = crate::project::storage::service_store(&root.join("src/Lighting"));
                let mut document =
                    crate::bytecode::add_batch::new_store_document(&store, &service)?;
                if let Some(own) = own {
                    (document.instances[0].properties).insert("Brightness".into(), json!(own));
                }
                document.write_file(&store)?;
                let project = root.join("renium.project.jsonc");
                let _selection =
                    crate::app::context::select_automation_for_thread(None, project, None);
                let state = root.join(".renium/reconcile/pair.pull.rmp");
                let scopes = service_publish_paths(root, source, services)?;
                SyncedFiles {
                    path: state.clone(),
                    ..Default::default()
                }
                .remember(
                    &scopes,
                    &[],
                    &collect_publish_hashes(root, &scopes)?,
                    SettledFiles::new(),
                )?;
                let held = ExportProjectStage::create(root, source, services)?;
                let captured = held.import_project_root.join(&service);
                give(after)?;
                let files = SyncedFiles::read(state)?.unwrap();
                let mut stage = ExportProjectStage::create(root, source, services)?;
                let copy = stage.import_project_root.join(&service);
                fs::remove_dir_all(&copy)?;
                copy_isolated_path(&captured, &copy)?;
                let copied = crate::system::files::service_settings_path(&copy);
                let mut document = SettingsBytecode::read_file(&copied)?;
                (document.instances[0].properties).insert("GlobalShadows".into(), json!(true));
                let studio: Map<String, Value> = serde_json::from_str(studio)?;
                document.instances[0].properties.extend(studio);
                document.write_file(&copied)?;
                let known = json!([{
                    "pathSegments": [service], "className": service, "name": "Brightness",
                    "value": 50, "holds": 10, "described": true,
                }]);
                fs::write(files.unkept_path(), known.to_string())?;
                let known = KnownUnkept::read(files.unkept_path())?;
                stage.pull_guard = Some(files.guard());
                stage.last_sync = Some(files);
                stage.unkept = Mutex::new(UnkeptValues::Known(known));
                stage.finish_projection(false)?;
                let part = Path::new("renium.project.jsonc").join(&service);
                let part = config::ProjectParts::default().read(&stage.project_root, &part)?;
                let part: Value = serde_json::from_slice(&part.context("No part")?)?;
                let told: Value = serde_json::from_str(told)?;
                assert_eq!(part, json!({ "$properties": told }), "{own:?} {after}");
                let store = stage.project_root.join(store.strip_prefix(root)?);
                let store = SettingsBytecode::read_file(&store)?;
                let held = store.instances[0].properties.get("Brightness");
                assert_eq!(held.cloned(), own.map(|own| json!(own)), "{after}");
            }
        }
        Ok(())
    }

    /// Beside an edit that waits to be sent, a pull takes no script of a
    /// service in which Studio put same-named instances in another order.
    #[test]
    fn a_pull_puts_no_text_of_a_namesake_beside_an_edit() {
        use crate::tests::support::{settings_document, settings_instance};
        let service = "ReplicatedStorage";
        let folder = Path::new("src").join(service);
        let scripts = ["Car/Main.luau", "Car_2/Main.luau"].map(|path| folder.join(path));
        for (moved, edits_store) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            let write = |root: &Path, order: [&str; 2], text: &str| {
                let store = crate::system::files::service_settings_path(&root.join(&folder));
                let mut rows = vec![settings_instance("root", service, service, None)];
                for (id, script) in order.into_iter().zip(&scripts) {
                    let parent = Some(rows.len());
                    rows.push(settings_instance(id, "Car", "Folder", Some(0)));
                    rows.push(settings_instance(
                        format!("{id}-main"),
                        "Main",
                        "ModuleScript",
                        parent,
                    ));
                    fs::create_dir_all(root.join(script).parent().unwrap()).unwrap();
                    fs::write(root.join(script), format!("return '{id}{text}'\n")).unwrap();
                }
                settings_document(rows).write_file(&store).unwrap();
                store.strip_prefix(root).unwrap().to_path_buf()
            };
            let store = write(&fixture.root, ["a", "b"], "");
            let services = [service.to_string()];
            let mut stage =
                ExportProjectStage::create(&fixture.root, Path::new("src"), &services).unwrap();
            let order = if moved { ["b", "a"] } else { ["a", "b"] };
            write(
                &stage.project_root,
                order,
                if moved { "" } else { " of Studio" },
            );
            let edited = if edits_store { &store } else { &scripts[1] };
            if !edits_store {
                fs::write(fixture.root.join(edited), "return 'edited'\n").unwrap();
                stage.publish_baseline.extend(
                    collect_publish_hashes(&fixture.root, std::slice::from_ref(edited)).unwrap(),
                );
            }
            stage.settings_already_aligned = true;
            stage.pull_guard = Some(unsynced(edited));
            let published = stage.publish(&fixture.root, false).unwrap();
            let held = scripts
                .each_ref()
                .map(|script| fs::read_to_string(fixture.root.join(script)).unwrap());
            let own = if edits_store { "b" } else { "edited" };
            let expected = match (moved, edits_store) {
                (true, _) => ["a", own],
                (false, true) => ["a of Studio", "b of Studio"],
                (false, false) => ["a of Studio", own],
            };
            let expected = expected.map(|text| format!("return '{text}'\n"));
            assert_eq!(
                held, expected,
                "moved {moved}, edits the store {edits_store}"
            );
            for path in scripts.iter().chain([&store]).filter(|_| moved) {
                assert!(published.preserved.contains(path), "{}", path.display());
            }
        }
    }

    /// The text of each script beside an edit that Studio does not have, after
    /// Studio renamed the first of its namesakes, put the edited one last or
    /// added something else: as Live Sync pulls it, and with the last sync at
    /// hand.
    #[test]
    fn a_pull_beside_an_edit_leaves_each_script_its_text() -> Result<()> {
        use crate::automation::reconcile::script_paths_in;
        use crate::tests::support::{settings_document, settings_instance};
        let service = "ReplicatedStorage";
        let folder = Path::new("src").join(service);
        let edited = folder.join("Car_2/Main.luau");
        for case in 0..10 {
            let studio = ["renames", "adds", "puts last"][case / 4];
            let [alike, live] = [case & 1 != 0, case & 2 == 0];
            let case = format!("{studio}, alike {alike}, live {live}");
            let mut fixture = Fixture::new();
            drop(fixture.stage.take());
            let text = |id: &str| match alike {
                true => "return 1\n".to_string(),
                false => format!("return '{id}'\n"),
            };
            let project = fixture.root.clone();
            let _selection = crate::app::context::select_automation_for_thread(
                None,
                project.join("renium.project.jsonc"),
                None,
            );
            let write = |root: &Path, studio: &str| -> Result<PathBuf> {
                let mut rows = vec![settings_instance("root", service, service, None)];
                let order = match studio {
                    "puts last" => ["a", "c", "b"],
                    _ => ["a", "b", "c"],
                };
                for id in order {
                    let parent = Some(rows.len());
                    let renamed = studio == "renames" && id == "a";
                    let name = if renamed { "Ren" } else { "Car" };
                    rows.push(settings_instance(id, name, "Folder", Some(0)));
                    let script = format!("{id}-main");
                    rows.push(settings_instance(script, "Main", "ModuleScript", parent));
                }
                if studio == "adds" {
                    rows.push(settings_instance("new", "New", "Folder", Some(0)));
                }
                let store = crate::system::files::service_settings_path(&project.join(&folder));
                let store = store.strip_prefix(&project)?.to_path_buf();
                settings_document(rows).write_file(&root.join(&store))?;
                let held = fs::read(root.join(&store))?;
                for (id, script) in script_paths_in(held, &project, &store)? {
                    fs::create_dir_all(root.join(&script).parent().unwrap())?;
                    fs::write(root.join(script), text(&id))?;
                }
                Ok(store)
            };
            let store = write(&fixture.root, "")?;
            let scopes = [store.clone(), folder.clone(), PathBuf::from(SOURCE)];
            let files = SyncedFiles {
                path: fixture.root.join(".renium/reconcile/pair.pull.rmp"),
                ..Default::default()
            };
            let synced = collect_publish_hashes(&fixture.root, &scopes)?;
            let files = files.remember(&scopes, &[], &synced, SettledFiles::new())?;
            fs::write(fixture.root.join(&edited), "return 'edited'\n")?;
            let services = [service.to_string()];
            let mut stage = ExportProjectStage::create(&fixture.root, Path::new("src"), &services)?;
            write(&stage.project_root, studio)?;
            stage.settings_already_aligned = true;
            stage.pull_guard = Some(match live {
                true => unsynced(&edited),
                false => files.guard(),
            });
            let published = stage.publish(&fixture.root, false)?;
            let kept = published.preserved.contains(&store);
            assert_eq!(kept, live && studio != "adds", "{case}");
            assert!(published.conflicts.is_empty() || live, "{case}");
            let held = fs::read(fixture.root.join(&store))?;
            let rows = crate::settings::bytecode::decode_settings_bytecode(&held)?.instances;
            let taken = (rows.iter()).any(|row| ["Ren", "New"].contains(&row.name.as_str()));
            assert_eq!(taken, !kept && studio != "puts last", "{case}");
            for (id, script) in script_paths_in(held, &fixture.root, &store)? {
                let expected = match id.as_str() {
                    "b-main" => "return 'edited'\n".to_string(),
                    id => text(id),
                };
                let found = fs::read_to_string(fixture.root.join(&script))?;
                assert_eq!(found, expected, "{case}: {}", script.display());
            }
        }
        Ok(())
    }

    #[test]
    fn export_publication_keeps_unsynced_files_in_place() {
        let mut fixture = Fixture::new();
        let mut stage = fixture.stage.take().unwrap();
        stage.pull_guard = Some(unsynced(Path::new(SOURCE)));
        let published = stage.publish(&fixture.root, false).unwrap();
        assert_eq!(published.preserved, [PathBuf::from(SOURCE)]);
        assert!(!published.changed_roots.contains(&PathBuf::from(SOURCE)));
        assert!(!published.expected.contains_key(Path::new(SOURCE)));
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'original'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join("sourcemap.json")).unwrap(),
            "{\"name\":\"Captured\"}"
        );
    }

    #[test]
    fn a_stage_for_a_comparison_lists_the_project_once() -> Result<()> {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let listed = || crate::system::listing::LISTED.take();
        listed();
        ExportProjectStage::create_for_comparison(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )?;
        let source = fixture.root.join("src");
        let times = listed().into_iter().filter(|folder| *folder == source);
        assert_eq!(times.count(), 1);
        Ok(())
    }

    #[test]
    fn a_pull_tells_what_studio_has_beside_a_new_script_in_a_new_folder() -> Result<()> {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let fresh = Path::new("src/ReplicatedStorage/Fresh");
        let kept = fresh.join("Deep/New.luau");
        fs::create_dir_all(fixture.root.join(fresh.join("Deep")))?;
        fs::write(fixture.root.join(&kept), "return 'new'\n")?;
        let services = ["ReplicatedStorage".to_string()];
        let mut stage = ExportProjectStage::create(&fixture.root, Path::new("src"), &services)?;
        fs::remove_dir_all(stage.project_root.join(fresh))?;
        let new = kept.clone();
        stage.pull_guard = Some(PullGuard::new(move |path, state| {
            path != new || state.is_none()
        }));
        let published = stage.publish(&fixture.root, false)?;
        assert!(published.tells_all_of_studio());
        let files = capture_snapshot(&fixture.root, &published.publish_paths)?;
        assert!(files.entries.contains_key(&kept));
        let studio = published.as_studio_has(files);
        let studio = studio.context("the new folder counts as a change")?;
        assert_eq!(studio.entries.at_and_below(fresh).count(), 0);
        Ok(())
    }

    #[test]
    fn export_publication_writes_a_swapped_directory_entry_by_entry_around_a_kept_file() {
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let nested = PathBuf::from("src/ReplicatedStorage/Nested");
        let kept = nested.join("Keep.luau");
        let child = nested.join("Child.luau");
        fs::create_dir_all(fixture.root.join(&nested)).unwrap();
        fs::write(fixture.root.join(&kept), "return 'kept edit'\n").unwrap();
        let mut stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        fs::remove_file(stage.project_root.join(&kept)).unwrap();
        fs::write(stage.project_root.join(&child), "return 'child'\n").unwrap();
        fs::write(stage.project_root.join(SOURCE), "return 'captured'\n").unwrap();
        stage.pull_guard = Some(unsynced(&kept));
        let published = stage.publish(&fixture.root, false).unwrap();
        assert_eq!(published.preserved, std::slice::from_ref(&kept));
        assert!(published.changed_roots.contains(&child));
        assert!(
            !published
                .changed_roots
                .iter()
                .any(|root| kept.starts_with(root))
        );
        assert!(!published.expected.contains_key(&kept));
        assert_eq!(
            fs::read_to_string(fixture.root.join(&kept)).unwrap(),
            "return 'kept edit'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join(&child)).unwrap(),
            "return 'child'\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join(SOURCE)).unwrap(),
            "return 'captured'\n"
        );
    }

    /// A file saved after the publication checked the files and before it
    /// moves that file aside is put back, with every swap before it.
    #[test]
    fn export_publication_puts_back_a_file_saved_before_its_swap() {
        for by_file in [false, true] {
            let mut fixture = Fixture::new();
            let stage = two_services(&mut fixture, by_file);
            let saved = fixture.root.join(OTHER);
            let _hook = hook_publication_steps(move |step| {
                if matches!(step, PublicationStep::MoveAside(path) if Path::new(OTHER).starts_with(path))
                {
                    save(&saved, "saved meanwhile");
                }
            });
            let stage_container = stage.container.clone();
            let error = publish_two(&fixture, stage, by_file).err().unwrap();
            assert!(error.is::<ProjectFilesChanged>(), "{error:#}");
            assert_eq!(read(&fixture, SOURCE), "return 'original'\n");
            assert_eq!(read(&fixture, OTHER), "saved meanwhile");
            assert_eq!(read(&fixture, EXTRA), "extra original");
            assert!(!stage_container.exists());
        }
    }

    /// A path saved once the publication moved the project's copy aside is
    /// never replaced: the save stays, beside what was moved aside with it,
    /// and every swap before it is undone. Elsewhere the two change places.
    #[cfg(windows)]
    #[test]
    fn export_publication_keeps_a_path_saved_once_it_was_moved_aside() {
        for by_file in [false, true] {
            let mut fixture = Fixture::new();
            let stage = two_services(&mut fixture, by_file);
            let saved = fixture.root.join(OTHER);
            let _hook = hook_publication_steps(move |step| {
                if matches!(step, PublicationStep::MovedAside(path) if Path::new(OTHER).starts_with(path))
                {
                    save(&saved, "saved meanwhile");
                }
            });
            let stage_container = stage.container.clone();
            let error = publish_two(&fixture, stage, by_file).err().unwrap();
            assert!(error.is::<ProjectFilesChanged>(), "{error:#}");
            assert!(error.to_string().contains("Project files changed"));
            assert_eq!(read(&fixture, SOURCE), "return 'original'\n");
            assert_eq!(read(&fixture, OTHER), "saved meanwhile");
            assert_eq!(read(&fixture, EXTRA), "extra original");
            assert!(!stage_container.exists());
        }
    }

    /// Undoing the swaps takes back only what the publication put in place:
    /// a file saved over one of them since stays as saved.
    #[test]
    fn export_publication_rolls_back_around_a_save_over_what_it_put_in_place() {
        for by_file in [false, true] {
            let mut fixture = Fixture::new();
            let added = "src/ReplicatedStorage/Added.luau";
            let beside = "src/ReplicatedStorage/Beside.luau";
            fs::write(fixture.root.join(beside), "beside original").unwrap();
            let stage = two_services(&mut fixture, by_file);
            fs::write(stage.project_root.join(added), "added captured").unwrap();
            fs::write(stage.project_root.join(beside), "beside captured").unwrap();
            let (first, second) = (fixture.root.join(SOURCE), fixture.root.join(OTHER));
            let _hook = hook_publication_steps(move |step| match step {
                PublicationStep::PublishedIn(path) if Path::new(SOURCE).starts_with(path) => {
                    save(&first, "saved after");
                }
                PublicationStep::MoveAside(path) if Path::new(OTHER).starts_with(path) => {
                    save(&second, "saved meanwhile");
                }
                _ => {}
            });
            let stage_container = stage.container.clone();
            let error = publish_two(&fixture, stage, by_file).err().unwrap();
            assert!(error.is::<ProjectFilesChanged>(), "{error:#}");
            assert_eq!(read(&fixture, SOURCE), "saved after");
            assert_eq!(read(&fixture, beside), "beside original");
            assert!(!fixture.root.join(added).exists());
            assert_eq!(read(&fixture, OTHER), "saved meanwhile");
            assert_eq!(read(&fixture, EXTRA), "extra original");
            assert!(!stage_container.exists());
        }
    }

    /// The swap reads a file again unless it holds the size and last write
    /// the check before it read: a save within the file system's clock of
    /// the last write can keep both, so a stamp that recent is not trusted.
    #[test]
    fn export_publication_reads_a_moved_aside_file_again_unless_its_stamp_holds() {
        for (by_file, settled) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut fixture = Fixture::new();
            let stage = two_services(&mut fixture, by_file);
            let saved = fixture.root.join(OTHER);
            let written = if settled {
                SystemTime::now() - 10 * contents::STAMP_SETTLES
            } else {
                // However long the machine takes, this stays too recent.
                SystemTime::now() + 1000 * contents::STAMP_SETTLES
            };
            date_writes(&fixture.root.join("src"), written);
            let _hook = hook_publication_steps(move |step| {
                if matches!(step, PublicationStep::MoveAside(path) if Path::new(OTHER).starts_with(path))
                {
                    save_under_the_same_stamp(&saved, "other reedited");
                }
            });
            let published = publish_two(&fixture, stage, by_file);
            if settled {
                // Only a write that keeps the size and an old last write
                // passes for no write: the file was not read again.
                published.unwrap();
                assert_eq!(read(&fixture, OTHER), "other captured");
            } else {
                let error = published.err().unwrap();
                assert!(error.is::<ProjectFilesChanged>(), "{error:#}");
                assert_eq!(read(&fixture, OTHER), "other reedited");
                assert_eq!(read(&fixture, SOURCE), "return 'original'\n");
            }
        }
    }

    /// Stamps that hold stand for the files that carry them alone: a
    /// directory an entry left or joined since the check before the swaps is
    /// read again, and put back as it was found.
    #[test]
    fn export_publication_reads_a_moved_aside_directory_again_where_its_entries_differ() {
        for renamed in [false, true] {
            let mut fixture = Fixture::new();
            let stage = two_services(&mut fixture, false);
            let settled = SystemTime::now() - 10 * contents::STAMP_SETTLES;
            date_writes(&fixture.root.join("src"), settled);
            let extra = fixture.root.join(EXTRA);
            let moved = fixture.root.join("src/ServerStorage/Renamed.luau");
            let renames = moved.clone();
            let _hook = hook_publication_steps(move |step| {
                if !matches!(step, PublicationStep::MoveAside(path) if Path::new(EXTRA).starts_with(path))
                {
                    return;
                }
                if renamed {
                    fs::rename(&extra, &renames).unwrap();
                } else {
                    fs::remove_file(&extra).unwrap();
                }
            });
            let error = publish_two(&fixture, stage, false).err().unwrap();
            assert!(error.is::<ProjectFilesChanged>(), "{error:#}");
            assert_eq!(read(&fixture, SOURCE), "return 'original'\n");
            assert_eq!(read(&fixture, OTHER), "other original");
            assert!(!fixture.root.join(EXTRA).exists());
            assert_eq!(moved.exists(), renamed);
        }
    }

    #[test]
    fn export_publication_undo_history_keeps_a_file_saved_after_the_write() {
        let mut fixture = Fixture::new();
        fs::create_dir_all(fixture.root.join(".renium")).unwrap();
        let stage = fixture.stage.take().unwrap();
        let saved = fixture.root.join(SOURCE);
        let hook = hook_publication_steps(move |step| {
            if *step == PublicationStep::Swapped {
                fs::write(&saved, "return 'saved again'\n").unwrap();
            }
        });
        let published = stage.publish(&fixture.root, false).unwrap();
        drop(hook);
        use crate::automation::reconcile::history::{record_published_files, revert_sync};
        let source = Path::new("src");
        let entry = record_published_files(&fixture.root, source, &published).unwrap();
        assert!(entry.is_some());
        assert!(revert_sync(&fixture.root, source, "latest").is_err());
        assert_eq!(read(&fixture, SOURCE), "return 'saved again'\n");
        fs::write(fixture.root.join(SOURCE), "return 'captured'\n").unwrap();
        revert_sync(&fixture.root, source, "latest").unwrap();
        assert_eq!(read(&fixture, SOURCE), "return 'original'\n");
    }

    #[test]
    fn export_publication_carries_a_renamed_target_into_a_store_the_pull_left_out() {
        for (never_synced, renamed_here) in [(false, false), (true, false), (false, true)] {
            carries_a_renamed_target(never_synced, renamed_here);
        }
    }

    fn carries_a_renamed_target(never_synced: bool, renamed_here: bool) {
        use crate::tests::support::{settings_document, settings_instance};
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let store = |service: &str| PathBuf::from("instances").join(format!("{service}.renium"));
        let replicated = || settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None);
        // Studio's own id of an instance pairs a capture with the files.
        let folder = |settings_id: &str, name: &str, unique_id: u8| {
            let mut instance = settings_instance(settings_id, name, "Folder", Some(0));
            instance.properties.insert(
                "UniqueId".to_string(),
                json!({"_type": "UniqueId", "value": format!("{unique_id:032x}")}),
            );
            instance
        };
        let reference = |name: &str| {
            json!({
                "_type": "Ref",
                "settingsId": "a",
                "pathSegments": ["ReplicatedStorage", name],
                "pathOrdinals": [1, 1],
            })
        };
        let write = |name: &str| {
            settings_document(vec![replicated(), folder("a", name, 1)])
                .write_file(&fixture.root.join(store("ReplicatedStorage")))
                .unwrap();
            let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
            (holder.properties).insert("Value".to_string(), reference(name));
            let workspace = settings_instance("ws", "Workspace", "Workspace", None);
            settings_document(vec![workspace, holder])
                .write_file(&fixture.root.join(store("Workspace")))
                .unwrap();
        };
        write("A");
        let guard = renamed_here.then(|| {
            let stores = ["ReplicatedStorage", "Workspace"].map(store);
            let last_sync = SyncedFiles {
                path: fixture.root.join(".renium/reconcile/pair.pull.rmp"),
                ..Default::default()
            };
            let held = collect_publish_hashes(&fixture.root, &stores).unwrap();
            let last_sync = last_sync.remember(&stores, &[], &held, SettledFiles::new());
            write("Renamed");
            last_sync.unwrap().guard()
        });
        let mut stage = ExportProjectStage::create(
            &fixture.root,
            Path::new("src"),
            &["ReplicatedStorage".into()],
        )
        .unwrap();
        if never_synced {
            stage.last_sync = Some(SyncedFiles::default());
        }
        stage.pull_guard = guard;
        // Studio renamed A and put another instance under its old name, or it
        // only added one while the files renamed A.
        let (named, other) = match renamed_here {
            false => ("Renamed", "A"),
            true => ("A", "Other"),
        };
        settings_document(vec![
            replicated(),
            folder("a", named, 1),
            folder("b", other, 2),
        ])
        .write_file(&stage.project_root.join(store("ReplicatedStorage")))
        .unwrap();
        let published = stage.publish(&fixture.root, true).unwrap();
        assert_eq!(published.gone.contains(&store("Workspace")), never_synced);
        let workspace =
            SettingsBytecode::read_file(&fixture.root.join(store("Workspace"))).unwrap();
        assert_eq!(
            workspace.instances[1].properties["Value"],
            reference("Renamed")
        );
        let replicated =
            SettingsBytecode::read_file(&fixture.root.join(store("ReplicatedStorage"))).unwrap();
        let names = replicated.instances.iter().map(|instance| &instance.name);
        assert_eq!(names.skip(1).collect::<Vec<_>>(), ["Renamed", other]);
    }

    #[test]
    fn a_pulled_reference_names_a_sibling_by_its_place_in_the_files() {
        use crate::tests::support::{settings_document, settings_instance};
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let store = |service: &str| PathBuf::from("instances").join(format!("{service}.renium"));
        let twins =
            ["first", "second", "third"].map(|id| settings_instance(id, "Twin", "Folder", Some(0)));
        let replicated = settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None);
        settings_document([vec![replicated], twins.to_vec()].concat())
            .write_file(&fixture.root.join(store("ReplicatedStorage")))
            .unwrap();
        let holder = |name: &str, ordinal: usize| {
            let mut holder = settings_instance(name, name, "ObjectValue", Some(0));
            let segments = ["ReplicatedStorage", "Twin"];
            let twin =
                json!({"_type": "Ref", "pathSegments": segments, "pathOrdinals": [1, ordinal]});
            holder.properties.insert("Value".to_string(), twin);
            holder
        };
        let workspace = settings_instance("ws", "Workspace", "Workspace", None);
        let files = settings_document(vec![workspace.clone(), holder("Second", 2)]);
        files
            .write_file(&fixture.root.join(store("Workspace")))
            .unwrap();
        // Studio has the second one last.
        for (pulled, wanted) in [
            (vec![("Second", 3)], vec![("Second", 2)]),
            (
                vec![("Second", 3), ("Third", 2)],
                vec![("Second", 2), ("Third", 3)],
            ),
        ] {
            let mut stage =
                ExportProjectStage::create(&fixture.root, Path::new("src"), &["Workspace".into()])
                    .unwrap();
            let apart = crate::automation::reconcile::Apart {
                ids: ["first", "third", "second"].map(String::from).to_vec(),
                namesakes: true,
            };
            stage.order = [(store("ReplicatedStorage"), apart)].into();
            let of = |holders: Vec<(&str, usize)>| {
                let holders = holders.into_iter().map(|(name, at)| holder(name, at));
                settings_document([vec![workspace.clone()], holders.collect()].concat())
            };
            of(pulled)
                .write_file(&stage.project_root.join(store("Workspace")))
                .unwrap();
            stage.publish(&fixture.root, false).unwrap();
            let held = SettingsBytecode::read_file(&fixture.root.join(store("Workspace"))).unwrap();
            assert_eq!(held, of(wanted));
        }
    }

    #[test]
    fn a_store_placed_in_a_stage_keeps_its_order_in_the_files() {
        use crate::tests::support::{settings_document, settings_instance};
        let mut fixture = Fixture::new();
        drop(fixture.stage.take());
        let path = PathBuf::from("instances/ReplicatedStorage.renium");
        let store = |order: [&str; 3]| {
            let root = settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None);
            let twins = order.map(|id| settings_instance(id, "Twin", "Folder", Some(0)));
            settings_document([vec![root], twins.to_vec()].concat())
        };
        let file = fixture.root.join(&path);
        store(["first", "second", "third"])
            .write_file(&file)
            .unwrap();
        let services = ["ReplicatedStorage".into()];
        let mut stage =
            ExportProjectStage::create(&fixture.root, Path::new("src"), &services).unwrap();
        let studio = store(["first", "third", "second"]);
        let held = SnapshotEntry::file(encode_settings_bytecode(&studio).unwrap());
        let entries = [(path, held)].into();
        stage.place(&ProjectSnapshot { entries }).unwrap();
        stage.publish(&fixture.root, false).unwrap();
        assert_eq!(SettingsBytecode::read_file(&file).unwrap(), studio);
    }

    /// Publishes `stage`, whose services are swapped as `two_services` says.
    fn publish_two(
        fixture: &Fixture,
        stage: ExportProjectStage,
        by_file: bool,
    ) -> Result<PublishedProjectChanges> {
        let swaps = fixture.planned_directory_swaps(&stage);
        if by_file {
            assert!(swaps.is_empty(), "{swaps:?}");
        } else {
            assert_eq!(
                swaps,
                [
                    PathBuf::from("src/ReplicatedStorage"),
                    PathBuf::from("src/ServerStorage")
                ]
            );
        }
        stage.publish(&fixture.root, false)
    }

    fn read(fixture: &Fixture, path: &str) -> String {
        fs::read_to_string(fixture.root.join(path)).unwrap()
    }

    /// Rewrites `path` as a save that leaves its size and last write alone.
    fn save_under_the_same_stamp(path: &Path, text: &str) {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(fs::metadata(path).unwrap().len(), text.len() as u64);
        fs::write(path, text).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    fn save(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Dates the last write of each file under `root`: a publication trusts
    /// the stamp of one longer than `STAMP_SETTLES` ago.
    fn date_writes(root: &Path, written: SystemTime) {
        for entry in WalkDir::new(root) {
            let entry = entry.unwrap();
            if entry.file_type().is_file() {
                let file = fs::File::options().write(true).open(entry.path()).unwrap();
                file.set_modified(written).unwrap();
            }
        }
    }
}

#[cfg(test)]
#[test]
fn a_capture_that_read_everything_asks_for_no_last_sync() -> Result<()> {
    let parts = ExportedSnapshotParts {
        class_defaults: serde_json::json!({}),
        unread_root_fields: Vec::new(),
        open_root_fields: Vec::new(),
        instances: vec![Default::default()],
        native_properties_by_instance: None,
    };
    let last_sync = || bail!("The last sync is read for nothing");
    let held = parts.unread_from("Workspace", last_sync, Path::new("no.renium"))?;
    assert!(held.is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn a_service_gets_the_marks_of_roblox_only_where_the_capture_lacks_them() -> Result<()> {
    for (open, marks) in [(vec!["Tags"], 1), (vec![], 0)] {
        let parts = ExportedSnapshotParts {
            class_defaults: serde_json::json!({}),
            unread_root_fields: Vec::new(),
            open_root_fields: open,
            instances: vec![crate::snapshot::types::SnapshotInstance {
                class_name: "Workspace".into(),
                name: "Workspace".into(),
                instance_index: Some(1),
                ..Default::default()
            }],
            native_properties_by_instance: None,
        };
        let held = HeldService {
            attributes: Map::from_iter([("RBXMark".into(), true.into()), ("Own".into(), 1.into())]),
            ..Default::default()
        };
        let state = exported_parts_to_service_state("Workspace", parts, Some(held))?;
        assert_eq!(state.instances[0].attributes.len(), marks);
    }
    Ok(())
}
