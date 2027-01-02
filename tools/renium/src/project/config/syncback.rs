use std::borrow::Cow;
use std::cell::{LazyCell, OnceCell};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use globset::escape as escape_glob;
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::automation::reconcile::{UnkeptValues, keep_aside};
use crate::bytecode::apply_file_mutations;
use crate::bytecode::edit::validate_settings_model_internal_references;
use crate::editor::document::EditorDocumentIndex;
use crate::editor::paths::{
    infer_editor_source_path_spec_in_service, infer_source_script,
    merge_editor_source_files_into_document, run_context_name, script_of_folder, script_suffix,
    source_context, take_in_folders,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::twins::{Disk, Named, Sibling, init_files, name_children, scripts_named};
use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, decode_settings_bytecode, encode_settings_bytecode,
    reindex_reference_indices, reindex_store_reference_indices, visit_reference_objects_mut,
};
use crate::settings::equivalence::align_settings_ids_to_reference;
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::SyncedFiles;
use crate::snapshot::refs::{remap_record_reference_ids, store_service};
use crate::system::contents::read_own;
use crate::system::files::{
    atomic_write_file, discard_directory, path_extension_is, reach, read_file_if_present,
    retry_denied, service_settings_path, sha256_hex, unique_child_stem,
};
use crate::system::listing::Listing;
use crate::system::path_map::PathMap;
use crate::system::watch::FileWatcher;

use super::adapter_format::{
    AdapterFormat, adapter_format, adapter_output_path, compare_or_write, localization_json_to_csv,
    render_adapter, validate_adapter_source,
};
use super::projection::{
    copy_directory_tree, filter_allows_candidate_pair, find_document_target,
    find_document_target_optional, find_document_target_optional_with_ordinals,
    folder_projects_below, fresh_projection_stage, owned_filter_candidate, path_is_ignored,
    projection_field_owners, projection_source_owner_paths, put_in_order_of_store,
    refresh_stage_service_settings, stage_adapter, stage_mount, stage_project, target_segments,
};
use super::projection_references::{canonicalize_projection_references, id_in_file, way_to};
use super::validation::{validate_nested_project, validate_project};
use super::write_back::{
    Composed, Lookup, Lookups, Studio, as_last_synced, cannot_say, described_as_held,
    documents_alike, files_of, lookups, metadata_stem, place_there, projected_parts_alike,
    studio_place,
};
use super::{
    AdapterBaseline, AdapterBaselineEntry, AdapterDirection, AdapterSpec, DEFAULT_PROJECTS,
    DescribedFiles, FilterDirection, FilterRule, FilterScope, LoadedProject, MountOwnership,
    OwnedFilterCandidate, ProjectScriptNaming, ProjectTarget, ProjectionFieldOwner,
    ProjectionStage, ReverseOwner, ReverseSource, StageRoot, StagedPlaces, Unheld, UnheldKind,
    absolute_path, active_target_ordinals, cache_script_naming, cached_script_naming,
    filter_allows_scope, filter_path_segments, folder_project, load_nested_project, load_project,
    maps_folder_projects, may_change, name_and_row, names_of, parse_jsonc_value, path_slash,
    project_part, project_script_naming, project_source_roots, project_tree_nodes, recording_stage,
    scripts_of_folder, target_is_within, targets_are_equal, with_project_target, with_target_parts,
    write_project_parts,
};

fn adapter_key(adapter: &AdapterSpec) -> String {
    let segments = adapter.target.segments();
    let mut ordinals = adapter.target.ordinals();
    ordinals.resize(segments.len(), 1);
    format!(
        "{}\0{}",
        path_slash(&adapter.source),
        serde_json::to_string(&(segments, ordinals)).unwrap_or_else(|_| adapter.target.to_string())
    )
}

/// The target half of a baseline key: the `(segments, ordinals)` pair
/// `adapter_key` writes, or the project target text of an older baseline.
fn baseline_key_target(text: &str) -> Result<Vec<String>> {
    if let Ok((segments, _)) = serde_json::from_str::<(Vec<String>, Vec<usize>)>(text) {
        return Ok(segments);
    }
    let target = serde_json::from_str::<ProjectTarget>(text)
        .unwrap_or_else(|_| ProjectTarget::Shorthand(text.to_string()));
    target_segments(&target)
}

fn adapter_target_bytes_from_root(
    loaded: &LoadedProject,
    root: &Path,
    adapter: &AdapterSpec,
    format: AdapterFormat,
) -> Result<Option<Vec<u8>>> {
    with_project_target(&adapter.target, |target| {
        let service = target
            .first()
            .context("Adapter target must include a service")?;
        let settings = service_settings_path(&root.join(service));
        if !settings.is_file() {
            return Ok(None);
        }
        let document = SettingsBytecode::read_file(&settings)?;
        if find_document_target_optional(&document, target)?.is_none() {
            return Ok(None);
        }
        reversible_bytes(
            &loaded.root.join(&adapter.source),
            format,
            &document,
            target,
            None,
        )
        .map(Some)
    })
}

fn create_adapter_stage(loaded: &LoadedProject, name: &str) -> Result<ProjectionStage> {
    let root = fresh_projection_stage(
        &loaded.root.join(".renium").join("build-staging"),
        &format!("adapter-{name}-"),
    )?;
    let copy = StageRoot::of(loaded, root);
    let source_root = loaded.root.join(&loaded.project.source_root);
    crate::project::storage::copy_stores_to_stage(&source_root, &copy.0)?;
    if source_root.is_dir() {
        copy_directory_tree(&source_root, &copy.0)?;
    }
    cache_script_naming(&copy.0, loaded);
    Ok(ProjectionStage::of_copy(copy, BTreeMap::new()))
}

fn load_adapter_baseline(loaded: &LoadedProject) -> Result<(PathBuf, AdapterBaseline)> {
    let path = loaded.root.join(".renium").join("adapter-baseline.json");
    // One that a power cut left torn is no baseline.
    let bytes = read_file_if_present(&path)?;
    let baseline = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Ok((path, baseline.unwrap_or_default()))
}

pub(super) fn build_adapters(loaded: &LoadedProject, check: bool) -> Result<()> {
    let mut changed = Vec::new();
    let (baseline_path, mut baseline) = load_adapter_baseline(loaded)?;
    let mut transaction_paths = Vec::new();
    let mut active_baseline_keys = BTreeSet::new();
    let mut active_outputs = BTreeMap::new();
    let mut active_output_owned = BTreeMap::new();
    for adapter in &loaded.project.adapters {
        let key = adapter_key(adapter);
        active_baseline_keys.insert(key.clone());
        let format = adapter_format(adapter)?;
        if adapter.direction == AdapterDirection::FromProject {
            active_outputs.insert(key, None);
            continue;
        }
        let output = adapter_output_path(loaded, adapter, format)?;
        let owned = output.as_deref().is_some_and(|path| {
            baseline.entries.get(&key).is_some_and(|entry| {
                entry.output_owned
                    && entry.output.as_deref().is_some_and(|previous| {
                        absolute_path(&loaded.root.join(previous)) == absolute_path(path)
                    })
            }) || !path.exists()
        });
        if let Some(output) = output.as_ref() {
            transaction_paths.push(output.clone());
        }
        if format.is_reversible() {
            let target = target_segments(&adapter.target)?;
            let service = target
                .first()
                .context("Adapter target must include a service")?;
            transaction_paths.push(service_settings_path(
                &loaded.root.join(&loaded.project.source_root).join(service),
            ));
        }
        active_output_owned.insert(key.clone(), owned);
        active_outputs.insert(key, output);
    }
    for (key, entry) in &baseline.entries {
        if let Some(output) = entry.output.as_deref() {
            transaction_paths.push(loaded.root.join(output));
        }
        if active_baseline_keys.contains(key) {
            continue;
        }
        let Some((_, target)) = key.split_once('\0') else {
            continue;
        };
        let target = baseline_key_target(target)?;
        if let Some(service) = target.first() {
            transaction_paths.push(service_settings_path(
                &loaded.root.join(&loaded.project.source_root).join(service),
            ));
        }
    }
    if !active_baseline_keys.is_empty() || baseline_path.exists() {
        transaction_paths.push(baseline_path.clone());
    }
    transaction_paths.sort();
    transaction_paths.dedup();
    let originals = if check {
        Vec::new()
    } else {
        transaction_paths
            .iter()
            .map(|path| {
                fs::read(path).map(Some).or_else(|error| {
                    if error.kind() == io::ErrorKind::NotFound {
                        Ok(None)
                    } else {
                        Err(error)
                    }
                })
            })
            .collect::<io::Result<Vec<_>>>()?
    };
    let result = (|| -> Result<()> {
        prune_stale_adapter_targets(
            loaded,
            &mut baseline,
            &active_baseline_keys,
            &active_outputs,
            check,
            &mut changed,
        )?;
        for adapter in &loaded.project.adapters {
            if adapter.direction != AdapterDirection::FromProject {
                continue;
            }
            let key = adapter_key(adapter);
            let Some(entry) = baseline.entries.get_mut(&key) else {
                continue;
            };
            if entry.output.is_none() && entry.output_hash.is_none() && !entry.output_owned {
                continue;
            }
            if check {
                changed.push(format!("adapter baseline {}", adapter.source.display()));
            } else {
                entry.output = None;
                entry.output_hash = None;
                entry.output_owned = false;
            }
        }
        let reversible = loaded
            .project
            .adapters
            .iter()
            .filter_map(|adapter| {
                let format = adapter_format(adapter).ok()?;
                (adapter.direction != AdapterDirection::FromProject && format.is_reversible())
                    .then_some((adapter, format))
            })
            .collect::<Vec<_>>();
        let mut baseline_updates = BTreeMap::<String, (String, String)>::new();
        if !reversible.is_empty() {
            let expected_stage = create_adapter_stage(loaded, "expected")?;
            for (adapter, _) in &reversible {
                stage_adapter(loaded, expected_stage.root(), adapter)?;
            }
            let canonical_root = loaded.root.join(&loaded.project.source_root);
            let mut apply = Vec::new();
            for (adapter, format) in &reversible {
                let key = adapter_key(adapter);
                let source_hash = sha256_hex(&reach(loaded.root.join(&adapter.source), |at| {
                    fs::read(at)
                })?);
                let current =
                    adapter_target_bytes_from_root(loaded, &canonical_root, adapter, *format)?;
                let expected = adapter_target_bytes_from_root(
                    loaded,
                    expected_stage.root(),
                    adapter,
                    *format,
                )?
                .context("Adapter staging did not create its target")?;
                let current_hash = current.as_deref().map(sha256_hex);
                let expected_hash = sha256_hex(&expected);
                let equal = current.as_deref() == Some(expected.as_slice());
                let mut apply_source = adapter.direction == AdapterDirection::ToProject;
                let mut update_baseline = equal;
                if adapter.direction == AdapterDirection::TwoWay && !equal {
                    if let Some(previous) = baseline.entries.get(&key) {
                        if current.is_none() {
                            bail!(
                                "Two-way adapter target '{}' was deleted after its last successful sync; restore it from {} or remove the adapter",
                                adapter.target,
                                adapter.source.display()
                            );
                        }
                        let source_changed = source_hash != previous.source_hash;
                        let target_changed =
                            current_hash.as_deref() != Some(previous.target_hash.as_str());
                        match (source_changed, target_changed) {
                            (true, false) => apply_source = true,
                            (false, true) => {}
                            (true, true) => {
                                bail!(
                                    "Two-way adapter conflict for '{}': both {} and its canonical target changed since the last successful sync",
                                    adapter.target,
                                    adapter.source.display()
                                );
                            }
                            (false, false) => {
                                bail!(
                                    "Two-way adapter '{}' has a divergent baseline; edit one side before building",
                                    adapter.target
                                );
                            }
                        }
                    } else {
                        apply_source = true;
                    }
                }
                if apply_source {
                    apply.push((*adapter, *format));
                    update_baseline = true;
                }
                if update_baseline {
                    baseline_updates.insert(key, (source_hash, expected_hash));
                }
            }
            if !apply.is_empty() {
                let output_stage = create_adapter_stage(loaded, "apply")?;
                let mut services = BTreeSet::new();
                for (adapter, _) in &apply {
                    stage_adapter(loaded, output_stage.root(), adapter)?;
                    let target = target_segments(&adapter.target)?;
                    services.insert(
                        target
                            .first()
                            .context("Adapter target must include a service")?
                            .clone(),
                    );
                }
                for service in services {
                    let staged = service_settings_path(&output_stage.root().join(&service));
                    let canonical = service_settings_path(&canonical_root.join(&service));
                    compare_or_write(
                        &canonical,
                        &reach(&staged, |at| fs::read(at))?,
                        check,
                        &mut changed,
                    )?;
                }
            }
        }
        for adapter in &loaded.project.adapters {
            if adapter.direction == AdapterDirection::FromProject {
                continue;
            }
            let source = loaded.root.join(&adapter.source);
            let format = adapter_format(adapter)?;
            validate_adapter_source(&source, format)?;
            if let Some(output) = adapter_output_path(loaded, adapter, format)? {
                let bytes = render_adapter(&source, format)?;
                compare_or_write(&output, &bytes, check, &mut changed)?;
            }
        }
        if active_baseline_keys.is_empty() {
            if baseline_path.is_file() {
                if check {
                    changed.push(path_slash(&baseline_path));
                } else {
                    reach(&baseline_path, crate::system::files::remove_file)?;
                }
            }
        } else if !check {
            for adapter in &loaded.project.adapters {
                if adapter.direction == AdapterDirection::FromProject {
                    continue;
                }
                let format = adapter_format(adapter)?;
                let source_bytes = reach(loaded.root.join(&adapter.source), |at| fs::read(at))?;
                let key = adapter_key(adapter);
                let target_hash = if format.is_reversible() {
                    let Some((_, target_hash)) = baseline_updates.get(&key) else {
                        continue;
                    };
                    target_hash.clone()
                } else {
                    String::new()
                };
                let output = adapter_output_path(loaded, adapter, format)?;
                let output_hash = output
                    .as_deref()
                    .map(fs::read)
                    .transpose()?
                    .map(|bytes| sha256_hex(&bytes));
                baseline.entries.insert(
                    key.clone(),
                    AdapterBaselineEntry {
                        source_hash: sha256_hex(&source_bytes),
                        target_hash,
                        format: Some(format.as_str().to_string()),
                        output: output
                            .as_deref()
                            .and_then(|path| path.strip_prefix(&loaded.root).ok())
                            .map(path_slash),
                        output_hash,
                        output_owned: active_output_owned.get(&key).copied().unwrap_or(false),
                        model_json_hierarchical: if format == AdapterFormat::ModelJson {
                            Some(model_json_source_is_hierarchical(
                                &loaded.root.join(&adapter.source),
                            )?)
                        } else {
                            None
                        },
                    },
                );
            }
            atomic_write_file(&baseline_path, &serde_json::to_vec_pretty(&baseline)?)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        if !check {
            restore_file_snapshots(&transaction_paths, &originals)?;
        }
        return Err(error);
    }
    if check && !changed.is_empty() {
        bail!("Generated adapter output is stale: {}", changed.join(", "));
    }
    crate::app::output::emit_global_output(
        &json!({
            "ok": true,
            "checked": check,
            "adapters": loaded.project.adapters.len(),
            "project": loaded.path,
        }),
        &format!(
            "{} {} adapter output{}",
            if check { "Checked" } else { "Built" },
            loaded.project.adapters.len(),
            if loaded.project.adapters.len() == 1 {
                ""
            } else {
                "s"
            }
        ),
    )
}

fn prune_stale_adapter_targets(
    loaded: &LoadedProject,
    baseline: &mut AdapterBaseline,
    active_keys: &BTreeSet<String>,
    active_outputs: &BTreeMap<String, Option<PathBuf>>,
    check: bool,
    changed: &mut Vec<String>,
) -> Result<()> {
    for (key, entry) in &baseline.entries {
        let Some(previous_output) = entry.output.as_deref() else {
            continue;
        };
        let previous_output = loaded.root.join(previous_output);
        let still_active = active_outputs
            .get(key)
            .and_then(|output| output.as_deref())
            .is_some_and(|output| absolute_path(output) == absolute_path(&previous_output));
        let is_own = may_change(&loaded.root, &previous_output);
        if still_active || !is_own || !previous_output.is_file() {
            continue;
        }
        let unchanged = entry.output_hash.as_deref().is_some_and(|hash| {
            fs::read(&previous_output).is_ok_and(|bytes| sha256_hex(&bytes) == hash)
        });
        if entry.output_owned && unchanged {
            if check {
                changed.push(path_slash(&previous_output));
            } else {
                reach(&previous_output, crate::system::files::remove_file)?;
            }
        }
    }
    let stale = baseline
        .entries
        .keys()
        .filter(|key| !active_keys.contains(*key))
        .cloned()
        .collect::<Vec<_>>();
    for key in stale {
        let Some((_source, target_text)) = key.split_once('\0') else {
            if check {
                changed.push("adapter baseline entry".to_string());
            } else {
                baseline.entries.remove(&key);
            }
            continue;
        };
        if check {
            changed.push(format!("removed adapter {target_text}"));
            continue;
        }
        baseline.entries.remove(&key);
    }
    Ok(())
}

fn restore_file_snapshots(paths: &[PathBuf], originals: &[Option<Vec<u8>>]) -> Result<()> {
    let mut errors = Vec::new();
    for (path, original) in paths.iter().zip(originals).rev() {
        if let Err(error) = restore_file_snapshot(path, original.as_deref()) {
            errors.push(format!("{}: {error}", path.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("Adapter rollback was incomplete: {}", errors.join("; "))
    }
}

fn restore_file_snapshot(path: &Path, original: Option<&[u8]>) -> Result<()> {
    if let Some(bytes) = original {
        atomic_write_file(path, bytes)
    } else if path.is_file() {
        reach(path, crate::system::files::remove_file)
    } else {
        Ok(())
    }
}

pub(super) fn projection_copy(loaded: &LoadedProject) -> Result<StageRoot> {
    let parent = loaded.root.join(".renium").join("build-staging");
    fresh_projection_stage(&parent, "").map(|copy| StageRoot::of(loaded, copy))
}

/// The staged services under a folder, with the text of their scripts.
pub(super) struct StagedServices {
    root: PathBuf,
    pub(super) documents: HashMap<String, SettingsBytecode>,
    sources: HashMap<String, OnceCell<HashMap<String, ReverseSource>>>,
}

impl StagedServices {
    pub(super) fn of(root: &Path, documents: HashMap<String, SettingsBytecode>) -> Self {
        Self {
            root: root.to_path_buf(),
            sources: (documents.keys())
                .map(|service| (service.clone(), OnceCell::new()))
                .collect(),
            documents,
        }
    }

    fn sources(&self, service: &str) -> Result<&HashMap<String, ReverseSource>> {
        let missing = || format!("Missing projected service {service}");
        let sources = self.sources.get(service).with_context(missing)?;
        if let Some(sources) = sources.get() {
            return Ok(sources);
        }
        let read = projection_sources(&self.root, &self.documents[service])?;
        Ok(sources.get_or_init(|| read))
    }

    /// Takes what the filters of the project leave in Studio as the files
    /// `made` it. Studio numbers its instances anew with each start, so each is
    /// first told the id that the files have for it.
    fn leave_filtered(&mut self, loaded: &LoadedProject, made: &Self) -> Result<()> {
        if loaded.project.filters.is_empty() {
            return Ok(());
        }
        for (service, document) in &mut self.documents {
            let missing = || format!("Missing projected service {service}");
            let sources = self.sources.get_mut(service).with_context(missing)?;
            let (target, baseline) = (std::slice::from_ref(service), made.documents.get(service));
            if let (Some(baseline), None) = (baseline, sources.get()) {
                align_settings_ids_to_reference(baseline, document);
            }
            // The staged scripts stand where the instances do before that.
            let read = |held: &SettingsBytecode| {
                if sources.get().is_none() {
                    *sources = OnceCell::from(projection_sources(&self.root, held)?);
                }
                Ok(())
            };
            let left = apply_reverse_filters(loaded, target, (document, baseline), read)?;
            if let Some(sources) = sources.get_mut().filter(|_| !left.is_empty()) {
                leave_sources(sources, &left, made.sources(service)?);
            }
        }
        Ok(())
    }

    /// What the service holds at `target`, which its `places` tell, with the
    /// text of its scripts.
    pub(super) fn held(
        &self,
        places: &Lookups<'_>,
        target: &[String],
    ) -> Result<ProjectedPart<'_>> {
        let service = &target[0];
        let part = (places.get(service.as_str()))
            .and_then(|places| places.part(target))
            .with_context(|| format!("There is no {} in what is staged", target.join(".")))?;
        Ok((part, self.sources(service)?))
    }
}

/// Gives the scripts `left` in Studio the text that the files have.
fn leave_sources(
    sources: &mut HashMap<String, ReverseSource>,
    left: &[String],
    files: &HashMap<String, ReverseSource>,
) {
    for id in left {
        match files.get(id) {
            Some(source) => sources.insert(id.clone(), source.clone()),
            None => sources.remove(id),
        };
    }
}

/// The copies Studio has beside an instance that a file or folder of the
/// project `makes`, which nothing but a name of its own tells from it. Each is
/// told, and stays in Studio alone until it has one. Beside a file that is
/// `apart` from others of its name, scripts and folders have their own, and the
/// script of a file beside a project that went since the `last_sync` is no copy.
fn copies_beside<'a>(
    (loaded, last_sync): (&LoadedProject, Option<&SyncedFiles>),
    makes: impl Iterator<Item = (Vec<String>, &'a Path, bool)>,
    made: &Lookups<'_>,
    studio: &Studio<'_>,
    plan: &mut ReversePlan,
) -> Vec<ProjectTarget> {
    let mut seen = HashSet::new();
    let mut copies = Vec::new();
    let naming = project_script_naming(&loaded.project);
    let is_gone = |file: &Path| {
        let held = file.strip_prefix(&loaded.root).unwrap_or(file);
        last_sync.is_some_and(|last| last.hashes.contains_key(held)) && !file.exists()
    };
    for (whole, source, apart) in makes {
        let (Some(made), Some(held)) = (
            made.get(whole[0].as_str()),
            studio.lookups.get(whole[0].as_str()),
        ) else {
            continue;
        };
        for depth in 2..=whole.len() {
            let target = &whole[..depth];
            let class = made
                .class_at(target)
                .filter(|_| apart && depth == whole.len());
            let (mut alike, own) = (held.alike(target, class), made.alike(target, class));
            let own = own.len().max(1);
            if alike.len() > own && depth == whole.len() && is_nested_project_path(source) {
                let gone = scripts_named(&naming, files_of(source));
                for (_, class) in gone.filter(|(file, _)| is_gone(file)) {
                    let is_it = |nth: &usize| held.class_of(target, *nth) == Some(&*class);
                    let of_project = usize::from(made.class_at(target) == Some(&*class));
                    if alike.iter().filter(|nth| is_it(nth)).count() > of_project {
                        alike.remove(alike.iter().rposition(is_it).expect("one is counted"));
                    }
                }
            }
            let count = alike.len();
            if count <= own || !seen.insert(target.to_vec()) {
                continue;
            }
            let above = held.numbers(&target[..depth - 1]);
            copies.extend(alike[own..].iter().map(|nth| {
                let ordinals = [&above[..], &[*nth]].concat();
                ProjectTarget::from_parts(names_of(target), ordinals)
            }));
            plan.unheld.push(Unheld {
                service: target[0].clone(),
                path: PathBuf::new(),
                kind: UnheldKind::Changed,
                note: Some(format!(
                    "Studio has {} {count} times, and {} goes into the first. Give each copy a name of its own to have it in the files too, or delete it in Studio.",
                    names_of(target).join("."),
                    path_slash(source.strip_prefix(&loaded.root).unwrap_or(source))
                )),
            });
        }
    }
    copies
}

/// Gives Studio's rows the ids of the project's in services where only its row
/// tells a project from others of its name. Has the scripts beside it stand
/// where their files are, and gives its id to the one of them that has the
/// text of its script, where another was taken for it. Where Studio has just one
/// of two alike, it is the one that both sides held at the `last_sync`.
fn tell_projects_apart(
    (loaded, last_sync): (&LoadedProject, Option<&SyncedFiles>),
    made: &Composed,
    owners: &[ReverseOwner],
    changed: &mut StagedServices,
) -> Result<()> {
    let naming = project_script_naming(&loaded.project);
    let mut matched = HashSet::new();
    for ReverseOwner { target, source, .. } in owners {
        let (service, id) = (
            &target[0],
            target.last().and_then(|name| name_and_row(name).1),
        );
        let (Some(id), true) = (id, changed.documents.contains_key(service)) else {
            continue;
        };
        if matched.insert(service) {
            let held = changed.documents.get_mut(service);
            for (held, made) in held.into_iter().zip(made.services.documents.get(service)) {
                align_settings_ids_to_reference(made, held);
            }
        }
        let own = made.services.sources(service)?;
        changed.sources(service)?;
        let StagedServices {
            documents, sources, ..
        } = &mut *changed;
        let document = documents.get_mut(service).context("No service")?;
        let held = sources.get_mut(service).and_then(OnceCell::get_mut);
        let held = held.context("No scripts")?;
        let files = made.services.documents.get(service);
        let alone = files.and_then(|files| Some((files, one_of_alike(files, document, id)?)));
        if let Some((files, (at, other))) = alone {
            let other = &files.instances[other];
            let was = document.instances[at].settings_id.clone();
            let context = other
                .properties
                .get("RunContext")
                .and_then(run_context_name);
            let suffix = script_suffix(&naming, &other.class_name, source_context(context));
            let extension = own.get(&other.settings_id).map_or("", |own| &own.extension);
            let name = format!("{}{}.{extension}", other.name, suffix.unwrap_or_default());
            let project = files_of(source);
            let was_held = [project, &project.with_file_name(name)]
                .map(|file| last_sync.is_some_and(|last| last.held_below(&loaded.root, file)));
            let text = held.get(&was).map(|held| &held.text);
            let has_text = [id, &other.settings_id]
                .map(|id| text.is_some() && text == own.get(id).map(|own| &own.text));
            let told = [was_held, has_text]
                .into_iter()
                .find(|[one, other]| one != other);
            let now = told.map(|[is_project, _]| if is_project { id } else { &other.settings_id });
            let is_free = |now: &&str| {
                let mut rows = document.instances.iter().enumerate();
                rows.all(|(row, held)| row == at || held.settings_id != **now)
            };
            if let Some(now) = now.filter(is_free) {
                if let Some(mut script) = held.remove(&was) {
                    if let Some(own) = own.get(now) {
                        (script.in_folder, script.extension) =
                            (own.in_folder, own.extension.clone());
                    }
                    held.insert(now.to_string(), script);
                }
                give_ids(document, service, &HashMap::from([(was, now.to_string())]));
                continue;
            }
        }
        let rows = &document.instances;
        let Some(at) = rows.iter().position(|row| row.settings_id == id) else {
            continue;
        };
        let is_beside = |other: &usize| {
            let (row, other) = (&rows[at], &rows[*other]);
            row.parent_index == other.parent_index && row.name == other.name
        };
        let beside = (0..rows.len()).filter(is_beside).collect::<Vec<_>>();
        let has_text = |row: usize, of: usize| {
            let texts = (held.get(&rows[row].settings_id)).zip(own.get(&rows[of].settings_id));
            texts.is_some_and(|(held, own)| held.text == own.text)
        };
        let is_exchanged = |other: &usize| {
            let is_like = *other != at && rows[*other].class_name == rows[at].class_name;
            let stands = has_text(at, at) || has_text(*other, *other);
            is_like && !stands && (has_text(*other, at) || has_text(at, *other))
        };
        let other = beside.iter().find(|other| is_exchanged(other));
        let ids = other.map(|other| [at, *other].map(|row| rows[row].settings_id.clone()));
        let beside = beside.iter().map(|row| &rows[*row].settings_id);
        for id in beside.cloned().collect::<Vec<_>>() {
            if let (Some(held), Some(own)) = (held.get_mut(&id), own.get(&id)) {
                (held.in_folder, held.extension) = (own.in_folder, own.extension.clone());
            }
        }
        if let Some([one, other]) = ids {
            let texts = [&one, &other].map(|id| held.get(id).map(|held| held.text.clone()));
            for (id, text) in [&other, &one].into_iter().zip(texts) {
                if let Some((held, text)) = held.get_mut(id).zip(text) {
                    held.text = text;
                }
            }
            let ids = HashMap::from([(one.clone(), other.clone()), (other, one)]);
            give_ids(document, service, &ids);
        }
    }
    Ok(())
}

/// Gives the rows of `document` the other one of their `ids`, and what refers to them.
fn give_ids(document: &mut SettingsBytecode, service: &str, ids: &HashMap<String, String>) {
    for row in &mut document.instances {
        if let Some(id) = ids.get(&row.settings_id) {
            row.settings_id.clone_from(id);
        }
        remap_record_reference_ids(&mut row.properties, ids, Some(service));
        remap_record_reference_ids(&mut row.attributes, ids, Some(service));
    }
}

/// The row of the one script that Studio has where the files make two with nothing
/// in them that only their order tells apart, the project with the `id` and a
/// script beside it, and the row of that script in the files.
fn one_of_alike(
    files: &SettingsBytecode,
    studio: &SettingsBytecode,
    id: &str,
) -> Option<(usize, usize)> {
    let at = files
        .instances
        .iter()
        .position(|row| row.settings_id == id)?;
    let own = &files.instances[at];
    let above = &files.instances[own.parent_index?].settings_id;
    let alike = |document: &SettingsBytecode| {
        let rows = &document.instances;
        let above = rows.iter().position(|row| row.settings_id == *above)?;
        let is_alike = |at: &usize| {
            let row = &rows[*at];
            row.parent_index == Some(above)
                && (&row.name, &row.class_name) == (&own.name, &own.class_name)
                && !rows.iter().any(|below| below.parent_index == Some(*at))
        };
        Some((0..rows.len()).filter(is_alike).collect::<Vec<_>>())
    };
    let ([one, other], [there]) = (&alike(files)?[..], &alike(studio)?[..]) else {
        return None;
    };
    let other = [(*one, *other), (*other, *one)];
    let (_, other) = other.into_iter().find(|(own, _)| *own == at)?;
    is_lua_source_class(&own.class_name).then_some((*there, other))
}

/// Takes from `owners` those whose place Studio does not have, which stay as
/// the files have them, and gives the places Studio has them at instead. Each
/// that was there at the `last_sync` is told, and so is a read-only mount that
/// Studio changed.
fn settle_owners(
    loaded: &LoadedProject,
    owners: &mut Vec<ReverseOwner>,
    (composed, places, last_sync): (&StagedServices, &Lookups<'_>, Option<&SyncedFiles>),
    studio: &mut Studio<'_>,
    plan: &mut ReversePlan,
) -> Result<Vec<ProjectTarget>> {
    let mut elsewhere = Vec::new();
    let named = |path: &Path| path_slash(path.strip_prefix(&loaded.root).unwrap_or(path));
    let project = named(&loaded.tree_file());
    let mut kept = Vec::with_capacity(owners.len());
    for owner in owners.drain(..) {
        let service = owner.target[0].as_str();
        let (Some(made), Some(held)) = (places.get(service), studio.lookups.get(service)) else {
            kept.push(owner);
            continue;
        };
        if held.at(&owner.target).is_some() {
            let changed = owner.ownership == MountOwnership::ReadOnly
                && !projected_parts_alike(
                    composed.held(places, &owner.target)?,
                    studio.services.held(&studio.lookups, &owner.target)?,
                );
            if changed {
                let (target, source) = (names_of(&owner.target).join("."), named(&owner.source));
                plan.unheld.push(Unheld {
                    note: Some(format!(
                        "Studio changed {target}, which {project} mounts read-only. Edit {source}, make the mount writable, or put it back with `rbx ps {source} --replace-studio`."
                    )),
                    service: service.to_string(),
                    path: owner.source.clone(),
                    kind: UnheldKind::Changed,
                });
            }
            kept.push(owner);
            continue;
        }
        if made.at(&owner.target).is_none() {
            continue;
        }
        let files = files_of(&owner.source);
        // Its stores hold the rest of what the files give there.
        let mut paths = crate::project::storage::stores_below(&loaded.root, &owner.target)?;
        paths.insert(0, files.to_path_buf());
        let mut lacks = |kind, mut note: Option<String>| {
            plan.unheld.extend(paths.drain(..).map(|path| Unheld {
                service: service.to_string(),
                path,
                kind,
                note: note.take(),
            }));
        };
        if last_sync.is_some_and(|last| !last.held_below(&loaded.root, files)) {
            lacks(UnheldKind::Unsent, None);
            studio.unsent.push(owner.target);
            continue;
        }
        if (studio.lost.iter()).any(|lost| owner.target.starts_with(lost)) {
            lacks(UnheldKind::Gone, None);
            continue;
        }
        let gone = |depth: &usize| {
            let target = &owner.target[..*depth];
            let place = studio_place(made, held, target);
            place.is_none_or(|place| names_of(&place) != names_of(target))
        };
        let depth = (2..owner.target.len())
            .find(gone)
            .unwrap_or(owner.target.len());
        let lost = owner.target[..depth].to_vec();
        let (target, source) = (names_of(&lost).join("."), named(&owner.source));
        let note = match studio_place(made, held, &lost)
            .map(|place| names_of(&place))
            .filter(|place| *place != names_of(&lost))
        {
            Some(place) => {
                let now = place.join(".");
                elsewhere.push(ProjectTarget::from_parts(place, Vec::new()));
                format!(
                    "Studio has {target} as {now}, and {project} maps {source} into it. Rename it in {project} too, or make {target} again with `rbx ps {source} --replace-studio`."
                )
            }
            None => format!(
                "Studio has no {target}, and {project} maps {source} into it. Take it out of {project}, or put it back with `rbx ps {source} --replace-studio`."
            ),
        };
        studio.lost.push(lost);
        lacks(UnheldKind::Gone, Some(note));
    }
    *owners = kept;
    Ok(elsewhere)
}

/// The files that only keep a folder in git or that a file browser leaves.
const EMPTY_FOLDER_FILES: [&str; 4] = [".gitkeep", ".keep", ".DS_Store", "Thumbs.db"];

fn marks_empty_folder(file: &Path) -> bool {
    (file.file_name()).is_some_and(|name| EMPTY_FOLDER_FILES.iter().any(|empty| name == *empty))
}

/// Removes `folder` unless it holds anything but `EMPTY_FOLDER_FILES`.
fn remove_empty_folder(folder: &Path) -> std::io::Result<()> {
    let held = fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    if !held.iter().all(|file| marks_empty_folder(file)) {
        return Ok(());
    }
    let mut files = held.iter();
    files.try_for_each(|file| retry_denied(|| crate::system::files::remove_file(file)))?;
    match retry_denied(|| fs::remove_dir(folder)) {
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        removed => removed,
    }
}

/// The files a changed staged copy gives the project.
#[derive(Default)]
struct ReversePlan {
    writes: BTreeMap<PathBuf, Vec<u8>>,
    removals: BTreeSet<PathBuf>,
    /// The folders Studio has no instance for, the deepest first.
    folders: Vec<PathBuf>,
    /// What the files cannot hold, which stays as they have it.
    unheld: Vec<Unheld>,
    /// The project's folder, and the files it had at the last sync.
    synced: Option<(PathBuf, Arc<PathMap<String>>)>,
}

/// Whether two contents of the file at `path` say the same: those of a store
/// also where the instance it is for has another name.
fn files_alike(path: &Path, one: &[u8], other: &[u8]) -> Result<bool> {
    if one == other || !path_extension_is(path, &["renium"]) {
        return Ok(one == other);
    }
    let [one, mut other] = [one, other].map(decode_settings_bytecode);
    let one = one?;
    if let (Some(root), Ok(other)) = (one.instances.first(), &mut other)
        && let Some(named) = other.instances.first_mut()
    {
        named.name.clone_from(&root.name);
    }
    Ok(documents_alike(one, other?))
}

impl ReversePlan {
    /// Whether the last sync had no file at `path`.
    fn is_new(&self, path: &Path) -> bool {
        (self.synced.as_ref()).is_some_and(|(root, hashes)| {
            (path.strip_prefix(root)).is_ok_and(|path| !hashes.contains_key(path))
        })
    }

    /// Whether the script at `path` was there at the last sync and is gone,
    /// without another one that took its name with another ending.
    fn is_gone(&self, path: &Path) -> bool {
        let Some((root, hashes)) = &self.synced else {
            return false;
        };
        let was_there =
            |path: &Path| (path.strip_prefix(root)).is_ok_and(|path| hashes.contains_key(path));
        let is_new = |ending: &&str| {
            let path = path.with_extension(ending);
            path.is_file() && !was_there(&path)
        };
        was_there(path) && !path.is_file() && !["luau", "lua"].iter().any(is_new)
    }

    /// Of two places that fill one file, the one that changed it counts.
    fn write(&mut self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        if let Some(held) = self.writes.get(&path).filter(|held| **held != bytes) {
            let stands = read_file_if_present(&path)?;
            let is_as_it_stands = |bytes: &[u8]| match &stands {
                Some(stands) => files_alike(&path, stands, bytes),
                None => Ok(false),
            };
            if is_as_it_stands(&bytes)? || files_alike(&path, held, &bytes)? {
                return Ok(());
            }
            if !is_as_it_stands(held)? {
                bail!(
                    "Two places of the project fill {} and hold it differently; make them alike in Studio, or map it to one instance only",
                    path.display()
                );
            }
        }
        self.writes.insert(path, bytes);
        Ok(())
    }

    fn apply(mut self) -> Result<()> {
        // An `init` file that says nothing stays as long as the one that does.
        let stays = |file: &PathBuf| {
            self.writes.contains_key(file) || file.is_file() && !self.removals.contains(file)
        };
        let is_unread = |file: &PathBuf| {
            let (files, own) = init_files(file);
            files[..own].iter().any(stays)
        };
        let removals = self.removals.iter();
        let removals = removals.filter(|file| !self.writes.contains_key(*file) && !is_unread(file));
        self.removals = removals.cloned().collect();
        (self.writes).retain(|path, bytes| fs::read(path).map_or(true, |held| held != *bytes));
        if !self.writes.is_empty() || !self.removals.is_empty() {
            let removals = self.removals.into_iter().collect::<Vec<_>>();
            apply_file_mutations(&self.writes, &removals)?;
        }
        // Two places of the project can name the same one.
        for folder in self.folders.iter().filter(|folder| folder.is_dir()) {
            remove_empty_folder(folder)
                .with_context(|| format!("Failed to remove {}", folder.display()))?;
        }
        Ok(())
    }

    /// Plans to remove those of the `folders` in `place` that no instance of
    /// `document` stands for and that hold nothing, `EMPTY_FOLDER_FILES`
    /// aside, once the plan is applied. Notes those that other files which make no
    /// instance keep, or one that was never sent.
    fn drop_folders(
        &mut self,
        loaded: &LoadedProject,
        place: &ProjectPlace,
        document: &SettingsBytecode,
        found: &Found,
    ) -> Result<()> {
        let stays = |file: &&PathBuf| !marks_empty_folder(file) && !self.removals.contains(*file);
        let mapped = projection_source_owner_paths(loaded);
        let mut filled = HashSet::new();
        for path in (found.files.iter().filter(stays))
            .chain(self.writes.keys())
            .chain(&mapped)
        {
            let _ = path
                .ancestors()
                .try_for_each(|path| filled.insert(path).then_some(()));
        }
        let index = OnceCell::new();
        let apart = cached_script_naming(&place.folder).apart;
        let described = LazyCell::new(|| DescribedFiles::of_project(Some(loaded.clone())));
        let own = (found.files.iter().filter(stays)).filter(|file| {
            !crate::snapshot::export::holds_instances(file)
                && !super::only_gives_values(file)
                && !described.holds(file)
        });
        let unsent = (self.unheld.iter()).filter(|it| it.kind == UnheldKind::Unsent);
        let kept = own.chain(unsent.map(|it| &it.path));
        let kept = kept.flat_map(|file| file.ancestors().skip(1));
        let kept = (kept.take_while(|_| !found.folders.is_empty())).collect::<HashSet<_>>();
        let (mut folders, mut absent) = (Vec::new(), Vec::new());
        for folder in found.folders.iter().rev() {
            let is_kept = kept.contains(folder.as_path());
            if filled.contains(folder.as_path()) && !is_kept || path_is_ignored(loaded, folder)? {
                continue;
            }
            let index = index.get_or_init(|| EditorDocumentIndex::new(document));
            let mut instances = vec![0];
            for name in folder.strip_prefix(&place.folder)? {
                let name = name.to_str().unwrap_or_default();
                let below = |parent: &usize| index.folders_named(document, *parent, name, apart);
                instances = instances.iter().flat_map(below).collect();
            }
            if instances.is_empty() && is_kept {
                absent.push(Unheld {
                    service: store_service(document).unwrap_or_default().to_string(),
                    path: folder.clone(),
                    kind: UnheldKind::Absent,
                    note: None,
                });
            } else if instances.is_empty() {
                folders.push(folder.clone());
            }
        }
        self.folders.extend(folders);
        self.unheld.extend(absent);
        Ok(())
    }
}

/// Where a staged service, or a part of one, stands in the project.
struct ProjectPlace {
    folder: PathBuf,
    store: PathBuf,
    /// The folder of the source root named like the service, not a mapped one.
    of_source_root: bool,
}

impl ProjectPlace {
    fn of_service(loaded: &LoadedProject, service: &str) -> Self {
        let folder = loaded.root.join(&loaded.project.source_root).join(service);
        Self {
            store: crate::project::storage::service_store(&folder),
            folder,
            of_source_root: true,
        }
    }

    fn of_source(folder: PathBuf) -> Self {
        Self {
            store: service_settings_path(&folder),
            folder,
            of_source_root: false,
        }
    }

    /// What the project has there, unless it maps the folder to another place.
    fn found(&self, loaded: &LoadedProject) -> Result<Found> {
        if self.of_source_root
            && projection_source_owner_paths(loaded).contains(&absolute_path(&self.folder))
        {
            return Ok(Found::default());
        }
        let mut found = Found::in_folder(&self.folder)?;
        if maps_folder_projects(loaded)? {
            found.leave_projects(&self.folder);
        }
        Ok(found)
    }

    /// The script files of those `found` there, without those the project
    /// ignores or maps to another place.
    fn scripts(&self, loaded: &LoadedProject, found: &Found) -> Result<Vec<PathBuf>> {
        let naming = project_script_naming(&loaded.project);
        let files = found.scripts(&naming).map(|path| (path.clone(), ()));
        Ok(scripts_of_folder(loaded, &self.folder, files.collect())?
            .into_iter()
            .map(|(path, ())| path)
            .collect())
    }
}

/// The files and folders in a folder, each folder before what it holds.
#[derive(Default)]
struct Found {
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Found {
    fn in_folder(folder: &Path) -> Result<Self> {
        let listing = Listing::anew(folder);
        let folders = listing.folders_under(folder).iter();
        Ok(Self {
            files: listing.all_under(folder)?.to_vec(),
            folders: folders.filter(|at| *at != folder).cloned().collect(),
        })
    }

    /// Leaves out the folders below `folder` that are projects of their own,
    /// with all in them.
    fn leave_projects(&mut self, folder: &Path) {
        let is_default = |file: &&PathBuf| {
            (file.file_name()).is_some_and(|name| DEFAULT_PROJECTS.iter().any(|it| name == *it))
        };
        let projects = (self.files.iter().filter(is_default))
            .filter_map(|file| file.parent())
            .filter(|project| *project != folder)
            .map(Path::to_path_buf)
            .collect::<HashSet<_>>();
        if !projects.is_empty() {
            let is_own = |path: &PathBuf| !path.ancestors().any(|above| projects.contains(above));
            self.files.retain(is_own);
            self.folders.retain(is_own);
        }
    }

    fn scripts(&self, naming: &ProjectScriptNaming) -> impl Iterator<Item = &PathBuf> {
        self.files.iter().filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            infer_source_script(&name, naming).is_some()
        })
    }
}

/// The date of a staged file that nobody wrote since: long before any write,
/// at an even second, which every file system keeps.
fn staged_date() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}

fn date_staged(file: &Path) -> std::io::Result<()> {
    let mut opening = fs::OpenOptions::new();
    opening.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        opening.access_mode(FILE_WRITE_ATTRIBUTES);
    }
    opening.open(file)?.set_modified(staged_date())
}

fn is_as_dated(file: &Path) -> bool {
    let modified = fs::symlink_metadata(file).and_then(|file| file.modified());
    modified.is_ok_and(|modified| modified == staged_date())
}

impl ProjectionStage {
    /// Dates the staged files, which tells the services that nobody writes
    /// into from here on: `syncback_project_projection` leaves them out.
    pub(crate) fn dated(mut self) -> Self {
        if self.is_temporary() {
            let date = |service: &String| {
                let files = self.staged_files(service).ok()?;
                let dated =
                    (files.par_iter()).all(|file| !file.is_symlink() && date_staged(file).is_ok());
                dated.then(|| (service.clone(), files.len()))
            };
            self.dated = self.services.keys().filter_map(date).collect();
        }
        self
    }

    /// Whether nobody wrote into the files of `service` since they were dated.
    pub(super) fn stands(&self, service: &str) -> Result<bool> {
        let Some(count) = self.dated.get(service) else {
            return Ok(false);
        };
        let files = self.staged_files(service)?;
        Ok(files.len() == *count && files.par_iter().all(|file| is_as_dated(file)))
    }

    fn staged_files(&self, service: &str) -> Result<Vec<PathBuf>> {
        let folder = self.root.join(service);
        let mut files = Found::in_folder(&folder)?.files;
        let store = service_settings_path(&folder);
        if !store.starts_with(&folder) {
            files.push(store);
        }
        Ok(files)
    }
}

/// The place of a staged service that is the copy of one folder and one
/// store, or nothing where the project composes the service.
fn mirrored_place(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    service: &str,
) -> Option<ProjectPlace> {
    if (stage.services.get(service)).is_some_and(|record| record.composed) {
        return None;
    }
    let mapped = (loaded.project.tree.get(service)).and_then(|node| node.path.as_deref());
    Some(mapped.map_or_else(
        || ProjectPlace::of_service(loaded, service),
        |path| ProjectPlace::of_source(loaded.root.join(path)),
    ))
}

/// The store of the project that a staged service is a copy of.
pub(crate) fn mirrored_store(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    service: &str,
) -> Option<PathBuf> {
    mirrored_place(loaded, stage, service).map(|place| place.store)
}

/// The services in which files that are gone described instances at the last
/// sync.
fn described_then(loaded: &LoadedProject, last_sync: &SyncedFiles) -> BTreeSet<String> {
    let described = DescribedFiles::of_project(Some(loaded.clone()));
    let mut services = BTreeSet::new();
    let mut places = StagedPlaces::of(loaded).ok();
    for path in last_sync.hashes.keys() {
        let file = loaded.root.join(path);
        if project_part(path).is_some() || !described.holds(path) || file.exists() {
            continue;
        }
        let staged = places.as_mut().and_then(|it| it.of_source(&file).ok());
        let staged = staged.unwrap_or_default();
        let names = staged
            .iter()
            .filter_map(|staged| staged.iter().next()?.to_str());
        services.extend(names.map(|name| metadata_stem(name).to_string()));
    }
    services
}

/// What stands in the script files that are put back until Studio's text does.
const NOT_IN_STUDIO: &str = "-- not in Studio";

/// The projects in folders, the scripts of folders and the files that say the class of
/// one that the files lost since the last sync. They are put back into the staged copy:
/// what Studio has of them is not new, and only these files say where it belongs.
#[derive(Default)]
struct PutBack {
    /// The folders, each with the topmost one that was made for it, and whether others
    /// than scripts are put back into it.
    folders: Vec<([PathBuf; 2], bool)>,
    scripts: Vec<PathBuf>,
}

impl PutBack {
    fn of(loaded: &LoadedProject, last: &SyncedFiles) -> Result<Self> {
        use crate::automation::reconcile::is_source_path;
        let mut lost = Self::default();
        for (folder, is_described) in &last.lost {
            let at = loaded.root.join(folder);
            let missing = at.ancestors().take_while(|above| !above.exists());
            let top = missing.last().unwrap_or(&at).to_path_buf();
            let mut is_described = *is_described;
            for (path, _) in last.hashes.at_and_below(folder) {
                let file = loaded.root.join(path);
                if file.exists() {
                    continue;
                }
                let bytes = match is_source_path(path) {
                    true => Some(NOT_IN_STUDIO.into()),
                    false => last.kept(path),
                };
                let Some(bytes) = bytes else { continue };
                crate::system::files::write_bytes_if_changed(&file, &bytes)?;
                is_described |= !is_source_path(path);
                lost.scripts.extend(is_source_path(path).then_some(file));
            }
            lost.folders.push(([at, top], is_described));
        }
        lost.tell_listings();
        Ok(lost)
    }

    /// What was listed of the copy before lacks these, or has them.
    fn tell_listings(&self) {
        if !self.folders.is_empty() {
            crate::system::listing::list_again();
        }
    }

    fn has_described_in(&self, folder: &Path) -> bool {
        let mut described = self
            .folders
            .iter()
            .filter(|(_, is_described)| *is_described);
        described.any(|([lost, _], _)| lost.starts_with(folder))
    }

    /// Takes away again what Studio has nothing of, which `unheld` tells of a project.
    fn settle(self, unheld: &mut Vec<Unheld>) -> Result<()> {
        for script in &self.scripts {
            if fs::read(script).is_ok_and(|text| text == NOT_IN_STUDIO.as_bytes()) {
                reach(script, crate::system::files::remove_file)?;
            }
        }
        for ([folder, top], _) in &self.folders {
            let is_gone = |it: &Unheld| it.kind == UnheldKind::Gone && it.path == *folder;
            if unheld.iter().any(is_gone) {
                unheld.retain(|it| !is_gone(it));
                reach(folder, |at| fs::remove_dir_all(at))?;
            }
            let mut left = folder
                .ancestors()
                .take_while(|above| above.starts_with(top));
            left.try_for_each(|above| match above.is_dir() {
                true => remove_empty_folder(above),
                false => Ok(()),
            })?;
        }
        self.tell_listings();
        Ok(())
    }
}

/// Brings a changed staged copy back into the files of the project. Only the
/// services the project composes are taken apart, and one that nobody wrote
/// into since it was `dated` is what the files hold, unless its stores lack
/// instances the staging made or it has values known as not kept. A file that
/// describes instances and changed since the `last_sync` is as that sync left
/// it where Studio is. Gives what the files cannot hold, which stays as they
/// have it.
pub(crate) fn syncback_project_projection(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    last_sync: Option<&SyncedFiles>,
    unkept: &mut UnkeptValues,
) -> Result<Vec<Unheld>> {
    if !stage.is_temporary() {
        return Ok(Vec::new());
    }
    let naming = project_script_naming(&loaded.project);
    let keeps_unknown = (loaded.project.root.ignore_unknown_instances).unwrap_or(false);
    let mirrors = loaded.project.filters.is_empty() && !keeps_unknown;
    // What the project file or a file gone since gave at the last sync is no
    // change of Studio where they give nothing now.
    let project_file = loaded.tree_file();
    let project_file = project_file.strip_prefix(&loaded.root)?;
    let described = LazyCell::new(|| last_sync.map(|last| described_then(loaded, last)));
    let gave = |service: &str| {
        let part = last_sync.and_then(|last| last.kept(&project_file.join(service)));
        part.is_some_and(|part| *part != *b"{}")
            || (described.as_ref()).is_some_and(|services| services.contains(service))
    };
    let mut plan = ReversePlan {
        synced: last_sync.map(|last| (loaded.root.clone(), Arc::clone(&last.hashes))),
        ..ReversePlan::default()
    };
    let lost = last_sync
        .map(|last| PutBack::of(loaded, last))
        .transpose()?;
    let mut documents = HashMap::new();
    let mut composed = BTreeSet::new();
    for folder in crate::project::storage::service_directories(stage.root())? {
        let settings = service_settings_path(&folder);
        let Some(service) = folder.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if !settings.is_file() {
            continue;
        }
        let place = mirrored_place(loaded, stage, service).filter(|_| mirrors && !gave(service));
        let has_lost =
            |place: &ProjectPlace| lost.iter().any(|it| it.has_described_in(&place.folder));
        let place = place.filter(|place| !has_lost(place));
        if place.is_none() {
            composed.insert(service.to_string());
        }
        let lacks = (stage.services.get(service)).is_none_or(|made| !made.adopted.is_empty());
        let known = matches!(&*unkept, UnkeptValues::Known(known) if known.has_any_in(service));
        if !lacks && !known && stage.stands(service)? {
            continue;
        }
        let Some(place) = place else {
            documents.insert(service.to_string(), SettingsBytecode::read_file(&settings)?);
            continue;
        };
        (plan.removals).extend(place.scripts(loaded, &place.found(loaded)?)?);
        for path in Found::in_folder(&folder)?.scripts(&naming) {
            let bytes =
                fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
            plan.write(place.folder.join(path.strip_prefix(&folder)?), bytes)?;
        }
        plan.write(place.store, reach(&settings, |at| fs::read(at))?)?;
    }
    let mut parts = BTreeMap::new();
    if !documents.is_empty() {
        parts = plan_composed_services((loaded, stage), documents, (last_sync, unkept), &mut plan)?;
    }
    if let Some(last) = last_sync.filter(|_| !composed.is_empty()) {
        keep_aside(last, &loaded.root, &composed, &mut plan.unheld)?;
    }
    let mut unheld = std::mem::take(&mut plan.unheld);
    plan.apply()?;
    lost.map_or(Ok(()), |lost| lost.settle(&mut unheld))?;
    write_project_parts(
        &loaded.root,
        (parts.iter()).map(|(part, bytes)| (part.as_path(), bytes.as_deref())),
    )?;
    Ok(unheld)
}

/// A store of the project that a push changes.
pub(crate) struct ProjectedStore {
    pub(crate) path: PathBuf,
    /// The hash of the bytes the staged copy read there.
    pub(crate) staged_hash: Option<[u8; 32]>,
    pub(crate) document: SettingsBytecode,
}

/// The composed services a push changed, each with its store as it was staged
/// and as the push leaves it where that is another.
pub(crate) struct PushedServices {
    loaded: LoadedProject,
    services: Vec<(String, Vec<u8>, Option<Arc<SettingsBytecode>>)>,
}

impl PushedServices {
    /// Those `changed`, and of those `pushed` the ones with instances that
    /// the staging made, such as the ones of new script files.
    pub(crate) fn of(
        loaded: &LoadedProject,
        stage: &ProjectionStage,
        mut changed: HashMap<String, Arc<SettingsBytecode>>,
        pushed: &BTreeSet<String>,
    ) -> Result<Option<Self>> {
        let mut services = Vec::new();
        for (service, record) in &stage.services {
            let document = changed.remove(service);
            if document.is_none() && (record.adopted.is_empty() || !pushed.contains(service)) {
                continue;
            }
            let settings = service_settings_path(&stage.root().join(service));
            services.push((service.clone(), read_own(&settings)?, document));
        }
        Ok((!services.is_empty()).then(|| Self {
            loaded: loaded.clone(),
            services,
        }))
    }
}

/// The stores behind the services a push changed: those whose part of the
/// service it changed, and those that lack instances the staging made.
pub(crate) fn projected_settings_writes(
    pushed: PushedServices,
    stage: &ProjectionStage,
) -> Result<Vec<ProjectedStore>> {
    let PushedServices { loaded, services } = pushed;
    let loaded = &loaded;
    let mut documents = HashMap::new();
    let mut staged = HashMap::new();
    for (service, held, document) in services {
        let mut held = decode_settings_bytecode(&held)?;
        super::turn_back(&mut held, &stage.services[&service].turned);
        let document = document.map_or_else(|| held.clone(), Arc::unwrap_or_clone);
        documents.insert(service.clone(), document);
        staged.insert(service, held);
    }
    for document in documents.values_mut() {
        canonicalize_projection_references(document)?;
    }
    let naming = crate::app::profile::span("sources of the project named");
    let owners = owners_in(loaded, stage)?;
    let fields = projection_field_owners(loaded, stage, &owners)?;
    drop(naming);
    let taking = crate::app::profile::span("services taken apart");
    let apart = made_outside_stores(loaded, stage, &staged)?;
    let before = reverse_parts(loaded, (&owners, &fields, apart.clone()), &staged, &staged)?;
    let after = reverse_parts(loaded, (&owners, &fields, apart), &documents, &staged)?;
    drop(taking);
    // Each reads every script of its service, which many libraries can be in.
    let mut sources = HashMap::new();
    let own = (after.iter())
        .filter(|part| !is_nested_project_path(&part.place.folder))
        .flat_map(|part| [part.place.store.clone(), part.place.folder.clone()])
        .collect::<HashSet<_>>();
    let mut stores = Vec::new();
    for after in after {
        let record = &stage.services[&after.service];
        let before = (before.iter()).find(|before| {
            before.service == after.service && before.place.folder == after.place.folder
        });
        let lacks_adopted = (after.document.instances.iter())
            .any(|instance| record.adopted.contains(&instance.settings_id));
        // A library without a store gets none for what its files make.
        let has_none = is_nested_project_path(&after.place.folder)
            && record.stores.keys().all(|store| own.contains(store));
        if before.is_some_and(|before| before.document == after.document)
            && (!lacks_adopted || has_none)
        {
            continue;
        }
        let mut write = |path: PathBuf, document| {
            stores.push(ProjectedStore {
                staged_hash: record.stores.get(&path).copied(),
                path,
                document,
            });
        };
        if is_nested_project_path(&after.place.folder) {
            let mut plan = ReversePlan::default();
            let [now, held] = match sources.entry(after.service.clone()) {
                Entry::Occupied(read) => read.into_mut(),
                Entry::Vacant(unread) => {
                    let sides = [&documents, &staged].map(|side| &side[&after.service]);
                    let [now, held] = sides.map(|side| projection_sources(stage.root(), side));
                    unread.insert([now?, held?])
                }
            };
            syncback_nested_owner(
                &after.place.folder,
                &after.document,
                (after.baseline.as_ref()).context("Nested project has no staged document")?,
                now,
                held,
                &fields_below(&fields, &after.target),
                &mut plan,
            )?;
            for (path, bytes) in plan.writes {
                if path_extension_is(&path, &["renium"]) {
                    write(path, decode_settings_bytecode(&bytes)?);
                }
            }
        } else if path_extension_is(&after.place.folder, &["renium"]) {
            write(after.place.folder, after.document);
        } else if crate::project::storage::source_directory_exists(&after.place.folder)
            || after.place.of_source_root
        {
            let sides = (&documents[&after.service], staged.get(&after.service));
            let rows =
                with_rows_of_projects(&after.place, &owners, sides, (&after.document, true))?;
            write(after.place.store, rows.unwrap_or(after.document));
        }
    }
    Ok(stores)
}

/// The stores of the service `document` where the project maps the instance at
/// `target` to one of its own: the service's, and that one.
#[cfg(test)]
pub(crate) fn parts_of_mapped(
    mut document: SettingsBytecode,
    target: &[String],
) -> Result<[SettingsBytecode; 2]> {
    canonicalize_projection_references(&mut document)?;
    let mapped = [ProjectTarget::from_parts(target.to_vec(), Vec::new())];
    Ok([
        extract_projection_document(&document, &target[..1], &mapped, None)?,
        extract_projection_document(&document, target, &[], None)?,
    ])
}

/// What one source of the project holds of a composed service.
struct ReversePart {
    place: ProjectPlace,
    service: String,
    target: Vec<String>,
    document: SettingsBytecode,
    /// The same instances as the project held them.
    baseline: Option<SettingsBytecode>,
}

/// Tells which files that adapters only bring into the project have made
/// something that Studio holds otherwise.
fn tell_one_way_adapters(
    loaded: &LoadedProject,
    (made, places): (&StagedServices, &Lookups<'_>),
    studio: &Studio<'_>,
    plan: &mut ReversePlan,
) -> Result<()> {
    let one_way = (loaded.project.adapters.iter()).filter(|it| !loaded.takes_back(it));
    for adapter in one_way {
        let target = adapter.target.segments();
        let held = studio.services.held(&studio.lookups, &target);
        let alike = match (made.held(places, &target), held) {
            (Ok(made), Ok(held)) => projected_parts_alike(made, held),
            (made, _) => made.is_err(),
        };
        if !alike {
            let source = path_slash(&adapter.source);
            plan.unheld.push(Unheld {
                note: Some(cannot_say(
                    &adapter.target.to_string(),
                    &source,
                    "that file",
                    &source,
                )),
                service: target[0].clone(),
                path: loaded.root.join(&adapter.source),
                kind: UnheldKind::Changed,
            });
        }
    }
    Ok(())
}

/// What the files of sync rules and of adapters make in the `staged` services
/// and no store holds. `rbx ad build` writes what a file such as a text makes
/// into the store as well.
fn made_outside_stores(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    staged: &HashMap<String, SettingsBytecode>,
) -> Result<Vec<ProjectTarget>> {
    let mut apart = stage.made_targets();
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let service = &adapter.target.segments()[0];
        let stored = adapter_format(adapter)?.is_reversible()
            && match (staged.get(service), stage.services.get(service)) {
                (Some(document), Some(record)) => with_project_target(&adapter.target, |target| {
                    find_document_target_optional(document, target)
                })?
                .is_some_and(|index| {
                    !(record.adopted).contains(&document.instances[index].settings_id)
                }),
                _ => false,
            };
        if !stored {
            apart.push(adapter.target.clone());
        }
    }
    Ok(apart)
}

/// The `targets` as `held` names the instances that they have in `made`: one may
/// have others of its name beside it there.
fn targets_as_held(
    service: &str,
    targets: &[ProjectTarget],
    (made, held): (&SettingsBytecode, &SettingsBytecode),
) -> Vec<ProjectTarget> {
    let (made, held) = (Lookup::new(made), Lookup::new(held));
    let as_held = |target: &ProjectTarget| {
        let mut segments = target.segments();
        if segments[0] == service
            && target.ordinals().is_empty()
            && let Some(name) = place_there(&made, &held, &segments).and_then(|mut it| it.pop())
        {
            *segments.last_mut().expect("a target has its service") = name;
            return ProjectTarget::from_parts(segments, Vec::new());
        }
        target.clone()
    };
    targets.iter().map(as_held).collect()
}

/// Takes the composed services apart into what each source of the project
/// holds of them: of `owners` with the `fields` files give, without what
/// stands `apart` from both.
fn reverse_parts(
    loaded: &LoadedProject,
    (owners, fields, apart): (&[ReverseOwner], &[ProjectionFieldOwner], Vec<ProjectTarget>),
    documents: &HashMap<String, SettingsBytecode>,
    baseline_documents: &HashMap<String, SettingsBytecode>,
) -> Result<Vec<ReversePart>> {
    let mut external_targets = apart;
    external_targets.extend(owners.iter().map(|owner| owner.place()));
    let mut held_targets = HashMap::new();
    if loaded.shares_with_rojo() {
        for (service, document) in documents {
            let Some(baseline) = baseline_documents.get(service) else {
                continue;
            };
            let targets = targets_as_held(service, &external_targets, (baseline, document));
            held_targets.insert(service, targets);
        }
    }
    let held_targets = |service| held_targets.get(service).unwrap_or(&external_targets);
    let keeps_unknown = (loaded.project.root.ignore_unknown_instances).unwrap_or(false);
    let mut parts = Vec::new();
    let mut services = documents.iter().collect::<Vec<_>>();
    services.sort_by_key(|(service, _)| *service);
    for (service, document) in services {
        let target = vec![service.clone()];
        let target_selector = ProjectTarget::from_parts(target.clone(), Vec::new());
        let baseline_document = baseline_documents.get(service);
        if (external_targets.iter()).any(|owner| targets_are_equal(owner, &target_selector))
            || (keeps_unknown && baseline_document.is_none())
        {
            continue;
        }
        let allowed = baseline_document
            .filter(|_| keeps_unknown)
            .map(|baseline| projection_identity_set(baseline, &target))
            .transpose()?;
        let mut output = extract_projection_document(
            document,
            &target,
            held_targets(service),
            allowed.as_ref(),
        )?;
        let baseline_output = baseline_document
            .map(|baseline| extract_projection_document(baseline, &target, &external_targets, None))
            .transpose()?;
        let place = ProjectPlace::of_service(loaded, service);
        restore_project_owned_fields(fields, &target, &place, &mut output)?;
        parts.push(ReversePart {
            place,
            service: service.clone(),
            target,
            document: output,
            baseline: baseline_output,
        });
    }
    for owner in owners {
        let service = &owner.target[0];
        let Some(document) = documents.get(service) else {
            continue;
        };
        if owner.ownership == MountOwnership::ReadOnly
            || (owner.optional && find_document_target_optional(document, &owner.target)?.is_none())
        {
            continue;
        }
        let baseline_document = baseline_documents.get(service);
        let overlay = (owner.ownership == MountOwnership::Overlay)
            .then(|| overlay_owner_provenance(loaded, owner))
            .transpose()?;
        let unknown = baseline_document
            .filter(|_| overlay.is_none() && owner.ignore_unknown_instances)
            .map(|baseline| projection_identity_set(baseline, &owner.target))
            .transpose()?;
        let allowed = (overlay.as_ref().map(|overlay| &overlay.identities)).or(unknown.as_ref());
        let extracted = |document: &SettingsBytecode, targets: &[ProjectTarget]| {
            let nested_exclusions = targets
                .iter()
                .filter(|target| {
                    target.segments().len() > owner.target.len()
                        && target_is_within(target, &owner.place())
                })
                .cloned()
                .collect::<Vec<_>>();
            extract_projection_document(document, &owner.target, &nested_exclusions, allowed)
        };
        let mut output = extracted(document, held_targets(service))?;
        let baseline_output = baseline_document
            .map(|baseline| extracted(baseline, &external_targets))
            .transpose()?;
        if let Some(overlay) = overlay {
            output.instances[0] = overlay.root;
            output.instances[0].parent_index = None;
        }
        let place = ProjectPlace::of_source(owner.source.clone());
        restore_project_owned_fields(fields, &owner.target, &place, &mut output)?;
        parts.push(ReversePart {
            place,
            service: service.clone(),
            target: owner.target.clone(),
            document: output,
            baseline: baseline_output,
        });
    }
    Ok(parts)
}

/// Plans the files of the composed services, and gives the parts of the
/// project file.
fn plan_composed_services(
    (loaded, stage): (&LoadedProject, &ProjectionStage),
    mut documents: HashMap<String, SettingsBytecode>,
    (last_sync, unkept): (Option<&SyncedFiles>, &mut UnkeptValues),
    plan: &mut ReversePlan,
) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let services = documents.keys().cloned().collect();
    let made = Composed::of(loaded, &services, (Some(stage.root()), false))?;
    for document in documents.values_mut() {
        canonicalize_projection_references(document)?;
    }
    if let UnkeptValues::Known(known) = unkept {
        let then = LazyCell::new(|| {
            let last = last_sync?;
            as_last_synced(loaded, &services, &made, last).ok()?
        });
        for (service, document) in &mut documents {
            if let Some(files) = made.services.documents.get(service) {
                let synced = || then.as_ref()?.services.documents.get(service);
                known.give(
                    std::slice::from_ref(service),
                    (files, false),
                    &synced,
                    document,
                );
            }
        }
        known.save()?;
    }
    let mut owners = owners_in(loaded, &made.stage)?;
    for made in made.stage.transforms().filter(|made| made.is_project()) {
        let nested = load_nested_project(&made.source)?;
        owners.push(owner_of_project(made.target.clone(), nested));
    }
    owners.sort_by_key(|owner| owner.target.len());
    let mut changed = StagedServices::of(stage.root(), documents);
    tell_projects_apart((loaded, last_sync), &made, &owners, &mut changed)?;
    changed.leave_filtered(loaded, &made.services)?;
    let mut studio = Studio::of(&changed);
    let apart = loaded.shares_with_rojo();
    let adapters =
        (loaded.project.adapters.iter()).filter(|it| it.direction != AdapterDirection::FromProject);
    let makes = (owners
        .iter()
        .map(|owner| (owner.target.clone(), &*owner.source, false)))
    .chain((made.stage.transforms()).map(|made| (made.target.clone(), &*made.source, apart)))
    .chain(adapters.map(|adapter| (adapter.target.segments(), &*adapter.source, false)));
    let places = lookups(&made.services);
    let mut outside = copies_beside((loaded, last_sync), makes, &places, &studio, plan);
    let composed = (&made.services, &places, last_sync);
    let elsewhere = settle_owners(loaded, &mut owners, composed, &mut studio, plan)?;
    if !matches!(unkept, UnkeptValues::Replaced) {
        outside.extend(elsewhere);
    }
    tell_one_way_adapters(loaded, (&made.services, &places), &studio, plan)?;
    drop(places);
    let found = match unkept {
        UnkeptValues::Sent { sent, found } => Some((&*sent, found)),
        _ => None,
    };
    let (made, files, unsaid) =
        described_as_held((loaded, &services), made, &studio, last_sync, found)?;
    for unsaid in &unsaid {
        outside.extend(studio.places_of(&made, &unsaid.path));
    }
    plan.unheld.extend(unsaid);
    outside.extend(made_outside_stores(
        loaded,
        &made.stage,
        &made.services.documents,
    )?);
    drop(studio);
    let parts = reverse_parts(
        loaded,
        (&owners, &made.fields, outside),
        &changed.documents,
        &made.services.documents,
    )?;
    let mut project_parts = BTreeMap::new();
    for (path, bytes) in files {
        match bytes {
            _ if project_part(&path).is_some() => {
                let part = path.strip_prefix(&loaded.root)?.to_path_buf();
                project_parts.insert(part, bytes);
            }
            Some(bytes) => plan.write(path, bytes)?,
            None => drop(plan.removals.insert(path)),
        }
    }
    for part in parts {
        let sources = changed.sources(&part.service)?;
        if is_nested_project_path(&part.place.folder) {
            let baseline_document = (part.baseline.as_ref())
                .context("Nested project mount has no baseline projection")?;
            syncback_nested_owner(
                &part.place.folder,
                &part.document,
                baseline_document,
                sources,
                made.services.sources(&part.service)?,
                &fields_below(&made.fields, &part.target),
                plan,
            )?;
        } else {
            plan_reverse_owner(loaded, &part.place, &part.document, None, sources, plan)?;
            let (studio, files) = (&changed.documents, &made.services.documents);
            let sides = (&studio[&part.service], files.get(&part.service));
            let rows = with_rows_of_projects(&part.place, &owners, sides, (&part.document, false))?;
            if let Some(whole) = rows {
                let store = part.place.store.clone();
                plan.writes.insert(store, encode_settings_bytecode(&whole)?);
            }
        }
    }
    Ok(project_parts)
}

/// `document`, which is what Studio has of the folder at `place`, with the rows
/// that the store there has for the files of the projects in the folder. `studio`
/// has what these projects make of them, so without the rows a merge takes the files
/// as gone. The row of a project has the values it has in Studio, and those that
/// Studio alone has where no other store takes them, as the project is one script:
/// `files` has what the files make. In a store that is not there yet, and in one
/// that a push writes, a project beside a script of its name has its rows at once,
/// as their order says which of the two is which. `None` where the store has no such
/// rows.
fn with_rows_of_projects(
    place: &ProjectPlace,
    owners: &[ReverseOwner],
    (studio, files): (&SettingsBytecode, Option<&SettingsBytecode>),
    (document, is_push): (&SettingsBytecode, bool),
) -> Result<Option<SettingsBytecode>> {
    let projects = owners.iter().filter_map(|owner| {
        let folder = (owner.source.parent()).filter(|_| is_nested_project_path(&owner.source))?;
        let below = folder.strip_prefix(&place.folder).ok()?;
        (below != Path::new("")).then_some((owner, folder, below))
    });
    let projects = projects.collect::<Vec<_>>();
    if projects.is_empty() || document.instances.is_empty() {
        return Ok(None);
    }
    let is_stored = place.store.is_file();
    let mut held = match is_stored {
        true => SettingsBytecode::read_file(&place.store)?,
        false => SettingsBytecode {
            version: document.version,
            instances: vec![document.instances[0].bare()],
        },
    };
    if held.instances.is_empty() {
        return Ok(None);
    }
    let mut children = settings_children_by_parent(&held);
    let there = settings_children_by_parent(document);
    let of_store = held.instances.len();
    if is_push || !is_stored {
        let lacks = |(owner, folder, below): &&(&ReverseOwner, &Path, &Path)| {
            let name = owner.target.last().map(|name| super::name_and_row(name).0);
            below.file_name() == name.map(OsStr::new)
                && !rows_named(document, &there, below).is_empty()
                && row_of_project(&held, &children, (folder, below)).is_none()
        };
        let lacking = projects.iter().filter(lacks).map(|(_, folder, _)| *folder);
        let lacking = lacking.collect::<Vec<_>>();
        if !lacking.is_empty() {
            take_in_folders(&mut held, &place.folder, &lacking)?;
            children = settings_children_by_parent(&held);
        }
    }
    let mut ids = (document.instances.iter())
        .map(|instance| instance.settings_id.clone())
        .collect::<AHashSet<_>>();
    let mut whole = None;
    let mut places = HashMap::new();
    for (owner, folder, below) in projects {
        let Some(project) = row_of_project(&held, &children, (folder, below)) else {
            continue;
        };
        let made = find_document_target_optional(studio, &owner.target)?;
        // The ids of Studio's rows can be others than those of the store.
        let above = rows_named(document, &there, below.parent().unwrap_or(below));
        let (Some(made_at), Some(&above)) = (made, above.first()) else {
            continue;
        };
        let made = &studio.instances[made_at];
        let row = &held.instances[project];
        let given = match files {
            Some(files) => find_document_target_optional(files, &owner.target)?
                .map(|row| &files.instances[row]),
            None => None,
        };
        let is_new = |name: &str| {
            !row.attributes.contains_key(name)
                && !given.is_some_and(|given| given.attributes.contains_key(name))
        };
        let mut new = (made.attributes.iter())
            .filter(|(name, _)| is_new(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<Map<_, _>>();
        let has_tags = row.properties.contains_key("Tags")
            || given.is_some_and(|given| given.properties.contains_key("Tags"));
        let mut tags = (made.properties.get_key_value("Tags")).filter(|_| !has_tags);
        if !new.is_empty() || tags.is_some() {
            let nested = load_nested_project(&owner.source)?;
            if !nested.root.join(&nested.project.source_root).is_file() {
                new.clear();
                tags = None;
            }
        }
        let whole = whole.get_or_insert_with(|| document.clone());
        let mut left = vec![(project, above)];
        while let Some((row, above)) = left.pop() {
            let mut instance = held.instances[row].clone();
            if row == project && row >= of_store {
                instance.settings_id.clone_from(&made.settings_id);
            }
            if !ids.insert(instance.settings_id.clone()) {
                continue;
            }
            instance.parent_index = Some(above);
            if row == project {
                places.insert(made_at, whole.instances.len());
                for (own, made) in [
                    (&mut instance.properties, &made.properties),
                    (&mut instance.attributes, &made.attributes),
                ] {
                    own.retain(|name, _| made.contains_key(name));
                    for (name, value) in own.iter_mut() {
                        value.clone_from(&made[name]);
                    }
                }
                instance.attributes.append(&mut new);
                let tags = tags.map(|(name, tags)| (name.clone(), tags.clone()));
                instance.properties.extend(tags);
            }
            let place = whole.instances.len();
            whole.instances.push(instance);
            left.extend(children[row].iter().map(|child| (*child, place)));
        }
    }
    if let Some(whole) = &mut whole {
        // The rows of one name have the order of Studio.
        let own = document.instances.iter().enumerate();
        let own = own.map(|(row, instance)| (instance.settings_id.as_str(), row));
        let own = own.collect::<HashMap<_, _>>();
        let there = studio.instances.iter().enumerate();
        let there = there.filter_map(|(at, row)| Some((at, *own.get(row.settings_id.as_str())?)));
        places.extend(there);
        put_in_order_of_store(whole, &places);
    }
    Ok(whole)
}

/// The rows of `document` at the place that `below` names, from its root on.
fn rows_named(document: &SettingsBytecode, children: &[Vec<usize>], below: &Path) -> Vec<usize> {
    below.iter().fold(vec![0], |above, name| {
        let rows = above.iter().flat_map(|row| &children[*row]).copied();
        let is_named = |row: &usize| name == document.instances[*row].name.as_str();
        rows.filter(is_named).collect()
    })
}

/// The row that the store `held` has for the project in `folder`, at the place that
/// `below` names.
fn row_of_project(
    held: &SettingsBytecode,
    children: &[Vec<usize>],
    (folder, below): (&Path, &Path),
) -> Option<usize> {
    // A script beside the folder has a row of this name too, after its own.
    let stands = |row: &usize| {
        let is_folder = !is_lua_source_class(&held.instances[*row].class_name);
        (is_folder, !children[*row].is_empty())
    };
    let rows = rows_named(held, children, below).into_iter().rev();
    let row = rows.max_by_key(stands);
    row.filter(|row| stands(row) != (false, false) || script_of_folder(folder).is_some())
}

pub(crate) fn is_nested_project_path(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            let name = name.as_bytes();
            [&b".project.json"[..], b".project.jsonc"]
                .iter()
                .any(|end| {
                    let from = name.len().checked_sub(end.len());
                    from.is_some_and(|from| name[from..].eq_ignore_ascii_case(end))
                })
        })
}

/// The fields given of the instance at `target` and those in it, named from
/// there down as the project nested at it names them.
fn fields_below(fields: &[ProjectionFieldOwner], target: &[String]) -> Vec<ProjectionFieldOwner> {
    let below = fields.iter().filter_map(|field| {
        Some(ProjectionFieldOwner {
            target: field.target.strip_prefix(target)?.to_vec(),
            ..field.clone()
        })
    });
    below.collect()
}

fn syncback_nested_owner(
    path: &Path,
    document: &SettingsBytecode,
    baseline_document: &SettingsBytecode,
    sources: &HashMap<String, ReverseSource>,
    baseline_sources: &HashMap<String, ReverseSource>,
    fields: &[ProjectionFieldOwner],
    plan: &mut ReversePlan,
) -> Result<()> {
    let nested = load_nested_project(path)?;
    validate_nested_project(&nested)?;
    let root_name = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .context("Nested project mount has no root instance")?;
    let baseline_root_name = baseline_document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.as_str())
        .context("Nested project baseline has no root instance")?;
    if baseline_root_name != root_name {
        bail!(
            "Nested project root changed from '{baseline_root_name}' to '{root_name}'; rename the outer mount instead"
        );
    }
    let root_target = vec![root_name];
    let root_selector = ProjectTarget::from_parts(root_target.clone(), Vec::new());
    let owners = reverse_owners(&nested)?;
    let naming = Arc::new(ProjectScriptNaming {
        apart: cached_script_naming(&nested.root).apart,
        ..project_script_naming(&nested.project)
    });
    let filtered = prefixed_nested_filter_project(&nested, &root_target);
    let mut external_targets = owners
        .iter()
        .map(|owner| owner.place().with_prefix(&root_target))
        .collect::<Vec<_>>();
    for adapter in &nested.project.adapters {
        if adapter.direction != AdapterDirection::FromProject {
            external_targets.push(adapter.target.with_prefix(&root_target));
        }
    }
    for owner in owners
        .iter()
        .filter(|owner| owner.ownership == MountOwnership::ReadOnly)
    {
        let target = owner.place().with_prefix(&root_target);
        let current = with_project_target(&target, |target| {
            extract_projection_document(document, target, &[], None)
        })?;
        let baseline = with_project_target(&target, |target| {
            extract_projection_document(baseline_document, target, &[], None)
        })?;
        if !projected_parts_alike((current, sources), (baseline, baseline_sources)) {
            plan.unheld.push(Unheld {
                note: Some(format!(
                    "Studio changed {}, which {} mounts read-only; edit its source or make the mount writable",
                    owner.target.join("."),
                    path_slash(path)
                )),
                service: owner.target[0].clone(),
                path: owner.source.clone(),
                kind: UnheldKind::Changed,
            });
        }
    }
    let allowed = if nested
        .project
        .root
        .ignore_unknown_instances
        .unwrap_or(false)
    {
        Some(projection_identity_set(baseline_document, &root_target)?)
    } else {
        None
    };
    let mut output = with_project_target(&root_selector, |target| {
        extract_projection_document(document, target, &external_targets, allowed.as_ref())
    })?;
    let baseline_output = with_project_target(&root_selector, |target| {
        extract_projection_document(
            baseline_document,
            target,
            &external_targets,
            allowed.as_ref(),
        )
    })?;
    let sides = (&mut output, Some(&baseline_output));
    let left = apply_reverse_filters(&filtered, &root_target, sides, |_| Ok(()))?;
    let mut own = Cow::Borrowed(sources);
    if !left.is_empty() {
        leave_sources(own.to_mut(), &left, baseline_sources);
    }
    let place = ProjectPlace::of_source(nested.root.join(&nested.project.source_root));
    let studio = output.clone();
    restore_project_owned_fields(fields, &[], &place, &mut output)?;
    let sides = Some((studio, baseline_output));
    plan_reverse_owner(&nested, &place, &output, sides, &own, plan)?;
    let mut overlay_provenance = HashMap::new();
    for owner in owners
        .iter()
        .filter(|owner| owner.ownership == MountOwnership::Overlay)
    {
        let target = owner.place().with_prefix(&root_target);
        overlay_provenance.insert(
            reverse_owner_key(owner),
            overlay_owner_provenance_at(&nested, owner, &target)?,
        );
    }
    for owner in owners {
        if owner.ownership == MountOwnership::ReadOnly {
            continue;
        }
        let target = owner.place().with_prefix(&root_target);
        if owner.optional
            && with_project_target(&target, |target| {
                Ok(find_document_target_optional(document, target)?.is_none())
            })?
        {
            continue;
        }
        let allowed = if owner.ownership == MountOwnership::Overlay {
            Some(
                overlay_provenance
                    .get(&reverse_owner_key(&owner))
                    .context("Nested overlay ownership provenance disappeared")?
                    .identities
                    .clone(),
            )
        } else if owner.ignore_unknown_instances {
            Some(with_project_target(&target, |target| {
                projection_identity_set(baseline_document, target)
            })?)
        } else {
            None
        };
        let exclusions = external_targets
            .iter()
            .filter(|candidate| {
                candidate.segments().len() > target.segments().len()
                    && target_is_within(candidate, &target)
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut owner_output = with_project_target(&target, |target| {
            extract_projection_document(document, target, &exclusions, allowed.as_ref())
        })?;
        let owner_baseline = with_project_target(&target, |target| {
            extract_projection_document(baseline_document, target, &exclusions, allowed.as_ref())
        })?;
        let left = apply_reverse_filters(
            &filtered,
            &target.segments(),
            (&mut owner_output, Some(&owner_baseline)),
            |_| Ok(()),
        )?;
        if !left.is_empty() {
            leave_sources(own.to_mut(), &left, baseline_sources);
        }
        if owner.ownership == MountOwnership::Overlay {
            owner_output.instances[0] = overlay_provenance
                .get(&reverse_owner_key(&owner))
                .context("Nested overlay ownership provenance disappeared")?
                .root
                .clone();
            owner_output.instances[0].parent_index = None;
        }
        let place = ProjectPlace::of_source(owner.source);
        let studio = owner_output.clone();
        restore_project_owned_fields(fields, &owner.target, &place, &mut owner_output)?;
        if is_nested_project_path(&place.folder) {
            syncback_nested_owner(
                &place.folder,
                &owner_output,
                &owner_baseline,
                &own,
                baseline_sources,
                &fields_below(fields, &owner.target),
                plan,
            )?;
        } else {
            let sides = Some((studio, owner_baseline));
            plan_reverse_owner(&nested, &place, &owner_output, sides, &own, plan)?;
        }
    }
    if nested
        .project
        .adapters
        .iter()
        .any(|adapter| adapter.direction != AdapterDirection::ToProject)
    {
        let root =
            fresh_projection_stage(&nested.root.join(".renium").join("nested-syncback"), "")?;
        let adapter_result: Result<()> = (|| {
            let children = settings_children_by_parent(document);
            let root_index = document
                .instances
                .iter()
                .position(|instance| instance.parent_index.is_none())
                .context("Nested project mount has no root instance")?;
            for child_index in children[root_index].iter().copied() {
                let child = extract_projection_subtree(document, child_index)?;
                let child_destination = root.join(&document.instances[child_index].name);
                child.write_file(&service_settings_path(&child_destination))?;
                for (source_path, source) in
                    reverse_script_plan(&child_destination, (&child, sources, &naming), &|_| false)?
                {
                    atomic_write_file(&source_path, source.as_bytes())?;
                }
            }
            let adapter_plan = plan_adapter_syncback(&nested, &root)?;
            for (path, bytes) in adapter_plan.writes {
                plan.write(path, bytes)?;
            }
            if adapter_plan.baseline_changed {
                plan.write(adapter_plan.baseline_path, adapter_plan.baseline_bytes)?;
            }
            Ok(())
        })();
        discard_directory(&root);
        adapter_result?;
    }
    Ok(())
}

fn prefixed_nested_filter_project(loaded: &LoadedProject, prefix: &[String]) -> LoadedProject {
    let mut filtered = loaded.clone();
    let escaped_prefix = escape_glob(&filter_path_segments(prefix));
    filtered.project.filters = loaded
        .project
        .filters
        .iter()
        .flat_map(|rule| {
            if let Some(glob) = rule.glob.as_deref() {
                let mut nested = rule.clone();
                nested.glob = Some(format!("{escaped_prefix}/{}", glob.trim_start_matches('/')));
                vec![nested]
            } else {
                let mut root = rule.clone();
                root.glob = Some(escaped_prefix.clone());
                let mut descendants = rule.clone();
                descendants.glob = Some(format!("{escaped_prefix}/**"));
                vec![root, descendants]
            }
        })
        .collect();
    filtered
}

pub(super) type ProjectedPart<'a> = (SettingsBytecode, &'a HashMap<String, ReverseSource>);

pub(super) fn extract_projection_subtree(
    document: &SettingsBytecode,
    root: usize,
) -> Result<SettingsBytecode> {
    if root >= document.instances.len() {
        bail!("Projected subtree root is outside the settings document");
    }
    let children = settings_children_by_parent(document);
    let mut selected = Vec::new();
    let mut stack = vec![root];
    while let Some(index) = stack.pop() {
        selected.push(index);
        for child in children[index].iter().rev() {
            stack.push(*child);
        }
    }
    Ok(extracted_settings_document(document, &selected))
}

pub(super) fn reverse_owners(loaded: &LoadedProject) -> Result<Vec<ReverseOwner>> {
    let mut owners = project_tree_nodes(&loaded.project.tree)
        .into_iter()
        .filter_map(|(target, node)| {
            node.path.map(|source| ReverseOwner {
                target,
                source: loaded.root.join(source),
                ownership: MountOwnership::Exclusive,
                ignore_unknown_instances: node.ignore_unknown_instances.unwrap_or(false),
                optional: false,
            })
        })
        .collect::<Vec<_>>();
    for mount in &loaded.project.mounts {
        let target = target_segments(&mount.target)?;
        let source = loaded.root.join(&mount.source);
        if mount.optional
            && !source.exists()
            && !crate::project::storage::source_directory_exists(&source)
        {
            continue;
        }
        let ignore_unknown_instances = if is_nested_project_path(&source) && source.is_file() {
            load_nested_project(&source)?
                .project
                .root
                .ignore_unknown_instances
                .unwrap_or(false)
        } else {
            false
        };
        owners.push(ReverseOwner {
            target,
            source,
            ownership: mount.ownership,
            ignore_unknown_instances,
            optional: mount.optional,
        });
    }
    let mut folder_projects = Vec::new();
    if maps_folder_projects(loaded)? {
        let source_root = loaded.root.join(&loaded.project.source_root);
        let folders = owners.iter().map(|owner| &owner.source);
        let folders = folders.chain([&source_root]).filter(|it| it.is_dir());
        let listing = Listing::all_anew(folders.map(|it| absolute_path(it)));
        folder_projects = folder_projects_below(loaded, &listing, &source_root, false)?;
        for owner in &mut owners {
            if let Some(nested) = folder_project(loaded, &owner.source)? {
                owner.source = nested.path;
                continue;
            }
            for (below, nested) in folder_projects_below(loaded, &listing, &owner.source, true)? {
                folder_projects.push(([&owner.target[..], &below].concat(), nested));
            }
        }
    }
    owners.extend(
        (folder_projects.into_iter()).map(|(target, nested)| owner_of_project(target, nested)),
    );
    owners.sort_by_key(|owner| owner.target.len());
    Ok(owners)
}

/// `reverse_owners`, with those that `stage` has beside others of their name
/// at their own instances.
pub(super) fn owners_in(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
) -> Result<Vec<ReverseOwner>> {
    let mut owners = reverse_owners(loaded)?;
    for (project, target) in stage.projects() {
        let names = names_of(target);
        let mut owners = owners.iter_mut();
        if let Some(owner) = owners.find(|owner| owner.source == *project && owner.target == names)
        {
            owner.target.clone_from(target);
        }
    }
    Ok(owners)
}

fn owner_of_project(target: Vec<String>, nested: LoadedProject) -> ReverseOwner {
    ReverseOwner {
        target,
        source: nested.path,
        ownership: MountOwnership::Exclusive,
        ignore_unknown_instances: (nested.project.root.ignore_unknown_instances).unwrap_or(false),
        optional: true,
    }
}

fn projection_identity_set(
    document: &SettingsBytecode,
    target: &[String],
) -> Result<HashSet<String>> {
    let root = find_document_target(document, target)?;
    let paths = projection_instance_path_parts(document);
    let mut output = HashSet::new();
    let children = settings_children_by_parent(document);
    let mut stack = vec![root];
    while let Some(index) = stack.pop() {
        let instance = &document.instances[index];
        output.insert(instance.settings_id.clone());
        output.insert(projection_path_identity(
            &paths[index],
            &instance.class_name,
        ));
        stack.extend(children[index].iter().copied());
    }
    Ok(output)
}

struct OverlayOwnerProvenance {
    identities: HashSet<String>,
    root: SettingsBytecodeInstance,
}

fn overlay_owner_provenance(
    loaded: &LoadedProject,
    owner: &ReverseOwner,
) -> Result<OverlayOwnerProvenance> {
    let selector = owner.place();
    overlay_owner_provenance_at(loaded, owner, &selector)
}

fn overlay_owner_provenance_at(
    loaded: &LoadedProject,
    owner: &ReverseOwner,
    staged_target: &ProjectTarget,
) -> Result<OverlayOwnerProvenance> {
    let selector = owner.place();
    let mount = loaded
        .project
        .mounts
        .iter()
        .find(|mount| {
            absolute_path(&loaded.root.join(&mount.source)) == absolute_path(&owner.source)
                && targets_are_equal(&mount.target, &selector)
        })
        .context("Overlay reverse owner no longer matches a project mount")?;
    let root = fresh_projection_stage(&env::temp_dir(), "renium-overlay-owner-")?;
    let result = (|| {
        cache_script_naming(&root, loaded);
        let mut staged_mount = mount.clone();
        staged_mount.target = staged_target.clone();
        let target = staged_target.segments();
        let ordinals = staged_target.ordinals();
        let service_dir = root.join(target.first().context("Overlay target has no service")?);
        let ((), mut record) = recording_stage(|| {
            stage_mount(loaded, &root, &staged_mount)?;
            refresh_stage_service_settings(&service_dir).map(drop)
        })?;
        let mut document = (record
            .documents
            .remove(&service_settings_path(&service_dir)))
        .context("The overlay has no staged store")?;
        canonicalize_projection_references(&mut document)?;
        with_target_parts(&target, &ordinals, |target| {
            let root_index = find_document_target(&document, target)?;
            let paths = projection_instance_path_parts(&document);
            let mut identities = projection_identity_set(&document, target)?;
            let root_instance = &document.instances[root_index];
            identities.remove(&root_instance.settings_id);
            identities.remove(&projection_path_identity(
                &paths[root_index],
                &root_instance.class_name,
            ));
            Ok(OverlayOwnerProvenance {
                identities,
                root: root_instance.clone(),
            })
        })
    })();
    let cleanup = fs::remove_dir_all(&root);
    if let Err(error) = cleanup {
        eprintln!(
            "[renium] warning: failed to remove overlay stage {}: {error}",
            root.display()
        );
    }
    result
}

fn reverse_owner_key(owner: &ReverseOwner) -> String {
    serde_json::to_string(&(&owner.target, path_slash(&absolute_path(&owner.source))))
        .unwrap_or_default()
}

fn projection_path_identity(path: &(Vec<String>, Vec<usize>), class_name: &str) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{class_name}",
        path.0.join("\0"),
        path.1
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn extract_projection_document(
    document: &SettingsBytecode,
    target: &[String],
    exclusions: &[ProjectTarget],
    allowed: Option<&HashSet<String>>,
) -> Result<SettingsBytecode> {
    let root = find_document_target(document, target)?;
    let target_selector =
        ProjectTarget::from_parts(target.to_vec(), active_target_ordinals(target));
    let excluded_roots = exclusions
        .iter()
        .filter(|path| target_is_within(path, &target_selector))
        .map(|path| {
            find_document_target_optional_with_ordinals(
                document,
                &path.segments(),
                &path.ordinals(),
            )
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<HashSet<_>>();
    let paths = allowed.map_or_else(Vec::new, |_| projection_instance_path_parts(document));
    let children = settings_children_by_parent(document);
    let mut selected = Vec::new();
    let mut stack = vec![root];
    while let Some(index) = stack.pop() {
        if index != root && excluded_roots.contains(&index) {
            continue;
        }
        let instance = &document.instances[index];
        let identity_allowed = allowed.is_none_or(|identities| {
            identities.contains(&instance.settings_id)
                || identities.contains(&projection_path_identity(
                    &paths[index],
                    &instance.class_name,
                ))
        });
        if index != root && !identity_allowed {
            if let Some(identities) = allowed {
                let mut descendants = children[index].clone();
                let mut visited = HashSet::new();
                while let Some(descendant) = descendants.pop() {
                    if !visited.insert(descendant) {
                        continue;
                    }
                    let descendant_instance = &document.instances[descendant];
                    if identities.contains(&descendant_instance.settings_id)
                        || identities.contains(&projection_path_identity(
                            &paths[descendant],
                            &descendant_instance.class_name,
                        ))
                    {
                        bail!(
                            "Owned instance '{}' was moved beneath unknown instance '{}'; move it back into its owned hierarchy before syncing",
                            descendant_instance.name,
                            instance.name
                        );
                    }
                    descendants.extend(children[descendant].iter().copied());
                }
            }
            continue;
        }
        selected.push(index);
        for child in children[index].iter().rev() {
            stack.push(*child);
        }
    }
    Ok(extracted_settings_document(document, &selected))
}

pub(super) fn extracted_settings_document(
    document: &SettingsBytecode,
    selected: &[usize],
) -> SettingsBytecode {
    let index_map = selected
        .iter()
        .enumerate()
        .map(|(new, old)| (*old, new))
        .collect::<HashMap<_, _>>();
    let above = |row: &usize| document.instances[*row].parent_index;
    let mut root = std::iter::successors(Some(selected[0]), above)
        .map(|row| document.instances[row].name.as_str())
        .collect::<Vec<_>>();
    root.reverse();
    let extracted = Extracted {
        root,
        indices: &index_map,
        rows: (selected.iter().enumerate())
            .map(|(new, old)| (document.instances[*old].settings_id.as_str(), new))
            .collect(),
    };
    let mut instances = selected
        .iter()
        .map(|old| {
            let mut instance = document.instances[*old].clone();
            instance.parent_index = instance
                .parent_index
                .and_then(|parent| index_map.get(&parent).copied());
            for record in [&mut instance.properties, &mut instance.attributes] {
                visit_reference_objects_mut(record, |reference| extracted.settle(reference));
            }
            instance
        })
        .collect::<Vec<_>>();
    instances[0].parent_index = None;
    SettingsBytecode {
        version: document.version,
        instances,
    }
}

/// The instances taken out of a service: the names from it to their root, and
/// their new rows by the old ones and by id.
struct Extracted<'a> {
    root: Vec<&'a str>,
    indices: &'a HashMap<usize, usize>,
    rows: HashMap<&'a str, usize>,
}

impl Extracted<'_> {
    /// Gives a reference to one of the instances its new row in place of its
    /// path, which starts at the service. Any other goes by its path alone.
    fn settle(&self, reference: &mut Map<String, Value>) {
        let id = ["settingsId", "instanceId"].map(|key| reference.get(key));
        let id = id.into_iter().flatten().find_map(Value::as_str);
        let path = reference.get("pathSegments").and_then(Value::as_array);
        let inside = path.is_none_or(|path| {
            let mut names = path.iter().map(Value::as_str);
            self.root
                .iter()
                .all(|name| names.next() == Some(Some(name)))
        });
        let old = reference.get("instanceIndex").and_then(Value::as_u64);
        let row = match id {
            Some(id) => self.rows.get(id),
            None => old.and_then(|old| self.indices.get(&(usize::try_from(old).ok()? - 1))),
        };
        if let Some(row) = row.filter(|_| inside) {
            reference.remove("pathSegments");
            reference.remove("pathOrdinals");
            reference.insert("instanceIndex".to_string(), json!(row + 1));
        } else {
            reference.remove("instanceIndex");
        }
    }
}

pub(super) fn projection_instance_paths(document: &SettingsBytecode) -> Vec<Vec<String>> {
    projection_instance_path_parts(document)
        .into_iter()
        .map(|(segments, _)| segments)
        .collect()
}

pub(super) fn projection_instance_path_parts(
    document: &SettingsBytecode,
) -> Vec<(Vec<String>, Vec<usize>)> {
    projection_instance_path_parts_from_instances(&document.instances)
}

fn projection_instance_path_parts_from_instances(
    instances: &[SettingsBytecodeInstance],
) -> Vec<(Vec<String>, Vec<usize>)> {
    let mut occurrences = AHashMap::<(Option<usize>, &str), usize>::new();
    let ordinals = (instances.iter())
        .map(|instance| {
            let place = (instance.parent_index, instance.name.as_str());
            let occurrence = occurrences.entry(place).or_insert(0);
            *occurrence += 1;
            *occurrence
        })
        .collect::<Vec<_>>();
    let path = |at| {
        let way = way_to(instances, at);
        let names = way.iter().map(|at| instances[*at].name.clone());
        (
            names.collect(),
            way.iter().map(|at| ordinals[*at]).collect(),
        )
    };
    (0..instances.len()).map(path).collect()
}

type BaselineFilterEntry = (SettingsBytecodeInstance, Option<String>, String);

fn projection_filter_path(target: &[String], path: &[String]) -> String {
    let segments = if path.starts_with(target) {
        path.to_vec()
    } else {
        target
            .iter()
            .chain(path.iter().skip(1))
            .cloned()
            .collect::<Vec<_>>()
    };
    filter_path_segments(&segments)
}

/// The instances of the `baseline` that Studio's `document` lacks and the
/// `rules` leave there, each with the id of its parent, and whether it only
/// holds others of them.
fn filtered_baseline_deletions(
    rules: &[FilterRule],
    document: &SettingsBytecode,
    baseline: Option<&SettingsBytecode>,
    baseline_by_id: &HashMap<String, BaselineFilterEntry>,
) -> Result<Vec<(SettingsBytecodeInstance, Option<String>, bool)>> {
    let mut lacking = Vec::new();
    let Some(baseline) = baseline else {
        return Ok(lacking);
    };
    let present = document
        .instances
        .iter()
        .map(|instance| &instance.settings_id)
        .collect::<HashSet<_>>();
    let mut restore = HashSet::new();
    for instance in &baseline.instances {
        if present.contains(&instance.settings_id) {
            continue;
        }
        let Some((baseline_instance, _, path)) = baseline_by_id.get(&instance.settings_id) else {
            continue;
        };
        let candidate = owned_filter_candidate(baseline_instance, path.clone());
        if !filter_allows_scope(
            rules,
            FilterDirection::StudioToFiles,
            &candidate.borrowed(),
            FilterScope::Instance,
        )? {
            restore.insert(instance.settings_id.clone());
        }
    }
    let mut anchors = HashSet::new();
    let mut pending = restore.iter().cloned().collect::<Vec<_>>();
    while let Some(id) = pending.pop() {
        let Some((_, parent, _)) = baseline_by_id.get(&id) else {
            continue;
        };
        let Some(parent) = parent else {
            continue;
        };
        if present.contains(parent) || restore.contains(parent) || !anchors.insert(parent.clone()) {
            continue;
        }
        pending.push(parent.clone());
    }
    for instance in &baseline.instances {
        let id = &instance.settings_id;
        if !restore.contains(id) && !anchors.contains(id) {
            continue;
        }
        let Some((original, parent_id, _)) = baseline_by_id.get(id) else {
            continue;
        };
        let mut output = original.clone();
        let is_anchor = anchors.contains(id) && !restore.contains(id);
        if is_anchor {
            output.properties.clear();
            output.attributes.clear();
        }
        lacking.push((output, parent_id.clone(), is_anchor));
    }
    Ok(lacking)
}

#[derive(Clone, Copy)]
enum FilteredFieldKind {
    Property,
    Attribute,
}

impl FilteredFieldKind {
    fn scope(self, name: &str) -> FilterScope<'_> {
        match self {
            Self::Property => FilterScope::Property(name),
            Self::Attribute => FilterScope::Attribute(name),
        }
    }
}

fn apply_reverse_field_filters(
    rules: &[FilterRule],
    candidate: &OwnedFilterCandidate,
    baseline_candidate: Option<&OwnedFilterCandidate>,
    fields: &mut Map<String, Value>,
    baseline_fields: Option<&Map<String, Value>>,
    kind: FilteredFieldKind,
) -> Result<()> {
    let names = fields
        .keys()
        .chain(baseline_fields.into_iter().flat_map(Map::keys))
        .cloned()
        .collect::<BTreeSet<_>>();
    for name in names {
        if filter_allows_candidate_pair(
            rules,
            FilterDirection::StudioToFiles,
            candidate,
            baseline_candidate,
            kind.scope(&name),
        )? {
            continue;
        }
        if let Some(value) = baseline_fields.and_then(|fields| fields.get(&name)) {
            fields.insert(name, value.clone());
        } else {
            fields.remove(&name);
        }
    }
    Ok(())
}

/// Takes the instances and values of `document` that the filters of the
/// project leave in Studio as the `baseline` has them, and gives the ids of
/// those whose scripts go by it too. Where there are any, or instances go or
/// come, `before` gets the document as its instances stood.
fn apply_reverse_filters(
    loaded: &LoadedProject,
    target: &[String],
    (document, baseline): (&mut SettingsBytecode, Option<&SettingsBytecode>),
    before: impl FnOnce(&SettingsBytecode) -> Result<()>,
) -> Result<Vec<String>> {
    if loaded.project.filters.is_empty() {
        return Ok(Vec::new());
    }
    let mut left = Vec::new();
    let baseline_by_id = baseline
        .map(|baseline| {
            let paths = projection_instance_paths(baseline);
            let reference_paths = projection_instance_path_parts(baseline);
            baseline
                .instances
                .iter()
                .enumerate()
                .map(|(index, instance)| {
                    let mut instance = instance.clone();
                    stabilize_instance_references(&mut instance, &reference_paths, |index| {
                        baseline
                            .instances
                            .get(index)
                            .map(|instance| instance.settings_id.as_str())
                    });
                    let parent_id = instance
                        .parent_index
                        .and_then(|parent| baseline.instances.get(parent))
                        .map(|parent| parent.settings_id.clone());
                    let path = projection_filter_path(target, &paths[index]);
                    (instance.settings_id.clone(), (instance, parent_id, path))
                })
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let mut parent_ids = document
        .instances
        .iter()
        .map(|instance| {
            instance
                .parent_index
                .and_then(|parent| document.instances.get(parent))
                .map(|parent| parent.settings_id.clone())
        })
        .collect::<Vec<_>>();
    stabilize_document_references(document);
    let paths = projection_instance_paths(document);
    let mut allowed = vec![true; document.instances.len()];
    for index in 0..document.instances.len() {
        let instance = document.instances[index].clone();
        let candidate =
            owned_filter_candidate(&instance, projection_filter_path(target, &paths[index]));
        let baseline_candidate = baseline_by_id
            .get(&instance.settings_id)
            .map(|(baseline, _, path)| owned_filter_candidate(baseline, path.clone()));
        allowed[index] = filter_allows_candidate_pair(
            &loaded.project.filters,
            FilterDirection::StudioToFiles,
            &candidate,
            baseline_candidate.as_ref(),
            FilterScope::Instance,
        )?;
        let with_source = allowed[index]
            && filter_allows_candidate_pair(
                &loaded.project.filters,
                FilterDirection::StudioToFiles,
                &candidate,
                baseline_candidate.as_ref(),
                FilterScope::Property("Source"),
            )?;
        if !with_source && baseline_candidate.is_some() {
            left.push(instance.settings_id.clone());
        }
        if allowed[index] {
            let baseline_instance = baseline_by_id
                .get(&instance.settings_id)
                .map(|(instance, _, _)| instance);
            apply_reverse_field_filters(
                &loaded.project.filters,
                &candidate,
                baseline_candidate.as_ref(),
                &mut document.instances[index].properties,
                baseline_instance.map(|instance| &instance.properties),
                FilteredFieldKind::Property,
            )?;
            apply_reverse_field_filters(
                &loaded.project.filters,
                &candidate,
                baseline_candidate.as_ref(),
                &mut document.instances[index].attributes,
                baseline_instance.map(|instance| &instance.attributes),
                FilteredFieldKind::Attribute,
            )?;
        }
    }
    let restored =
        filtered_baseline_deletions(&loaded.project.filters, document, baseline, &baseline_by_id)?;
    let stands = restored.is_empty() && !allowed.contains(&false);
    if !stands || !left.is_empty() {
        before(document)?;
    }
    if stands {
        return Ok(left);
    }
    let held = document.instances.len();
    for (instance, parent, is_anchor) in restored {
        document.instances.push(instance);
        parent_ids.push(parent);
        allowed.push(is_anchor);
    }
    let restored = document.instances[held..].iter();
    left.extend(restored.map(|instance| instance.settings_id.clone()));
    let mut keep = allowed.clone();
    let indices_by_id = document
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for index in 0..document.instances.len() {
        if !keep[index] {
            continue;
        }
        let mut parent_id = parent_ids[index].as_deref();
        let mut seen = HashSet::new();
        while let Some(id) = parent_id {
            let Some(parent) = indices_by_id.get(id).copied() else {
                break;
            };
            if !seen.insert(parent) {
                break;
            }
            keep[parent] = true;
            parent_id = parent_ids[parent].as_deref();
        }
    }
    let mut remove = HashSet::new();
    for index in 0..document.instances.len() {
        if allowed[index] {
            continue;
        }
        let instance = &document.instances[index];
        if let Some((original, parent_id, _)) = baseline_by_id.get(&instance.settings_id) {
            document.instances[index].clone_from(original);
            parent_ids[index].clone_from(parent_id);
        } else if keep[index] {
            document.instances[index].properties.clear();
            document.instances[index].attributes.clear();
        } else {
            remove.insert(index);
        }
    }
    let kept = (0..document.instances.len())
        .filter(|index| !remove.contains(index))
        .collect::<Vec<_>>();
    let mut instances = kept
        .iter()
        .map(|old| document.instances[*old].clone())
        .collect::<Vec<_>>();
    let kept_parent_ids = kept
        .iter()
        .map(|old| parent_ids[*old].clone())
        .collect::<Vec<_>>();
    let mut indices_by_id = HashMap::new();
    for (index, instance) in instances.iter().enumerate() {
        if indices_by_id
            .insert(instance.settings_id.clone(), index)
            .is_some()
        {
            bail!(
                "Filtered projection contains duplicate settings id '{}'",
                instance.settings_id
            );
        }
    }
    for (index, instance) in instances.iter_mut().enumerate() {
        instance.parent_index = match kept_parent_ids[index].as_deref() {
            Some(parent_id) => Some(*indices_by_id.get(parent_id).with_context(|| {
                format!(
                    "Filtered projection cannot restore parent '{}' for '{}'",
                    parent_id, instance.settings_id
                )
            })?),
            None => None,
        };
        reindex_reference_indices(&mut instance.properties, &indices_by_id);
        reindex_reference_indices(&mut instance.attributes, &indices_by_id);
    }
    document.instances = instances;
    Ok(left)
}

pub(super) fn stabilize_reference_indices(
    record: &mut Map<String, Value>,
    instances: &[SettingsBytecodeInstance],
) {
    let paths = projection_instance_path_parts_from_instances(instances);
    stabilize_reference_indices_with_paths(record, &paths, |index| {
        instances
            .get(index)
            .map(|instance| instance.settings_id.as_str())
    });
}

pub(super) fn stabilize_reference_indices_with_paths<'a>(
    record: &mut Map<String, Value>,
    paths: &[(Vec<String>, Vec<usize>)],
    settings_id: impl Fn(usize) -> Option<&'a str>,
) {
    crate::settings::bytecode::stabilize_reference_objects(record, |object, index| {
        if let (Some(settings_id), Some((path_segments, path_ordinals))) =
            (settings_id(index), paths.get(index))
        {
            object.insert(
                "settingsId".to_string(),
                Value::String(settings_id.to_string()),
            );
            object.insert(
                "pathSegments".to_string(),
                Value::Array(path_segments.iter().cloned().map(Value::String).collect()),
            );
            object.insert(
                "pathOrdinals".to_string(),
                Value::Array(path_ordinals.iter().map(|value| json!(value)).collect()),
            );
        }
    });
}

fn stabilize_instance_references<'a>(
    instance: &mut SettingsBytecodeInstance,
    paths: &[(Vec<String>, Vec<usize>)],
    settings_id: impl Copy + Fn(usize) -> Option<&'a str>,
) {
    stabilize_reference_indices_with_paths(&mut instance.properties, paths, settings_id);
    stabilize_reference_indices_with_paths(&mut instance.attributes, paths, settings_id);
}

fn stabilize_document_references(document: &mut SettingsBytecode) {
    let paths = projection_instance_path_parts(document);
    let ids = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    for instance in &mut document.instances {
        stabilize_instance_references(instance, &paths, |index| ids.get(index).map(String::as_str));
    }
}

fn projection_sources(
    root: &Path,
    document: &SettingsBytecode,
) -> Result<HashMap<String, ReverseSource>> {
    let service = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.as_str())
        .context("Projected settings have no root")?;
    let service_dir = root.join(service);
    let mut reconciled = document.clone();
    let paths = merge_editor_source_files_into_document(&mut reconciled, service, &service_dir)?;
    let mut output = HashMap::new();
    for (settings_id, path) in paths {
        let text = super::lent::read_script(&path)
            .with_context(|| format!("Failed to read projected source {}", path.display()))?;
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("luau")
            .to_string();
        let spec = infer_editor_source_path_spec_in_service(&service_dir, service, &path);
        let source = ReverseSource {
            text,
            extension,
            in_folder: spec.is_some_and(|spec| spec.is_init),
        };
        output.insert(settings_id, source);
    }
    Ok(output)
}

fn restore_project_owned_fields(
    fields: &[ProjectionFieldOwner],
    owner_target: &[String],
    place: &ProjectPlace,
    output: &mut SettingsBytecode,
) -> Result<()> {
    let field_owners = (fields.iter())
        .filter(|owner| owner.target.starts_with(owner_target))
        .collect::<Vec<_>>();
    let destination = &place.folder;
    let mut canonical = if field_owners.is_empty() {
        None
    } else if place.store.is_file() {
        Some(SettingsBytecode::read_file(&place.store)?)
    } else {
        match destination
            .extension()
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("renium") if destination.is_file() => {
                Some(SettingsBytecode::read_file(destination)?)
            }
            Some("rbxm" | "rbxmx") if destination.is_file() => Some(
                crate::rbx::model::read_settings_model_document(destination)?,
            ),
            _ => None,
        }
    };
    if let Some(canonical) = canonical.as_mut() {
        stabilize_document_references(canonical);
    }
    let output_root_name = output
        .instances
        .first()
        .map(|instance| instance.name.clone())
        .context("Projected owner has no root instance")?;
    let mut id_remap = HashMap::new();
    for owner in field_owners {
        let mut local_target = vec![output_root_name.clone()];
        local_target.extend(owner.target.iter().skip(owner_target.len()).cloned());
        let find = |document: &SettingsBytecode| {
            find_document_target_optional_with_ordinals(document, &local_target, &[])
        };
        let Some(output_index) = find(output)? else {
            continue;
        };
        let canonical_index = canonical
            .as_ref()
            .and_then(|canonical| {
                canonical.instances.iter().position(|instance| {
                    instance.settings_id == output.instances[output_index].settings_id
                })
            })
            .or(canonical.as_ref().map(find).transpose()?.flatten());
        let canonical_instance = canonical_index.and_then(|index| {
            canonical
                .as_ref()
                .and_then(|canonical| canonical.instances.get(index))
        });
        let projected_id = output.instances[output_index].settings_id.clone();
        if owner.settings_id
            && let Some(canonical_instance) = canonical_instance
            && projected_id != canonical_instance.settings_id
        {
            id_remap.insert(projected_id, canonical_instance.settings_id.clone());
            output.instances[output_index]
                .settings_id
                .clone_from(&canonical_instance.settings_id);
        }
        if owner.class_name
            && let Some(canonical_instance) = canonical_instance
        {
            output.instances[output_index]
                .class_name
                .clone_from(&canonical_instance.class_name);
        }
        for property in &owner.properties {
            // A file that gives the hour gives all of it, while one that gives
            // a part of a CFrame leaves the rest to the store.
            let class_name = output.instances[output_index].class_name.as_str();
            let whole = crate::bytecode::property_derived_from(class_name, property)
                .filter(|saved| *saved != "CFrame");
            // Studio tells the hour under either name.
            for property in std::iter::once(property.as_str()).chain(whole) {
                let held = canonical_instance.and_then(|held| held.properties.get(property));
                let properties = &mut output.instances[output_index].properties;
                match held {
                    Some(value) => drop(properties.insert(property.to_string(), value.clone())),
                    None => drop(properties.remove(property)),
                }
            }
        }
        for attribute in &owner.attributes {
            if let Some(value) =
                canonical_instance.and_then(|instance| instance.attributes.get(attribute))
            {
                output.instances[output_index]
                    .attributes
                    .insert(attribute.clone(), value.clone());
            } else {
                output.instances[output_index].attributes.remove(attribute);
            }
        }
        if owner.tags {
            if let Some(value) =
                canonical_instance.and_then(|instance| instance.properties.get("Tags"))
            {
                output.instances[output_index]
                    .properties
                    .insert("Tags".to_string(), value.clone());
            } else {
                output.instances[output_index].properties.remove("Tags");
            }
        }
    }
    let service = store_service(output).map(str::to_string);
    if !id_remap.is_empty() {
        for instance in &mut output.instances {
            remap_record_reference_ids(&mut instance.properties, &id_remap, service.as_deref());
            remap_record_reference_ids(&mut instance.attributes, &id_remap, service.as_deref());
        }
    }
    let indices_by_id = output
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for instance in &mut output.instances {
        for record in [&mut instance.properties, &mut instance.attributes] {
            match service.as_deref() {
                Some(service) => reindex_store_reference_indices(record, &indices_by_id, service),
                None => reindex_reference_indices(record, &indices_by_id),
            }
        }
    }
    Ok(())
}

/// `sides` is what Studio holds there and what the files make, where a store
/// that is not there yet is only wanted for a difference: a package gets none.
fn plan_reverse_owner(
    loaded: &LoadedProject,
    place: &ProjectPlace,
    document: &SettingsBytecode,
    sides: Option<(SettingsBytecode, SettingsBytecode)>,
    projected_sources: &HashMap<String, ReverseSource>,
    plan: &mut ReversePlan,
) -> Result<()> {
    let destination = &place.folder;
    if path_extension_is(destination, &["rbxm", "rbxmx"]) {
        let bytes = reverse_model_bytes(destination, document, projected_sources)?;
        return plan.write(destination.clone(), bytes);
    }
    if path_extension_is(destination, &["renium"]) {
        return plan.write(destination.clone(), encode_settings_bytecode(document)?);
    }
    if destination.is_file() || path_extension_is(destination, &["lua", "luau"]) {
        let source = (document.instances.first())
            .and_then(|instance| projected_sources.get(&instance.settings_id));
        if source.is_none() && plan.is_new(destination) {
            // Studio has no script yet where this one goes.
            plan.removals.insert(destination.clone());
            return Ok(());
        }
        let source = source.context("Projected script owner has no source")?;
        return plan.write(destination.clone(), source.text.as_bytes().to_vec());
    }
    let naming = Arc::new(ProjectScriptNaming {
        apart: cached_script_naming(destination).apart,
        ..project_script_naming(&loaded.project)
    });
    let needs_none = |(studio, files)| !place.store.is_file() && documents_alike(studio, files);
    if !sides.is_some_and(needs_none) {
        plan.write(place.store.clone(), encode_settings_bytecode(document)?)?;
    }
    let is_gone = |path: &Path| plan.is_gone(path);
    let scripts = (document, projected_sources, &naming);
    for (path, source) in reverse_script_plan(destination, scripts, &is_gone)? {
        plan.write(path, source.into_bytes())?;
    }
    let found = place.found(loaded)?;
    plan.removals.extend(place.scripts(loaded, &found)?);
    plan.drop_folders(loaded, place, document, &found)
}

/// The bytes of the model file at `destination` that hold `document`: those it
/// has where they say the same.
pub(super) fn reverse_model_bytes(
    destination: &Path,
    document: &SettingsBytecode,
    sources: &HashMap<String, ReverseSource>,
) -> Result<Vec<u8>> {
    let mut model = document.clone();
    let there = crate::rbx::model::read_settings_model_document(destination)?;
    restore_model_roots(&there, &mut model)?;
    for instance in &mut model.instances {
        if let Some(source) = sources.get(&instance.settings_id) {
            instance
                .properties
                .insert("Source".to_string(), Value::String(source.text.clone()));
        }
    }
    validate_settings_model_internal_references(&model, &destination.to_string_lossy())?;
    let binary = path_extension_is(destination, &["rbxm"]);
    let bytes = crate::rbx::model::encode_settings_model(&model, binary)?;
    let held = crate::rbx::model::decode_settings_model(&bytes, binary)?;
    match documents_alike(there, held) {
        true => fs::read(destination)
            .with_context(|| format!("Failed to read {}", destination.display())),
        false => Ok(bytes),
    }
}

/// Gives a staged model the roots its file has: the project names a single
/// one, and holds several in a folder.
fn restore_model_roots(there: &SettingsBytecode, model: &mut SettingsBytecode) -> Result<()> {
    // The ways to the instances change with the roots, their ids do not.
    let ids = (model.instances.iter())
        .map(|instance| instance.settings_id.clone())
        .collect::<HashSet<_>>();
    for instance in &mut model.instances {
        for record in [&mut instance.properties, &mut instance.attributes] {
            visit_reference_objects_mut(record, |reference| {
                let id = reference.get("settingsId").and_then(Value::as_str);
                if id.is_some_and(|id| ids.contains(id)) {
                    reference.remove("pathSegments");
                    reference.remove("pathOrdinals");
                }
            });
        }
    }
    let is_root = |instance: &&SettingsBytecodeInstance| instance.parent_index.is_none();
    let roots = there.instances.iter().filter(is_root).collect::<Vec<_>>();
    let top = (model.instances.iter())
        .position(|instance| instance.parent_index.is_none())
        .context("The model has no instance")?;
    if let [root] = roots[..] {
        model.instances[top].name.clone_from(&root.name);
        return Ok(());
    }
    let in_top = |instance: &&SettingsBytecodeInstance| instance.parent_index == Some(top);
    let left = model.instances.iter().filter(in_top).count();
    if left < 2 {
        bail!(
            "The model file held {} instances side by side and would hold {left}, which the project then takes for the folder itself",
            roots.len()
        );
    }
    model.instances.remove(top);
    for instance in &mut model.instances {
        instance.parent_index = match instance.parent_index {
            Some(parent) if parent == top => None,
            Some(parent) if parent > top => Some(parent - 1),
            parent => parent,
        };
    }
    let indices_by_id = model
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for instance in &mut model.instances {
        reindex_reference_indices(&mut instance.properties, &indices_by_id);
        reindex_reference_indices(&mut instance.attributes, &indices_by_id);
    }
    Ok(())
}

fn reverse_script_plan(
    root: &Path,
    (document, sources, naming): (
        &SettingsBytecode,
        &HashMap<String, ReverseSource>,
        &Arc<ProjectScriptNaming>,
    ),
    is_gone: &dyn Fn(&Path) -> bool,
) -> Result<Vec<(PathBuf, String)>> {
    let children = settings_children_by_parent(document);
    let roots = document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| instance.parent_index.is_none().then_some(index))
        .collect::<Vec<_>>();
    let mut output = Vec::new();
    let mut context = ReverseScriptPlanContext {
        document,
        children: &children,
        sources,
        naming,
        is_gone,
        output: &mut output,
    };
    let mut used_root_names = AHashSet::new();
    let mut next_root_suffix = AHashMap::new();
    for index in &roots {
        let directory = if roots.len() == 1 {
            root.to_path_buf()
        } else {
            root.join(unique_child_stem(
                &document.instances[*index].name,
                &document.instances[*index].class_name,
                &mut used_root_names,
                &mut next_root_suffix,
            ))
        };
        plan_reverse_script_node(&mut context, *index, &directory, true, None)?;
    }
    Ok(output)
}

struct ReverseScriptPlanContext<'a> {
    document: &'a SettingsBytecode,
    children: &'a [Vec<usize>],
    sources: &'a HashMap<String, ReverseSource>,
    naming: &'a Arc<ProjectScriptNaming>,
    /// `ReversePlan::is_gone`
    is_gone: &'a dyn Fn(&Path) -> bool,
    output: &'a mut Vec<(PathBuf, String)>,
}

fn plan_reverse_script_node(
    context: &mut ReverseScriptPlanContext<'_>,
    index: usize,
    parent: &Path,
    is_root: bool,
    named: Option<&Named>,
) -> Result<()> {
    let stem = named.map(|named| &*named.stem);
    let instance = &context.document.instances[index];
    let source = context.sources.get(&instance.settings_id);
    let in_folder =
        !context.children[index].is_empty() || source.is_some_and(|source| source.in_folder);
    let child_root = if let Some(source) = source {
        let suffix = reverse_script_suffix(instance, context.naming, &source.extension)?;
        let named_file = named.and_then(|named| named.file.as_ref());
        let mut path = if is_root {
            parent.join(format!("init{suffix}"))
        } else if let Some(file) = named_file {
            parent.join(file)
        } else if in_folder {
            let directory = parent.join(stem.unwrap_or(&instance.name));
            directory.join(format!("init{suffix}"))
        } else {
            parent.join(format!("{}{suffix}", stem.unwrap_or(&instance.name)))
        };
        // Studio has it as that file gave it.
        let as_it_was = path.with_extension("lua");
        if named_file.is_none() && !path.is_file() && (context.is_gone)(&as_it_was) {
            path = as_it_was;
        }
        context.output.push((path, source.text.clone()));
        if in_folder && !is_root {
            parent.join(stem.unwrap_or(&instance.name))
        } else {
            parent.to_path_buf()
        }
    } else if is_root {
        parent.to_path_buf()
    } else {
        parent.join(stem.unwrap_or(&instance.name))
    };
    let (document, children) = (context.document, context.children);
    let children = &children[index];
    let names = children.iter().map(|child| {
        let child = &document.instances[*child];
        (&*child.name, &*child.class_name)
    });
    let below = context.children;
    let sibling = |at: usize| Sibling::of(document, children[at], below, None, true);
    let disk = Disk {
        is_file: &|path| path.is_file() || (context.is_gone)(path),
        is_dir: &|path| path.is_dir(),
    };
    let naming = || Arc::clone(context.naming);
    let named = name_children(&child_root, names, naming, sibling, disk);
    for (child, named) in children.iter().zip(&named) {
        plan_reverse_script_node(context, *child, &child_root, false, Some(named))?;
    }
    Ok(())
}

fn reverse_script_suffix(
    instance: &SettingsBytecodeInstance,
    naming: &ProjectScriptNaming,
    extension: &str,
) -> Result<String> {
    let run_context = instance
        .properties
        .get("RunContext")
        .and_then(run_context_name);
    let suffix = if instance.class_name == "Script"
        && run_context.is_some_and(|value| value.eq_ignore_ascii_case("Client"))
    {
        &naming.client_run_context_suffix
    } else if instance.class_name == "Script"
        && run_context.is_some_and(|value| value.eq_ignore_ascii_case("Plugin"))
    {
        &naming.plugin_suffix
    } else {
        match instance.class_name.as_str() {
            "Script" => &naming.server_suffix,
            "LocalScript" => &naming.client_suffix,
            "ModuleScript" => &naming.module_suffix,
            class_name => bail!("{class_name} is not a script class"),
        }
    };
    Ok(format!("{suffix}.{extension}"))
}

pub fn syncback_project_adapters(loaded: &LoadedProject, check: bool) -> Result<usize> {
    let projection = stage_adapter_syncback_projection(loaded)?;
    syncback_project_adapters_from_root(loaded, projection.root(), check)
}

pub(super) fn stage_adapter_syncback_projection(loaded: &LoadedProject) -> Result<ProjectionStage> {
    let mut loaded = loaded.clone();
    loaded.project.adapters.clear();
    stage_project(&loaded)
}

pub fn syncback_project_adapters_from_root(
    loaded: &LoadedProject,
    source_root: &Path,
    check: bool,
) -> Result<usize> {
    let plan = plan_adapter_syncback(loaded, source_root)?;
    let source_changes = plan.writes.len();
    let changed = source_changes + usize::from(plan.baseline_changed);
    if check && changed > 0 {
        let mut changed_paths = plan
            .writes
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>();
        if plan.baseline_changed {
            changed_paths.push(plan.baseline_path.display().to_string());
        }
        bail!(
            "Adapter source files are stale: {}",
            changed_paths.join(", ")
        );
    }
    if !check {
        let mut writes = plan.writes;
        if plan.baseline_changed {
            writes.push((plan.baseline_path, plan.baseline_bytes));
        }
        if !writes.is_empty() {
            write_file_transaction(&writes)?;
        }
    }
    Ok(source_changes)
}

pub(super) struct AdapterSyncbackPlan {
    pub(super) writes: Vec<(PathBuf, Vec<u8>)>,
    pub(super) baseline_path: PathBuf,
    baseline_bytes: Vec<u8>,
    pub(super) baseline_changed: bool,
}

pub(super) fn plan_adapter_syncback(
    loaded: &LoadedProject,
    source_root: &Path,
) -> Result<AdapterSyncbackPlan> {
    validate_project(loaded)?;
    let mut writes = Vec::new();
    let (baseline_path, mut baseline) = load_adapter_baseline(loaded)?;
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::ToProject {
            continue;
        }
        with_project_target(&adapter.target, |target| {
            let format = adapter_format(adapter)?;
            let service = target
                .first()
                .context("Adapter target must include a service")?;
            let settings_path = service_settings_path(&source_root.join(service));
            if !settings_path.is_file() {
                bail!(
                    "Cannot sync back adapter {} because {} does not exist",
                    adapter.target,
                    settings_path.display()
                );
            }
            let source = loaded.root.join(&adapter.source);
            let document = SettingsBytecode::read_file(&settings_path)?;
            if find_document_target_optional(&document, target)?.is_none() {
                // The projection creates a two-way target from its file;
                // until a pull records Studio's copy in the store there is
                // nothing to sync back.
                if adapter.direction == AdapterDirection::TwoWay {
                    return Ok(());
                }
                bail!(
                    "Cannot sync back adapter {} because {} has no {} yet; rbx pl pulls it from Studio",
                    adapter.target,
                    settings_path.display(),
                    target.join(".")
                );
            }
            let current = match fs::read(&source) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Failed to read {}", source.display()));
                }
            };
            let key = adapter_key(adapter);
            let previous = baseline.entries.get(&key);
            let model_json_hierarchical = if format == AdapterFormat::ModelJson {
                Some(match current.as_deref() {
                    Some(bytes) => model_json_bytes_are_hierarchical(bytes)?,
                    None => previous
                        .and_then(|entry| entry.model_json_hierarchical)
                        .unwrap_or(true),
                })
            } else {
                None
            };
            let bytes =
                reversible_bytes(&source, format, &document, target, model_json_hierarchical)?;
            let source_hash = current.as_deref().map(sha256_hex);
            let target_hash = sha256_hex(&bytes);
            let mut write_target = adapter.direction == AdapterDirection::FromProject;
            let mut update_baseline = write_target;
            if adapter.direction == AdapterDirection::TwoWay {
                if let Some(previous) = previous {
                    let source_changed = source_hash
                        .as_ref()
                        .is_none_or(|hash| *hash != previous.source_hash);
                    let target_changed = target_hash != previous.target_hash;
                    let values_match = source_hash.as_ref() == Some(&target_hash);
                    if current.is_none() {
                        if target_changed {
                            bail!(
                                "Two-way adapter conflict for '{}': {} was removed and {} changed since the last successful sync",
                                adapter.target,
                                source.display(),
                                settings_path.display()
                            );
                        }
                        write_target = true;
                        update_baseline = true;
                    } else {
                        match (source_changed, target_changed, values_match) {
                            (true, false, _) | (false, false, false) => {}
                            (false, true, _) => {
                                write_target = true;
                                update_baseline = true;
                            }
                            (true, true, false) => {
                                bail!(
                                    "Two-way adapter conflict for '{}': both {} and {} changed since the last successful sync",
                                    adapter.target,
                                    source.display(),
                                    settings_path.display()
                                );
                            }
                            (_, _, true) => update_baseline = true,
                        }
                    }
                } else {
                    write_target = true;
                    update_baseline = true;
                }
            }
            if write_target && current.as_deref() != Some(bytes.as_slice()) {
                writes.push((source, bytes));
            }
            if update_baseline {
                baseline.entries.insert(
                    key,
                    AdapterBaselineEntry {
                        source_hash: if write_target {
                            target_hash.clone()
                        } else {
                            source_hash.context("Adapter source disappeared during syncback")?
                        },
                        target_hash,
                        format: Some(format.as_str().to_string()),
                        output: previous.and_then(|entry| entry.output.clone()),
                        output_hash: previous.and_then(|entry| entry.output_hash.clone()),
                        output_owned: previous.is_some_and(|entry| entry.output_owned),
                        model_json_hierarchical,
                    },
                );
            }
            Ok(())
        })?;
    }
    let baseline_bytes = serde_json::to_vec_pretty(&baseline)?;
    let baseline_changed =
        read_file_if_present(&baseline_path)?.as_deref() != Some(baseline_bytes.as_slice());
    Ok(AdapterSyncbackPlan {
        writes,
        baseline_path,
        baseline_bytes,
        baseline_changed,
    })
}

pub(super) fn reversible_bytes(
    source: &Path,
    format: AdapterFormat,
    document: &SettingsBytecode,
    target: &[String],
    model_json_hierarchical: Option<bool>,
) -> Result<Vec<u8>> {
    match format {
        AdapterFormat::Text => {
            let index = find_document_target(document, target)?;
            let instance = &document.instances[index];
            if instance.class_name != "StringValue" {
                bail!(
                    "{} fills a {}, expected StringValue",
                    source.display(),
                    instance.class_name
                );
            }
            Ok(instance
                .properties
                .get("Value")
                .and_then(Value::as_str)
                .context("StringValue adapter target is missing a string Value")?
                .as_bytes()
                .to_vec())
        }
        AdapterFormat::Csv => {
            let index = find_document_target(document, target)?;
            let instance = &document.instances[index];
            if instance.class_name != "LocalizationTable" {
                bail!(
                    "{} fills a {}, expected LocalizationTable",
                    source.display(),
                    instance.class_name
                );
            }
            let contents = instance
                .properties
                .get("Contents")
                .and_then(Value::as_str)
                .context("LocalizationTable adapter target is missing string Contents")?;
            localization_json_to_csv(contents, "")
        }
        AdapterFormat::ModelJson => {
            let hierarchical = match model_json_hierarchical {
                Some(hierarchical) => hierarchical,
                None if source.is_file() => model_json_source_is_hierarchical(source)?,
                None => true,
            };
            export_model_json(document, target, hierarchical)
        }
        _ => unreachable!("validation rejects non-reversible adapter formats"),
    }
}

pub(super) fn write_file_transaction(writes: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    let originals = writes
        .iter()
        .map(|(path, _)| read_file_if_present(path))
        .collect::<Result<Vec<_>>>()?;
    for (index, (path, bytes)) in writes.iter().enumerate() {
        if let Err(error) = atomic_write_file(path, bytes) {
            let mut rollback_errors = Vec::new();
            for rollback in (0..index).rev() {
                let rollback_path = &writes[rollback].0;
                if let Err(rollback_error) =
                    restore_file_snapshot(rollback_path, originals[rollback].as_deref())
                {
                    rollback_errors.push(format!("{}: {rollback_error}", rollback_path.display()));
                }
            }
            if rollback_errors.is_empty() {
                return Err(error);
            }
            return Err(error).context(format!(
                "Adapter rollback was incomplete: {}",
                rollback_errors.join("; ")
            ));
        }
    }
    Ok(())
}

fn model_json_source_is_hierarchical(source: &Path) -> Result<bool> {
    model_json_bytes_are_hierarchical(&reach(source, |at| fs::read(at))?)
}

pub(super) fn model_json_bytes_are_hierarchical(bytes: &[u8]) -> Result<bool> {
    let text = std::str::from_utf8(bytes).context("Model JSON is not UTF-8")?;
    let value = parse_jsonc_value(text)?;
    let object = value
        .as_object()
        .context("Model JSON root must be an object")?;
    Ok(!object.get("instances").is_some_and(Value::is_array))
}

fn export_model_instance_values(
    document: &SettingsBytecode,
    reference_paths: &[(Vec<String>, Vec<usize>)],
    instance: &SettingsBytecodeInstance,
) -> (Map<String, Value>, Map<String, Value>, Value) {
    let mut properties = instance.properties.clone();
    let mut attributes = instance.attributes.clone();
    let settings_id = |index: usize| {
        document
            .instances
            .get(index)
            .map(|instance| instance.settings_id.as_str())
    };
    stabilize_reference_indices_with_paths(&mut properties, reference_paths, settings_id);
    stabilize_reference_indices_with_paths(&mut attributes, reference_paths, settings_id);
    let tags = properties
        .remove("Tags")
        .unwrap_or(Value::Array(Vec::new()));
    (properties, attributes, tags)
}

pub(super) fn export_model_json(
    document: &SettingsBytecode,
    target: &[String],
    hierarchical: bool,
) -> Result<Vec<u8>> {
    let target_index = find_document_target(document, target)?;
    let children = settings_children_by_parent(document);
    let reference_paths = projection_instance_path_parts(document);
    if hierarchical {
        let root = export_hierarchical_model_json_node(
            document,
            &children,
            &reference_paths,
            target_index,
            false,
        );
        return Ok((serde_json::to_string_pretty(&root)? + "\n").into_bytes());
    }
    let mut indices = Vec::new();
    let mut stack = children
        .get(target_index)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    while let Some(index) = stack.pop() {
        indices.push(index);
        if let Some(child_indices) = children.get(index) {
            stack.extend(child_indices.iter().rev().copied());
        }
    }
    let included = indices.iter().copied().collect::<BTreeSet<_>>();
    let instances = indices
        .into_iter()
        .map(|index| {
            let instance = &document.instances[index];
            let (properties, attributes, tags) =
                export_model_instance_values(document, &reference_paths, instance);
            json!({
                "id": instance.settings_id,
                "name": instance.name,
                "className": instance.class_name,
                "parentId": instance.parent_index
                    .filter(|parent| included.contains(parent))
                    .map(|parent| document.instances[parent].settings_id.clone()),
                "properties": properties,
                "attributes": attributes,
                "tags": tags,
            })
        })
        .collect::<Vec<_>>();
    Ok((serde_json::to_string_pretty(&json!({
        "schemaVersion": 1,
        "instances": instances,
    }))? + "\n")
        .into_bytes())
}

fn export_hierarchical_model_json_node(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    reference_paths: &[(Vec<String>, Vec<usize>)],
    index: usize,
    include_name: bool,
) -> Value {
    let instance = &document.instances[index];
    let (properties, attributes, tags) =
        export_model_instance_values(document, reference_paths, instance);
    let child_values = children
        .get(index)
        .into_iter()
        .flatten()
        .map(|child| {
            export_hierarchical_model_json_node(document, children, reference_paths, *child, true)
        })
        .collect::<Vec<_>>();
    let mut output = Map::from_iter([
        (
            "id".to_string(),
            Value::String(id_in_file(&instance.settings_id).to_string()),
        ),
        (
            "className".to_string(),
            Value::String(instance.class_name.clone()),
        ),
        ("properties".to_string(), Value::Object(properties)),
        ("attributes".to_string(), Value::Object(attributes)),
        ("tags".to_string(), tags),
        ("children".to_string(), Value::Array(child_values)),
    ]);
    if include_name {
        output.insert("name".to_string(), Value::String(instance.name.clone()));
    }
    Value::Object(output)
}

pub(super) fn watch_adapters(loaded: &LoadedProject, interval_ms: u64) -> Result<()> {
    let project_path = loaded.path.clone();
    let mut watcher = FileWatcher::new(4_096)?;
    // Watched before they are read, so that an edit during a build has the next.
    let build = |inputs: &mut BTreeSet<PathBuf>, watcher: &mut FileWatcher| {
        let loaded = load_project(Some(&project_path), None)?;
        validate_project(&loaded)?;
        let now = adapter_watch_inputs(&loaded)?;
        let (directories, files) = now.iter().cloned().partition(|input| input.is_dir());
        watcher.set_inputs(&files, &directories)?;
        *inputs = now;
        build_adapters(&loaded, false)
    };
    let mut inputs = BTreeSet::new();
    build(&mut inputs, &mut watcher)?;
    println!("Watching {} adapter inputs", inputs.len());
    let debounce = Duration::from_millis(interval_ms.clamp(25, 60_000));
    loop {
        let mut relevant = false;
        loop {
            if watcher.take_overflowed() {
                break;
            }
            let event = watcher.receiver().recv()??;
            relevant |= event.paths.iter().any(|path| {
                let path = absolute_path(path);
                inputs.iter().any(|input| {
                    let input = absolute_path(input);
                    path == input || input.is_dir() && path.starts_with(&input)
                })
            });
            if !relevant {
                continue;
            }
            while let Ok(event) = watcher.receiver().recv_timeout(debounce) {
                event?;
            }
            break;
        }
        if let Err(error) = build(&mut inputs, &mut watcher) {
            eprintln!("Adapter build failed: {error:#}");
        }
    }
}

fn adapter_watch_inputs(loaded: &LoadedProject) -> Result<BTreeSet<PathBuf>> {
    let mut inputs = loaded.own_files();
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let source = loaded.root.join(&adapter.source);
        inputs.insert(source.clone());
        if adapter_format(adapter)? == AdapterFormat::NestedProject && source.is_file() {
            let nested = load_nested_project(&source)?;
            inputs.insert(nested.path.clone());
            inputs.extend(project_source_roots(&nested)?);
        }
    }
    Ok(inputs)
}

/// A store that Git holds changes with none of the hours its project file gives,
/// under whichever name Studio told them.
#[cfg(windows)]
#[cfg(test)]
#[test]
fn a_staged_file_is_dated_while_another_program_reads_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let file = crate::tests::support::temp_dir("dated").join("Door.luau");
    fs::write(&file, "return 1").unwrap();
    let share_for_reading = 1;
    let mut reads = fs::OpenOptions::new();
    let _read = reads.read(true).share_mode(share_for_reading).open(&file);
    assert!(!is_as_dated(&file) && fs::write(&file, "").is_err());
    date_staged(&file).unwrap();
    assert!(is_as_dated(&file));
}

#[cfg(test)]
#[test]
fn a_store_keeps_its_hour_where_the_project_file_gives_it() -> Result<()> {
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;
    let root = crate::tests::support::temp_dir("owned-hour");
    let _cleanup = crate::system::files::OnDrop::new(|| drop(fs::remove_dir_all(&root)));
    let store = root.join("Lighting.renium");
    let lighting = |values: Value| {
        let mut row =
            SettingsBytecodeInstance::new("l".into(), "Lighting".into(), "Lighting".into(), None);
        row.properties = values.as_object().cloned().unwrap_or_default();
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![row],
        }
    };
    let owner = ProjectionFieldOwner {
        target: vec!["Lighting".into()],
        file: root.join("default.project.json"),
        pointer: Vec::new(),
        class_name: false,
        settings_id: false,
        properties: BTreeSet::from(["ClockTime".to_string()]),
        attributes: BTreeSet::new(),
        tags: false,
    };
    let place = ProjectPlace {
        folder: root.join("Lighting"),
        store: store.clone(),
        of_source_root: true,
    };
    let told = json!({"ClockTime": 7, "TimeOfDay": "07:00:00", "FogEnd": 9});
    for held in [
        json!({"ClockTime": 14}),
        json!({"TimeOfDay": "14:00:00"}),
        json!({}),
    ] {
        fs::write(&store, encode_settings_bytecode(&lighting(held.clone()))?)?;
        let mut output = lighting(told.clone());
        let target = ["Lighting".to_string()];
        restore_project_owned_fields(std::slice::from_ref(&owner), &target, &place, &mut output)?;
        let mut kept = output.instances.remove(0).properties;
        assert_eq!(kept.remove("FogEnd"), Some(json!(9)));
        assert_eq!(Value::Object(kept), held);
    }
    Ok(())
}

/// What a pull is compared with takes the scripts where they are. With files of
/// another time in place for a moment it keeps their text.
#[test]
fn a_comparison_copies_scripts_only_where_their_files_change() -> Result<()> {
    let root = crate::tests::support::temp_dir("compared-scripts");
    let project = json!({"name": "a", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Shared": {"$path": "shared"}}}});
    fs::write(root.join("default.project.json"), project.to_string())?;
    fs::create_dir(root.join("shared"))?;
    let services = BTreeSet::from(["ReplicatedStorage".to_string()]);
    let loaded = load_project(Some(&root), None)?;
    for (copies, now) in [(false, "return 2"), (true, "return 1")] {
        fs::write(root.join("shared/Main.luau"), "return 1")?;
        let made = Composed::of(&loaded, &services, (None, copies))?;
        let staged = made.stage.root().join("ReplicatedStorage/Shared/Main.luau");
        assert_eq!(staged.exists(), copies);
        fs::write(root.join("shared/Main.luau"), "return 2")?;
        let sources = made.services.sources("ReplicatedStorage")?;
        let texts = sources.values().map(|source| &*source.text);
        assert_eq!(texts.collect::<Vec<_>>(), [now]);
    }
    Ok(())
}

#[test]
fn a_model_file_keeps_its_references_where_the_project_names_it_otherwise() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let file = crate::tests::support::temp_dir("renamed-model").join("lib.rbxmx");
    let document = |root: &str, word: &str| {
        let mut text = settings_instance("b", "Word", "StringValue", Some(0));
        text.properties.insert("Value".into(), json!(word));
        let mut link = settings_instance("c", "Link", "ObjectValue", Some(0));
        let to = json!({
            "_type": "Ref", "settingsId": "b",
            "pathSegments": [root, "Word"], "pathOrdinals": [1, 1],
        });
        link.properties.insert("Value".into(), to);
        settings_document(vec![
            settings_instance("a", root, "Folder", None),
            text,
            link,
        ])
    };
    let before = crate::rbx::model::encode_settings_model(&document("lib", "before"), false)?;
    fs::write(&file, &before)?;
    let now = reverse_model_bytes(&file, &document("Named", "after"), &HashMap::new())?;
    let text = String::from_utf8(before)?;
    assert_eq!(String::from_utf8(now)?, text.replace("before", "after"));
    Ok(())
}

#[cfg(test)]
mod lost_folder_tests {
    use super::*;
    use crate::automation::reconcile::is_source_path;
    use crate::system::files::sha256_hex;
    use crate::system::listing::ListedOnce;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    fn project(name: &str, file: &str, text: &str) -> Result<LoadedProject> {
        let root = temp_dir(name);
        // Only a folder that is there is mapped as one.
        fs::create_dir(root.join("map"))?;
        fs::write(root.join(file), text)?;
        load_project(None, Some(&root))
    }

    #[test]
    fn what_the_files_lost_is_put_back_until_it_is_known_what_studio_has() -> Result<()> {
        let tree = r#"{"name":"P","tree":{"$className":"DataModel"}}"#;
        let loaded = project("put-back", "default.project.json", tree)?;
        let at = |path: &str| loaded.root.join(path);
        fs::create_dir(at("old"))?;
        let mut last = SyncedFiles {
            path: at(".renium/reconcile/p.pull.rmp"),
            ..SyncedFiles::default()
        };
        let library = r#"{"name":"Twin","tree":{"$path":"lib"}}"#;
        let mut hashes = PathMap::default();
        let files = [
            ("libs/Twin/default.project.json", library),
            ("libs/Twin/In.luau", "return 1"),
            ("old/Kit/init.luau", "return 2"),
            ("Half/init.luau", "return 3"),
            ("Half/init.meta.json", "{ }"),
        ];
        for (path, text) in files {
            let digest = match is_source_path(Path::new(path)) {
                true => sha256_hex(text.as_bytes()),
                false => last.keep(Path::new(path), text)?,
            };
            hashes.insert(path.into(), digest);
        }
        last.hashes = Arc::new(hashes);
        last.lost = [("libs/Twin", true), ("old/Kit", false), ("Half", false)]
            .map(|(folder, is_described)| (folder.into(), is_described))
            .to_vec();
        let _held = ListedOnce::begin();
        let listed = || -> Result<Vec<String>> {
            let listing = Listing::of(&loaded.root);
            let files = listing.all_under(&loaded.root)?.iter();
            let files = files.map(|file| path_slash(file.strip_prefix(&loaded.root).unwrap()));
            Ok(files.filter(|file| file.contains('/')).collect())
        };
        let has = |listed: Vec<String>| files.map(|(file, _)| listed.iter().any(|it| it == file));
        assert_eq!(has(listed()?), [false; 5]);

        let lost = PutBack::of(&loaded, &last)?;
        let folders = [
            ([at("libs/Twin"), at("libs")], true),
            ([at("old/Kit"), at("old/Kit")], false),
            ([at("Half"), at("Half")], true),
        ];
        assert_eq!(lost.folders, folders);
        assert_eq!(has(listed()?), [true; 5]);
        for (path, text) in files {
            let wanted = match is_source_path(Path::new(path)) {
                true => NOT_IN_STUDIO,
                false => text,
            };
            assert_eq!(fs::read_to_string(at(path))?, wanted, "{path}");
        }
        let described = ["libs", "libs/Twin", "libs/Twin/lib", "old", "Half"];
        let described = described.map(|folder| lost.has_described_in(&at(folder)));
        assert_eq!(described, [true, true, false, false, true]);

        fs::write(at("Half/init.luau"), "return 4")?;
        let told = |folder: &str, kind| Unheld {
            service: "ReplicatedStorage".into(),
            path: at(folder),
            kind,
            note: None,
        };
        let mut unheld = vec![
            told("libs/Twin", UnheldKind::Gone),
            told("Half", UnheldKind::Changed),
            told("other", UnheldKind::Gone),
        ];
        lost.settle(&mut unheld)?;
        let left = unheld.iter().map(|it| it.path.clone()).collect::<Vec<_>>();
        assert_eq!(left, [at("Half"), at("other")]);
        assert_eq!(has(listed()?), [false, false, false, true, true]);
        assert!(!at("libs").exists() && at("old").is_dir() && !at("old/Kit").exists());
        assert_eq!(fs::read_to_string(at("Half/init.luau"))?, "return 4");
        Ok(())
    }

    /// A folder goes with its instance, unless something in it makes no
    /// instance: that it stays is told then. Of one that files of instances
    /// keep nothing is told.
    #[test]
    fn a_folder_studio_lacks_stays_for_files_that_make_no_instance() -> Result<()> {
        let tree = r#"{"schemaVersion":1,"globIgnorePaths":["map/Skipped","map/Void"],
            "syncRules":[{"pattern":"**/*.story","use":"txt"}],
            "tree":{"Workspace":{"$path":"map"}}}"#;
        let loaded = project("kept-folders", "renium.project.jsonc", tree)?;
        let place = ProjectPlace::of_source(loaded.root.join("map"));
        for file in [
            "Doc/README.md",
            "Known/README.md",
            "Skipped/README.md",
            "Code/Old.luau",
            "Values/Part.meta.json",
            "Said/Thing.story",
            "Library/Kit.project.json",
        ] {
            let file = place.folder.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, "{}")?;
        }
        for folder in ["Empty", "Void"] {
            fs::create_dir(place.folder.join(folder))?;
        }
        let document = settings_document(vec![
            settings_instance("w", "Workspace", "Workspace", None),
            settings_instance("k", "Known", "Folder", Some(0)),
        ]);
        let mut plan = ReversePlan::default();
        let found = Found::in_folder(&place.folder)?;
        plan.drop_folders(&loaded, &place, &document, &found)?;
        assert_eq!(plan.folders, [place.folder.join("Empty")]);
        let told = plan.unheld.iter().map(|it| (&*it.service, &*it.path));
        let doc = place.folder.join("Doc");
        assert_eq!(told.collect::<Vec<_>>(), [("Workspace", &*doc)]);
        assert!(plan.unheld[0].kind == UnheldKind::Absent);
        Ok(())
    }
}
